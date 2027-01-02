use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::num::NonZeroU32;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use lune_domain::flows::{FlowTitle, GitOid};
use lune_protocol::github::{GitHubPullPage, PullNumber, PullPage, PullRequest, State};
use lune_protocol::telemetry::parse_rfc3339_utc;
use serde::Deserialize;

use crate::api;
use crate::checks;
use crate::git;
use crate::log;
use crate::program::{self, Ran, Wanted};

use super::{
    Based, Closes, GhMergeState, GhMergeability, GhPullComment, GhPullReview, GhReviewDecision,
    Pulled, RepositoryName, collect_pull_posts, flow_merge_state, flow_mergeable,
};

pub const CONCURRENT_MAX: usize = 4;

pub const REST_CAPACITY: u32 = 40;
pub const REST_REFILL_PER_MIN: u32 = 180;

pub const GRAPHQL_CAPACITY: u32 = 40;
pub const GRAPHQL_REFILL_PER_MIN: u32 = 80;

pub const GRAPHQL_USAGE_WINDOW_SECS: u32 = 3600;
const USAGE_BUCKETS: usize = 60;
const USAGE_BUCKET_SECS: u64 = 60;
const USAGE_CALLERS_MAX: usize = 64;
const USAGE_CALLER_OVERFLOW: &str = "other";

const QUOTA_COUNTERS_MAX: usize = 8;
const QUOTA_WINDOW_SECS: u64 = 3600;
const QUOTA_RESERVE_PERCENT: u64 = 5;
const QUOTA_RESERVE_TRICKLE_PERMILLE: u64 = 100;
const QUOTA_SHARE_PERCENT_MAX: u64 = 50;
const QUOTA_PROBE_IDLE_AFTER_SECS: u64 = 300;
const BACKGROUND_FULL_HEALTH_PERMILLE: u64 = 850;
const BACKGROUND_STOP_HEALTH_PERMILLE: u64 = 350;
const PACED_REFILL_MILLI_PER_SEC_MIN: u64 = 17;

pub const BACKOFF_INITIAL: Duration = Duration::from_secs(15);
pub const BACKOFF_MAX: Duration = Duration::from_mins(5);
pub const RESET_WAIT_MAX: Duration = Duration::from_mins(15);
pub const JITTER_PERCENT: u32 = 20;

pub const PR_CACHE_TTL: Duration = Duration::from_secs(15);
pub const PR_CACHE_MAX: usize = 512;
pub(super) const FINISHED_PULLS_MAX: usize = 512;

pub const ETAG_CACHE_MAX: usize = 256;
pub const ETAG_BODY_MAX: usize = 512 * 1024;

pub const ACQUIRE_WAIT_MAX: Duration = Duration::from_secs(10);

const BATCH_PULLS_MAX: usize = 50;
const BATCH_REPOS_MAX: usize = 256;
const UNSUPPORTED_HOSTS_MAX: usize = 64;
pub const BRANCHES_PER_BATCH_MAX: usize = 25;
const HEADS_PER_BRANCH_MAX: usize = 30;

const _: () = assert!(CONCURRENT_MAX > 0);
const _: () = assert!(REST_CAPACITY > 0);
const _: () = assert!(REST_REFILL_PER_MIN > 0);
const _: () = assert!(GRAPHQL_CAPACITY > 0);
const _: () = assert!(GRAPHQL_REFILL_PER_MIN > 0);
const _: () = assert!(BACKOFF_INITIAL.as_secs() > 0);
const _: () = assert!(BACKOFF_INITIAL.as_secs() <= BACKOFF_MAX.as_secs());
const _: () = assert!(BACKOFF_MAX.as_secs() <= RESET_WAIT_MAX.as_secs());
const _: () = assert!(PR_CACHE_MAX > 0);
const _: () = assert!(FINISHED_PULLS_MAX > 0);
const _: () = assert!(ETAG_CACHE_MAX > 0);
const _: () = assert!(ETAG_BODY_MAX > 0);
const _: () = assert!(BATCH_PULLS_MAX > 0);
const _: () = assert!(BATCH_REPOS_MAX > 0);
const _: () = assert!(UNSUPPORTED_HOSTS_MAX > 0);
const _: () = assert!(BRANCHES_PER_BATCH_MAX > 0);
const _: () = assert!(HEADS_PER_BRANCH_MAX > 0);
const _: () = assert!(USAGE_BUCKETS as u64 * USAGE_BUCKET_SECS == GRAPHQL_USAGE_WINDOW_SECS as u64);
const _: () = assert!(USAGE_CALLERS_MAX > 0);
const _: () = assert!(QUOTA_COUNTERS_MAX >= 2);
const _: () = assert!(QUOTA_RESERVE_PERCENT > 0);
const _: () = assert!(QUOTA_RESERVE_PERCENT < 50);
const _: () = assert!(QUOTA_RESERVE_TRICKLE_PERMILLE > 0);
const _: () = assert!(QUOTA_RESERVE_TRICKLE_PERMILLE <= 250);
const _: () = assert!(QUOTA_SHARE_PERCENT_MAX > 0);
const _: () = assert!(QUOTA_SHARE_PERCENT_MAX <= 50);
const _: () = assert!(QUOTA_PROBE_IDLE_AFTER_SECS > 0);
const _: () = assert!(BACKGROUND_STOP_HEALTH_PERMILLE < BACKGROUND_FULL_HEALTH_PERMILLE);
const _: () = assert!(BACKGROUND_FULL_HEALTH_PERMILLE <= 1000);
const _: () = assert!(PACED_REFILL_MILLI_PER_SEC_MIN > 0);

const RATE_LIMIT_MARKERS: [&str; 10] = [
    "api rate limit already exceeded",
    "secondary rate limit",
    "exceeded a secondary",
    "rate limit exceeded",
    "rate_limit",
    "rate_limited",
    "abuse detection",
    "too many requests",
    "http 429",
    "wait a few minutes before you try again",
];

const BATCH_OPEN_PULLS_QUERY: &str = "query($owner: String!, $name: String!, $first: Int!) { \
    rateLimit { limit remaining resetAt cost } \
    repository(owner: $owner, name: $name) { \
        pullRequests(states: [OPEN], first: $first, orderBy: {field: UPDATED_AT, direction: DESC}) { \
            pageInfo { hasNextPage } \
            nodes { \
                number \
                state \
                isDraft \
                url \
                title \
                baseRefName \
                headRefName \
                headRefOid \
                author { login } \
                headRepository { name } \
                headRepositoryOwner { login } \
                mergeable \
                mergeStateStatus \
                reviewDecision \
                closingIssuesReferences(first: 10) { nodes { url } } \
                comments(last: 20) { \
                    nodes { \
                        id \
                        url \
                        createdAt \
                        authorAssociation \
                        author { __typename login } \
                    } \
                } \
                reviews(last: 20) { \
                    nodes { \
                        id \
                        url \
                        state \
                        submittedAt \
                        authorAssociation \
                        author { __typename login } \
                    } \
                } \
                commits(last: 1) { \
                    nodes { \
                        commit { \
                            oid \
                            statusCheckRollup { \
                                contexts(first: 100) { \
                                    pageInfo { hasNextPage } \
                                    nodes { \
                                        __typename \
                                        ... on CheckRun { \
                                            name \
                                            status \
                                            conclusion \
                                            detailsUrl \
                                            startedAt \
                                            completedAt \
                                            checkSuite { workflowRun { workflow { name } } } \
                                        } \
                                        ... on StatusContext { \
                                            context \
                                            state \
                                            targetUrl \
                                            createdAt \
                                        } \
                                    } \
                                } \
                            } \
                            checkSuites(first: 100) { \
                                totalCount \
                                pageInfo { hasNextPage } \
                                nodes { \
                                    status \
                                    app { databaseId slug } \
                                    checkRuns(filterBy: { checkType: LATEST }) { totalCount } \
                                } \
                            } \
                        } \
                    } \
                } \
            } \
        } \
    } \
}";

fn branch_pulls_query(aliases: &[String]) -> String {
    let variables = aliases
        .iter()
        .map(|alias| format!(", ${alias}: String!"))
        .collect::<Vec<_>>()
        .concat();
    let newest = "orderBy: {field: CREATED_AT, direction: DESC}";
    let branches = aliases
        .iter()
        .map(|alias| {
            format!(
                "{alias}: repository(owner: $owner, name: $name) {{ \
                    heads: pullRequests(headRefName: ${alias}, first: {HEADS_PER_BRANCH_MAX}, {newest}) {{ \
                        nodes {{ ...Head }} \
                    }} \
                    open: pullRequests(baseRefName: ${alias}, states: [OPEN], first: 1, {newest}) {{ \
                        nodes {{ number }} \
                    }} \
                    merged: pullRequests(baseRefName: ${alias}, states: [MERGED], first: 1, {newest}) {{ \
                        nodes {{ number }} \
                    }} \
                }} "
            )
        })
        .collect::<Vec<_>>()
        .concat();
    format!(
        "query($owner: String!, $name: String!{variables}) {{ \
            rateLimit {{ limit remaining resetAt cost }} \
            {branches}\
        }} \
        fragment Head on PullRequest {{ \
            state \
            isDraft \
            url \
            baseRefName \
            headRefName \
            headRefOid \
            author {{ login }} \
            headRepository {{ name }} \
            headRepositoryOwner {{ login }} \
        }}"
    )
}

pub trait Clock: Send + Sync {
    fn now(&self) -> Instant;
    fn unix_secs(&self) -> u64;
}

pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }

    fn unix_secs(&self) -> u64 {
        unix_now_secs()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PollTier {
    Landing,
    Background,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallerUsage {
    pub caller: String,
    pub requests: u64,
    pub points: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GraphQlUsageSnapshot {
    pub window_secs: u32,
    pub requests: u64,
    pub points: u64,
    pub callers: Vec<CallerUsage>,
}

impl GraphQlUsageSnapshot {
    #[must_use]
    pub fn to_api(&self) -> api::GraphQlUsage {
        api::GraphQlUsage {
            window_secs: self.window_secs,
            requests: self.requests,
            points: self.points,
            callers: self
                .callers
                .iter()
                .map(|entry| api::GraphQlCallerUsage {
                    caller: entry.caller.clone(),
                    requests: entry.requests,
                    points: entry.points,
                })
                .collect(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resource {
    Rest,
    GraphQl,
}

impl Resource {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Resource::Rest => "REST",
            Resource::GraphQl => "GraphQL",
        }
    }
}

impl fmt::Display for Resource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BudgetConfig {
    pub concurrent_max: usize,
    pub rest_capacity: u32,
    pub rest_refill_per_min: u32,
    pub graphql_capacity: u32,
    pub graphql_refill_per_min: u32,
    pub backoff_initial: Duration,
    pub backoff_max: Duration,
    pub jitter_percent: u32,
    pub pr_cache_ttl: Duration,
    pub acquire_wait_max: Duration,
}

impl Default for BudgetConfig {
    fn default() -> BudgetConfig {
        BudgetConfig {
            concurrent_max: CONCURRENT_MAX,
            rest_capacity: REST_CAPACITY,
            rest_refill_per_min: REST_REFILL_PER_MIN,
            graphql_capacity: GRAPHQL_CAPACITY,
            graphql_refill_per_min: GRAPHQL_REFILL_PER_MIN,
            backoff_initial: BACKOFF_INITIAL,
            backoff_max: BACKOFF_MAX,
            jitter_percent: JITTER_PERCENT,
            pr_cache_ttl: PR_CACHE_TTL,
            acquire_wait_max: ACQUIRE_WAIT_MAX,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QuotaInfo {
    pub limit: u32,
    pub remaining: u32,
    pub reset_secs: u64,
}

impl QuotaInfo {
    #[must_use]
    pub const fn try_new(limit: u32, remaining: u32, reset_secs: u64) -> Option<QuotaInfo> {
        if limit == 0 {
            return None;
        }
        let clamped = if remaining > limit { limit } else { remaining };
        Some(QuotaInfo {
            limit,
            remaining: clamped,
            reset_secs,
        })
    }

    #[must_use]
    pub fn to_api(self) -> api::GitHubQuota {
        api::GitHubQuota {
            limit: self.limit,
            remaining: self.remaining,
            reset_secs: self.reset_secs,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BudgetSnapshot {
    pub rest: Option<QuotaInfo>,
    pub graphql: Option<QuotaInfo>,
    pub in_flight: u32,
    pub concurrent_max: u32,
    pub backoff_until_secs: Option<u64>,
    pub rate_limit_hits: u64,
    pub requests_total: u64,
    pub cache_hits: u64,
    pub etag_304s: u64,
}

impl BudgetSnapshot {
    #[must_use]
    pub fn to_api(&self) -> api::GitHubBudget {
        api::GitHubBudget {
            rest: self.rest.map(QuotaInfo::to_api),
            graphql: self.graphql.map(QuotaInfo::to_api),
            in_flight: self.in_flight,
            concurrent_max: self.concurrent_max,
            backoff_until_secs: self.backoff_until_secs,
            rate_limit_hits: self.rate_limit_hits,
            requests_total: self.requests_total,
            cache_hits: self.cache_hits,
            etag_304s: self.etag_304s,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RateLimitHit {
    pub resource: Resource,
    pub retry_after: Duration,
    pub reset_secs: Option<u64>,
    pub caller: String,
    pub why: String,
}

impl fmt::Display for RateLimitHit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "GitHub {} rate limit ({}, retry in {}s): {}",
            self.resource,
            self.caller,
            self.retry_after.as_secs().max(1),
            self.why
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GitHubError {
    RateLimited(RateLimitHit),
    Failed(String),
}

impl GitHubError {
    #[must_use]
    pub fn rate_limited(&self) -> Option<&RateLimitHit> {
        match self {
            GitHubError::RateLimited(hit) => Some(hit),
            GitHubError::Failed(_) => None,
        }
    }
}

impl fmt::Display for GitHubError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GitHubError::RateLimited(hit) => fmt::Display::fmt(hit, f),
            GitHubError::Failed(why) => f.write_str(why),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResponseHeaders {
    pub etag: Option<String>,
    pub retry_after_secs: Option<u64>,
    pub ratelimit_limit: Option<u32>,
    pub ratelimit_remaining: Option<u32>,
    pub ratelimit_reset_secs: Option<u64>,
    pub ratelimit_resource: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawResponse {
    pub status: Option<u16>,
    pub headers: ResponseHeaders,
    pub body: Vec<u8>,
    pub stderr: Vec<u8>,
    pub success: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GraphQlField {
    String(String),
    Int(u32),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RestRequest<'a> {
    Get {
        host: &'a str,
        path: &'a str,
        if_none_match: Option<&'a str>,
        accept: Option<&'a str>,
    },
    GraphQl {
        host: &'a str,
        query: &'a str,
        fields: Vec<(&'a str, GraphQlField)>,
    },
}

struct Batch<'a> {
    cost: u32,
    query: &'a str,
    fields: Vec<(&'a str, GraphQlField)>,
}

pub trait Transport: Send + Sync {
    fn execute(&self, request: &RestRequest<'_>, limit: Duration) -> Result<RawResponse, String>;
}

pub struct GhTransport;

impl Transport for GhTransport {
    fn execute(&self, request: &RestRequest<'_>, limit: Duration) -> Result<RawResponse, String> {
        let mut gh = Command::new("gh");
        let asked = match request {
            RestRequest::Get {
                host,
                path,
                if_none_match,
                accept,
            } => {
                gh.args(["api", "--hostname", host, path, "-i"]);
                if let Some(etag) = if_none_match {
                    gh.args(["-H", &format!("If-None-Match: {etag}")]);
                }
                if let Some(accept) = accept {
                    gh.args(["-H", &format!("Accept: {accept}")]);
                }
                format!("gh api --hostname {host} {path}")
            }
            RestRequest::GraphQl {
                host,
                query,
                fields,
            } => {
                gh.args(["api", "--hostname", host, "graphql", "-i"]);
                for (key, value) in fields {
                    match value {
                        GraphQlField::String(text) => {
                            gh.args(["-f", &format!("{key}={text}")]);
                        }
                        GraphQlField::Int(number) => {
                            gh.args(["-F", &format!("{key}={number}")]);
                        }
                    }
                }
                gh.args(["-f", &format!("query={query}")]);
                format!("gh api --hostname {host} graphql")
            }
        };
        let ran = program::run(git::local(&mut gh), limit)
            .map_err(|error| format!("{asked} could not be run: {error}"))?;
        match ran {
            Ran::Stuck => Err(format!("{asked}: it did not answer in time")),
            Ran::Ended {
                status,
                stdout,
                stderr,
            } => {
                let (http_status, headers, body) = parse_http_include(&stdout);
                Ok(RawResponse {
                    status: http_status,
                    headers,
                    body,
                    stderr,
                    success: status.success(),
                })
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CachedPull {
    Found {
        pulled: Box<Pulled>,
        suites_checked: bool,
    },
    Missing,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CachedPagePull {
    pub pulled: Pulled,
    pub suites_checked: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BatchOutcome {
    Fetched {
        pulls: Vec<CachedPagePull>,
        has_more: bool,
    },
    Unsupported,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BranchPulls {
    heads: Vec<Pulled>,
    based: Based,
}

impl BranchPulls {
    #[must_use]
    pub fn pull_from(&self, head: &RepositoryName) -> Option<&Pulled> {
        let head = repo_name_key(head);
        let from = |pulled: &&Pulled| {
            pulled
                .head_repository
                .as_ref()
                .is_some_and(|repository| repo_name_key(repository) == head)
        };
        let mut newest = self.heads.iter().filter(from);
        newest
            .clone()
            .find(|pulled| pulled.pull_request.is_open())
            .or_else(|| newest.next())
    }

    #[must_use]
    pub fn based(&self) -> Based {
        self.based
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BranchPullsOutcome {
    Fetched(HashMap<String, BranchPulls>),
    Unsupported,
}

#[derive(Clone, Debug)]
struct TokenBucket {
    tokens_milli: u64,
    capacity_milli: u64,
    refill_per_sec_milli: u64,
    last_refill: Instant,
}

impl TokenBucket {
    fn new(capacity: u32, refill_per_min: u32, now: Instant) -> TokenBucket {
        assert!(capacity > 0);
        assert!(refill_per_min > 0);
        let capacity_milli = u64::from(capacity) * 1000;
        let refill_per_sec_milli = (u64::from(refill_per_min) * 1000).div_ceil(60);
        TokenBucket {
            tokens_milli: capacity_milli,
            capacity_milli,
            refill_per_sec_milli,
            last_refill: now,
        }
    }

    fn refill_with_rate(&mut self, now: Instant, refill_per_sec_milli: u64) {
        if now <= self.last_refill {
            return;
        }
        let elapsed_ms = now
            .duration_since(self.last_refill)
            .as_millis()
            .min(u128::from(u64::MAX)) as u64;
        if elapsed_ms == 0 {
            return;
        }
        let added = elapsed_ms
            .saturating_mul(refill_per_sec_milli.max(1))
            .div_euclid(1000);
        if added > 0 {
            self.tokens_milli = self
                .tokens_milli
                .saturating_add(added)
                .min(self.capacity_milli);
            self.last_refill = now;
        }
    }

    fn cap_tokens(&mut self, max_tokens_milli: u64, now: Instant) {
        if self.tokens_milli > max_tokens_milli {
            self.tokens_milli = max_tokens_milli;
            if now > self.last_refill {
                self.last_refill = now;
            }
        }
        assert!(self.tokens_milli <= self.capacity_milli);
    }

    fn try_take_with_rate(
        &mut self,
        cost: u32,
        now: Instant,
        rate_cap_milli: Option<u64>,
    ) -> Result<(), Duration> {
        let effective_rate = rate_cap_milli
            .map_or(self.refill_per_sec_milli, |cap| {
                self.refill_per_sec_milli.min(cap.max(1))
            })
            .max(1);
        assert!(effective_rate > 0);
        self.refill_with_rate(now, effective_rate);
        let needed = u64::from(cost.max(1)) * 1000;
        let capped = needed.min(self.capacity_milli);
        if self.tokens_milli >= capped {
            self.tokens_milli -= capped;
            return Ok(());
        }
        let deficit = capped - self.tokens_milli;
        let wait_ms = deficit.saturating_mul(1000).div_ceil(effective_rate);
        Err(Duration::from_millis(wait_ms.max(1)))
    }
}

#[derive(Clone, Copy, Debug)]
struct TrackedCounter {
    limit: u32,
    observed_remaining: u32,
    unreported_spent: u32,
    reset_secs: u64,
}

impl TrackedCounter {
    fn from_info(info: QuotaInfo) -> TrackedCounter {
        assert!(info.limit > 0);
        assert!(info.remaining <= info.limit);
        TrackedCounter {
            limit: info.limit,
            observed_remaining: info.remaining,
            unreported_spent: 0,
            reset_secs: info.reset_secs,
        }
    }

    fn effective_remaining(self) -> u32 {
        self.observed_remaining
            .saturating_sub(self.unreported_spent)
    }

    fn to_quota_info(self) -> QuotaInfo {
        let remaining = self.effective_remaining();
        assert!(remaining <= self.limit);
        QuotaInfo {
            limit: self.limit,
            remaining,
            reset_secs: self.reset_secs,
        }
    }
}

#[derive(Clone, Debug, Default)]
struct QuotaTracker {
    counters: Vec<TrackedCounter>,
    last: Option<QuotaInfo>,
    last_observed_secs: Option<u64>,
}

impl QuotaTracker {
    fn observe(&mut self, info: QuotaInfo, now_secs: u64) {
        assert!(info.limit > 0);
        assert!(info.remaining <= info.limit);
        self.last = Some(info);
        self.last_observed_secs = Some(now_secs);
        self.counters.retain(|entry| entry.reset_secs > now_secs);
        if info.reset_secs > now_secs {
            if let Some(existing) = self
                .counters
                .iter_mut()
                .find(|entry| entry.reset_secs == info.reset_secs)
            {
                existing.limit = info.limit;
                existing.observed_remaining = existing.observed_remaining.min(info.limit);
                if info.remaining <= existing.observed_remaining {
                    existing.observed_remaining = info.remaining;
                    existing.unreported_spent = 0;
                } else {
                    existing.unreported_spent =
                        existing.unreported_spent.min(existing.observed_remaining);
                }
                assert!(existing.observed_remaining <= existing.limit);
                assert!(existing.unreported_spent <= existing.observed_remaining);
            } else if self.counters.len() < QUOTA_COUNTERS_MAX {
                self.counters.push(TrackedCounter::from_info(info));
            } else if let Some((evict_index, evict_entry)) =
                self.counters.iter().enumerate().max_by_key(|(_, entry)| {
                    (entry.effective_remaining(), Reverse(entry.reset_secs))
                })
                && (info.remaining, Reverse(info.reset_secs))
                    < (
                        evict_entry.effective_remaining(),
                        Reverse(evict_entry.reset_secs),
                    )
            {
                self.counters.swap_remove(evict_index);
                self.counters.push(TrackedCounter::from_info(info));
            }
            assert!(self.active(now_secs).is_some());
        }
        assert!(self.counters.len() <= QUOTA_COUNTERS_MAX);
    }

    fn spend(&mut self, cost: u32, now_secs: u64) {
        self.counters.retain(|entry| entry.reset_secs > now_secs);
        for entry in &mut self.counters {
            entry.unreported_spent = entry
                .unreported_spent
                .saturating_add(cost)
                .min(entry.observed_remaining);
            assert!(entry.unreported_spent <= entry.observed_remaining);
            assert!(entry.observed_remaining <= entry.limit);
        }
        assert!(self.counters.len() <= QUOTA_COUNTERS_MAX);
    }

    fn active(&self, now_secs: u64) -> Option<QuotaInfo> {
        self.counters
            .iter()
            .copied()
            .filter(|entry| entry.reset_secs > now_secs)
            .map(TrackedCounter::to_quota_info)
            .min_by_key(|entry| (entry.remaining, Reverse(entry.reset_secs)))
    }

    fn snapshot(&self, now_secs: u64) -> Option<QuotaInfo> {
        self.active(now_secs).or(self.last)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum QuotaPace {
    Exhausted {
        secs_left: u64,
    },
    ReserveOnly {
        secs_left: u64,
        allowed_milli_per_sec: u64,
    },
    Active {
        secs_left: u64,
        health_permille: u64,
        allowed_milli_per_sec: u64,
    },
}

impl QuotaPace {
    fn allowed_milli_per_sec(self) -> u64 {
        match self {
            QuotaPace::Exhausted { .. } => 0,
            QuotaPace::ReserveOnly {
                allowed_milli_per_sec,
                ..
            }
            | QuotaPace::Active {
                allowed_milli_per_sec,
                ..
            } => allowed_milli_per_sec,
        }
    }
}

fn compute_quota_pace(quota: QuotaInfo, now_secs: u64) -> Option<QuotaPace> {
    if quota.reset_secs <= now_secs {
        return None;
    }
    let secs_left = (quota.reset_secs - now_secs).clamp(1, QUOTA_WINDOW_SECS);
    assert!(secs_left >= 1);
    assert!(secs_left <= QUOTA_WINDOW_SECS);
    let limit = u64::from(quota.limit);
    assert!(limit > 0);
    let remaining = u64::from(quota.remaining);
    assert!(remaining <= limit);
    if remaining == 0 {
        return Some(QuotaPace::Exhausted { secs_left });
    }
    let reserve = (limit.saturating_mul(QUOTA_RESERVE_PERCENT) / 100)
        .max(1)
        .min(limit / 2);
    let reserve_trickle_milli = remaining
        .min(reserve)
        .saturating_mul(QUOTA_RESERVE_TRICKLE_PERMILLE)
        / secs_left;
    if remaining <= reserve {
        return Some(QuotaPace::ReserveOnly {
            secs_left,
            allowed_milli_per_sec: reserve_trickle_milli,
        });
    }
    let spendable = remaining - reserve;
    let sustainable_milli = spendable.saturating_mul(1000) / secs_left;
    let nominal_milli = limit
        .saturating_mul(1000)
        .div_ceil(QUOTA_WINDOW_SECS)
        .max(1);
    let health_permille = sustainable_milli
        .saturating_mul(1000)
        .div_euclid(nominal_milli)
        .min(1000);
    assert!(health_permille <= 1000);
    let share_permille = QUOTA_SHARE_PERCENT_MAX
        .saturating_mul(10)
        .saturating_mul(health_permille)
        / 1000;
    let budgeted_milli = sustainable_milli.saturating_mul(share_permille) / 1000;
    let allowed_milli_per_sec = budgeted_milli.max(reserve_trickle_milli);
    Some(QuotaPace::Active {
        secs_left,
        health_permille,
        allowed_milli_per_sec,
    })
}

fn paced_interval_for_quota(
    quota: QuotaInfo,
    now_secs: u64,
    tier: PollTier,
    base: Duration,
    active_pollers: usize,
) -> Duration {
    let Some(pace) = compute_quota_pace(quota, now_secs) else {
        return base;
    };
    let active = u64::try_from(active_pollers.max(1)).unwrap_or(u64::MAX);
    let (secs_left, paced) = match (tier, pace) {
        (_, QuotaPace::Exhausted { secs_left })
        | (PollTier::Background, QuotaPace::ReserveOnly { secs_left, .. }) => {
            let max_wait = Duration::from_secs(secs_left).max(base);
            (secs_left, max_wait)
        }
        (
            PollTier::Landing,
            QuotaPace::ReserveOnly {
                secs_left,
                allowed_milli_per_sec,
            }
            | QuotaPace::Active {
                secs_left,
                allowed_milli_per_sec,
                ..
            },
        ) => {
            let max_wait = Duration::from_secs(secs_left).max(base);
            let paced = if allowed_milli_per_sec == 0 {
                max_wait
            } else {
                let paced_secs = active.saturating_mul(1000).div_ceil(allowed_milli_per_sec);
                Duration::from_secs(paced_secs).clamp(base, max_wait)
            };
            (secs_left, paced)
        }
        (
            PollTier::Background,
            QuotaPace::Active {
                secs_left,
                health_permille,
                allowed_milli_per_sec,
            },
        ) => {
            let max_wait = Duration::from_secs(secs_left).max(base);
            if health_permille < BACKGROUND_STOP_HEALTH_PERMILLE {
                (secs_left, max_wait)
            } else {
                let (scaled_base_secs, background_allowed_milli) =
                    if health_permille >= BACKGROUND_FULL_HEALTH_PERMILLE {
                        (base.as_secs(), allowed_milli_per_sec / 2)
                    } else {
                        let ratio_permille = BACKGROUND_FULL_HEALTH_PERMILLE
                            .saturating_mul(1000)
                            .div_ceil(health_permille.max(1));
                        let factor_permille =
                            ratio_permille.saturating_mul(ratio_permille).div_ceil(1000);
                        let scaled = base
                            .as_secs()
                            .max(1)
                            .saturating_mul(factor_permille)
                            .div_ceil(1000);
                        let head = health_permille - BACKGROUND_STOP_HEALTH_PERMILLE;
                        let allowed = allowed_milli_per_sec.saturating_mul(head) / 1000;
                        (scaled, allowed)
                    };
                let paced = if background_allowed_milli == 0 {
                    max_wait
                } else {
                    let rate_secs = active
                        .saturating_mul(1000)
                        .div_ceil(background_allowed_milli);
                    Duration::from_secs(scaled_base_secs.max(rate_secs)).clamp(base, max_wait)
                };
                (secs_left, paced)
            }
        }
    };
    let max_wait = Duration::from_secs(secs_left).max(base);
    assert!(paced >= base);
    assert!(paced <= max_wait);
    paced
}

#[derive(Clone, Copy, Default)]
struct UsageCounts {
    requests: u64,
    points: u64,
}

impl UsageCounts {
    fn add(&mut self, requests: u64, points: u64) {
        self.requests = self.requests.saturating_add(requests);
        self.points = self.points.saturating_add(points);
    }
}

struct UsageBucket {
    minute: u64,
    callers: HashMap<String, UsageCounts>,
}

impl UsageBucket {
    fn new(minute: u64) -> UsageBucket {
        UsageBucket {
            minute,
            callers: HashMap::new(),
        }
    }
}

struct GraphQlUsageTracker {
    buckets: [Option<UsageBucket>; USAGE_BUCKETS],
}

impl Default for GraphQlUsageTracker {
    fn default() -> GraphQlUsageTracker {
        GraphQlUsageTracker {
            buckets: std::array::from_fn(|_| None),
        }
    }
}

impl GraphQlUsageTracker {
    fn record(&mut self, caller: &str, requests: u64, points: u64, now_secs: u64) {
        assert_ne!(caller, "");
        let minute = now_secs / USAGE_BUCKET_SECS;
        let slot =
            usize::try_from(minute % USAGE_BUCKETS as u64).expect("usage bucket slot fits usize");
        assert!(slot < USAGE_BUCKETS);
        let bucket = match &mut self.buckets[slot] {
            Some(existing) if existing.minute == minute => existing,
            empty_or_stale => empty_or_stale.insert(UsageBucket::new(minute)),
        };
        let key = if bucket.callers.contains_key(caller) || bucket.callers.len() < USAGE_CALLERS_MAX
        {
            caller
        } else {
            USAGE_CALLER_OVERFLOW
        };
        if let Some(counts) = bucket.callers.get_mut(key) {
            counts.add(requests, points);
        } else {
            bucket
                .callers
                .insert(key.to_owned(), UsageCounts { requests, points });
        }
        assert!(bucket.callers.len() <= USAGE_CALLERS_MAX + 1);
    }

    fn snapshot(&self, now_secs: u64) -> GraphQlUsageSnapshot {
        let current_minute = now_secs / USAGE_BUCKET_SECS;
        let mut by_caller: HashMap<&str, UsageCounts> = HashMap::new();
        let mut total_requests: u64 = 0;
        let mut total_points: u64 = 0;
        for bucket in self.buckets.iter().flatten() {
            if bucket.minute > current_minute
                || current_minute - bucket.minute >= USAGE_BUCKETS as u64
            {
                continue;
            }
            for (caller, counts) in &bucket.callers {
                total_requests = total_requests.saturating_add(counts.requests);
                total_points = total_points.saturating_add(counts.points);
                let key = if by_caller.contains_key(caller.as_str())
                    || by_caller.len() < USAGE_CALLERS_MAX
                {
                    caller.as_str()
                } else {
                    USAGE_CALLER_OVERFLOW
                };
                by_caller
                    .entry(key)
                    .or_default()
                    .add(counts.requests, counts.points);
            }
        }
        assert!(by_caller.len() <= USAGE_CALLERS_MAX + 1);
        let mut callers: Vec<CallerUsage> = by_caller
            .into_iter()
            .map(|(caller, counts)| CallerUsage {
                caller: caller.to_owned(),
                requests: counts.requests,
                points: counts.points,
            })
            .collect();
        callers.sort_by(|a, b| {
            b.points
                .cmp(&a.points)
                .then_with(|| b.requests.cmp(&a.requests))
                .then_with(|| a.caller.cmp(&b.caller))
        });
        assert!(callers.len() <= USAGE_CALLERS_MAX + 1);
        assert_eq!(
            callers
                .iter()
                .fold(0_u64, |acc, entry| acc.saturating_add(entry.requests)),
            total_requests
        );
        assert_eq!(
            callers
                .iter()
                .fold(0_u64, |acc, entry| acc.saturating_add(entry.points)),
            total_points
        );
        GraphQlUsageSnapshot {
            window_secs: GRAPHQL_USAGE_WINDOW_SECS,
            requests: total_requests,
            points: total_points,
            callers,
        }
    }
}

#[derive(Clone, Copy)]
struct ActiveBackoff {
    until: Instant,
    until_secs: u64,
}

#[derive(Default)]
struct BackoffState {
    active: Option<ActiveBackoff>,
    streak: u32,
}

struct BudgetState {
    in_flight: usize,
    rest_bucket: TokenBucket,
    graphql_bucket: TokenBucket,
    rest_backoff: BackoffState,
    graphql_backoff: BackoffState,
    rest_quota: QuotaTracker,
    graphql_quota: QuotaTracker,
    graphql_usage: GraphQlUsageTracker,
    first_graphql_request_secs: Option<u64>,
    last_graphql_request_secs: Option<u64>,
    rate_limit_hits: u64,
    requests_total: u64,
    cache_hits: u64,
    etag_304s: u64,
    batch_unsupported_hosts: HashSet<String>,
}

impl BudgetState {
    fn new(config: &BudgetConfig, now: Instant) -> BudgetState {
        BudgetState {
            in_flight: 0,
            rest_bucket: TokenBucket::new(config.rest_capacity, config.rest_refill_per_min, now),
            graphql_bucket: TokenBucket::new(
                config.graphql_capacity,
                config.graphql_refill_per_min,
                now,
            ),
            rest_backoff: BackoffState::default(),
            graphql_backoff: BackoffState::default(),
            rest_quota: QuotaTracker::default(),
            graphql_quota: QuotaTracker::default(),
            graphql_usage: GraphQlUsageTracker::default(),
            first_graphql_request_secs: None,
            last_graphql_request_secs: None,
            rate_limit_hits: 0,
            requests_total: 0,
            cache_hits: 0,
            etag_304s: 0,
            batch_unsupported_hosts: HashSet::new(),
        }
    }

    fn bucket_mut(&mut self, resource: Resource) -> &mut TokenBucket {
        match resource {
            Resource::Rest => &mut self.rest_bucket,
            Resource::GraphQl => &mut self.graphql_bucket,
        }
    }

    fn backoff(&self, resource: Resource) -> &BackoffState {
        match resource {
            Resource::Rest => &self.rest_backoff,
            Resource::GraphQl => &self.graphql_backoff,
        }
    }

    fn backoff_mut(&mut self, resource: Resource) -> &mut BackoffState {
        match resource {
            Resource::Rest => &mut self.rest_backoff,
            Resource::GraphQl => &mut self.graphql_backoff,
        }
    }

    fn graphql_rate_cap_milli(&self, now_secs: u64) -> Option<u64> {
        let quota = self.graphql_quota.active(now_secs)?;
        let pace = compute_quota_pace(quota, now_secs)?;
        Some(
            pace.allowed_milli_per_sec()
                .max(PACED_REFILL_MILLI_PER_SEC_MIN),
        )
    }

    fn sync_graphql_bucket_cap(&mut self, now: Instant, now_secs: u64) {
        if let Some(quota) = self.graphql_quota.active(now_secs) {
            let remaining_milli = u64::from(quota.remaining).saturating_mul(1000);
            self.graphql_bucket.cap_tokens(remaining_milli, now);
        }
    }

    fn observe_graphql_quota(&mut self, info: QuotaInfo, now: Instant, now_secs: u64) {
        self.graphql_quota.observe(info, now_secs);
        self.sync_graphql_bucket_cap(now, now_secs);
    }

    fn apply_headers(
        &mut self,
        default_resource: Resource,
        headers: &ResponseHeaders,
        now: Instant,
        now_secs: u64,
    ) -> bool {
        let (Some(limit), Some(remaining), Some(reset_secs)) = (
            headers.ratelimit_limit,
            headers.ratelimit_remaining,
            headers.ratelimit_reset_secs,
        ) else {
            return false;
        };
        let Some(info) = QuotaInfo::try_new(limit, remaining, reset_secs) else {
            return false;
        };
        let observed_resource = match headers
            .ratelimit_resource
            .as_deref()
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("graphql") => {
                self.observe_graphql_quota(info, now, now_secs);
                Some(Resource::GraphQl)
            }
            Some("core") => {
                self.rest_quota.observe(info, now_secs);
                Some(Resource::Rest)
            }
            Some(_) => None,
            None => match default_resource {
                Resource::Rest => {
                    self.rest_quota.observe(info, now_secs);
                    Some(Resource::Rest)
                }
                Resource::GraphQl => {
                    self.observe_graphql_quota(info, now, now_secs);
                    Some(Resource::GraphQl)
                }
            },
        };
        observed_resource == Some(default_resource)
    }
    fn record_batch_unsupported(&mut self, host_lower: String) {
        if self.batch_unsupported_hosts.contains(&host_lower) {
            return;
        }
        if self.batch_unsupported_hosts.len() < UNSUPPORTED_HOSTS_MAX {
            self.batch_unsupported_hosts.insert(host_lower);
        }
        assert!(self.batch_unsupported_hosts.len() <= UNSUPPORTED_HOSTS_MAX);
    }
}

struct EtagEntry {
    etag: String,
    body: Vec<u8>,
    order: u64,
}

#[derive(Default)]
struct EtagCache {
    entries: HashMap<(String, String), EtagEntry>,
    next_order: u64,
}

impl EtagCache {
    fn get(&self, host: &str, path: &str) -> Option<(&str, &[u8])> {
        let key = (host.to_ascii_lowercase(), path.to_owned());
        self.entries
            .get(&key)
            .map(|entry| (entry.etag.as_str(), entry.body.as_slice()))
    }

    fn touch(&mut self, host: &str, path: &str, new_etag: Option<String>) {
        let key = (host.to_ascii_lowercase(), path.to_owned());
        if let Some(entry) = self.entries.get_mut(&key) {
            self.next_order = self.next_order.wrapping_add(1);
            entry.order = self.next_order;
            if let Some(etag) = new_etag
                && !etag.is_empty()
            {
                entry.etag = etag;
            }
        }
    }

    fn remove(&mut self, host: &str, path: &str) {
        let key = (host.to_ascii_lowercase(), path.to_owned());
        self.entries.remove(&key);
    }

    fn insert(&mut self, host: &str, path: &str, etag: String, body: Vec<u8>) {
        if etag.is_empty() || body.len() > ETAG_BODY_MAX {
            return;
        }
        let key = (host.to_ascii_lowercase(), path.to_owned());
        if !self.entries.contains_key(&key)
            && self.entries.len() >= ETAG_CACHE_MAX
            && let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.order)
                .map(|(k, _)| k.clone())
        {
            self.entries.remove(&oldest);
        }
        self.next_order = self.next_order.wrapping_add(1);
        self.entries.insert(
            key,
            EtagEntry {
                etag,
                body,
                order: self.next_order,
            },
        );
        assert!(self.entries.len() <= ETAG_CACHE_MAX);
    }
}

#[derive(Clone)]
struct CachedBranchPull {
    pulled: Option<Pulled>,
    suites_checked: bool,
    fetched_at: Instant,
    order: u64,
}

#[derive(Clone)]
struct CachedNumberPull {
    pulled: Pulled,
    suites_checked: bool,
    fetched_at: Instant,
    order: u64,
}

#[derive(Default)]
struct PrCache {
    by_branch: HashMap<(String, String), CachedBranchPull>,
    by_number: HashMap<(String, PullNumber), CachedNumberPull>,
    batch_at: HashMap<String, Instant>,
    next_order: u64,
}

impl PrCache {
    fn get_branch(
        &self,
        repo_key: &str,
        branch_key: &str,
        now: Instant,
        max_age: Duration,
    ) -> Option<CachedPull> {
        if max_age.is_zero() {
            return None;
        }
        let entry = self
            .by_branch
            .get(&(repo_key.to_owned(), branch_key.to_owned()))?;
        (now.saturating_duration_since(entry.fetched_at) <= max_age).then(|| match &entry.pulled {
            Some(pulled) => CachedPull::Found {
                pulled: Box::new(pulled.clone()),
                suites_checked: entry.suites_checked,
            },
            None => CachedPull::Missing,
        })
    }

    fn get_page(&self, page: &PullPage, now: Instant, max_age: Duration) -> Option<CachedPagePull> {
        if max_age.is_zero() {
            return None;
        }
        let key = (page_repo_key(page), page.number());
        let entry = self.by_number.get(&key)?;
        (now.saturating_duration_since(entry.fetched_at) <= max_age).then(|| CachedPagePull {
            pulled: entry.pulled.clone(),
            suites_checked: entry.suites_checked,
        })
    }

    fn insert_branch(
        &mut self,
        repo_key: String,
        branch_key: String,
        pulled: Option<Pulled>,
        suites_checked: bool,
        now: Instant,
    ) {
        if let Some(found) = &pulled {
            self.insert_number(found.clone(), suites_checked, now);
        }
        let key = (repo_key, branch_key);
        if !self.by_branch.contains_key(&key)
            && self.by_branch.len() >= PR_CACHE_MAX
            && let Some(oldest) = self
                .by_branch
                .iter()
                .min_by_key(|(_, entry)| entry.order)
                .map(|(k, _)| k.clone())
        {
            self.by_branch.remove(&oldest);
        }
        self.next_order = self.next_order.wrapping_add(1);
        self.by_branch.insert(
            key,
            CachedBranchPull {
                pulled,
                suites_checked,
                fetched_at: now,
                order: self.next_order,
            },
        );
        assert!(self.by_branch.len() <= PR_CACHE_MAX);
    }

    fn insert_number(&mut self, pulled: Pulled, suites_checked: bool, now: Instant) {
        let key = (
            page_repo_key(&pulled.pull_request.page),
            pulled.pull_request.number(),
        );
        if !self.by_number.contains_key(&key)
            && self.by_number.len() >= PR_CACHE_MAX
            && let Some(oldest) = self
                .by_number
                .iter()
                .min_by_key(|(_, entry)| entry.order)
                .map(|(k, _)| k.clone())
        {
            self.by_number.remove(&oldest);
        }
        self.next_order = self.next_order.wrapping_add(1);
        self.by_number.insert(
            key,
            CachedNumberPull {
                pulled,
                suites_checked,
                fetched_at: now,
                order: self.next_order,
            },
        );
        assert!(self.by_number.len() <= PR_CACHE_MAX);
    }

    fn insert_pulled(&mut self, pulled: &Pulled, suites_checked: bool, now: Instant) {
        let repo_key = page_repo_key(&pulled.pull_request.page);
        self.insert_number(pulled.clone(), suites_checked, now);
        if is_same_repo_head(pulled) {
            let bare_key = pulled.head_name.clone();
            self.insert_branch(
                repo_key.clone(),
                bare_key,
                Some(pulled.clone()),
                suites_checked,
                now,
            );
        }
        if let Some(head_repo) = &pulled.head_repository {
            let qualified = format!("{}:{}", head_repo.owner(), pulled.head_name);
            self.insert_branch(
                repo_key,
                qualified,
                Some(pulled.clone()),
                suites_checked,
                now,
            );
        }
    }

    fn invalidate_pull(&mut self, page: &PullPage) {
        let repo_key = page_repo_key(page);
        let number = page.number();
        self.by_number.remove(&(repo_key.clone(), number));
        self.by_branch.retain(|(rk, _), entry| {
            if *rk != repo_key {
                return true;
            }
            entry.pulled.as_ref().is_none_or(|pulled| {
                pulled.pull_request.number() != number
                    || !pulled.pull_request.page.same_repository(page)
            })
        });
        self.batch_at.remove(&repo_key);
    }

    fn invalidate_repo(&mut self, repo_key: &str) {
        self.by_branch.retain(|(rk, _), _| rk != repo_key);
        self.by_number.retain(|(rk, _), _| rk != repo_key);
        self.batch_at.remove(repo_key);
    }

    fn evict_open_and_missing_for_repo(&mut self, repo_key: &str) {
        self.by_branch.retain(|(rk, _), entry| {
            rk != repo_key
                || entry
                    .pulled
                    .as_ref()
                    .is_some_and(|pulled| !pulled.pull_request.is_open())
        });
        self.by_number
            .retain(|(rk, _), entry| rk != repo_key || !entry.pulled.pull_request.is_open());
    }

    fn batch_is_fresh(&self, repo_key: &str, now: Instant, max_age: Duration) -> bool {
        if max_age.is_zero() {
            return false;
        }
        self.batch_at
            .get(repo_key)
            .is_some_and(|at| now.saturating_duration_since(*at) <= max_age)
    }

    fn mark_batch_fresh(&mut self, repo_key: String, now: Instant) {
        if !self.batch_at.contains_key(&repo_key)
            && self.batch_at.len() >= BATCH_REPOS_MAX
            && let Some(oldest) = self
                .batch_at
                .iter()
                .min_by_key(|(_, at)| **at)
                .map(|(k, _)| k.clone())
        {
            self.batch_at.remove(&oldest);
        }
        self.batch_at.insert(repo_key, now);
        assert!(self.batch_at.len() <= BATCH_REPOS_MAX);
    }
}

pub struct Permit<'a> {
    client: &'a GitHubClient,
}

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        let mut state = locked(&self.client.budget);
        assert!(state.in_flight > 0, "in-flight permits never underflow");
        state.in_flight -= 1;
        drop(state);
        self.client.ready.notify_all();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PullStanding {
    Open,
    Finished,
}

impl PullStanding {
    #[must_use]
    pub const fn of_open(open: bool) -> PullStanding {
        if open {
            PullStanding::Open
        } else {
            PullStanding::Finished
        }
    }
}

#[derive(Default)]
struct FinishedPulls {
    entries: HashMap<GitHubPullPage, u64>,
    next_order: u64,
}

impl FinishedPulls {
    fn note(&mut self, page: &PullPage, standing: PullStanding) {
        let Ok(page) = GitHubPullPage::from_pull_page(page.clone()) else {
            return;
        };
        match standing {
            PullStanding::Open => {
                self.entries.remove(&page);
                assert!(!self.entries.contains_key(&page));
            }
            PullStanding::Finished => {
                if !self.entries.contains_key(&page)
                    && self.entries.len() >= FINISHED_PULLS_MAX
                    && let Some(oldest) = self
                        .entries
                        .iter()
                        .min_by_key(|(_, order)| **order)
                        .map(|(oldest, _)| oldest.clone())
                {
                    self.entries.remove(&oldest);
                    assert!(self.entries.len() < FINISHED_PULLS_MAX);
                }
                self.next_order = self
                    .next_order
                    .checked_add(1)
                    .expect("finished pull order fits a u64");
                self.entries.insert(page.clone(), self.next_order);
                assert!(self.entries.contains_key(&page));
                assert!(self.entries.len() <= FINISHED_PULLS_MAX);
            }
        }
    }

    fn contains(&self, page: &GitHubPullPage) -> bool {
        self.entries.contains_key(page)
    }

    fn pages(&self) -> Vec<GitHubPullPage> {
        let pages: Vec<GitHubPullPage> = self.entries.keys().cloned().collect();
        assert!(pages.len() <= FINISHED_PULLS_MAX);
        pages
    }
}

pub struct GitHubClient {
    config: BudgetConfig,
    transport: Arc<dyn Transport>,
    clock: Arc<dyn Clock>,
    budget: Mutex<BudgetState>,
    ready: Arc<Condvar>,
    etags: Mutex<EtagCache>,
    pulls: Mutex<PrCache>,
    finished_pulls: Mutex<FinishedPulls>,
    streams_listening: Mutex<HashSet<String>>,
    jitter_counter: AtomicU64,
}

static SHARED: LazyLock<GitHubClient> =
    LazyLock::new(|| GitHubClient::new(BudgetConfig::default(), Arc::new(GhTransport)));

#[must_use]
pub fn shared() -> &'static GitHubClient {
    &SHARED
}

impl GitHubClient {
    #[must_use]
    pub fn new(config: BudgetConfig, transport: Arc<dyn Transport>) -> GitHubClient {
        GitHubClient::with_clock(config, transport, Arc::new(SystemClock))
    }

    #[must_use]
    pub fn with_clock(
        config: BudgetConfig,
        transport: Arc<dyn Transport>,
        clock: Arc<dyn Clock>,
    ) -> GitHubClient {
        assert!(config.concurrent_max > 0);
        assert!(config.rest_capacity > 0);
        assert!(config.rest_refill_per_min > 0);
        assert!(config.graphql_capacity > 0);
        assert!(config.graphql_refill_per_min > 0);
        assert!(config.backoff_initial <= config.backoff_max);
        let now = clock.now();
        GitHubClient {
            budget: Mutex::new(BudgetState::new(&config, now)),
            config,
            transport,
            clock,
            ready: Arc::new(Condvar::new()),
            etags: Mutex::new(EtagCache::default()),
            pulls: Mutex::new(PrCache::default()),
            finished_pulls: Mutex::new(FinishedPulls::default()),
            streams_listening: Mutex::new(HashSet::new()),
            jitter_counter: AtomicU64::new(1),
        }
    }

    #[must_use]
    pub fn pr_cache_ttl(&self) -> Duration {
        self.config.pr_cache_ttl
    }

    #[must_use]
    pub fn snapshot(&self) -> BudgetSnapshot {
        let now = self.clock.now();
        let now_secs = self.clock.unix_secs();
        let state = locked(&self.budget);
        let rest_until = state
            .rest_backoff
            .active
            .filter(|active| active.until > now)
            .map(|active| active.until_secs);
        let gql_until = state
            .graphql_backoff
            .active
            .filter(|active| active.until > now)
            .map(|active| active.until_secs);
        let backoff_until_secs = match (rest_until, gql_until) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        BudgetSnapshot {
            rest: state.rest_quota.snapshot(now_secs),
            graphql: state.graphql_quota.snapshot(now_secs),
            in_flight: u32::try_from(state.in_flight).unwrap_or(u32::MAX),
            concurrent_max: u32::try_from(self.config.concurrent_max).unwrap_or(u32::MAX),
            backoff_until_secs,
            rate_limit_hits: state.rate_limit_hits,
            requests_total: state.requests_total,
            cache_hits: state.cache_hits,
            etag_304s: state.etag_304s,
        }
    }

    #[must_use]
    pub fn graphql_usage(&self) -> GraphQlUsageSnapshot {
        let now_secs = self.clock.unix_secs();
        locked(&self.budget).graphql_usage.snapshot(now_secs)
    }

    pub fn observe_graphql_quota(&self, quota: QuotaInfo) {
        let now = self.clock.now();
        let now_secs = self.clock.unix_secs();
        locked(&self.budget).observe_graphql_quota(quota, now, now_secs);
    }

    pub fn observe_quotas(&self, quotas: super::quota::Quotas) {
        let now = self.clock.now();
        let now_secs = self.clock.unix_secs();
        let mut state = locked(&self.budget);
        if let Some(rest) = QuotaInfo::try_new(
            u32::try_from(quotas.core.limit).unwrap_or(u32::MAX),
            u32::try_from(quotas.core.remaining).unwrap_or(u32::MAX),
            quotas.core.reset,
        ) {
            state.rest_quota.observe(rest, now_secs);
        }
        if let Some(graphql) = QuotaInfo::try_new(
            u32::try_from(quotas.graphql.limit).unwrap_or(u32::MAX),
            u32::try_from(quotas.graphql.remaining).unwrap_or(u32::MAX),
            quotas.graphql.reset,
        ) {
            state.observe_graphql_quota(graphql, now, now_secs);
        }
    }

    #[must_use]
    pub fn graphql_quota_probe_wait(&self, interval: Duration) -> Option<Duration> {
        assert!(!interval.is_zero());
        let now = self.clock.now();
        let now_secs = self.clock.unix_secs();
        let state = locked(&self.budget);
        if state
            .graphql_backoff
            .active
            .is_some_and(|active| active.until > now)
        {
            return None;
        }
        let first = state.first_graphql_request_secs?;
        let last = state.last_graphql_request_secs?;
        if now_secs.saturating_sub(last) > QUOTA_PROBE_IDLE_AFTER_SECS {
            return None;
        }
        let interval_secs = interval.as_secs().max(1);
        let first_due = first.saturating_add(interval_secs);
        let stale_due = state
            .graphql_quota
            .last_observed_secs
            .map_or(first_due, |observed| observed.saturating_add(interval_secs));
        let due_secs = first_due.max(stale_due);
        Some(Duration::from_secs(due_secs.saturating_sub(now_secs)))
    }

    #[must_use]
    pub fn should_probe_graphql_quota(&self, max_age: Duration) -> bool {
        self.graphql_quota_probe_wait(max_age) == Some(Duration::ZERO)
    }

    pub fn add_graphql_points(&self, caller: &str, extra_points: u32) {
        if extra_points == 0 {
            return;
        }
        let now_secs = self.clock.unix_secs();
        locked(&self.budget)
            .graphql_usage
            .record(caller, 0, u64::from(extra_points), now_secs);
    }

    #[must_use]
    pub fn poll_interval(&self, tier: PollTier, base: Duration, active_pollers: usize) -> Duration {
        let now_secs = self.clock.unix_secs();
        let quota = locked(&self.budget).graphql_quota.active(now_secs);
        match quota {
            Some(quota) => paced_interval_for_quota(quota, now_secs, tier, base, active_pollers),
            None => base,
        }
    }

    fn record_graphql_call(&self, caller: &str, points: u32) {
        let now_secs = self.clock.unix_secs();
        let mut state = locked(&self.budget);
        state.first_graphql_request_secs.get_or_insert(now_secs);
        state.last_graphql_request_secs = Some(now_secs);
        state
            .graphql_usage
            .record(caller, 1, u64::from(points), now_secs);
    }

    pub fn set_stream_listening(&self, url: &str, listening: bool) {
        let mut set = locked(&self.streams_listening);
        if listening {
            set.insert(url.to_owned());
        } else {
            set.remove(url);
        }
    }

    #[must_use]
    pub fn is_stream_listening(&self, page: &PullPage) -> bool {
        locked(&self.streams_listening).contains(page.url())
    }

    pub fn note_pull_state(&self, page: &PullPage, standing: PullStanding) {
        locked(&self.finished_pulls).note(page, standing);
    }

    #[must_use]
    pub fn is_pull_finished(&self, page: &GitHubPullPage) -> bool {
        locked(&self.finished_pulls).contains(page)
    }

    #[must_use]
    pub fn finished_pulls(&self) -> Vec<GitHubPullPage> {
        locked(&self.finished_pulls).pages()
    }

    #[must_use]
    pub fn backoff_remaining(&self, resource: Resource) -> Option<Duration> {
        let now = self.clock.now();
        let state = locked(&self.budget);
        let active = state.backoff(resource).active?;
        (active.until > now).then(|| active.until.duration_since(now))
    }

    pub fn acquire(
        &self,
        resource: Resource,
        cost: u32,
        caller: &str,
        max_wait: Duration,
    ) -> Result<Permit<'_>, RateLimitHit> {
        match self.acquire_while(resource, cost, caller, max_wait, None)? {
            Some(permit) => Ok(permit),
            None => unreachable!("acquire without cancellation token never returns None"),
        }
    }

    fn wait_ready<'a>(
        &self,
        state: MutexGuard<'a, BudgetState>,
        wait: Duration,
        wanted: Option<&Wanted>,
    ) -> MutexGuard<'a, BudgetState> {
        let cancel_slice = Duration::from_millis(50);
        let slice = wanted.map_or(wait, |_| wait.min(cancel_slice));
        let (next, _) = self
            .ready
            .wait_timeout(state, slice)
            .unwrap_or_else(PoisonError::into_inner);
        next
    }

    pub fn acquire_while(
        &self,
        resource: Resource,
        cost: u32,
        caller: &str,
        max_wait: Duration,
        wanted: Option<&Wanted>,
    ) -> Result<Option<Permit<'_>>, RateLimitHit> {
        let _watching = wanted.map(|wanted| {
            let ready = Arc::clone(&self.ready);
            wanted.on_give_up(move || ready.notify_all())
        });
        let start = self.clock.now();
        let deadline = start + max_wait;
        let mut state = locked(&self.budget);
        loop {
            if wanted.is_some_and(|w| !w.still()) {
                return Ok(None);
            }
            let now = self.clock.now();
            let now_secs = self.clock.unix_secs();
            if let Some(active) = state.backoff(resource).active
                && active.until > now
            {
                let remaining = active.until.duration_since(now);
                let reset_secs = Some(active.until_secs);
                if now + remaining > deadline {
                    return Err(RateLimitHit {
                        resource,
                        retry_after: remaining,
                        reset_secs,
                        caller: caller.to_owned(),
                        why: format!("waiting out {resource} rate limit backoff"),
                    });
                }
                state = self.wait_ready(state, remaining, wanted);
                continue;
            }
            if state.in_flight >= self.config.concurrent_max {
                if now >= deadline {
                    return Err(RateLimitHit {
                        resource,
                        retry_after: Duration::from_secs(2),
                        reset_secs: Some(now_secs.saturating_add(2)),
                        caller: caller.to_owned(),
                        why: format!(
                            "GitHub concurrency limit ({}) saturated",
                            self.config.concurrent_max
                        ),
                    });
                }
                let wait = deadline
                    .saturating_duration_since(now)
                    .min(Duration::from_millis(200));
                state = self.wait_ready(state, wait, wanted);
                continue;
            }
            let rate_cap = match resource {
                Resource::GraphQl => state.graphql_rate_cap_milli(now_secs),
                Resource::Rest => None,
            };
            match state
                .bucket_mut(resource)
                .try_take_with_rate(cost, now, rate_cap)
            {
                Ok(()) => {
                    state.in_flight += 1;
                    state.requests_total = state.requests_total.saturating_add(1);
                    assert!(state.in_flight <= self.config.concurrent_max);
                    return Ok(Some(Permit { client: self }));
                }
                Err(wait_needed) => {
                    if now + wait_needed > deadline {
                        return Err(RateLimitHit {
                            resource,
                            retry_after: wait_needed.max(Duration::from_secs(1)),
                            reset_secs: Some(now_secs.saturating_add(wait_needed.as_secs().max(1))),
                            caller: caller.to_owned(),
                            why: format!("local {resource} token bucket empty"),
                        });
                    }
                    state = self.wait_ready(state, wait_needed, wanted);
                }
            }
        }
    }

    pub fn record_success(&self, resource: Resource, headers: &ResponseHeaders) {
        let _ = self.record_success_observing(resource, headers);
    }

    fn record_success_observing(&self, resource: Resource, headers: &ResponseHeaders) -> bool {
        let now = self.clock.now();
        let now_secs = self.clock.unix_secs();
        let mut state = locked(&self.budget);
        let observed = state.apply_headers(resource, headers, now, now_secs);
        let backoff = state.backoff_mut(resource);
        backoff.streak = 0;
        if backoff.active.is_some_and(|active| active.until <= now) {
            backoff.active = None;
        }
        observed
    }

    pub fn record_rate_limit(
        &self,
        resource: Resource,
        caller: &str,
        headers: &ResponseHeaders,
        why: String,
    ) -> RateLimitHit {
        let now = self.clock.now();
        let now_secs = self.clock.unix_secs();
        let mut state = locked(&self.budget);
        let _ = state.apply_headers(resource, headers, now, now_secs);
        state.rate_limit_hits = state.rate_limit_hits.saturating_add(1);
        let backoff = state.backoff_mut(resource);
        let streak = backoff.streak;
        backoff.streak = backoff.streak.saturating_add(1).min(8);

        let base_wait = compute_backoff_wait(
            headers,
            now_secs,
            streak,
            self.config.backoff_initial,
            self.config.backoff_max,
        );
        let wait = apply_jitter(base_wait, self.config.jitter_percent, &self.jitter_counter);
        let until = now + wait;
        let until_secs = now_secs.saturating_add(wait.as_secs().max(1));
        let reset_secs = headers.ratelimit_reset_secs.or(Some(until_secs));

        if backoff.active.is_none_or(|existing| until > existing.until) {
            backoff.active = Some(ActiveBackoff { until, until_secs });
        }
        drop(state);
        self.ready.notify_all();

        let reset_note = match headers.ratelimit_reset_secs {
            Some(ts) if ts > now_secs => format!(", reset in {}s", ts - now_secs),
            _ => String::new(),
        };
        log::say(&format!(
            "github rate limit hit by {caller} ({resource}): waiting {}s{reset_note} ({why})",
            wait.as_secs().max(1),
        ));

        RateLimitHit {
            resource,
            retry_after: wait,
            reset_secs,
            caller: caller.to_owned(),
            why,
        }
    }

    fn rest_get_response(
        &self,
        host: &str,
        path: &str,
        if_none_match: Option<&str>,
        accept: Option<&str>,
        caller: &str,
        limit: Duration,
    ) -> Result<RawResponse, GitHubError> {
        let _permit = self
            .acquire(Resource::Rest, 1, caller, self.config.acquire_wait_max)
            .map_err(GitHubError::RateLimited)?;
        let req = RestRequest::Get {
            host,
            path,
            if_none_match,
            accept,
        };
        let response = self
            .transport
            .execute(&req, limit)
            .map_err(GitHubError::Failed)?;

        let not_modified = if_none_match.is_some() && response.status == Some(304);
        if !not_modified {
            if let Some(why) = detect_rate_limit(Resource::Rest, &response) {
                return Err(GitHubError::RateLimited(self.record_rate_limit(
                    Resource::Rest,
                    caller,
                    &response.headers,
                    why,
                )));
            }
            if !response.success {
                let why = response_error_line(&response);
                return Err(GitHubError::Failed(format!(
                    "gh api --hostname {host} {path}: {why}"
                )));
            }
        }

        self.record_success(Resource::Rest, &response.headers);
        Ok(response)
    }

    pub fn rest_get(
        &self,
        host: &str,
        path: &str,
        caller: &str,
        limit: Duration,
    ) -> Result<Vec<u8>, GitHubError> {
        let cached = locked(&self.etags)
            .get(host, path)
            .map(|(etag, body)| (etag.to_owned(), body.to_vec()));
        let if_none_match = cached.as_ref().map(|(etag, _)| etag.as_str());
        let response = self.rest_get_response(host, path, if_none_match, None, caller, limit)?;

        if response.status == Some(304)
            && let Some((_, cached_body)) = cached
        {
            {
                let mut state = locked(&self.budget);
                state.etag_304s = state.etag_304s.saturating_add(1);
            }
            locked(&self.etags).touch(host, path, response.headers.etag);
            return Ok(cached_body);
        }

        if let Some(etag) = response.headers.etag {
            locked(&self.etags).insert(host, path, etag, response.body.clone());
        } else if cached.is_some() {
            locked(&self.etags).remove(host, path);
        }
        Ok(response.body)
    }

    pub fn rest_get_with_accept(
        &self,
        host: &str,
        path: &str,
        accept: &str,
        caller: &str,
        limit: Duration,
    ) -> Result<Vec<u8>, GitHubError> {
        self.rest_get_response(host, path, None, Some(accept), caller, limit)
            .map(|response| response.body)
    }

    fn fetch_batch(
        &self,
        repo: &RepositoryName,
        batch: Batch<'_>,
        caller: &str,
        limit: Duration,
    ) -> Result<RawResponse, GitHubError> {
        let _permit = self
            .acquire(
                Resource::GraphQl,
                batch.cost,
                caller,
                self.config.acquire_wait_max,
            )
            .map_err(GitHubError::RateLimited)?;
        let mut fields = vec![
            ("owner", GraphQlField::String(repo.owner().to_owned())),
            ("name", GraphQlField::String(repo.name().to_owned())),
        ];
        fields.extend(batch.fields);
        let req = RestRequest::GraphQl {
            host: repo.host(),
            query: batch.query,
            fields,
        };
        let response = self
            .transport
            .execute(&req, limit)
            .map_err(GitHubError::Failed)?;

        if let Some(why) = detect_rate_limit(Resource::GraphQl, &response) {
            self.record_graphql_call(caller, 1);
            return Err(GitHubError::RateLimited(self.record_rate_limit(
                Resource::GraphQl,
                caller,
                &response.headers,
                why,
            )));
        }
        if !response.success && response.status != Some(200) {
            self.record_graphql_call(caller, 1);
            return Err(GitHubError::Failed(format!(
                "gh api --hostname {} graphql: {}",
                repo.host(),
                response_error_line(&response)
            )));
        }
        Ok(response)
    }

    fn supported_batch(
        &self,
        repo: &RepositoryName,
        batch: Batch<'_>,
        caller: &str,
        limit: Duration,
    ) -> Result<Option<RawResponse>, GitHubError> {
        let host_lower = repo.host().to_ascii_lowercase();
        if locked(&self.budget)
            .batch_unsupported_hosts
            .contains(&host_lower)
        {
            return Ok(None);
        }
        match self.fetch_batch(repo, batch, caller, limit) {
            Ok(response) => Ok(Some(response)),
            Err(GitHubError::Failed(why)) if looks_unsupported_graphql(&why) => {
                locked(&self.budget).record_batch_unsupported(host_lower);
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    pub fn batch_open_pulls(
        &self,
        repo: &RepositoryName,
        caller: &str,
        limit: Duration,
    ) -> Result<BatchOutcome, GitHubError> {
        let first = u32::try_from(BATCH_PULLS_MAX).expect("batch pull bound fits u32");
        let batch = Batch {
            cost: 5,
            query: BATCH_OPEN_PULLS_QUERY,
            fields: vec![("first", GraphQlField::Int(first))],
        };
        let Some(response) = self.supported_batch(repo, batch, caller, limit)? else {
            return Ok(BatchOutcome::Unsupported);
        };
        let repo_key = repo_name_key(repo);
        let parsed = match parse_batch_open_pulls(&response) {
            Ok(parsed) => parsed,
            Err(why) => {
                self.record_graphql_call(caller, 1);
                return Err(GitHubError::Failed(why));
            }
        };
        let points = parsed.cost.unwrap_or(5);
        self.record_graphql_call(caller, points);
        let observed_from_headers =
            self.record_success_observing(Resource::GraphQl, &response.headers);
        if let Some(quota) = parsed.quota {
            self.observe_graphql_quota(quota);
        } else if !observed_from_headers {
            let now_secs = self.clock.unix_secs();
            locked(&self.budget).graphql_quota.spend(points, now_secs);
        }
        let now = self.clock.now();
        {
            let mut cache = locked(&self.pulls);
            cache.evict_open_and_missing_for_repo(&repo_key);
            for item in &parsed.pulls {
                cache.insert_pulled(&item.pulled, item.suites_checked, now);
            }
            cache.mark_batch_fresh(repo_key, now);
        }
        {
            let mut finished = locked(&self.finished_pulls);
            for item in &parsed.pulls {
                finished.note(
                    &item.pulled.pull_request.page,
                    PullStanding::of_open(item.pulled.pull_request.is_open()),
                );
            }
        }
        Ok(BatchOutcome::Fetched {
            pulls: parsed.pulls,
            has_more: parsed.has_more,
        })
    }

    pub fn branch_pulls(
        &self,
        repo: &RepositoryName,
        branches: &[&str],
        caller: &str,
        limit: Duration,
    ) -> Result<BranchPullsOutcome, GitHubError> {
        assert!((1..=BRANCHES_PER_BATCH_MAX).contains(&branches.len()));
        let aliases: Vec<String> = (0..branches.len()).map(|at| format!("b{at}")).collect();
        let named = aliases.iter().map(String::as_str).zip(branches);
        let batch = Batch {
            cost: 1,
            query: &branch_pulls_query(&aliases),
            fields: named
                .clone()
                .map(|(alias, branch)| (alias, GraphQlField::String((*branch).to_owned())))
                .collect(),
        };
        let Some(response) = self.supported_batch(repo, batch, caller, limit)? else {
            return Ok(BranchPullsOutcome::Unsupported);
        };
        let mut parsed = match parse_branch_pulls(&response) {
            Ok(parsed) => parsed,
            Err(why) => {
                self.record_graphql_call(caller, 1);
                return Err(GitHubError::Failed(why));
            }
        };
        let points = parsed.cost.unwrap_or(1);
        self.record_graphql_call(caller, points);
        let observed_from_headers =
            self.record_success_observing(Resource::GraphQl, &response.headers);
        if let Some(quota) = parsed.quota {
            self.observe_graphql_quota(quota);
        } else if !observed_from_headers {
            let now_secs = self.clock.unix_secs();
            locked(&self.budget).graphql_quota.spend(points, now_secs);
        }
        named
            .map(|(alias, branch)| {
                let said = parsed.branches.remove(alias).flatten();
                let said = said.ok_or_else(|| format!("GitHub said nothing of {branch}"))?;
                Ok(((*branch).to_owned(), said.into_pulls(branch)?))
            })
            .collect::<Result<_, String>>()
            .map(BranchPullsOutcome::Fetched)
            .map_err(GitHubError::Failed)
    }

    pub fn batch_is_fresh(&self, repo: &RepositoryName, max_age: Duration) -> bool {
        let repo_key = repo_name_key(repo);
        locked(&self.pulls).batch_is_fresh(&repo_key, self.clock.now(), max_age)
    }

    #[must_use]
    pub fn cached_pull_by_branch(
        &self,
        repo: &RepositoryName,
        branch_key: &str,
        max_age: Duration,
    ) -> Option<CachedPull> {
        let repo_key = repo_name_key(repo);
        let found =
            locked(&self.pulls).get_branch(&repo_key, branch_key, self.clock.now(), max_age);
        if found.is_some() {
            let mut state = locked(&self.budget);
            state.cache_hits = state.cache_hits.saturating_add(1);
        }
        found
    }

    #[must_use]
    pub fn cached_pull_by_page(
        &self,
        page: &PullPage,
        max_age: Duration,
    ) -> Option<CachedPagePull> {
        let found = locked(&self.pulls).get_page(page, self.clock.now(), max_age);
        if found.is_some() {
            let mut state = locked(&self.budget);
            state.cache_hits = state.cache_hits.saturating_add(1);
        }
        found
    }

    pub fn cache_branch_pull(
        &self,
        repo: &RepositoryName,
        branch_key: &str,
        pulled: Option<Pulled>,
    ) {
        let repo_key = repo_name_key(repo);
        locked(&self.pulls).insert_branch(
            repo_key,
            branch_key.to_owned(),
            pulled,
            true,
            self.clock.now(),
        );
    }

    pub fn cache_pulled(&self, pulled: &Pulled) {
        self.note_pull_state(
            &pulled.pull_request.page,
            PullStanding::of_open(pulled.pull_request.is_open()),
        );
        locked(&self.pulls).insert_pulled(pulled, true, self.clock.now());
    }

    pub(super) fn cache_unfinished_suites(
        &self,
        original: &Pulled,
        unfinished: u32,
        requested_at: Instant,
    ) {
        let mut cache = locked(&self.pulls);
        let update = |pulled: &mut Pulled, checked: &mut bool, fetched_at: Instant| {
            if !*checked && fetched_at <= requested_at && pulled == original {
                super::set_unfinished_suites(pulled, unfinished);
                *checked = true;
            }
        };
        let page = &original.pull_request.page;
        if let Some(entry) = cache
            .by_number
            .get_mut(&(page_repo_key(page), page.number()))
        {
            update(
                &mut entry.pulled,
                &mut entry.suites_checked,
                entry.fetched_at,
            );
        }
        for entry in cache.by_branch.values_mut() {
            if let Some(pulled) = &mut entry.pulled {
                update(pulled, &mut entry.suites_checked, entry.fetched_at);
            }
        }
    }

    pub fn invalidate_pull(&self, page: &PullPage) {
        locked(&self.pulls).invalidate_pull(page);
    }

    pub fn invalidate_repo(&self, repo: &RepositoryName) {
        let repo_key = repo_name_key(repo);
        locked(&self.pulls).invalidate_repo(&repo_key);
    }

    pub fn run_gh(
        &self,
        resource: Resource,
        caller: &str,
        command: &mut Command,
        asked: &str,
        limit: Duration,
    ) -> Result<Vec<u8>, GitHubError> {
        let _permit = self
            .acquire(resource, 1, caller, self.config.acquire_wait_max)
            .map_err(GitHubError::RateLimited)?;
        let ran = program::run(command, limit)
            .map_err(|error| GitHubError::Failed(format!("{asked} could not be run: {error}")))?;
        self.finish_ran(resource, caller, asked, ran)
    }

    pub fn run_gh_while(
        &self,
        resource: Resource,
        caller: &str,
        command: &mut Command,
        asked: &str,
        limit: Duration,
        wanted: &Wanted,
    ) -> Option<Result<Vec<u8>, GitHubError>> {
        let _permit = match self.acquire_while(
            resource,
            1,
            caller,
            self.config.acquire_wait_max,
            Some(wanted),
        ) {
            Ok(Some(permit)) => permit,
            Ok(None) => return None,
            Err(hit) => return Some(Err(GitHubError::RateLimited(hit))),
        };
        let ran = match program::run_while(command, limit, wanted) {
            Ok(Some(ran)) => ran,
            Ok(None) => return None,
            Err(error) => {
                return Some(Err(GitHubError::Failed(format!(
                    "{asked} could not be run: {error}"
                ))));
            }
        };
        Some(self.finish_ran(resource, caller, asked, ran))
    }

    pub fn run_gh_tail(
        &self,
        resource: Resource,
        caller: &str,
        command: &mut Command,
        asked: &str,
        limit: Duration,
        max_bytes: u64,
    ) -> Result<(Vec<u8>, u64), GitHubError> {
        let _permit = self
            .acquire(resource, 1, caller, self.config.acquire_wait_max)
            .map_err(GitHubError::RateLimited)?;
        let (ran, before) = program::run_tail(command, limit, max_bytes)
            .map_err(|error| GitHubError::Failed(format!("{asked} could not be run: {error}")))?;
        let out = self.finish_ran(resource, caller, asked, ran)?;
        Ok((out, before))
    }

    fn finish_ran(
        &self,
        resource: Resource,
        caller: &str,
        asked: &str,
        ran: Ran,
    ) -> Result<Vec<u8>, GitHubError> {
        if resource == Resource::GraphQl {
            self.record_graphql_call(caller, 1);
        }
        match ran {
            Ran::Ended { status, stdout, .. } if status.success() => {
                self.record_success(resource, &ResponseHeaders::default());
                if resource == Resource::GraphQl {
                    let now_secs = self.clock.unix_secs();
                    locked(&self.budget).graphql_quota.spend(1, now_secs);
                }
                Ok(stdout)
            }
            Ran::Ended {
                status,
                stdout,
                stderr,
            } => {
                let (http_status, headers, body) = parse_http_include(&stdout);
                let raw = RawResponse {
                    status: http_status,
                    headers,
                    body,
                    stderr,
                    success: status.success(),
                };
                if let Some(why) = detect_rate_limit(resource, &raw) {
                    return Err(GitHubError::RateLimited(self.record_rate_limit(
                        resource,
                        caller,
                        &raw.headers,
                        why,
                    )));
                }
                let why = first_line(&raw.stderr).unwrap_or_else(|| status.to_string());
                Err(GitHubError::Failed(format!("{asked}: {why}")))
            }
            Ran::Stuck => Err(GitHubError::Failed(format!(
                "{asked}: it did not answer in time"
            ))),
        }
    }
}

#[must_use]
pub fn is_rate_limit_message(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    RATE_LIMIT_MARKERS
        .iter()
        .any(|marker| lower.contains(marker))
}

#[must_use]
pub fn parse_http_include(raw: &[u8]) -> (Option<u16>, ResponseHeaders, Vec<u8>) {
    if !raw.starts_with(b"HTTP/") {
        return (None, ResponseHeaders::default(), raw.to_vec());
    }
    let mut slice = raw;
    let mut last_status = None;
    let mut last_headers = ResponseHeaders::default();
    for _ in 0..4 {
        let Some((head, rest)) = split_header_body(slice) else {
            break;
        };
        let (status, headers) = parse_header_block(head);
        last_status = status;
        last_headers = headers;
        if matches!(status, Some(100..=199)) || (status == Some(200) && rest.starts_with(b"HTTP/"))
        {
            slice = rest;
            continue;
        }
        return (last_status, last_headers, rest.to_vec());
    }
    (last_status, last_headers, slice.to_vec())
}

fn split_header_body(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
    let mut i = 0;
    while i + 1 < bytes.len() {
        if i + 3 < bytes.len()
            && bytes[i] == b'\r'
            && bytes[i + 1] == b'\n'
            && bytes[i + 2] == b'\r'
            && bytes[i + 3] == b'\n'
        {
            return Some((&bytes[..i], &bytes[i + 4..]));
        }
        if bytes[i] == b'\n' && bytes[i + 1] == b'\n' {
            return Some((&bytes[..i], &bytes[i + 2..]));
        }
        i += 1;
    }
    None
}

fn parse_header_block(head: &[u8]) -> (Option<u16>, ResponseHeaders) {
    let text = String::from_utf8_lossy(head);
    let mut lines = text.lines();
    let status = lines.next().and_then(|line| {
        let mut parts = line.split_ascii_whitespace();
        let proto = parts.next()?;
        if !proto.starts_with("HTTP/") {
            return None;
        }
        parts.next()?.parse::<u16>().ok()
    });
    let mut headers = ResponseHeaders::default();
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        if value.is_empty() {
            continue;
        }
        if name.eq_ignore_ascii_case("etag") {
            headers.etag = Some(value.to_owned());
        } else if name.eq_ignore_ascii_case("retry-after") {
            if let Ok(secs) = value.parse::<u64>() {
                headers.retry_after_secs = Some(secs);
            }
        } else if name.eq_ignore_ascii_case("x-ratelimit-limit") {
            if let Ok(limit) = value.parse::<u32>() {
                headers.ratelimit_limit = Some(limit);
            }
        } else if name.eq_ignore_ascii_case("x-ratelimit-remaining") {
            if let Ok(remaining) = value.parse::<u32>() {
                headers.ratelimit_remaining = Some(remaining);
            }
        } else if name.eq_ignore_ascii_case("x-ratelimit-reset") {
            if let Ok(reset) = value.parse::<u64>() {
                headers.ratelimit_reset_secs = Some(reset);
            }
        } else if name.eq_ignore_ascii_case("x-ratelimit-resource") {
            headers.ratelimit_resource = Some(value.to_owned());
        }
    }
    (status, headers)
}

fn detect_rate_limit(resource: Resource, response: &RawResponse) -> Option<String> {
    if response.status == Some(429) {
        return Some(response_error_line(response));
    }
    if response.status == Some(403) {
        if response.headers.retry_after_secs.is_some()
            || response.headers.ratelimit_remaining == Some(0)
        {
            return Some(response_error_line(response));
        }
        let body_text = String::from_utf8_lossy(&response.body);
        let stderr_text = String::from_utf8_lossy(&response.stderr);
        if is_rate_limit_message(&body_text) || is_rate_limit_message(&stderr_text) {
            return Some(response_error_line(response));
        }
    }
    if resource == Resource::GraphQl
        && let Ok(envelope) = serde_json::from_slice::<GraphQlErrorEnvelope>(&response.body)
    {
        for error in &envelope.errors {
            let kind = error.kind.as_deref().unwrap_or("");
            let code = error.code.as_deref().unwrap_or("");
            if kind.eq_ignore_ascii_case("RATE_LIMIT")
                || kind.eq_ignore_ascii_case("RATE_LIMITED")
                || code.eq_ignore_ascii_case("graphql_rate_limit")
                || is_rate_limit_message(&error.message)
            {
                return Some(error.message.clone());
            }
        }
    }
    if !response.success {
        let stderr_text = String::from_utf8_lossy(&response.stderr);
        if is_rate_limit_message(&stderr_text) {
            return Some(
                first_line(&response.stderr).unwrap_or_else(|| "GitHub rate limit".to_owned()),
            );
        }
        let body_text = String::from_utf8_lossy(&response.body);
        if is_rate_limit_message(&body_text) {
            return Some(
                first_line(&response.body).unwrap_or_else(|| "GitHub rate limit".to_owned()),
            );
        }
    }
    None
}

fn response_error_line(response: &RawResponse) -> String {
    if let Some(line) = first_line(&response.stderr) {
        return line;
    }
    if let Some(line) = first_line(&response.body) {
        return line;
    }
    match response.status {
        Some(code) => format!("HTTP {code}"),
        None => "gh failed".to_owned(),
    }
}

fn first_line(bytes: &[u8]) -> Option<String> {
    String::from_utf8_lossy(bytes)
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_owned)
}

fn compute_backoff_wait(
    headers: &ResponseHeaders,
    now_secs: u64,
    streak: u32,
    initial: Duration,
    max: Duration,
) -> Duration {
    if let Some(retry_after) = headers.retry_after_secs
        && retry_after > 0
    {
        return Duration::from_secs(retry_after).min(RESET_WAIT_MAX);
    }
    if headers.ratelimit_remaining == Some(0)
        && let Some(reset_secs) = headers.ratelimit_reset_secs
        && reset_secs > now_secs
    {
        let wait = Duration::from_secs(reset_secs - now_secs);
        return wait.clamp(Duration::from_secs(1), RESET_WAIT_MAX);
    }
    let factor = 1_u32.checked_shl(streak.min(5)).unwrap_or(32);
    initial.saturating_mul(factor).min(max)
}

fn apply_jitter(base: Duration, jitter_percent: u32, counter: &AtomicU64) -> Duration {
    if jitter_percent == 0 || base.is_zero() {
        return base;
    }
    let step = counter.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    let mixed = step
        .wrapping_mul(6364136223846793005)
        .wrapping_add(u64::from(nanos));
    let spread_ms = base
        .as_millis()
        .saturating_mul(u128::from(jitter_percent))
        .div_euclid(100)
        .min(u128::from(u64::MAX)) as u64;
    if spread_ms == 0 {
        return base;
    }
    let extra_ms = mixed % (spread_ms + 1);
    base.saturating_add(Duration::from_millis(extra_ms))
}

fn looks_unsupported_graphql(why: &str) -> bool {
    let lower = why.to_ascii_lowercase();
    lower.contains("http 404")
        || lower.contains("unexpected gh args")
        || lower.contains("only views a pull request")
}

#[derive(Deserialize)]
struct GraphQlErrorEnvelope {
    #[serde(default)]
    errors: Vec<GraphQlErrorItem>,
}

#[derive(Deserialize)]
struct GraphQlErrorItem {
    path: Option<serde_json::Value>,
    #[serde(rename = "type", default)]
    kind: Option<String>,
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    message: String,
}

#[derive(Deserialize)]
struct BatchEnvelope {
    data: Option<BatchData>,
    #[serde(default)]
    errors: Vec<GraphQlErrorItem>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BatchData {
    rate_limit: Option<BatchRateLimit>,
    repository: Option<BatchRepository>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BatchRateLimit {
    limit: u32,
    remaining: u32,
    reset_at: String,
    #[serde(default)]
    cost: Option<u32>,
}

impl BatchRateLimit {
    fn quota(&self) -> Option<QuotaInfo> {
        let reset = parse_rfc3339_utc(&self.reset_at)?;
        let reset_secs = reset.duration_since(UNIX_EPOCH).ok()?.as_secs();
        QuotaInfo::try_new(self.limit, self.remaining, reset_secs)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BatchRepository {
    pull_requests: Option<BatchPullConnection>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct BatchPageInfo {
    #[serde(default)]
    has_next_page: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BatchPullConnection {
    #[serde(default)]
    page_info: BatchPageInfo,
    #[serde(default)]
    nodes: Vec<Option<BatchPullNode>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BatchPullNode {
    state: BatchPrState,
    is_draft: bool,
    url: String,
    base_ref_name: String,
    head_ref_name: String,
    #[serde(with = "lune_domain::flows::git_oid")]
    head_ref_oid: GitOid,
    author: Option<BatchActor>,
    head_repository: Option<BatchHeadRepo>,
    head_repository_owner: Option<BatchActor>,
    #[serde(default)]
    mergeable: Option<GhMergeability>,
    #[serde(default)]
    merge_state_status: Option<GhMergeState>,
    #[serde(default)]
    review_decision: Option<GhReviewDecision>,
    #[serde(default)]
    closing_issues_references: Option<BatchIssueRefConnection>,
    #[serde(default)]
    commits: Option<BatchCommitConnection>,
    #[serde(default)]
    comments: Option<BatchPostConnection<GhPullComment>>,
    #[serde(default)]
    reviews: Option<BatchPostConnection<GhPullReview>>,
    #[serde(default)]
    title: String,
}

#[derive(Deserialize)]
#[serde(bound(deserialize = "T: Deserialize<'de>"))]
struct BatchPostConnection<T> {
    #[serde(default)]
    nodes: Vec<Option<T>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "UPPERCASE")]
enum BatchPrState {
    Open,
    Closed,
    Merged,
}

#[derive(Deserialize)]
struct BatchActor {
    login: String,
}

#[derive(Deserialize)]
struct BatchHeadRepo {
    name: String,
}

#[derive(Deserialize)]
struct BatchIssueRefConnection {
    #[serde(default)]
    nodes: Vec<Option<BatchIssueRef>>,
}

#[derive(Deserialize)]
struct BatchIssueRef {
    url: String,
}

#[derive(Deserialize)]
struct BatchCommitConnection {
    #[serde(default)]
    nodes: Vec<Option<BatchCommitNode>>,
}

#[derive(Deserialize)]
struct BatchCommitNode {
    commit: Option<BatchCommit>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BatchCommit {
    oid: Option<String>,
    status_check_rollup: Option<BatchRollup>,
    #[serde(default)]
    check_suites: Option<checks::GraphQlCheckSuites>,
}

#[derive(Deserialize)]
struct BatchRollup {
    contexts: Option<BatchContextConnection>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BatchContextConnection {
    #[serde(default)]
    page_info: BatchPageInfo,
    #[serde(default)]
    nodes: Vec<serde_json::Value>,
}

struct ParsedBatch {
    pulls: Vec<CachedPagePull>,
    has_more: bool,
    quota: Option<QuotaInfo>,
    cost: Option<u32>,
}

fn suite_error_pull(path: &serde_json::Value) -> Option<usize> {
    let [
        repo,
        pulls,
        nodes,
        pull_index,
        commits,
        commit_nodes,
        commit_index,
        commit,
        suites,
        ..,
    ] = path.as_array()?.as_slice()
    else {
        return None;
    };
    if repo == "repository"
        && pulls == "pullRequests"
        && nodes == "nodes"
        && commits == "commits"
        && commit_nodes == "nodes"
        && commit_index.as_u64() == Some(0)
        && commit == "commit"
        && suites == "checkSuites"
    {
        usize::try_from(pull_index.as_u64()?).ok()
    } else {
        None
    }
}

fn parse_batch_open_pulls(response: &RawResponse) -> Result<ParsedBatch, String> {
    let envelope: BatchEnvelope = serde_json::from_slice(&response.body).map_err(|error| {
        if response.success {
            format!("invalid batch GraphQL JSON: {error}")
        } else {
            response_error_line(response)
        }
    })?;
    if !response.success && envelope.errors.is_empty() {
        return Err(response_error_line(response));
    }
    let Some(data) = envelope.data else {
        return Err(envelope.errors.into_iter().next().map_or_else(
            || "batch GraphQL response omitted data".to_owned(),
            |err| err.message,
        ));
    };
    let cost = data
        .rate_limit
        .as_ref()
        .and_then(|rate_limit| rate_limit.cost);
    let quota = data.rate_limit.as_ref().and_then(BatchRateLimit::quota);
    let Some(mut conn) = data.repository.and_then(|repo| repo.pull_requests) else {
        return Err(envelope.errors.into_iter().next().map_or_else(
            || "batch GraphQL response omitted repository pullRequests".to_owned(),
            |err| err.message,
        ));
    };
    for error in envelope.errors {
        let commit = error
            .path
            .as_ref()
            .and_then(suite_error_pull)
            .and_then(|index| conn.nodes.get_mut(index)?.as_mut())
            .and_then(|pull| {
                pull.commits
                    .as_mut()?
                    .nodes
                    .first_mut()?
                    .as_mut()?
                    .commit
                    .as_mut()
            });
        let Some(commit) = commit else {
            return Err(error.message);
        };
        commit.check_suites = None;
    }
    let returned = conn.nodes.len();
    if returned > BATCH_PULLS_MAX {
        return Err(format!(
            "batch returned {returned} pull requests, above the {BATCH_PULLS_MAX} limit"
        ));
    }
    let pulls: Vec<_> = conn
        .nodes
        .into_iter()
        .flatten()
        .filter_map(convert_batch_node)
        .collect();
    Ok(ParsedBatch {
        has_more: conn.page_info.has_next_page || pulls.len() < returned,
        pulls,
        quota,
        cost,
    })
}

fn batch_head_repository(
    page: &PullPage,
    owner: Option<BatchActor>,
    repository: Option<BatchHeadRepo>,
) -> Option<RepositoryName> {
    RepositoryName::parse(page.host(), &owner?.login, &repository?.name).ok()
}

fn convert_batch_node(node: BatchPullNode) -> Option<CachedPagePull> {
    let commit = node
        .commits
        .and_then(|c| c.nodes.into_iter().flatten().next())
        .and_then(|cn| cn.commit);
    let (contexts, check_suites) = match commit {
        Some(commit) => {
            if commit
                .oid
                .as_deref()
                .is_some_and(|oid| oid != node.head_ref_oid.as_str())
            {
                return None;
            }
            (
                commit.status_check_rollup.and_then(|r| r.contexts),
                commit.oid.and(commit.check_suites),
            )
        }
        None => (None, None),
    };
    if contexts
        .as_ref()
        .is_some_and(|ctx| ctx.page_info.has_next_page)
    {
        return None;
    }
    let rollup_value = contexts.map(|ctx| normalize_graphql_contexts(ctx.nodes));
    let mut rollup = checks::rolled_up(rollup_value);
    let statuses_pending = rollup.is_none_or(|r| r.statuses_pending);
    let mut suites_checked = false;
    if matches!(node.state, BatchPrState::Open)
        && let Some(rolled) = &mut rollup
        && rolled.checks.pending == 0
        && let Some(unfinished) = check_suites.and_then(checks::unfinished_graphql_suites)
    {
        rolled.checks.pending = unfinished;
        suites_checked = true;
    }
    let state = match node.state {
        BatchPrState::Open => State::Open {
            draft: node.is_draft,
            checks: rollup.map(|r| r.checks),
            mergeability: node.mergeable.map(GhMergeability::into_protocol),
        },
        BatchPrState::Merged => State::Merged,
        BatchPrState::Closed => State::Closed,
    };
    let page = PullPage::parse(&node.url).ok()?;
    let head_repository =
        batch_head_repository(&page, node.head_repository_owner, node.head_repository);
    let mergeable = flow_mergeable(node.mergeable);
    let merge_state = flow_merge_state(node.merge_state_status, node.review_decision);
    let closing_urls: Vec<String> = node
        .closing_issues_references
        .map(|c| c.nodes.into_iter().flatten().map(|item| item.url).collect())
        .unwrap_or_default();
    let closing_refs: Vec<&str> = closing_urls.iter().map(String::as_str).collect();
    let closes = Closes::read(&closing_refs);
    let comments: Vec<GhPullComment> = node
        .comments
        .map(|c| c.nodes.into_iter().flatten().collect())
        .unwrap_or_default();
    let reviews: Vec<GhPullReview> = node
        .reviews
        .map(|r| r.nodes.into_iter().flatten().collect())
        .unwrap_or_default();
    let posts = collect_pull_posts(&page, comments, reviews);
    Some(CachedPagePull {
        pulled: Pulled {
            pull_request: PullRequest {
                page,
                state,
                stale: false,
            },
            base_name: node.base_ref_name,
            head_name: node.head_ref_name,
            head: node.head_ref_oid,
            author: node
                .author
                .map(|a| a.login)
                .filter(|login| !login.is_empty()),
            head_repository,
            mergeable,
            merge_state,
            closes,
            statuses_pending,
            title: FlowTitle::folded(&node.title),
            posts,
        },
        suites_checked,
    })
}

fn normalize_graphql_contexts(nodes: Vec<serde_json::Value>) -> serde_json::Value {
    let mut normalized = Vec::with_capacity(nodes.len());
    for mut item in nodes {
        if let Some(obj) = item.as_object_mut() {
            if obj.get("__typename").and_then(serde_json::Value::as_str) == Some("CheckRun")
                && !obj.contains_key("workflowName")
                && let Some(wf_name) = obj
                    .get("checkSuite")
                    .and_then(|cs| cs.get("workflowRun"))
                    .and_then(|wr| wr.get("workflow"))
                    .and_then(|wf| wf.get("name"))
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
            {
                obj.insert(
                    "workflowName".to_owned(),
                    serde_json::Value::String(wf_name),
                );
            }
            normalized.push(item);
        }
    }
    serde_json::Value::Array(normalized)
}

#[derive(Deserialize)]
struct BranchPullsEnvelope {
    data: Option<BranchPullsData>,
    #[serde(default)]
    errors: Vec<GraphQlErrorItem>,
}

#[derive(Deserialize)]
struct BranchPullsData {
    #[serde(rename = "rateLimit")]
    rate_limit: Option<BatchRateLimit>,
    #[serde(flatten)]
    branches: HashMap<String, Option<SaidOfBranch>>,
}

#[derive(Deserialize)]
struct SaidOfBranch {
    heads: Nodes<HeadNode>,
    open: Nodes<NumberNode>,
    merged: Nodes<NumberNode>,
}

#[derive(Deserialize)]
struct Nodes<T> {
    nodes: Vec<T>,
}

#[derive(Deserialize)]
struct NumberNode {
    number: NonZeroU32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HeadNode {
    state: BatchPrState,
    is_draft: bool,
    url: String,
    base_ref_name: String,
    head_ref_name: String,
    #[serde(with = "lune_domain::flows::git_oid")]
    head_ref_oid: GitOid,
    author: Option<BatchActor>,
    head_repository: Option<BatchHeadRepo>,
    head_repository_owner: Option<BatchActor>,
}

impl HeadNode {
    fn into_pulled(self) -> Result<Pulled, String> {
        let page = PullPage::parse(&self.url)?;
        let head_repository =
            batch_head_repository(&page, self.head_repository_owner, self.head_repository);
        let state = match self.state {
            BatchPrState::Open => State::Open {
                draft: self.is_draft,
                checks: None,
                mergeability: None,
            },
            BatchPrState::Merged => State::Merged,
            BatchPrState::Closed => State::Closed,
        };
        Ok(Pulled {
            pull_request: PullRequest {
                page,
                state,
                stale: false,
            },
            base_name: self.base_ref_name,
            head_name: self.head_ref_name,
            head: self.head_ref_oid,
            author: self
                .author
                .map(|author| author.login)
                .filter(|login| !login.is_empty()),
            head_repository,
            mergeable: flow_mergeable(None),
            merge_state: flow_merge_state(None, None),
            closes: Closes::default(),
            statuses_pending: true,
            title: None,
            posts: Vec::new(),
        })
    }
}

impl SaidOfBranch {
    fn into_pulls(self, branch: &str) -> Result<BranchPulls, String> {
        let first = |pulls: Nodes<NumberNode>| {
            let pull = pulls.nodes.into_iter().next()?;
            Some(PullNumber::new(pull.number))
        };
        let based = match (first(self.open), first(self.merged)) {
            (Some(open), _) => Based::Open(open),
            (None, Some(merged)) => Based::Merged(merged),
            (None, None) => Based::Neither,
        };
        let heads = self
            .heads
            .nodes
            .into_iter()
            .filter(|head| head.head_ref_name == branch)
            .map(HeadNode::into_pulled)
            .collect::<Result<_, String>>()?;
        Ok(BranchPulls { heads, based })
    }
}

struct ParsedBranchPulls {
    branches: HashMap<String, Option<SaidOfBranch>>,
    quota: Option<QuotaInfo>,
    cost: Option<u32>,
}

fn parse_branch_pulls(response: &RawResponse) -> Result<ParsedBranchPulls, String> {
    let envelope: BranchPullsEnvelope =
        serde_json::from_slice(&response.body).map_err(|error| {
            if response.success {
                format!("invalid branch pulls GraphQL JSON: {error}")
            } else {
                response_error_line(response)
            }
        })?;
    if let Some(error) = envelope.errors.into_iter().next() {
        return Err(error.message);
    }
    if !response.success {
        return Err(response_error_line(response));
    }
    let Some(data) = envelope.data else {
        return Err("branch pulls GraphQL response omitted data".to_owned());
    };
    Ok(ParsedBranchPulls {
        cost: data
            .rate_limit
            .as_ref()
            .and_then(|rate_limit| rate_limit.cost),
        quota: data.rate_limit.as_ref().and_then(BatchRateLimit::quota),
        branches: data.branches,
    })
}

#[must_use]
pub fn is_same_repo_head(pulled: &Pulled) -> bool {
    pulled.head_repository.as_ref().is_some_and(|head_repo| {
        repo_name_key(head_repo) == page_repo_key(&pulled.pull_request.page)
    })
}

#[must_use]
pub fn repo_name_key(repo: &RepositoryName) -> String {
    format!("{}/{}/{}", repo.host(), repo.owner(), repo.name()).to_ascii_lowercase()
}

#[must_use]
pub fn page_repo_key(page: &PullPage) -> String {
    format!("{}/{}", page.host(), page.repository()).to_ascii_lowercase()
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
    use lune_domain::flows::FlowTitle;

    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Barrier, Mutex, mpsc};
    use std::thread;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use lune_protocol::github::{PullNumber, PullPage, State};

    use super::{
        Based, BatchOutcome, BranchPullsOutcome, BudgetConfig, CachedPull, GitHubClient,
        GitHubError, GraphQlField, RawResponse, RepositoryName, Resource, ResponseHeaders,
        RestRequest, Transport, parse_http_include, unix_now_secs,
    };

    type Handler = Box<dyn Fn(&RestRequest<'_>) -> Result<RawResponse, String> + Send + Sync>;

    struct ScriptedTransport {
        calls: AtomicUsize,
        seen_etags: Mutex<Vec<Option<String>>>,
        responses: Mutex<VecDeque<Handler>>,
    }

    impl ScriptedTransport {
        fn new(handlers: Vec<Handler>) -> Arc<ScriptedTransport> {
            Arc::new(ScriptedTransport {
                calls: AtomicUsize::new(0),
                seen_etags: Mutex::new(Vec::new()),
                responses: Mutex::new(handlers.into()),
            })
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    impl Transport for ScriptedTransport {
        fn execute(
            &self,
            request: &RestRequest<'_>,
            _limit: Duration,
        ) -> Result<RawResponse, String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if let RestRequest::Get { if_none_match, .. } = request {
                self.seen_etags
                    .lock()
                    .unwrap()
                    .push(if_none_match.map(str::to_owned));
            }
            let handler = self
                .responses
                .lock()
                .unwrap()
                .pop_front()
                .expect("scripted transport had another response queued");
            handler(request)
        }
    }

    fn ok_response(body: &str, headers: ResponseHeaders) -> RawResponse {
        RawResponse {
            status: Some(200),
            headers,
            body: body.as_bytes().to_vec(),
            stderr: Vec::new(),
            success: true,
        }
    }

    #[test]
    fn shared_budget_caps_concurrency_and_throttles_token_bucket() {
        struct BlockingTransport {
            active: Arc<AtomicUsize>,
            max_active: Arc<AtomicUsize>,
            entered: Arc<Barrier>,
            release_rx: Arc<Mutex<mpsc::Receiver<()>>>,
        }

        impl Transport for BlockingTransport {
            fn execute(
                &self,
                _request: &RestRequest<'_>,
                _limit: Duration,
            ) -> Result<RawResponse, String> {
                let now = self.active.fetch_add(1, Ordering::SeqCst) + 1;
                self.max_active.fetch_max(now, Ordering::SeqCst);
                self.entered.wait();
                let _ = self.release_rx.lock().unwrap().recv();
                self.active.fetch_sub(1, Ordering::SeqCst);
                Ok(ok_response("{}", ResponseHeaders::default()))
            }
        }

        let active = Arc::new(AtomicUsize::new(0));
        let max_active = Arc::new(AtomicUsize::new(0));
        let entered = Arc::new(Barrier::new(3));
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let release_rx = Arc::new(Mutex::new(release_rx));

        let transport = Arc::new(BlockingTransport {
            active: Arc::clone(&active),
            max_active: Arc::clone(&max_active),
            entered: Arc::clone(&entered),
            release_rx: Arc::clone(&release_rx),
        });
        let config = BudgetConfig {
            concurrent_max: 2,
            rest_capacity: 2,
            rest_refill_per_min: 1,
            acquire_wait_max: Duration::from_millis(20),
            ..BudgetConfig::default()
        };
        let client = Arc::new(GitHubClient::new(config, transport));

        let c1 = Arc::clone(&client);
        let t1 = thread::spawn(move || {
            c1.rest_get(
                "github.com",
                "repos/o/r",
                "caller-1",
                Duration::from_secs(5),
            )
        });
        let c2 = Arc::clone(&client);
        let t2 = thread::spawn(move || {
            c2.rest_get(
                "github.com",
                "repos/o/r",
                "caller-2",
                Duration::from_secs(5),
            )
        });
        entered.wait();

        assert_eq!(client.snapshot().in_flight, 2);
        let third = client.rest_get(
            "github.com",
            "repos/o/r",
            "caller-3",
            Duration::from_secs(5),
        );
        assert!(
            matches!(third, Err(GitHubError::RateLimited(_))),
            "third concurrent call must be throttled when concurrency limit is saturated"
        );
        release_tx.send(()).unwrap();
        release_tx.send(()).unwrap();
        assert!(t1.join().unwrap().is_ok());
        assert!(t2.join().unwrap().is_ok());
        assert_eq!(max_active.load(Ordering::SeqCst), 2);
        assert_eq!(client.snapshot().in_flight, 0);

        let exhausted = client.rest_get(
            "github.com",
            "repos/o/r",
            "caller-4",
            Duration::from_secs(5),
        );
        assert!(
            matches!(exhausted, Err(GitHubError::RateLimited(_))),
            "empty token bucket must throttle instead of exceeding budget"
        );
    }

    #[test]
    fn fake_github_secondary_rate_limit_honors_retry_after_and_x_ratelimit_reset_with_jitter() {
        let now_secs = unix_now_secs();
        let transport = ScriptedTransport::new(vec![Box::new(move |_| {
            Ok(RawResponse {
                status: Some(403),
                headers: ResponseHeaders {
                    retry_after_secs: Some(45),
                    ratelimit_limit: Some(5000),
                    ratelimit_remaining: Some(3000),
                    ratelimit_reset_secs: Some(now_secs + 1800),
                    ratelimit_resource: Some("core".to_owned()),
                    etag: None,
                },
                body: b"You have exceeded a secondary rate limit.".to_vec(),
                stderr: b"gh: You have exceeded a secondary rate limit. (HTTP 403)".to_vec(),
                success: false,
            })
        })]);
        let config = BudgetConfig {
            jitter_percent: 20,
            acquire_wait_max: Duration::from_millis(5),
            ..BudgetConfig::default()
        };
        let client = GitHubClient::new(config, transport.clone());

        let first = client.rest_get(
            "github.com",
            "repos/o/r/pulls/1",
            "flows::poll",
            Duration::from_secs(5),
        );
        let Err(GitHubError::RateLimited(hit)) = first else {
            panic!("expected RateLimited, got {first:?}");
        };
        assert_eq!(hit.resource, Resource::Rest);
        assert_eq!(hit.caller, "flows::poll");
        assert!(
            hit.retry_after >= Duration::from_secs(45)
                && hit.retry_after <= Duration::from_secs(55),
            "retry_after {:?} must honor Retry-After=45 with up to 20% jitter",
            hit.retry_after
        );
        let snap = client.snapshot();
        assert_eq!(snap.rate_limit_hits, 1);
        assert!(snap.backoff_until_secs.is_some());
        assert_eq!(snap.rest.unwrap().remaining, 3000);

        let second = client.rest_get(
            "github.com",
            "repos/o/r/pulls/2",
            "flows::poll2",
            Duration::from_secs(5),
        );
        assert!(matches!(second, Err(GitHubError::RateLimited(_))));
        assert_eq!(
            transport.calls(),
            1,
            "second caller must back off locally without hitting GitHub again"
        );

        let gql_reset = unix_now_secs() + 120;
        let gql_transport = ScriptedTransport::new(vec![Box::new(move |_| {
            Ok(RawResponse {
                status: Some(200),
                headers: ResponseHeaders {
                    ratelimit_limit: Some(5000),
                    ratelimit_remaining: Some(0),
                    ratelimit_reset_secs: Some(gql_reset),
                    ratelimit_resource: Some("graphql".to_owned()),
                    ..ResponseHeaders::default()
                },
                body: br#"{"errors":[{"type":"RATE_LIMIT","code":"graphql_rate_limit","message":"API rate limit already exceeded for user ID 38786333."}]}"#.to_vec(),
                stderr: b"gh: API rate limit already exceeded for user ID 38786333.".to_vec(),
                success: false,
            })
        })]);
        let gql_client = GitHubClient::new(
            BudgetConfig {
                jitter_percent: 20,
                acquire_wait_max: Duration::from_millis(5),
                ..BudgetConfig::default()
            },
            gql_transport.clone(),
        );
        let repo = RepositoryName::parse("github.com", "acme", "widget").unwrap();
        let gql_err = gql_client.batch_open_pulls(&repo, "flows::merge_pr", Duration::from_secs(5));
        let Err(GitHubError::RateLimited(gql_hit)) = gql_err else {
            panic!("expected GraphQL RateLimited, got {gql_err:?}");
        };
        assert_eq!(gql_hit.resource, Resource::GraphQl);
        assert!(
            gql_hit.retry_after >= Duration::from_secs(115),
            "GraphQL rate limit must honor x-ratelimit-reset ({:?})",
            gql_hit.retry_after
        );
        let gql_snap = gql_client.snapshot();
        assert_eq!(gql_snap.graphql.unwrap().remaining, 0);
        assert_eq!(gql_snap.graphql.unwrap().limit, 5000);
        assert_eq!(gql_snap.graphql.unwrap().reset_secs, gql_reset);
    }

    #[test]
    fn rest_get_uses_etag_and_304_not_modified_serves_cached_body() {
        let now_secs = unix_now_secs();
        let body = r#"{"total_count":0,"check_suites":[]}"#;
        let transport = ScriptedTransport::new(vec![
            Box::new(move |_| {
                Ok(ok_response(
                    body,
                    ResponseHeaders {
                        etag: Some(r#"W/"etag-v1""#.to_owned()),
                        ratelimit_limit: Some(5000),
                        ratelimit_remaining: Some(4999),
                        ratelimit_reset_secs: Some(now_secs + 3600),
                        ratelimit_resource: Some("core".to_owned()),
                        retry_after_secs: None,
                    },
                ))
            }),
            Box::new(move |req| {
                let RestRequest::Get { if_none_match, .. } = req else {
                    panic!("expected GET");
                };
                assert_eq!(*if_none_match, Some(r#"W/"etag-v1""#));
                Ok(RawResponse {
                    status: Some(304),
                    headers: ResponseHeaders {
                        etag: Some(r#"W/"etag-v1""#.to_owned()),
                        ratelimit_limit: Some(5000),
                        ratelimit_remaining: Some(4999),
                        ratelimit_reset_secs: Some(now_secs + 3600),
                        ratelimit_resource: Some("core".to_owned()),
                        retry_after_secs: None,
                    },
                    body: Vec::new(),
                    stderr: b"gh: HTTP 304".to_vec(),
                    success: false,
                })
            }),
        ]);
        let client = GitHubClient::new(BudgetConfig::default(), transport.clone());

        let first = client
            .rest_get(
                "github.com",
                "repos/acme/widget/commits/abc/check-suites?per_page=100",
                "checks::asked_suites",
                Duration::from_secs(5),
            )
            .unwrap();
        assert_eq!(first, body.as_bytes());
        assert_eq!(client.snapshot().etag_304s, 0);

        let second = client
            .rest_get(
                "github.com",
                "repos/acme/widget/commits/abc/check-suites?per_page=100",
                "checks::asked_suites",
                Duration::from_secs(5),
            )
            .unwrap();
        assert_eq!(second, body.as_bytes());
        assert_eq!(client.snapshot().etag_304s, 1);
        assert_eq!(client.snapshot().rest.unwrap().remaining, 4999);
        assert_eq!(
            *transport.seen_etags.lock().unwrap(),
            vec![None, Some(r#"W/"etag-v1""#.to_owned())]
        );
    }

    #[test]
    fn rest_get_with_accept_forwards_header_skips_etags_and_handles_errors_and_rate_limits() {
        let now_secs = unix_now_secs();
        let path = "repos/acme/widget/pulls/42";
        let diff_accept = "application/vnd.github.v3.diff";
        let diff_body = "diff --git a/a.rs b/a.rs\n";
        let json_body = r#"{"number":42}"#;
        let transport = ScriptedTransport::new(vec![
            Box::new(move |req| {
                let RestRequest::Get {
                    if_none_match,
                    accept,
                    ..
                } = req
                else {
                    panic!("expected GET");
                };
                assert_eq!(*if_none_match, None);
                assert_eq!(*accept, None);
                Ok(ok_response(
                    json_body,
                    ResponseHeaders {
                        etag: Some(r#"W/"json-etag""#.to_owned()),
                        ratelimit_limit: Some(5000),
                        ratelimit_remaining: Some(4998),
                        ratelimit_reset_secs: Some(now_secs + 3600),
                        ratelimit_resource: Some("core".to_owned()),
                        retry_after_secs: None,
                    },
                ))
            }),
            Box::new(move |req| {
                let RestRequest::Get {
                    if_none_match,
                    accept,
                    ..
                } = req
                else {
                    panic!("expected GET");
                };
                assert_eq!(*if_none_match, None);
                assert_eq!(*accept, Some(diff_accept));
                Ok(ok_response(
                    diff_body,
                    ResponseHeaders {
                        etag: Some(r#"W/"diff-etag""#.to_owned()),
                        ratelimit_limit: Some(5000),
                        ratelimit_remaining: Some(4997),
                        ratelimit_reset_secs: Some(now_secs + 3600),
                        ratelimit_resource: Some("core".to_owned()),
                        retry_after_secs: None,
                    },
                ))
            }),
            Box::new(move |req| {
                let RestRequest::Get {
                    if_none_match,
                    accept,
                    ..
                } = req
                else {
                    panic!("expected GET");
                };
                assert_eq!(*if_none_match, Some(r#"W/"json-etag""#));
                assert_eq!(*accept, None);
                Ok(RawResponse {
                    status: Some(304),
                    headers: ResponseHeaders {
                        etag: Some(r#"W/"json-etag""#.to_owned()),
                        ratelimit_limit: Some(5000),
                        ratelimit_remaining: Some(4997),
                        ratelimit_reset_secs: Some(now_secs + 3600),
                        ratelimit_resource: Some("core".to_owned()),
                        retry_after_secs: None,
                    },
                    body: Vec::new(),
                    stderr: b"gh: HTTP 304".to_vec(),
                    success: false,
                })
            }),
            Box::new(move |req| {
                let RestRequest::Get {
                    if_none_match,
                    accept,
                    ..
                } = req
                else {
                    panic!("expected GET");
                };
                assert_eq!(*if_none_match, None);
                assert_eq!(*accept, Some(diff_accept));
                Ok(RawResponse {
                    status: Some(404),
                    headers: ResponseHeaders::default(),
                    body: Vec::new(),
                    stderr: b"gh: Not Found (HTTP 404)".to_vec(),
                    success: false,
                })
            }),
            Box::new(move |req| {
                let RestRequest::Get {
                    if_none_match,
                    accept,
                    ..
                } = req
                else {
                    panic!("expected GET");
                };
                assert_eq!(*if_none_match, None);
                assert_eq!(*accept, Some(diff_accept));
                Ok(RawResponse {
                    status: Some(403),
                    headers: ResponseHeaders {
                        etag: None,
                        ratelimit_limit: Some(5000),
                        ratelimit_remaining: Some(0),
                        ratelimit_reset_secs: Some(now_secs + 120),
                        ratelimit_resource: Some("core".to_owned()),
                        retry_after_secs: None,
                    },
                    body: br#"{"message":"API rate limit exceeded"}"#.to_vec(),
                    stderr: b"gh: API rate limit exceeded (HTTP 403)".to_vec(),
                    success: false,
                })
            }),
        ]);
        let client = GitHubClient::new(BudgetConfig::default(), transport.clone());

        let initial_json = client
            .rest_get("github.com", path, "flows::ops", Duration::from_secs(5))
            .unwrap();
        assert_eq!(initial_json, json_body.as_bytes());

        let diff = client
            .rest_get_with_accept(
                "github.com",
                path,
                diff_accept,
                "flows::ops",
                Duration::from_secs(5),
            )
            .unwrap();
        assert_eq!(diff, diff_body.as_bytes());
        assert_eq!(client.snapshot().rest.unwrap().remaining, 4997);

        let cached_json = client
            .rest_get("github.com", path, "flows::ops", Duration::from_secs(5))
            .unwrap();
        assert_eq!(cached_json, json_body.as_bytes());
        assert_eq!(client.snapshot().etag_304s, 1);

        let err = client
            .rest_get_with_accept(
                "github.com",
                path,
                diff_accept,
                "flows::ops",
                Duration::from_secs(5),
            )
            .unwrap_err();
        let GitHubError::Failed(msg) = err else {
            panic!("expected Failed error, got {err:?}");
        };
        assert_eq!(
            msg,
            format!("gh api --hostname github.com {path}: gh: Not Found (HTTP 404)")
        );

        let rate_err = client
            .rest_get_with_accept(
                "github.com",
                path,
                diff_accept,
                "flows::ops",
                Duration::from_secs(5),
            )
            .unwrap_err();
        let GitHubError::RateLimited(hit) = rate_err else {
            panic!("expected RateLimited error, got {rate_err:?}");
        };
        assert_eq!(hit.resource, Resource::Rest);
        assert_eq!(client.snapshot().rest.unwrap().remaining, 0);
        assert_eq!(client.snapshot().rate_limit_hits, 1);
        assert_eq!(transport.calls(), 5);
    }

    #[test]
    fn batch_graphql_fans_out_40_prs_in_one_request_and_populates_shared_cache() {
        let mut nodes = Vec::new();
        for n in 1..=40_u32 {
            let oid = format!("{n:040x}");
            nodes.push(serde_json::json!({
                "number": n,
                "state": "OPEN",
                "isDraft": false,
                "url": format!("https://github.com/acme/widget/pull/{n}"),
                "baseRefName": "main",
                "headRefName": format!("issue-{n}"),
                "headRefOid": oid,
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
                            "statusCheckRollup": {
                                "contexts": {
                                    "nodes": [{
                                        "__typename": "CheckRun",
                                        "name": "test",
                                        "status": "COMPLETED",
                                        "conclusion": "SUCCESS",
                                        "detailsUrl": format!("https://github.com/acme/widget/actions/runs/{n}/job/{n}"),
                                        "startedAt": "2026-12-14T08:00:00Z",
                                        "completedAt": "2026-12-14T08:01:00Z",
                                        "checkSuite": {
                                            "workflowRun": {
                                                "workflow": { "name": "CI" }
                                            }
                                        }
                                    }]
                                }
                            }
                        }
                    }]
                }
            }));
        }
        let payload = serde_json::json!({
            "data": {
                "rateLimit": {
                    "limit": 5000,
                    "remaining": 4950,
                    "resetAt": "2026-12-14T10:00:00Z",
                    "cost": 20
                },
                "repository": {
                    "pullRequests": { "nodes": nodes }
                }
            }
        })
        .to_string();

        let transport = ScriptedTransport::new(vec![Box::new(move |_| {
            Ok(ok_response(&payload, ResponseHeaders::default()))
        })]);
        let client = GitHubClient::new(BudgetConfig::default(), transport.clone());
        let repo = RepositoryName::parse("github.com", "acme", "widget").unwrap();

        let outcome = client
            .batch_open_pulls(&repo, "flows::batch_poll", Duration::from_secs(5))
            .unwrap();
        let BatchOutcome::Fetched { pulls, has_more } = outcome else {
            panic!("expected BatchOutcome::Fetched");
        };
        assert_eq!(pulls.len(), 40);
        assert!(!has_more);
        assert_eq!(transport.calls(), 1);
        assert!(client.batch_is_fresh(&repo, Duration::from_secs(15)));
        assert_eq!(client.snapshot().graphql.unwrap().remaining, 4950);

        for n in 1..=40_u32 {
            let branch = format!("issue-{n}");
            let CachedPull::Found {
                pulled: cached,
                suites_checked,
            } = client
                .cached_pull_by_branch(&repo, &branch, Duration::from_secs(15))
                .expect("branch must be cached")
            else {
                panic!("PR must be present");
            };
            assert!(
                !suites_checked,
                "batch GraphQL entries must require suite check"
            );
            assert_eq!(cached.pull_request.number().get().get(), n);
            assert!(matches!(cached.pull_request.state, State::Open { .. }));

            let page =
                PullPage::parse(&format!("https://github.com/acme/widget/pull/{n}")).unwrap();
            let by_page = client
                .cached_pull_by_page(&page, Duration::from_secs(15))
                .expect("PR must also be cached by page");
            assert!(!by_page.suites_checked);
            assert_eq!(by_page.pulled.head_name, branch);
        }
        assert_eq!(
            transport.calls(),
            1,
            "all 80 lookups served with 1 GitHub call"
        );
        assert_eq!(client.snapshot().cache_hits, 80);

        let page1 = PullPage::parse("https://github.com/acme/widget/pull/1").unwrap();
        client.invalidate_pull(&page1);
        assert!(
            client
                .cached_pull_by_page(&page1, Duration::from_secs(15))
                .is_none()
        );
        assert!(!client.batch_is_fresh(&repo, Duration::from_secs(15)));
        let page2 = PullPage::parse("https://github.com/acme/widget/pull/2").unwrap();
        assert!(
            client
                .cached_pull_by_page(&page2, Duration::from_secs(15))
                .is_some()
        );
    }

    #[test]
    fn parse_http_include_handles_http2_proxy_connect_and_plain_json() {
        let http2 = b"HTTP/2.0 200 OK\r\nEtag: W/\"abc\"\r\nX-Ratelimit-Limit: 5000\r\nX-Ratelimit-Remaining: 4990\r\nX-Ratelimit-Reset: 1797241025\r\nX-Ratelimit-Resource: core\r\n\r\n{\"ok\":true}";
        let (status, headers, body) = parse_http_include(http2);
        assert_eq!(status, Some(200));
        assert_eq!(headers.etag.as_deref(), Some("W/\"abc\""));
        assert_eq!(headers.ratelimit_limit, Some(5000));
        assert_eq!(headers.ratelimit_remaining, Some(4990));
        assert_eq!(headers.ratelimit_reset_secs, Some(1797241025));
        assert_eq!(headers.ratelimit_resource.as_deref(), Some("core"));
        assert_eq!(body, b"{\"ok\":true}");

        let proxied = b"HTTP/1.1 200 Connection established\r\n\r\nHTTP/2.0 304 Not Modified\r\nRetry-After: 30\r\n\r\n";
        let (status, headers, body) = parse_http_include(proxied);
        assert_eq!(status, Some(304));
        assert_eq!(headers.retry_after_secs, Some(30));
        assert_eq!(body, b"");

        let plain = b"{\"total_count\":0}";
        let (status, headers, body) = parse_http_include(plain);
        assert_eq!(status, None);
        assert_eq!(headers, ResponseHeaders::default());
        assert_eq!(body, plain);
    }

    #[test]
    fn exponential_backoff_grows_on_consecutive_429_and_resets_after_success() {
        let transport = ScriptedTransport::new(vec![
            Box::new(|_| {
                Ok(RawResponse {
                    status: Some(429),
                    headers: ResponseHeaders::default(),
                    body: b"Too Many Requests".to_vec(),
                    stderr: b"gh: Too Many Requests (HTTP 429)".to_vec(),
                    success: false,
                })
            }),
            Box::new(|_| {
                Ok(RawResponse {
                    status: Some(429),
                    headers: ResponseHeaders::default(),
                    body: b"Too Many Requests".to_vec(),
                    stderr: b"gh: Too Many Requests (HTTP 429)".to_vec(),
                    success: false,
                })
            }),
            Box::new(|_| Ok(ok_response("{}", ResponseHeaders::default()))),
        ]);
        let config = BudgetConfig {
            backoff_initial: Duration::from_secs(10),
            backoff_max: Duration::from_secs(60),
            jitter_percent: 0,
            acquire_wait_max: Duration::from_millis(5),
            ..BudgetConfig::default()
        };
        let client = GitHubClient::new(config, transport);

        let hit1 = client.record_rate_limit(
            Resource::GraphQl,
            "test-1",
            &ResponseHeaders::default(),
            "secondary limit".to_owned(),
        );
        assert_eq!(hit1.retry_after, Duration::from_secs(10));

        let hit2 = client.record_rate_limit(
            Resource::GraphQl,
            "test-2",
            &ResponseHeaders::default(),
            "secondary limit".to_owned(),
        );
        assert_eq!(hit2.retry_after, Duration::from_secs(20));

        let hit3 = client.record_rate_limit(
            Resource::GraphQl,
            "test-3",
            &ResponseHeaders::default(),
            "secondary limit".to_owned(),
        );
        assert_eq!(hit3.retry_after, Duration::from_secs(40));

        client.record_success(Resource::GraphQl, &ResponseHeaders::default());
        let hit_after_reset = client.record_rate_limit(
            Resource::GraphQl,
            "test-4",
            &ResponseHeaders::default(),
            "secondary limit".to_owned(),
        );
        assert_eq!(hit_after_reset.retry_after, Duration::from_secs(10));
        let _ = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    }

    #[test]
    fn fork_prs_do_not_hijack_bare_branch_cache_and_truncated_contexts_are_skipped() {
        let oid1 = format!("{:040x}", 1_u32);
        let oid2 = format!("{:040x}", 2_u32);
        let payload = serde_json::json!({
            "data": {
                "repository": {
                    "pullRequests": {
                        "pageInfo": { "hasNextPage": true },
                        "nodes": [
                            {
                                "number": 1,
                                "state": "OPEN",
                                "isDraft": false,
                                "url": "https://github.com/acme/widget/pull/1",
                                "title": "Lead with the work",
                                "baseRefName": "main",
                                "headRefName": "fix-bug",
                                "headRefOid": oid1,
                                "author": { "login": "stranger" },
                                "headRepository": { "name": "widget" },
                                "headRepositoryOwner": { "login": "stranger" },
                                "mergeable": "MERGEABLE",
                                "mergeStateStatus": "CLEAN",
                                "reviewDecision": "APPROVED",
                                "closingIssuesReferences": { "nodes": [] },
                                "commits": { "nodes": [] }
                            },
                            {
                                "number": 2,
                                "state": "OPEN",
                                "isDraft": false,
                                "url": "https://github.com/acme/widget/pull/2",
                                "baseRefName": "main",
                                "headRefName": "big-ci",
                                "headRefOid": oid2,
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
                                            "statusCheckRollup": {
                                                "contexts": {
                                                    "pageInfo": { "hasNextPage": true },
                                                    "nodes": []
                                                }
                                            }
                                        }
                                    }]
                                }
                            }
                        ]
                    }
                }
            }
        })
        .to_string();

        let transport = ScriptedTransport::new(vec![Box::new(move |req| {
            let RestRequest::GraphQl { fields, .. } = req else {
                panic!("expected GraphQL request");
            };
            assert!(
                fields.contains(&("owner", super::GraphQlField::String("acme".to_owned()))),
                "owner must be sent as raw String field: {fields:?}"
            );
            assert!(
                fields.contains(&("first", super::GraphQlField::Int(50))),
                "first must be sent as typed Int field: {fields:?}"
            );
            Ok(ok_response(&payload, ResponseHeaders::default()))
        })]);
        let client = GitHubClient::new(BudgetConfig::default(), transport);
        let repo = RepositoryName::parse("github.com", "acme", "widget").unwrap();

        let BatchOutcome::Fetched { pulls, has_more } = client
            .batch_open_pulls(&repo, "test", Duration::from_secs(5))
            .unwrap()
        else {
            panic!("expected BatchOutcome::Fetched");
        };
        assert!(has_more, "pageInfo.hasNextPage must propagate");
        assert_eq!(
            pulls.len(),
            1,
            "PR with truncated check contexts must be omitted from batch cache"
        );
        assert_eq!(
            pulls[0].pulled.title.as_ref().map(FlowTitle::as_str),
            Some("Lead with the work")
        );
        assert!(
            client
                .cached_pull_by_branch(&repo, "fix-bug", Duration::from_secs(15))
                .is_none(),
            "fork PR must NOT be cached under bare branch name"
        );
        assert!(
            client
                .cached_pull_by_branch(&repo, "stranger:fix-bug", Duration::from_secs(15))
                .is_some(),
            "fork PR must still be cached under qualified owner:branch"
        );
        assert!(
            client
                .cached_pull_by_branch(&repo, "big-ci", Duration::from_secs(15))
                .is_none(),
            "PR with truncated contexts must not enter cache"
        );
    }

    #[test]
    fn single_repo_missing_does_not_disable_batching_for_whole_host() {
        let missing_repo = r#"{"data":{"repository":null}}"#;
        let ok_repo = r#"{"data":{"repository":{"pullRequests":{"pageInfo":{"hasNextPage":false},"nodes":[]}}}}"#;
        let transport = ScriptedTransport::new(vec![
            Box::new(move |_| Ok(ok_response(missing_repo, ResponseHeaders::default()))),
            Box::new(move |_| Ok(ok_response(ok_repo, ResponseHeaders::default()))),
        ]);
        let client = GitHubClient::new(BudgetConfig::default(), transport.clone());
        let private_repo = RepositoryName::parse("github.com", "acme", "missing").unwrap();
        let healthy_repo = RepositoryName::parse("github.com", "acme", "healthy").unwrap();

        let err = client.batch_open_pulls(&private_repo, "test", Duration::from_secs(5));
        assert!(
            matches!(err, Err(GitHubError::Failed(_))),
            "missing repo must fail without poisoning host: {err:?}"
        );
        let second = client
            .batch_open_pulls(&healthy_repo, "test", Duration::from_secs(5))
            .unwrap();
        assert!(
            matches!(second, BatchOutcome::Fetched { .. }),
            "healthy repo on same host must still batch: {second:?}"
        );
        assert_eq!(transport.calls(), 2);
    }

    #[test]
    fn acquire_while_exits_promptly_when_cancelled() {
        let transport = ScriptedTransport::new(vec![]);
        let client = Arc::new(GitHubClient::new(
            BudgetConfig {
                concurrent_max: 1,
                acquire_wait_max: Duration::from_secs(5),
                ..BudgetConfig::default()
            },
            transport,
        ));
        let held = client
            .acquire(Resource::GraphQl, 1, "holder", Duration::from_secs(1))
            .unwrap();
        let (cancel, wanted) = crate::program::cancel();
        let started = Arc::new(Barrier::new(2));
        let c = Arc::clone(&client);
        let ready = Arc::clone(&started);
        let waiter = thread::spawn(move || {
            ready.wait();
            c.acquire_while(
                Resource::GraphQl,
                1,
                "waiter",
                Duration::from_secs(5),
                Some(&wanted),
            )
            .map(|opt| opt.is_some())
        });
        started.wait();
        cancel.give_up();
        let result = waiter.join().unwrap().unwrap();
        assert!(!result, "cancelled waiter must return Ok(None) promptly");
        drop(held);
    }

    #[test]
    fn batch_open_pulls_evicts_stale_open_and_missing_entries_for_repo() {
        let oid = format!("{:040x}", 7_u32);
        let first_payload = serde_json::json!({
            "data": {
                "repository": {
                    "pullRequests": {
                        "pageInfo": { "hasNextPage": false },
                        "nodes": [{
                            "number": 7,
                            "state": "OPEN",
                            "isDraft": false,
                            "url": "https://github.com/acme/widget/pull/7",
                            "baseRefName": "main",
                            "headRefName": "feat",
                            "headRefOid": oid,
                            "author": { "login": "lorenzo" },
                            "headRepository": { "name": "widget" },
                            "headRepositoryOwner": { "login": "acme" },
                            "mergeable": "MERGEABLE",
                            "mergeStateStatus": "CLEAN",
                            "reviewDecision": "APPROVED",
                            "closingIssuesReferences": { "nodes": [] },
                            "commits": { "nodes": [] }
                        }]
                    }
                }
            }
        })
        .to_string();
        let second_payload = serde_json::json!({
            "data": {
                "repository": {
                    "pullRequests": {
                        "pageInfo": { "hasNextPage": false },
                        "nodes": []
                    }
                }
            }
        })
        .to_string();

        let transport = ScriptedTransport::new(vec![
            Box::new(move |_| Ok(ok_response(&first_payload, ResponseHeaders::default()))),
            Box::new(move |_| Ok(ok_response(&second_payload, ResponseHeaders::default()))),
        ]);
        let client = GitHubClient::new(BudgetConfig::default(), transport);
        let repo = RepositoryName::parse("github.com", "acme", "widget").unwrap();

        client
            .batch_open_pulls(&repo, "test", Duration::from_secs(5))
            .unwrap();
        client.cache_branch_pull(&repo, "no-pr-yet", None);

        let page7 = PullPage::parse("https://github.com/acme/widget/pull/7").unwrap();
        assert!(
            client
                .cached_pull_by_branch(&repo, "feat", Duration::from_secs(15))
                .is_some()
        );
        assert!(
            client
                .cached_pull_by_page(&page7, Duration::from_secs(15))
                .is_some()
        );
        assert!(matches!(
            client.cached_pull_by_branch(&repo, "no-pr-yet", Duration::from_secs(15)),
            Some(CachedPull::Missing)
        ));

        client
            .batch_open_pulls(&repo, "test", Duration::from_secs(5))
            .unwrap();
        assert!(
            client
                .cached_pull_by_branch(&repo, "feat", Duration::from_secs(15))
                .is_none(),
            "PR no longer returned as OPEN must be evicted from branch cache"
        );
        assert!(
            client
                .cached_pull_by_page(&page7, Duration::from_secs(15))
                .is_none(),
            "PR no longer returned as OPEN must be evicted from page cache"
        );
        assert!(
            client
                .cached_pull_by_branch(&repo, "no-pr-yet", Duration::from_secs(15))
                .is_none(),
            "stale Missing branch entry must be evicted on batch refresh"
        );
    }

    #[test]
    fn batch_open_pulls_sets_suites_checked_from_inline_check_suites() {
        let make_node = |n: u32,
                         branch: &str,
                         rollup: serde_json::Value,
                         check_suites: Option<serde_json::Value>| {
            let mut commit = serde_json::json!({
                "oid": format!("{n:040x}"),
                "statusCheckRollup": rollup,
            });
            if let Some(suites) = check_suites {
                commit
                    .as_object_mut()
                    .unwrap()
                    .insert("checkSuites".to_owned(), suites);
            }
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
                "commits": { "nodes": [{ "commit": commit }] }
            })
        };
        let passed_rollup = serde_json::json!({
            "contexts": {
                "pageInfo": { "hasNextPage": false },
                "nodes": [{
                    "__typename": "CheckRun",
                    "name": "test",
                    "status": "COMPLETED",
                    "conclusion": "SUCCESS",
                    "detailsUrl": "https://github.com/acme/widget/actions/runs/1/job/1",
                    "startedAt": "2026-12-14T08:00:00Z",
                    "completedAt": "2026-12-14T08:01:00Z",
                    "checkSuite": { "workflowRun": { "workflow": { "name": "CI" } } }
                }]
            }
        });
        let mut moved_head = make_node(
            6,
            "moved-head",
            passed_rollup.clone(),
            Some(
                serde_json::json!({"totalCount": 0, "pageInfo": {"hasNextPage": false}, "nodes": []}),
            ),
        );
        moved_head["headRefOid"] = format!("{:040x}", 7).into();
        let denied = make_node(
            7,
            "denied-suite",
            passed_rollup.clone(),
            Some(serde_json::json!({
                "totalCount": 1, "pageInfo": {"hasNextPage": false},
                "nodes": [{"status": "COMPLETED", "app": null, "checkRuns": {"totalCount": 1}}]
            })),
        );
        let payload = serde_json::json!({
            "errors": [{
                "type": "FORBIDDEN",
                "message": "Resource not accessible by integration",
                "path": ["repository", "pullRequests", "nodes", 6, "commits", "nodes", 0, "commit", "checkSuites", "nodes", 0, "app"]
            }],
            "data": {
                "repository": {
                    "pullRequests": {
                        "pageInfo": { "hasNextPage": false },
                        "nodes": [
                            make_node(
                                1,
                                "complete-settled",
                                passed_rollup.clone(),
                                Some(serde_json::json!({
                                    "totalCount": 1,
                                    "pageInfo": { "hasNextPage": false },
                                    "nodes": [{
                                        "status": "COMPLETED",
                                        "app": { "databaseId": 15368, "slug": "github-actions" },
                                        "checkRuns": { "totalCount": 1 }
                                    }]
                                })),
                            ),
                            make_node(
                                2,
                                "queued-no-runs",
                                serde_json::Value::Null,
                                Some(serde_json::json!({
                                    "totalCount": 1,
                                    "pageInfo": { "hasNextPage": false },
                                    "nodes": [{
                                        "status": "QUEUED",
                                        "app": { "databaseId": 15368, "slug": "github-actions" },
                                        "checkRuns": { "totalCount": 0 }
                                    }]
                                })),
                            ),
                            make_node(
                                3,
                                "paged-suites",
                                passed_rollup.clone(),
                                Some(serde_json::json!({
                                    "totalCount": 2,
                                    "pageInfo": { "hasNextPage": true },
                                    "nodes": [{
                                        "status": "COMPLETED",
                                        "app": { "databaseId": 15368, "slug": "github-actions" },
                                        "checkRuns": { "totalCount": 1 }
                                    }]
                                })),
                            ),
                            make_node(
                                4,
                                "over-limit-suites",
                                passed_rollup.clone(),
                                Some(serde_json::json!({
                                    "totalCount": crate::checks::SUITES_MAX + 1,
                                    "pageInfo": { "hasNextPage": false },
                                    "nodes": [{
                                        "status": "COMPLETED",
                                        "app": { "databaseId": 15368, "slug": "github-actions" },
                                        "checkRuns": { "totalCount": 1 }
                                    }]
                                })),
                            ),
                            make_node(
                                5,
                                "null-suites",
                                passed_rollup,
                                Some(serde_json::Value::Null),
                            ),
                            moved_head,
                            denied,
                        ]
                    }
                }
            }
        })
        .to_string();

        let transport = ScriptedTransport::new(vec![Box::new(move |req| {
            let RestRequest::GraphQl { query, .. } = req else {
                panic!("expected GraphQL request");
            };
            assert!(query.contains("commit { oid "));
            assert!(query.contains("checkSuites(first: 100)"));
            assert!(query.contains("checkRuns(filterBy: { checkType: LATEST }) { totalCount }"));
            let mut response = ok_response(&payload, ResponseHeaders::default());
            response.success = false;
            Ok(response)
        })]);
        let client = GitHubClient::new(BudgetConfig::default(), transport);
        let repo = RepositoryName::parse("github.com", "acme", "widget").unwrap();

        let before_batch = std::time::Instant::now()
            .checked_sub(Duration::from_secs(1))
            .unwrap();
        let BatchOutcome::Fetched { pulls, has_more } = client
            .batch_open_pulls(&repo, "test", Duration::from_secs(5))
            .unwrap()
        else {
            panic!("expected BatchOutcome::Fetched");
        };
        assert!(
            has_more,
            "an omitted PR prevents concluding another branch has no PR"
        );
        assert_eq!(pulls.len(), 6);
        assert!(
            client
                .cached_pull_by_branch(&repo, "moved-head", Duration::from_secs(15))
                .is_none()
        );

        assert!(pulls[0].suites_checked);
        assert_eq!(
            pulls[0].pulled.pull_request.state,
            State::Open {
                draft: false,
                checks: Some(lune_protocol::github::Checks {
                    pending: 0,
                    failed: 0,
                    passed: 1,
                }),
                mergeability: Some(lune_protocol::github::Mergeability::Mergeable),
            }
        );

        assert!(pulls[1].suites_checked);
        assert_eq!(
            pulls[1].pulled.pull_request.state,
            State::Open {
                draft: false,
                checks: Some(lune_protocol::github::Checks {
                    pending: 1,
                    failed: 0,
                    passed: 0,
                }),
                mergeability: Some(lune_protocol::github::Mergeability::Mergeable),
            }
        );

        client.cache_unfinished_suites(&pulls[2].pulled, 1, before_batch);
        assert_eq!(
            client
                .cached_pull_by_page(&pulls[2].pulled.pull_request.page, Duration::from_secs(15))
                .unwrap(),
            pulls[2],
            "a REST request started before this batch cannot enrich its snapshot",
        );
        for (idx, branch) in [
            (2, "paged-suites"),
            (3, "over-limit-suites"),
            (4, "null-suites"),
            (5, "denied-suite"),
        ] {
            assert!(!pulls[idx].suites_checked, "{branch} must require fallback");
            let CachedPull::Found { suites_checked, .. } = client
                .cached_pull_by_branch(&repo, branch, Duration::from_secs(15))
                .expect("PR must remain cached")
            else {
                panic!("expected cached Found");
            };
            assert!(
                !suites_checked,
                "{branch} cache entry must have suites_checked = false"
            );
        }

        for branch in ["complete-settled", "queued-no-runs"] {
            let CachedPull::Found { suites_checked, .. } = client
                .cached_pull_by_branch(&repo, branch, Duration::from_secs(15))
                .expect("PR must be cached")
            else {
                panic!("expected cached Found");
            };
            assert!(
                suites_checked,
                "{branch} cache entry must have suites_checked = true"
            );
        }
    }
    #[test]
    fn batch_errors_outside_check_suites_do_not_populate_the_cache() {
        use serde_json::json;

        let repo = RepositoryName::parse("github.com", "acme", "widget").unwrap();
        for path in [
            json!(["repository", "pullRequests"]),
            json!([
                "repository",
                "pullRequests",
                "nodes",
                0,
                "commits",
                "nodes",
                0,
                "commit",
                "statusCheckRollup"
            ]),
            json!([
                "repository",
                "pullRequests",
                "nodes",
                17,
                "commits",
                "nodes",
                0,
                "commit",
                "checkSuites"
            ]),
        ] {
            let payload = json!({
                "errors": [{"message":"permission denied", "path":path}],
                "data": {"repository": {"pullRequests": {"nodes":[]}}}
            })
            .to_string();
            let transport = ScriptedTransport::new(vec![Box::new(move |_| {
                Ok(ok_response(&payload, ResponseHeaders::default()))
            })]);
            let client = GitHubClient::new(BudgetConfig::default(), transport);
            assert!(
                matches!(client.batch_open_pulls(&repo, "test", Duration::from_secs(5)),
                Err(GitHubError::Failed(why)) if why.contains("permission denied"))
            );
            assert!(!client.batch_is_fresh(&repo, Duration::from_secs(15)));
        }
    }

    fn head_node(
        number: u32,
        state: &str,
        branch: &str,
        repository: (&str, &str),
    ) -> serde_json::Value {
        serde_json::json!({
            "state": state,
            "isDraft": false,
            "url": format!("https://github.com/acme/widget/pull/{number}"),
            "baseRefName": "main",
            "headRefName": branch,
            "headRefOid": "1".repeat(40),
            "author": { "login": "me" },
            "headRepository": { "name": repository.1 },
            "headRepositoryOwner": { "login": repository.0 },
        })
    }

    fn said_of_branch(
        heads: &[serde_json::Value],
        open: &[u32],
        merged: &[u32],
    ) -> serde_json::Value {
        let numbers = |numbers: &[u32]| -> Vec<serde_json::Value> {
            let node = |number: &u32| serde_json::json!({ "number": number });
            numbers.iter().map(node).collect()
        };
        serde_json::json!({
            "heads": { "nodes": heads },
            "open": { "nodes": numbers(open) },
            "merged": { "nodes": numbers(merged) },
        })
    }

    #[test]
    fn branch_pulls_answers_every_branch_it_names_in_one_request() {
        let repo = RepositoryName::parse("github.com", "Acme", "widget").unwrap();
        let ours = ("acme", "widget");
        let mut gone = head_node(6, "MERGED", "reused", ours);
        gone["headRepository"] = serde_json::Value::Null;
        gone["headRepositoryOwner"] = serde_json::Value::Null;
        let body = serde_json::json!({
            "data": {
                "rateLimit": { "limit": 5000, "remaining": 4999, "resetAt": "2030-01-01T00:00:00Z", "cost": 1 },
                "b0": said_of_branch(
                    &[
                        gone,
                        head_node(5, "OPEN", "reused", ("stranger", "widget")),
                        head_node(4, "MERGED", "reused", ours),
                        head_node(3, "OPEN", "reused", ours),
                    ],
                    &[],
                    &[8],
                ),
                "b1": said_of_branch(
                    &[
                        head_node(2, "CLOSED", "done", ours),
                        head_node(1, "MERGED", "done", ours),
                    ],
                    &[7],
                    &[8],
                ),
                "b2": said_of_branch(&[], &[], &[]),
            }
        })
        .to_string();
        let transport = ScriptedTransport::new(vec![Box::new(move |req| {
            let RestRequest::GraphQl { query, fields, .. } = req else {
                panic!("expected GraphQL request");
            };
            for (alias, branch) in [("b0", "reused"), ("b1", "done"), ("b2", "none")] {
                let named = GraphQlField::String(branch.to_owned());
                assert!(fields.contains(&(alias, named)), "{fields:?}");
                assert!(query.contains(&format!("${alias}: String!")), "{query}");
                assert!(
                    query.contains(&format!("headRefName: ${alias},")),
                    "{query}"
                );
            }
            Ok(ok_response(&body, ResponseHeaders::default()))
        })]);
        let client = GitHubClient::new(BudgetConfig::default(), transport.clone());

        let said = client
            .branch_pulls(
                &repo,
                &["reused", "done", "none"],
                "test",
                Duration::from_secs(5),
            )
            .unwrap();
        let BranchPullsOutcome::Fetched(said) = said else {
            panic!("expected fetched branches");
        };
        let read = |branch: &str| {
            let pulls = &said[branch];
            let pull = pulls.pull_from(&repo);
            let number = pull.map(|pull| pull.pull_request.number().get().get());
            (number, pulls.based())
        };
        let number = |number: u32| PullNumber::new(number.try_into().unwrap());
        assert_eq!(read("reused"), (Some(3), Based::Merged(number(8))));
        assert_eq!(read("done"), (Some(2), Based::Open(number(7))));
        assert_eq!(read("none"), (None, Based::Neither));
        assert_eq!(said.len(), 3);
        assert_eq!(transport.calls(), 1);
        assert_eq!(client.snapshot().graphql.unwrap().remaining, 4999);
    }

    #[test]
    fn branch_pulls_says_nothing_where_github_left_something_out() {
        let repo = RepositoryName::parse("github.com", "acme", "widget").unwrap();
        let whole = said_of_branch(&[], &[], &[]);
        let nameless = said_of_branch(&[serde_json::Value::Null], &[], &[]);
        for body in [
            serde_json::json!({ "data": { "b0": whole } }),
            serde_json::json!({ "data": { "b0": whole, "b1": null } }),
            serde_json::json!({ "data": { "b0": whole, "b1": nameless } }),
            serde_json::json!({ "data": { "b0": whole, "b1": { "heads": { "nodes": [] } } } }),
            serde_json::json!({ "data": { "b0": whole, "b1": whole }, "errors": [{ "message": "partly" }] }),
            serde_json::json!({ "data": null }),
        ] {
            let body = body.to_string();
            let said = body.clone();
            let transport = ScriptedTransport::new(vec![Box::new(move |_| {
                Ok(ok_response(&body, ResponseHeaders::default()))
            })]);
            let client = GitHubClient::new(BudgetConfig::default(), transport);
            let read = client.branch_pulls(&repo, &["one", "two"], "test", Duration::from_secs(5));
            assert!(
                matches!(read, Err(GitHubError::Failed(_))),
                "{said}: {read:?}"
            );
        }
    }

    #[test]
    fn branch_pulls_asks_a_host_without_graphql_only_once() {
        let repo = RepositoryName::parse("ghe.local", "acme", "widget").unwrap();
        let transport = ScriptedTransport::new(vec![Box::new(|_| {
            Ok(RawResponse {
                status: Some(404),
                headers: ResponseHeaders::default(),
                body: Vec::new(),
                stderr: b"gh: Not Found (HTTP 404)".to_vec(),
                success: false,
            })
        })]);
        let client = GitHubClient::new(BudgetConfig::default(), transport.clone());
        for _ in 0..2 {
            let read = client.branch_pulls(&repo, &["one"], "test", Duration::from_secs(5));
            assert_eq!(read, Ok(BranchPullsOutcome::Unsupported));
        }
        assert_eq!(transport.calls(), 1);
    }

    #[test]
    fn finished_pulls_records_closed_clears_reopened_ignores_non_github_and_is_bounded() {
        let transport = ScriptedTransport::new(Vec::new());
        let client = GitHubClient::new(BudgetConfig::default(), transport);
        let merged = super::GitHubPullPage::parse("https://github.com/Owner/Repo/pull/7").unwrap();
        let merged_lower =
            super::GitHubPullPage::parse("https://github.com/owner/repo/pull/7").unwrap();
        let ghe = PullPage::parse("https://ghe.example.com/owner/repo/pull/7").unwrap();

        assert!(!client.is_pull_finished(&merged));
        client.note_pull_state(merged.as_pull_page(), super::PullStanding::Finished);
        assert!(client.is_pull_finished(&merged));
        assert!(client.is_pull_finished(&merged_lower));
        assert_eq!(client.finished_pulls().len(), 1);

        client.note_pull_state(merged_lower.as_pull_page(), super::PullStanding::Open);
        assert!(!client.is_pull_finished(&merged));
        assert_eq!(client.finished_pulls(), Vec::<super::GitHubPullPage>::new());

        client.note_pull_state(&ghe, super::PullStanding::Finished);
        assert_eq!(client.finished_pulls(), Vec::<super::GitHubPullPage>::new());

        for number in 1..=(super::FINISHED_PULLS_MAX + 5) {
            let page =
                PullPage::parse(&format!("https://github.com/owner/repo/pull/{number}")).unwrap();
            client.note_pull_state(&page, super::PullStanding::Finished);
        }
        assert_eq!(client.finished_pulls().len(), super::FINISHED_PULLS_MAX);
        let evicted = super::GitHubPullPage::parse("https://github.com/owner/repo/pull/1").unwrap();
        let kept = super::GitHubPullPage::parse(&format!(
            "https://github.com/owner/repo/pull/{}",
            super::FINISHED_PULLS_MAX + 5
        ))
        .unwrap();
        assert!(!client.is_pull_finished(&evicted));
        assert!(client.is_pull_finished(&kept));
    }

    struct FakeClock {
        origin: std::time::Instant,
        unix_origin: u64,
        elapsed_secs: Mutex<u64>,
    }

    impl FakeClock {
        fn new(unix_origin: u64) -> Arc<FakeClock> {
            Arc::new(FakeClock {
                origin: std::time::Instant::now(),
                unix_origin,
                elapsed_secs: Mutex::new(0),
            })
        }

        fn advance(&self, secs: u64) {
            let mut offset = self.elapsed_secs.lock().unwrap();
            *offset = offset.saturating_add(secs);
        }
    }

    impl super::Clock for FakeClock {
        fn now(&self) -> std::time::Instant {
            let secs = *self.elapsed_secs.lock().unwrap();
            self.origin + Duration::from_secs(secs)
        }

        fn unix_secs(&self) -> u64 {
            let secs = *self.elapsed_secs.lock().unwrap();
            self.unix_origin.saturating_add(secs)
        }
    }

    #[test]
    fn two_counters_keep_separate_reset_times_and_use_the_lower_remaining() {
        let start = 1_800_000_000_u64;
        let clock = FakeClock::new(start);
        let client = GitHubClient::with_clock(
            BudgetConfig::default(),
            ScriptedTransport::new(Vec::new()),
            clock.clone(),
        );

        let reset_a = start + 3500;
        let reset_b = start + 3545;
        let low = super::QuotaInfo::try_new(5000, 400, reset_a).unwrap();
        let high = super::QuotaInfo::try_new(5000, 4800, reset_b).unwrap();

        client.observe_graphql_quota(low);
        assert_eq!(client.snapshot().graphql, Some(low));

        clock.advance(1);
        client.observe_graphql_quota(high);
        assert_eq!(
            client.snapshot().graphql,
            Some(low),
            "a higher counter with a different reset time must not mask the lower counter"
        );

        let landing_low =
            client.poll_interval(super::PollTier::Landing, Duration::from_secs(10), 14);
        assert!(
            landing_low > Duration::from_secs(60),
            "pacing must follow the 400-remaining counter, got {landing_low:?}"
        );

        client.observe_graphql_quota(super::QuotaInfo::try_new(5000, 420, reset_a).unwrap());
        assert_eq!(
            client.snapshot().graphql.unwrap().remaining,
            400,
            "stale out-of-order answers from the same counter never raise remaining"
        );

        client.observe_graphql_quota(super::QuotaInfo::try_new(5000, 4799, reset_b).unwrap());
        assert_eq!(client.snapshot().graphql.unwrap().remaining, 400);

        clock.advance(3505);
        let after_a_reset = client.snapshot().graphql.unwrap();
        assert_eq!(after_a_reset.reset_secs, reset_b);
        assert_eq!(after_a_reset.remaining, 4799);
    }

    #[test]
    fn plenty_of_points_keeps_landing_fast_and_background_slows_down_first() {
        let start = 1_800_000_000_u64;
        let clock = FakeClock::new(start);
        let client = GitHubClient::with_clock(
            BudgetConfig::default(),
            ScriptedTransport::new(Vec::new()),
            clock,
        );

        let base_landing = Duration::from_secs(10);
        let base_background = Duration::from_mins(2);

        client.observe_graphql_quota(super::QuotaInfo::try_new(5000, 4800, start + 3500).unwrap());
        assert_eq!(
            client.poll_interval(super::PollTier::Landing, base_landing, 1),
            base_landing
        );
        assert_eq!(
            client.poll_interval(super::PollTier::Landing, base_landing, 5),
            base_landing
        );
        assert_eq!(
            client.poll_interval(super::PollTier::Background, base_background, 1),
            base_background
        );

        client.observe_graphql_quota(super::QuotaInfo::try_new(5000, 1800, start + 1800).unwrap());
        assert_eq!(
            client.poll_interval(super::PollTier::Landing, base_landing, 1),
            base_landing
        );
        assert!(
            client.poll_interval(super::PollTier::Background, base_background, 1) > base_background,
            "background worktrees slow down before a landing flow"
        );

        client.observe_graphql_quota(super::QuotaInfo::try_new(5000, 1000, start + 1800).unwrap());
        let landing_tight = client.poll_interval(super::PollTier::Landing, base_landing, 1);
        let bg_tight = client.poll_interval(super::PollTier::Background, base_background, 1);
        assert!(landing_tight < Duration::from_mins(1));
        assert_eq!(bg_tight, Duration::from_mins(30));
    }

    #[test]
    fn graphql_usage_counts_requests_and_points_by_caller_over_the_last_hour() {
        let start = 1_800_000_000_u64;
        let clock = FakeClock::new(start);
        let payload = serde_json::json!({
            "data": {
                "rateLimit": {
                    "limit": 5000,
                    "remaining": 4996,
                    "resetAt": "2030-01-01T00:00:00Z",
                    "cost": 4
                },
                "repository": {
                    "pullRequests": {
                        "pageInfo": { "hasNextPage": false },
                        "nodes": []
                    }
                }
            }
        })
        .to_string();
        let transport = ScriptedTransport::new(vec![
            Box::new({
                let payload = payload.clone();
                move |_| Ok(ok_response(&payload, ResponseHeaders::default()))
            }),
            Box::new(move |_| Ok(ok_response(&payload, ResponseHeaders::default()))),
        ]);
        let client = GitHubClient::with_clock(BudgetConfig::default(), transport, clock.clone());
        let repo = RepositoryName::parse("github.com", "acme", "widget").unwrap();

        client
            .batch_open_pulls(&repo, "github::follow_batch", Duration::from_secs(5))
            .unwrap();
        client.record_graphql_call("flows::poll_pr", 1);
        client.record_graphql_call("flows::poll_pr", 1);
        client.record_graphql_call("review_watch::fetch_pull_activity", 1);
        client.add_graphql_points("review_watch::fetch_pull_activity", 2);

        let snap = client.graphql_usage();
        assert_eq!(snap.window_secs, super::GRAPHQL_USAGE_WINDOW_SECS);
        assert_eq!(snap.requests, 4);
        assert_eq!(snap.points, 9);
        assert_eq!(
            snap.callers,
            vec![
                super::CallerUsage {
                    caller: "github::follow_batch".to_owned(),
                    requests: 1,
                    points: 4,
                },
                super::CallerUsage {
                    caller: "review_watch::fetch_pull_activity".to_owned(),
                    requests: 1,
                    points: 3,
                },
                super::CallerUsage {
                    caller: "flows::poll_pr".to_owned(),
                    requests: 2,
                    points: 2,
                },
            ]
        );

        clock.advance(61 * 60);
        client
            .batch_open_pulls(&repo, "github::follow_batch", Duration::from_secs(5))
            .unwrap();
        let after = client.graphql_usage();
        assert_eq!(after.requests, 1);
        assert_eq!(after.points, 4);
        assert_eq!(after.callers.len(), 1);
        assert_eq!(after.callers[0].caller, "github::follow_batch");
    }

    #[test]
    fn fourteen_landing_flows_without_streams_stay_under_shared_hourly_limit() {
        struct SharedLimitGh {
            limit: u32,
            reset_secs: u64,
            reset_at: String,
            remaining: Mutex<u32>,
            min_remaining: Mutex<u32>,
            our_calls: AtomicUsize,
            exceeded: AtomicUsize,
        }

        impl SharedLimitGh {
            fn new(limit: u32, reset_secs: u64, reset_at: &str) -> Arc<SharedLimitGh> {
                Arc::new(SharedLimitGh {
                    limit,
                    reset_secs,
                    reset_at: reset_at.to_owned(),
                    remaining: Mutex::new(limit),
                    min_remaining: Mutex::new(limit),
                    our_calls: AtomicUsize::new(0),
                    exceeded: AtomicUsize::new(0),
                })
            }

            fn spend_other_machines(&self, points: u32) {
                let mut rem = self.remaining.lock().unwrap();
                *rem = rem.saturating_sub(points);
                let mut min = self.min_remaining.lock().unwrap();
                *min = (*min).min(*rem);
            }
        }

        impl Transport for SharedLimitGh {
            fn execute(
                &self,
                _request: &RestRequest<'_>,
                _limit: Duration,
            ) -> Result<RawResponse, String> {
                self.our_calls.fetch_add(1, Ordering::SeqCst);
                let mut rem = self.remaining.lock().unwrap();
                if *rem == 0 {
                    self.exceeded.fetch_add(1, Ordering::SeqCst);
                    return Ok(RawResponse {
                        status: Some(403),
                        headers: ResponseHeaders {
                            ratelimit_limit: Some(self.limit),
                            ratelimit_remaining: Some(0),
                            ratelimit_reset_secs: Some(self.reset_secs),
                            ratelimit_resource: Some("graphql".to_owned()),
                            ..ResponseHeaders::default()
                        },
                        body: br#"{"errors":[{"type":"RATE_LIMIT","message":"API rate limit exceeded"}]}"#
                            .to_vec(),
                        stderr: b"GraphQL: API rate limit exceeded".to_vec(),
                        success: false,
                    });
                }
                *rem -= 1;
                let left = *rem;
                let mut min = self.min_remaining.lock().unwrap();
                *min = (*min).min(left);
                drop(min);
                drop(rem);
                let body = serde_json::json!({
                    "data": {
                        "rateLimit": {
                            "limit": self.limit,
                            "remaining": left,
                            "resetAt": self.reset_at,
                            "cost": 1
                        },
                        "b0": {
                            "heads": { "nodes": [] },
                            "open": { "nodes": [] },
                            "merged": { "nodes": [] }
                        }
                    }
                })
                .to_string();
                Ok(ok_response(
                    &body,
                    ResponseHeaders {
                        ratelimit_limit: Some(self.limit),
                        ratelimit_remaining: Some(left),
                        ratelimit_reset_secs: Some(self.reset_secs),
                        ratelimit_resource: Some("graphql".to_owned()),
                        ..ResponseHeaders::default()
                    },
                ))
            }
        }

        let start = 1_798_624_800_u64;
        let hour = 3600_u64;
        let clock = FakeClock::new(start);
        let fake_gh = SharedLimitGh::new(5000, start + hour, "2026-12-30T11:00:00Z");
        let client = GitHubClient::with_clock(
            BudgetConfig {
                acquire_wait_max: Duration::ZERO,
                ..BudgetConfig::default()
            },
            fake_gh.clone(),
            clock.clone(),
        );

        let flows_count = 14usize;
        let base_interval = Duration::from_secs(10);
        let repos: Vec<RepositoryName> = (0..flows_count)
            .map(|i| RepositoryName::parse("github.com", "acme", &format!("repo-{i}")).unwrap())
            .collect();
        let mut last_polled: Vec<Option<u64>> = vec![None; flows_count];
        let mut polls_per_flow = vec![0usize; flows_count];
        let mut other_spent_total = 0u32;

        for second in 0..hour {
            if second > 0 {
                clock.advance(1);
            }
            let target_other = u32::try_from((second + 1) * 2500 / hour).unwrap();
            let delta = target_other.saturating_sub(other_spent_total);
            if delta > 0 {
                fake_gh.spend_other_machines(delta);
                other_spent_total = target_other;
            }
            for flow in 0..flows_count {
                let cadence = client
                    .poll_interval(super::PollTier::Landing, base_interval, flows_count)
                    .as_secs();
                let due = last_polled[flow].is_none_or(|at| second.saturating_sub(at) >= cadence);
                if due {
                    let result = client.branch_pulls(
                        &repos[flow],
                        &["feat"],
                        "flows::poll_pr",
                        Duration::from_secs(5),
                    );
                    assert!(
                        result.is_ok(),
                        "flow {flow} at {second}s hit error: {result:?}"
                    );
                    last_polled[flow] = Some(second);
                    polls_per_flow[flow] += 1;
                }
            }
        }

        assert_eq!(other_spent_total, 2500);
        assert_eq!(fake_gh.exceeded.load(Ordering::SeqCst), 0);
        assert_eq!(client.snapshot().rate_limit_hits, 0);
        let min_left = *fake_gh.min_remaining.lock().unwrap();
        assert!(
            min_left > 0,
            "shared 5000-point limit must never reach 0 (min remaining: {min_left})"
        );
        for (flow, &count) in polls_per_flow.iter().enumerate() {
            assert!(
                count >= 100,
                "flow {flow} should keep polling steadily through the hour (got {count} polls)"
            );
        }
        let usage = client.graphql_usage();
        assert_eq!(
            usage.requests,
            fake_gh.our_calls.load(Ordering::SeqCst) as u64
        );
        assert_eq!(usage.callers.len(), 1);
        assert_eq!(usage.callers[0].caller, "flows::poll_pr");
    }

    #[test]
    fn quota_pace_is_monotonic_across_reserve_boundary() {
        let now_secs = 1_800_000_000_u64;
        let limit = 5000_u32;
        let base_landing = Duration::from_secs(10);
        let base_background = Duration::from_mins(2);
        for secs_left in [60_u64, 900, 1800, 3600] {
            let mut prev_allowed = 0_u64;
            let mut prev_landing = Duration::MAX;
            let mut prev_background = Duration::MAX;
            for remaining in 0..=limit {
                let quota = super::QuotaInfo::try_new(limit, remaining, now_secs + secs_left)
                    .expect("limit is positive");
                let pace = super::compute_quota_pace(quota, now_secs).expect("reset is in future");
                let allowed = pace.allowed_milli_per_sec();
                assert!(
                    allowed >= prev_allowed,
                    "allowed rate dropped at remaining={remaining}, secs_left={secs_left}: \
                     {allowed} < {prev_allowed}"
                );
                let landing = super::paced_interval_for_quota(
                    quota,
                    now_secs,
                    super::PollTier::Landing,
                    base_landing,
                    14,
                );
                assert!(
                    landing <= prev_landing,
                    "landing interval grew at remaining={remaining}, secs_left={secs_left}: \
                     {landing:?} > {prev_landing:?}"
                );
                let background = super::paced_interval_for_quota(
                    quota,
                    now_secs,
                    super::PollTier::Background,
                    base_background,
                    14,
                );
                assert!(
                    background <= prev_background,
                    "background interval grew at remaining={remaining}, secs_left={secs_left}: \
                     {background:?} > {prev_background:?}"
                );
                prev_allowed = allowed;
                prev_landing = landing;
                prev_background = background;
            }
        }
    }

    #[test]
    fn spend_recovers_on_fresh_observation_and_eviction_keeps_lowest_counters() {
        let now = 1_800_000_000_u64;
        let mut tracker = super::QuotaTracker::default();
        let reset_a = now + 3500;
        let reset_b = now + 3545;
        tracker.observe(super::QuotaInfo::try_new(5000, 1000, reset_a).unwrap(), now);
        tracker.observe(super::QuotaInfo::try_new(5000, 4900, reset_b).unwrap(), now);

        tracker.spend(1000, now + 1);
        assert_eq!(tracker.active(now + 1).unwrap().remaining, 0);

        tracker.observe(
            super::QuotaInfo::try_new(5000, 1050, reset_a).unwrap(),
            now + 2,
        );
        assert_eq!(
            tracker.active(now + 2).unwrap().remaining,
            0,
            "stale out-of-order observation above observed_remaining must not clear spend"
        );

        tracker.observe(
            super::QuotaInfo::try_new(5000, 1000, reset_a).unwrap(),
            now + 3,
        );
        assert_eq!(
            tracker.active(now + 3).unwrap().remaining,
            1000,
            "fresh observation reconciles unreported spend"
        );

        let mut full = super::QuotaTracker::default();
        for index in 0..super::QUOTA_COUNTERS_MAX {
            let offset = u64::try_from(index).unwrap();
            let remaining = u32::try_from((index + 1) * 100).unwrap();
            full.observe(
                super::QuotaInfo::try_new(5000, remaining, now + 1000 + offset).unwrap(),
                now,
            );
        }
        full.observe(
            super::QuotaInfo::try_new(5000, 4900, now + 2000).unwrap(),
            now,
        );
        assert!(
            full.counters
                .iter()
                .all(|entry| entry.observed_remaining <= 800),
            "a high-remaining counter must not evict a lower tracked counter"
        );
        full.observe(
            super::QuotaInfo::try_new(5000, 50, now + 2001).unwrap(),
            now,
        );
        assert_eq!(full.active(now).unwrap().remaining, 50);
    }

    #[test]
    fn observing_exhausted_graphql_quota_caps_local_burst_tokens() {
        let start = 1_800_000_000_u64;
        let clock = FakeClock::new(start);
        let client = GitHubClient::with_clock(
            BudgetConfig {
                acquire_wait_max: Duration::ZERO,
                ..BudgetConfig::default()
            },
            ScriptedTransport::new(Vec::new()),
            clock,
        );
        client.observe_graphql_quota(super::QuotaInfo::try_new(5000, 0, start + 1800).unwrap());
        let acquired = client.acquire(Resource::GraphQl, 1, "test::burst", Duration::ZERO);
        assert!(
            acquired.is_err(),
            "exhausted shared quota must cap local burst tokens immediately"
        );
    }

    #[test]
    fn graphql_quota_probe_wait_tracks_startup_freshness_and_idle_timeout() {
        let start = 1_800_000_000_u64;
        let clock = FakeClock::new(start);
        let client = GitHubClient::with_clock(
            BudgetConfig::default(),
            ScriptedTransport::new(Vec::new()),
            clock.clone(),
        );
        let probe_period = Duration::from_secs(60);

        assert_eq!(client.graphql_quota_probe_wait(probe_period), None);
        assert!(!client.should_probe_graphql_quota(probe_period));

        client.record_graphql_call("flows::poll_pr", 1);
        assert_eq!(
            client.graphql_quota_probe_wait(probe_period),
            Some(probe_period)
        );
        assert!(!client.should_probe_graphql_quota(probe_period));

        clock.advance(60);
        assert_eq!(
            client.graphql_quota_probe_wait(probe_period),
            Some(Duration::ZERO)
        );
        assert!(client.should_probe_graphql_quota(probe_period));

        client.observe_graphql_quota(super::QuotaInfo::try_new(5000, 4999, start + 3600).unwrap());
        assert_eq!(
            client.graphql_quota_probe_wait(probe_period),
            Some(probe_period)
        );

        clock.advance(super::QUOTA_PROBE_IDLE_AFTER_SECS);
        assert_eq!(
            client.graphql_quota_probe_wait(probe_period),
            None,
            "idle daemon must stop probing gh api rate_limit"
        );
    }

    #[test]
    fn batch_open_pulls_parses_human_writer_posts_and_drops_bots_and_outsiders() {
        let body = serde_json::json!({
            "data": {
                "rateLimit": {
                    "limit": 5000,
                    "remaining": 4990,
                    "resetAt": "2027-01-02T12:00:00Z",
                    "cost": 1
                },
                "repository": {
                    "pullRequests": {
                        "pageInfo": { "hasNextPage": false },
                        "nodes": [{
                            "state": "OPEN",
                            "isDraft": false,
                            "url": "https://github.com/owner/repo/pull/77",
                            "baseRefName": "main",
                            "headRefName": "feat",
                            "headRefOid": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                            "author": { "login": "owner" },
                            "headRepository": { "name": "repo" },
                            "headRepositoryOwner": { "login": "owner" },
                            "mergeable": "MERGEABLE",
                            "mergeStateStatus": "CLEAN",
                            "reviewDecision": "APPROVED",
                            "closingIssuesReferences": { "nodes": [] },
                            "comments": {
                                "nodes": [
                                    {
                                        "id": "IC_1",
                                        "url": "https://github.com/owner/repo/pull/77#issuecomment-1",
                                        "createdAt": "2027-01-02T10:00:00Z",
                                        "authorAssociation": "MEMBER",
                                        "author": { "__typename": "User", "login": "carol" },
                                        "body": "SECRET_BATCH_COMMENT"
                                    },
                                    {
                                        "id": "IC_2",
                                        "url": "https://github.com/owner/repo/pull/77#issuecomment-2",
                                        "createdAt": "2027-01-02T10:01:00Z",
                                        "authorAssociation": "COLLABORATOR",
                                        "author": { "__typename": "Bot", "login": "ci-bot" }
                                    },
                                    {
                                        "id": "IC_3",
                                        "url": "https://github.com/owner/repo/pull/77#issuecomment-3",
                                        "createdAt": "2027-01-02T10:02:00Z",
                                        "authorAssociation": "NONE",
                                        "author": { "__typename": "User", "login": "stranger" }
                                    }
                                ]
                            },
                            "reviews": {
                                "nodes": [
                                    {
                                        "id": "PRR_1",
                                        "url": "https://github.com/owner/repo/pull/77#pullrequestreview-1",
                                        "state": "APPROVED",
                                        "submittedAt": "2027-01-02T10:03:00Z",
                                        "authorAssociation": "OWNER",
                                        "author": { "__typename": "User", "login": "alice" }
                                    }
                                ]
                            },
                            "commits": { "nodes": [] },
                            "title": "Test PR"
                        }]
                    }
                }
            }
        });
        let raw = RawResponse {
            status: Some(200),
            headers: ResponseHeaders::default(),
            body: serde_json::to_vec(&body).unwrap(),
            stderr: Vec::new(),
            success: true,
        };
        let parsed = super::parse_batch_open_pulls(&raw).unwrap();
        assert_eq!(parsed.pulls.len(), 1);
        let posts = &parsed.pulls[0].pulled.posts;
        assert_eq!(posts.len(), 2);
        assert_eq!(posts[0].author, "carol");
        assert_eq!(
            posts[0].url,
            "https://github.com/owner/repo/pull/77#issuecomment-1"
        );
        assert_eq!(posts[1].author, "alice");
        assert_eq!(
            posts[1].url,
            "https://github.com/owner/repo/pull/77#pullrequestreview-1"
        );
    }
}

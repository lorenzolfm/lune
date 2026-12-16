use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::hash::Hash;
use std::path::Path;
use std::process::Command;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub use lune_protocol::github::PullPage;

use lune_protocol::git::GitOid;
use lune_protocol::github::Checks;
use lune_protocol::said::Said;
use lune_protocol::telemetry::parse_rfc3339_utc;
use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::github::{self, GitHubError, Resource};
use crate::panics::{self, ContainedIn, Panicked};
use crate::printed::Kept;
use crate::{folder, git, keeps, log, program};

pub(crate) const FOLDER: &str = "checks";

const LIMIT: Duration = Duration::from_secs(30);

const ASKED: Duration = Duration::from_secs(10);

pub const FETCHING: Duration = Duration::from_secs(2 * LIMIT.as_secs() + 2 * ASKED.as_secs() + 5);

const NEVER_STARTED_BYTES_MAX: usize = 400;

const NO_STEPS: &str = "GitHub ran none of its steps";

const TAIL: usize = 2000;

pub(crate) const LOGS_MAX: usize = 8;

const ROLLUP_CHECKS_MAX: usize = 4096;

const _: () = assert!(ROLLUP_CHECKS_MAX > 0);
const _: () = assert!(ROLLUP_CHECKS_MAX <= u32::MAX as usize);

const NO_JOB: &str = "it is no job of GitHub Actions, whose log gh fetches";
const PANICKED: &str = "what fetched its log panicked";

const AS_IT_IS: &str = "--allow-escape-sequences";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum GhCheckStatus {
    Completed,
    Queued,
    InProgress,
    Waiting,
    Pending,
    Requested,
    #[serde(rename = "")]
    Empty,
    #[serde(other)]
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum GhCheckConclusion {
    Success,
    Neutral,
    Skipped,
    #[serde(other)]
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum GhStatusState {
    Success,
    Pending,
    Expected,
    #[serde(other)]
    Other,
}

impl GhStatusState {
    fn stands(self) -> Stands {
        match self {
            GhStatusState::Success => Stands::Passed,
            GhStatusState::Pending | GhStatusState::Expected => Stands::Pending,
            GhStatusState::Other => Stands::Failed,
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "__typename")]
enum Rolled {
    #[serde(rename_all = "camelCase")]
    CheckRun {
        name: String,
        #[serde(default)]
        workflow_name: Option<String>,
        status: GhCheckStatus,
        #[serde(default)]
        conclusion: Option<GhCheckConclusion>,
        #[serde(default)]
        details_url: Option<String>,
        #[serde(default)]
        started_at: Option<String>,
        #[serde(default)]
        completed_at: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    StatusContext {
        context: String,
        state: GhStatusState,
        #[serde(default)]
        target_url: Option<String>,
        #[serde(default)]
        started_at: Option<String>,
        #[serde(default)]
        created_at: Option<String>,
    },
    #[serde(other)]
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum RunCompletion {
    Unknown,
    CompletedAt(SystemTime),
    InFlight,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum CheckRunRecency {
    UntimedCompleted,
    Timed {
        started_or_completed_at: SystemTime,
        completion: RunCompletion,
    },
    Queued,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stands {
    Pending,
    Failed,
    Passed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RunOutcome {
    Failed,
    Passed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CompletedTiming {
    Untimed,
    Started(SystemTime),
    Completed(SystemTime),
    StartedAndCompleted {
        started_at: SystemTime,
        completed_at: SystemTime,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CheckRunState {
    Queued,
    InProgress {
        started_at: SystemTime,
    },
    Completed {
        outcome: RunOutcome,
        timing: CompletedTiming,
    },
}

impl CheckRunState {
    fn stands(self) -> Stands {
        match self {
            CheckRunState::Queued | CheckRunState::InProgress { .. } => Stands::Pending,
            CheckRunState::Completed {
                outcome: RunOutcome::Failed,
                ..
            } => Stands::Failed,
            CheckRunState::Completed {
                outcome: RunOutcome::Passed,
                ..
            } => Stands::Passed,
        }
    }

    fn recency(self) -> CheckRunRecency {
        match self {
            CheckRunState::Queued => CheckRunRecency::Queued,
            CheckRunState::InProgress { started_at } => CheckRunRecency::Timed {
                started_or_completed_at: started_at,
                completion: RunCompletion::InFlight,
            },
            CheckRunState::Completed { timing, .. } => match timing {
                CompletedTiming::Untimed => CheckRunRecency::UntimedCompleted,
                CompletedTiming::Started(started_at) => CheckRunRecency::Timed {
                    started_or_completed_at: started_at,
                    completion: RunCompletion::Unknown,
                },
                CompletedTiming::Completed(completed_at) => CheckRunRecency::Timed {
                    started_or_completed_at: completed_at,
                    completion: RunCompletion::CompletedAt(completed_at),
                },
                CompletedTiming::StartedAndCompleted {
                    started_at,
                    completed_at,
                } => CheckRunRecency::Timed {
                    started_or_completed_at: started_at,
                    completion: RunCompletion::CompletedAt(completed_at),
                },
            },
        }
    }
}

struct CheckRunEntry {
    name: String,
    workflow: Option<Said>,
    state: CheckRunState,
    link: Option<Said>,
}

struct StatusContextEntry {
    context: String,
    stands: Stands,
    link: Option<Said>,
    at: Option<SystemTime>,
}

enum CheckEntry {
    Run(CheckRunEntry),
    Status(StatusContextEntry),
}

#[derive(Debug, PartialEq, Eq)]
struct InvalidTimestamp(String);

enum RollupEntryError {
    EmptyCheckRunStatus,
    InvalidTimestamp(InvalidTimestamp),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Check {
    name: String,
    stands: Stands,
    link: Option<Said>,
}

fn parse_two_ascii_digits(tens: u8, ones: u8) -> Option<u64> {
    if !tens.is_ascii_digit() || !ones.is_ascii_digit() {
        return None;
    }
    let value = u64::from(tens - b'0') * 10 + u64::from(ones - b'0');
    assert!(value <= 99);
    Some(value)
}

#[must_use]
pub fn parse_rfc3339_offset(raw: &str) -> Option<SystemTime> {
    let bytes = raw.as_bytes();
    if bytes.len() < 6 {
        return None;
    }
    let split_index = bytes.len() - 6;
    let offset_bytes = &bytes[split_index..];
    let sign = offset_bytes[0];
    if (sign != b'+' && sign != b'-') || offset_bytes[3] != b':' {
        return None;
    }
    let offset_hours = parse_two_ascii_digits(offset_bytes[1], offset_bytes[2])?;
    let offset_minutes = parse_two_ascii_digits(offset_bytes[4], offset_bytes[5])?;
    if offset_hours >= 24 || offset_minutes >= 60 {
        return None;
    }
    assert!(offset_hours < 24);
    assert!(offset_minutes < 60);
    let prefix = raw.get(..split_index)?;
    let as_utc = parse_rfc3339_utc(&format!("{prefix}Z"))?;
    let offset = Duration::from_secs(offset_hours * 3600 + offset_minutes * 60);
    let utc = if sign == b'+' {
        as_utc.checked_sub(offset)?
    } else {
        as_utc.checked_add(offset)?
    };
    if utc < UNIX_EPOCH {
        return None;
    }
    assert!(utc >= UNIX_EPOCH);
    Some(utc)
}

fn parse_rollup_timestamp(raw: Option<&str>) -> Result<Option<SystemTime>, InvalidTimestamp> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed == "0001-01-01T00:00:00Z"
        || trimmed == "0001-01-01T00:00:00+00:00"
        || trimmed == "0001-01-01T00:00:00-00:00"
    {
        return Ok(None);
    }
    assert_ne!(trimmed, "");
    let parsed = parse_rfc3339_utc(trimmed).or_else(|| parse_rfc3339_offset(trimmed));
    match parsed {
        Some(at) => {
            assert!(at >= UNIX_EPOCH);
            Ok(Some(at))
        }
        None => Err(InvalidTimestamp(trimmed.to_owned())),
    }
}

impl Rolled {
    fn into_entry(self) -> Result<Option<CheckEntry>, RollupEntryError> {
        let given = |value: Option<String>| value.and_then(Said::new);
        match self {
            Rolled::CheckRun {
                name,
                workflow_name,
                status,
                conclusion,
                details_url,
                started_at,
                completed_at,
            } => {
                let started_at = parse_rollup_timestamp(started_at.as_deref())
                    .map_err(RollupEntryError::InvalidTimestamp)?;
                let completed_at = parse_rollup_timestamp(completed_at.as_deref())
                    .map_err(RollupEntryError::InvalidTimestamp)?;
                let state = match status {
                    GhCheckStatus::Empty => return Err(RollupEntryError::EmptyCheckRunStatus),
                    GhCheckStatus::Completed => {
                        let outcome = match conclusion {
                            Some(
                                GhCheckConclusion::Success
                                | GhCheckConclusion::Neutral
                                | GhCheckConclusion::Skipped,
                            ) => RunOutcome::Passed,
                            Some(GhCheckConclusion::Other) | None => RunOutcome::Failed,
                        };
                        let timing = match (started_at, completed_at) {
                            (None, None) => CompletedTiming::Untimed,
                            (Some(started_at), None) => CompletedTiming::Started(started_at),
                            (None, Some(completed_at)) => CompletedTiming::Completed(completed_at),
                            (Some(started_at), Some(completed_at)) => {
                                CompletedTiming::StartedAndCompleted {
                                    started_at,
                                    completed_at,
                                }
                            }
                        };
                        CheckRunState::Completed { outcome, timing }
                    }
                    GhCheckStatus::Queued
                    | GhCheckStatus::InProgress
                    | GhCheckStatus::Waiting
                    | GhCheckStatus::Pending
                    | GhCheckStatus::Requested
                    | GhCheckStatus::Other => match started_at {
                        Some(started_at) => CheckRunState::InProgress { started_at },
                        None => CheckRunState::Queued,
                    },
                };
                Ok(Some(CheckEntry::Run(CheckRunEntry {
                    name,
                    workflow: given(workflow_name),
                    state,
                    link: given(details_url),
                })))
            }
            Rolled::StatusContext {
                context,
                state,
                target_url,
                started_at,
                created_at,
            } => {
                let started_at = parse_rollup_timestamp(started_at.as_deref())
                    .map_err(RollupEntryError::InvalidTimestamp)?;
                let created_at = parse_rollup_timestamp(created_at.as_deref())
                    .map_err(RollupEntryError::InvalidTimestamp)?;
                Ok(Some(CheckEntry::Status(StatusContextEntry {
                    context,
                    stands: state.stands(),
                    link: given(target_url),
                    at: started_at.or(created_at),
                })))
            }
            Rolled::Other => Ok(None),
        }
    }
}

impl CheckEntry {
    fn into_check(self) -> Check {
        match self {
            CheckEntry::Run(run) => {
                let name = match run.workflow {
                    Some(workflow) => format!("{workflow} / {}", run.name),
                    None => run.name,
                };
                Check {
                    name,
                    stands: run.state.stands(),
                    link: run.link,
                }
            }
            CheckEntry::Status(status) => Check {
                name: status.context,
                stands: status.stands,
                link: status.link,
            },
        }
    }

    fn is_pending_status(&self) -> bool {
        match self {
            CheckEntry::Status(status) => status.stands == Stands::Pending,
            CheckEntry::Run(_) => false,
        }
    }
}

fn record_winner<K: Eq + Hash, R: Ord>(
    winners: &mut HashMap<K, (usize, R)>,
    key: K,
    entry_index: usize,
    recency: R,
) {
    match winners.entry(key) {
        Entry::Occupied(mut occupied) => {
            let &(winner_index, ref winner_recency) = occupied.get();
            assert!(winner_index < entry_index);
            if recency >= *winner_recency {
                occupied.insert((entry_index, recency));
            }
        }
        Entry::Vacant(vacant) => {
            vacant.insert((entry_index, recency));
        }
    }
}

fn newest(entries: Vec<CheckEntry>) -> Vec<CheckEntry> {
    let entries_len = entries.len();
    assert!(entries_len <= ROLLUP_CHECKS_MAX);
    let mut run_winners: HashMap<(Option<&str>, &str), (usize, CheckRunRecency)> = HashMap::new();
    let mut status_winners: HashMap<&str, (usize, Option<SystemTime>)> = HashMap::new();
    for (entry_index, entry) in entries.iter().enumerate() {
        match entry {
            CheckEntry::Run(run) => record_winner(
                &mut run_winners,
                (run.workflow.as_deref(), run.name.as_str()),
                entry_index,
                run.state.recency(),
            ),
            CheckEntry::Status(status) => record_winner(
                &mut status_winners,
                status.context.as_str(),
                entry_index,
                status.at,
            ),
        }
    }
    let kept_count = run_winners.len() + status_winners.len();
    let mut winners = vec![false; entries_len];
    for winner_index in run_winners
        .values()
        .map(|&(winner_index, _)| winner_index)
        .chain(
            status_winners
                .values()
                .map(|&(winner_index, _)| winner_index),
        )
    {
        assert!(winner_index < winners.len());
        assert!(!winners[winner_index]);
        winners[winner_index] = true;
    }
    drop(run_winners);
    drop(status_winners);
    let kept: Vec<CheckEntry> = entries
        .into_iter()
        .zip(winners)
        .filter_map(|(entry, is_winner)| is_winner.then_some(entry))
        .collect();
    assert_eq!(kept.len(), kept_count);
    assert!(kept.len() <= entries_len);
    kept
}

fn rolled_of(rollup: Option<serde_json::Value>) -> Option<Vec<CheckEntry>> {
    let rolled: Vec<Rolled> = match rollup {
        None | Some(serde_json::Value::Null) => Vec::new(),
        Some(rollup) => serde_json::from_value(rollup).ok()?,
    };
    let rolled_len = rolled.len();
    if rolled_len > ROLLUP_CHECKS_MAX {
        log::say(&format!(
            "checks: rollup held {rolled_len} entries, above the {ROLLUP_CHECKS_MAX} limit"
        ));
        return None;
    }
    let mut entries = Vec::with_capacity(rolled_len);
    for raw in rolled {
        match raw.into_entry() {
            Ok(Some(entry)) => entries.push(entry),
            Ok(None) => {}
            Err(RollupEntryError::EmptyCheckRunStatus) => {
                log::say("checks: rollup CheckRun had an empty status");
                return None;
            }
            Err(RollupEntryError::InvalidTimestamp(InvalidTimestamp(raw))) => {
                log::say(&format!("checks: could not parse rollup timestamp {raw:?}"));
                return None;
            }
        }
    }
    assert!(entries.len() <= rolled_len);
    assert!(entries.len() <= ROLLUP_CHECKS_MAX);
    let deduped = newest(entries);
    assert!(deduped.len() <= rolled_len);
    Some(deduped)
}

fn checks_of(rollup: Option<serde_json::Value>) -> Option<Vec<Check>> {
    let entries = rolled_of(rollup)?;
    Some(entries.into_iter().map(CheckEntry::into_check).collect())
}

fn counted(checks: &[Check]) -> Checks {
    let count = |stands| checks.iter().filter(|check| check.stands == stands).count();
    let count = |stands| u32::try_from(count(stands)).unwrap_or(u32::MAX);
    let (pending, failed, passed) = (
        count(Stands::Pending),
        count(Stands::Failed),
        count(Stands::Passed),
    );
    Checks {
        pending,
        failed,
        passed,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Rollup {
    pub(crate) checks: Checks,
    pub(crate) statuses_pending: bool,
}

pub(crate) fn rolled_up(rollup: Option<serde_json::Value>) -> Option<Rollup> {
    let entries = rolled_of(rollup)?;
    let statuses_pending = entries.iter().any(CheckEntry::is_pending_status);
    let checks: Vec<Check> = entries.into_iter().map(CheckEntry::into_check).collect();
    Some(Rollup {
        checks: counted(&checks),
        statuses_pending,
    })
}

pub(crate) const SUITES_MAX: usize = 100;

const _: () = assert!(SUITES_MAX > 0);
const _: () = assert!(SUITES_MAX <= u32::MAX as usize);

const ACTIONS: &str = "github-actions";

#[derive(Deserialize)]
struct SuitesSaid {
    total_count: u32,
    check_suites: Vec<Suite>,
}

#[derive(Deserialize)]
struct Suite {
    status: Option<SuiteStatus>,
    latest_check_runs_count: u32,
    #[serde(default)]
    app: SuiteApp,
}

#[derive(Deserialize, Default, PartialEq, Eq)]
#[serde(from = "Option<RestSuiteApp>")]
enum SuiteApp {
    Known {
        id: u64,
        actions: bool,
    },
    #[default]
    Absent,
    Hidden,
}

#[derive(Deserialize)]
struct RestSuiteApp {
    id: u64,
    slug: Option<String>,
}

impl From<Option<RestSuiteApp>> for SuiteApp {
    fn from(app: Option<RestSuiteApp>) -> Self {
        app.map_or(Self::Absent, |app| Self::Known {
            id: app.id,
            actions: app.slug.as_deref() == Some(ACTIONS),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum SuiteStatus {
    #[serde(alias = "COMPLETED")]
    Completed,
    #[serde(other)]
    Unfinished,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GraphQlCheckSuites {
    total_count: Option<u32>,
    page_info: Option<GraphQlSuitePageInfo>,
    nodes: Option<Vec<Option<GraphQlSuiteNode>>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphQlSuitePageInfo {
    has_next_page: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphQlSuiteNode {
    status: Option<SuiteStatus>,
    app: Option<GraphQlSuiteApp>,
    check_runs: Option<GraphQlCheckRunsCount>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphQlSuiteApp {
    database_id: Option<u64>,
    slug: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphQlCheckRunsCount {
    total_count: Option<u32>,
}

fn count_unfinished_suites(suites: &[Suite]) -> Result<u32, String> {
    assert!(suites.len() <= SUITES_MAX);
    let mut apps_that_ran = Vec::new();
    let mut hidden_app_ran = false;
    for suite in suites
        .iter()
        .filter(|suite| suite.latest_check_runs_count > 0)
    {
        match suite.app {
            SuiteApp::Known { id, .. } => apps_that_ran.push(id),
            SuiteApp::Hidden => hidden_app_ran = true,
            SuiteApp::Absent => {}
        }
    }
    let mut unfinished = 0;
    for suite in suites
        .iter()
        .filter(|suite| suite.status != Some(SuiteStatus::Completed))
    {
        let will_run = match suite.app {
            _ if suite.latest_check_runs_count > 0 => true,
            SuiteApp::Known { actions: true, .. } => true,
            SuiteApp::Known { id, .. } if apps_that_ran.contains(&id) => true,
            SuiteApp::Known { .. } if hidden_app_ran => {
                return Err("the app that ran is hidden".to_owned());
            }
            SuiteApp::Hidden => return Err("the app of an unfinished suite is hidden".to_owned()),
            SuiteApp::Absent | SuiteApp::Known { .. } => false,
        };
        unfinished += u32::from(will_run);
    }
    assert!(unfinished as usize <= suites.len());
    Ok(unfinished)
}

fn complete_suite_count(total: u32, received: usize) -> Result<(), String> {
    let named = usize::try_from(total).unwrap_or(usize::MAX);
    if named.max(received) > SUITES_MAX {
        return Err(format!(
            "it named {} check suites, above the {SUITES_MAX} limit",
            named.max(received)
        ));
    }
    if named != received {
        return Err(format!(
            "it named {total} check suites but returned {received}"
        ));
    }
    Ok(())
}

pub(crate) fn unfinished_suites(said: &[u8]) -> Result<u32, String> {
    let said: SuitesSaid = serde_json::from_slice(said).map_err(|error| error.to_string())?;
    complete_suite_count(said.total_count, said.check_suites.len())?;
    count_unfinished_suites(&said.check_suites)
}

pub(crate) fn unfinished_graphql_suites(suites: GraphQlCheckSuites) -> Option<u32> {
    if suites.page_info?.has_next_page? {
        return None;
    }
    let nodes = suites.nodes?;
    complete_suite_count(suites.total_count?, nodes.len()).ok()?;
    let mut items = Vec::with_capacity(nodes.len());
    for node in nodes {
        let node = node?;
        let app = match node.app.and_then(|app| Some((app.database_id?, app.slug?))) {
            Some((id, slug)) => SuiteApp::Known {
                id,
                actions: slug == ACTIONS,
            },
            None => SuiteApp::Hidden,
        };
        items.push(Suite {
            status: node.status,
            latest_check_runs_count: node.check_runs?.total_count?,
            app,
        });
    }
    count_unfinished_suites(&items).ok()
}

pub(crate) fn asked_suites_checked(page: &PullPage, head: &GitOid) -> Result<u32, GitHubError> {
    asked_suites_checked_with(github::client(), page, head)
}

pub(crate) fn asked_suites_checked_with(
    client: &github::GitHubClient,
    page: &PullPage,
    head: &GitOid,
) -> Result<u32, GitHubError> {
    let path = format!(
        "repos/{}/commits/{head}/check-suites?per_page={SUITES_MAX}",
        page.repository()
    );
    let asked = format!("gh api --hostname {} {path}", page.host());
    let said = client.rest_get(page.host(), &path, "checks::asked_suites", ASKED)?;
    unfinished_suites(&said)
        .map_err(|why| GitHubError::Failed(format!("{asked} said what does not read: {why}")))
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Job {
    host: String,
    repository: String,
    id: u64,
}

impl Job {
    fn ran_in(&self, repository: &str) -> bool {
        let ran = format!("{}/{}", self.host, self.repository);
        ran.eq_ignore_ascii_case(repository)
    }
}

fn job_of(link: &str) -> Option<Job> {
    let path = link.strip_prefix("https://")?;
    let path = path.split(['?', '#']).next()?;
    let parts: Vec<&str> = path.split('/').collect();
    let [host, owner, name, "actions", "runs", run, "job", job] = parts.as_slice() else {
        return None;
    };
    let named = |part: &str| !part.is_empty() && !part.starts_with('-');
    let number = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    if !(named(host) && named(owner) && named(name) && number(run)) {
        return None;
    }
    let id = job.parse().ok().filter(|_| number(job))?;
    Some(Job {
        host: (*host).to_owned(),
        repository: format!("{owner}/{name}"),
        id,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Log {
    Kept(Kept),
    Unkept(String),
    NeverStarted(Said),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Unfetched {
    Failed(String),
    NeverStarted(Said),
}

#[derive(Deserialize)]
struct JobRan {
    conclusion: Option<Conclusion>,
    steps: Option<Vec<serde::de::IgnoredAny>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Conclusion {
    Failure,
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct Annotation {
    annotation_level: Level,
    message: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Level {
    Failure,
    #[serde(other)]
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failed {
    pub name: String,
    pub link: Option<String>,
    pub log: Log,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failing {
    pub head: String,
    pub failed: Vec<Failed>,
    pub pending: u32,
    pub passed: u32,
}

const VIEWED: &str = "state,headRefOid,headRepository,headRepositoryOwner,statusCheckRollup";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Viewed {
    state: String,
    head_ref_oid: String,
    #[serde(default)]
    head_repository: Option<Named>,
    #[serde(default)]
    head_repository_owner: Option<Owner>,
    #[serde(default)]
    status_check_rollup: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct Named {
    name: String,
}

#[derive(Deserialize)]
struct Owner {
    login: String,
}

pub(crate) fn kept_failing(page: &PullPage) -> Result<Failing, String> {
    kept_failing_checked(page).map_err(|error| error.to_string())
}

pub(crate) fn kept_failing_checked(page: &PullPage) -> Result<Failing, GitHubError> {
    let url = page.url();
    let asked = format!("gh pr view {url}");
    let mut gh = Command::new("gh");
    git::local(gh.args(["pr", "view", url, "--json", VIEWED]));
    let said = github::client().run_gh(
        Resource::GraphQl,
        "checks::kept_failing",
        &mut gh,
        &asked,
        LIMIT,
    )?;
    let viewed: Viewed = serde_json::from_slice(&said)
        .map_err(|why| GitHubError::Failed(format!("{asked} said what does not read: {why}")))?;
    if viewed.state != "OPEN" {
        return Err(GitHubError::Failed(format!(
            "{url} is {} now",
            viewed.state.to_lowercase()
        )));
    }
    let checks = checks_of(viewed.status_check_rollup)
        .ok_or_else(|| GitHubError::Failed(format!("{asked} said checks that do not read")))?;
    let host = page.host();
    let head = match (viewed.head_repository_owner, viewed.head_repository) {
        (Some(Owner { login }), Some(Named { name })) => Some(format!("{host}/{login}/{name}")),
        _ => None,
    };
    let own = format!("{host}/{}", page.repository());
    let repositories: Vec<&str> = [own.as_str()].into_iter().chain(head.as_deref()).collect();
    let runtime = folder::find()
        .map_err(|unfound| GitHubError::Failed(format!("{unfound}, to keep it in")))?;
    Ok(keep(
        &runtime,
        viewed.head_ref_oid,
        &checks,
        &repositories,
        fetch,
        SystemTime::now(),
    ))
}

fn fetch(job: &Job) -> Result<(Vec<u8>, u64), Unfetched> {
    fetch_log(job).map_err(|why| match never_started(job) {
        Some(said) => Unfetched::NeverStarted(said),
        None => Unfetched::Failed(why),
    })
}

fn never_started(job: &Job) -> Option<Said> {
    let ran = format!("repos/{}/actions/jobs/{}", job.repository, job.id);
    let ran: JobRan = never_started_asked(job, &ran)?;
    if ran.steps.is_none() {
        log::say(&format!(
            "checks: no telling whether job {} of {} started: GitHub named no steps for it",
            job.id, job.repository
        ));
    }
    let annotations = format!("repos/{}/check-runs/{}/annotations", job.repository, job.id);
    never_started_said(&ran, || never_started_asked(job, &annotations))
}

fn never_started_asked<T: DeserializeOwned>(job: &Job, path: &str) -> Option<T> {
    let said = asked(job, path).and_then(|said| {
        serde_json::from_slice(&said)
            .map_err(|why| format!("gh api {path} said what does not read: {why}"))
    });
    match said {
        Ok(said) => Some(said),
        Err(why) => {
            log::say(&format!(
                "checks: no telling whether job {} of {} started: {why}",
                job.id, job.repository
            ));
            None
        }
    }
}

fn never_started_said(
    ran: &JobRan,
    annotations: impl FnOnce() -> Option<Vec<Annotation>>,
) -> Option<Said> {
    let Some([]) = ran.steps.as_deref() else {
        return None;
    };
    if ran.conclusion != Some(Conclusion::Failure) {
        return None;
    }
    let said = annotations()
        .and_then(|annotations| {
            annotations
                .into_iter()
                .find(|annotation| annotation.annotation_level == Level::Failure)
        })
        .map(|annotation| {
            annotation
                .message
                .trim()
                .trim_end_matches('.')
                .trim_end()
                .to_owned()
        })
        .filter(|message| !message.is_empty());
    let said = cut_at_char(
        said.unwrap_or_else(|| NO_STEPS.to_owned()),
        NEVER_STARTED_BYTES_MAX,
    );
    Some(Said::new(said).expect("a job that never started says why"))
}

fn cut_at_char(mut said: String, bytes_max: usize) -> String {
    let end = said.floor_char_boundary(bytes_max);
    said.truncate(end);
    assert!(said.len() <= bytes_max);
    said
}

fn asked(job: &Job, path: &str) -> Result<Vec<u8>, String> {
    github::client()
        .rest_get(&job.host, path, "checks::job_info", ASKED)
        .map_err(|error| error.to_string())
}

fn fetch_log(job: &Job) -> Result<(Vec<u8>, u64), String> {
    let logs = format!("repos/{}/actions/jobs/{}/logs", job.repository, job.id);
    let asked = format!("gh api --hostname {} {logs}", job.host);
    let ask = |flags: &[&str]| {
        let mut gh = Command::new("gh");
        gh.args(["api", "--hostname", &job.host])
            .args(flags)
            .arg(&logs);
        github::client().run_gh_tail(
            Resource::Rest,
            "checks::fetch_log",
            git::local(&mut gh),
            &asked,
            LIMIT,
            program::SAID_MAX,
        )
    };
    let unknown = format!("unknown flag: {AS_IT_IS}");
    match ask(&[AS_IT_IS]) {
        Err(GitHubError::Failed(why)) if why.contains(&unknown) => {
            ask(&[]).map_err(|error| error.to_string())
        }
        other => other.map_err(|error| error.to_string()),
    }
}

enum Plan {
    Fetch(Job),
    NoJob,
    Elsewhere(Job),
    Past,
}

enum Fetching<'scope> {
    Running(ContainedIn<'scope, Log>),
    Done(Log),
}

impl Fetching<'_> {
    fn log(self) -> Log {
        match self {
            Fetching::Running(running) => running
                .join()
                .unwrap_or_else(|Panicked| Log::Unkept(PANICKED.to_owned())),
            Fetching::Done(log) => log,
        }
    }
}

fn keep(
    runtime: &Path,
    head: String,
    checks: &[Check],
    repositories: &[&str],
    fetch: impl Fn(&Job) -> Result<(Vec<u8>, u64), Unfetched> + Sync,
    now: SystemTime,
) -> Failing {
    let Checks {
        pending, passed, ..
    } = counted(checks);
    let failed: Vec<&Check> = checks
        .iter()
        .filter(|check| check.stands == Stands::Failed)
        .collect();
    let mut jobs = 0;
    let plans = failed
        .iter()
        .map(|check| match check.link.as_deref().and_then(job_of) {
            None => Plan::NoJob,
            Some(job) if !repositories.iter().any(|repository| job.ran_in(repository)) => {
                Plan::Elsewhere(job)
            }
            Some(_) if jobs >= LOGS_MAX => Plan::Past,
            Some(job) => {
                jobs += 1;
                Plan::Fetch(job)
            }
        });
    let plans: Vec<Plan> = plans.collect();
    let fetched = |job: Job| match fetch(&job) {
        Ok((log, before)) => write(runtime, &log, before, now).map_or_else(Log::Unkept, Log::Kept),
        Err(Unfetched::Failed(why)) => Log::Unkept(why),
        Err(Unfetched::NeverStarted(said)) => Log::NeverStarted(said),
    };
    let fetched = &fetched;
    let logs: Vec<Log> = thread::scope(|scope| {
        let fetching: Vec<Fetching<'_>> = plans
            .into_iter()
            .map(|plan| match plan {
                Plan::NoJob => Fetching::Done(Log::Unkept(NO_JOB.to_owned())),
                Plan::Elsewhere(Job {
                    host, repository, ..
                }) => Fetching::Done(Log::Unkept(format!(
                    "its job ran in {host}/{repository}, which is neither the pull request's \
                     repository nor its head's"
                ))),
                Plan::Past => Fetching::Done(Log::Unkept(format!(
                    "lune fetches no more than {LOGS_MAX} logs"
                ))),
                Plan::Fetch(job) => {
                    let named = thread::Builder::new().name("check log".to_owned());
                    match panics::spawn_in(named, scope, move || fetched(job)) {
                        Ok(running) => Fetching::Running(running),
                        Err(error) => Fetching::Done(Log::Unkept(format!(
                            "no thread fetches its log: {error}"
                        ))),
                    }
                }
            })
            .collect();
        fetching.into_iter().map(Fetching::log).collect()
    });
    let failed = failed
        .into_iter()
        .zip(logs)
        .map(|(Check { name, link, .. }, log)| Failed {
            name: name.clone(),
            link: link.clone().map(String::from),
            log,
        });
    Failing {
        head,
        failed: failed.collect(),
        pending,
        passed,
    }
}

fn write(runtime: &Path, log: &[u8], before: u64, now: SystemTime) -> Result<Kept, String> {
    let log = String::from_utf8_lossy(log);
    let lines: Vec<String> = log.lines().map(plain).collect();
    let first = lines.iter().position(|line| !line.trim().is_empty());
    let last = lines.iter().rposition(|line| !line.trim().is_empty());
    let (Some(first), Some(last)) = (first, last) else {
        return Err("gh fetched a log with nothing in it".to_owned());
    };
    let lines = &lines[first..=last];
    let cut = lines.len().saturating_sub(TAIL);
    let lines = &lines[cut..];
    let before = usize::try_from(before).unwrap_or(usize::MAX);
    let blank = if before == 0 { 0 } else { first };
    let left_out = before.saturating_add(blank).saturating_add(cut);
    let mut draft = keeps::Draft::new(runtime, FOLDER, "log", now)?;
    let mut text = lines.join("\n");
    text.push('\n');
    draft.write(text.as_bytes())?;
    Ok(Kept {
        file: draft.keep()?,
        lines: lines.len(),
        left_out,
    })
}

fn plain(line: &str) -> String {
    let mut plain = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' if chars.peek() == Some(&'[') => {
                chars.next();
                while chars
                    .next_if(|c| ('\u{20}'..='\u{3f}').contains(c))
                    .is_some()
                {}
                chars.next_if(|c| ('\u{40}'..='\u{7e}').contains(c));
            }
            '\u{feff}' => {}
            c => plain.push(c),
        }
    }
    plain
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn run(name: &str, status: &str, conclusion: &str, job: u64) -> String {
        format!(
            r#"{{"__typename":"CheckRun","completedAt":"2026-11-08T11:29:09Z",
            "conclusion":"{conclusion}","detailsUrl":
            "https://github.com/owner/repo/actions/runs/42/job/{job}","name":"{name}",
            "startedAt":"2026-11-08T11:23:15Z","status":"{status}","workflowName":"ci"}}"#
        )
    }

    fn status(context: &str, state: &str) -> String {
        format!(
            r#"{{"__typename":"StatusContext","context":"{context}","state":"{state}",
            "startedAt":"2026-11-08T11:23:15Z","targetUrl":"https://ci.example.com/1"}}"#
        )
    }

    fn rollup(checks: &[String]) -> serde_json::Value {
        serde_json::from_str(&format!("[{}]", checks.join(","))).unwrap()
    }

    #[test]
    fn checks_are_counted_by_how_they_ended() {
        let checks = rollup(&[
            run("clippy", "COMPLETED", "SUCCESS", 1),
            run("lint", "COMPLETED", "NEUTRAL", 2),
            run("mac", "COMPLETED", "SKIPPED", 3),
            run("test", "COMPLETED", "FAILURE", 4),
            run("slow", "COMPLETED", "TIMED_OUT", 5),
            run("gone", "COMPLETED", "CANCELLED", 6),
            run("new", "COMPLETED", "SOMETHING_NEW", 7),
            run("arm", "IN_PROGRESS", "", 8),
            run("queued", "QUEUED", "", 9),
            status("ci/ok", "SUCCESS"),
            status("ci/bad", "FAILURE"),
            status("ci/broke", "ERROR"),
            status("ci/wait", "PENDING"),
            status("ci/expected", "EXPECTED"),
            r#"{"__typename":"SomethingNew","name":"x"}"#.to_owned(),
        ]);
        let counted = |rollup| rolled_up(rollup).map(|rollup| rollup.checks);
        assert_eq!(
            counted(Some(checks)),
            Some(Checks {
                pending: 4,
                failed: 6,
                passed: 4
            })
        );
        assert_eq!(counted(None), Some(Checks::default()));
        assert_eq!(
            counted(Some(serde_json::Value::Null)),
            Some(Checks::default())
        );
        assert_eq!(counted(Some(rollup(&[]))), Some(Checks::default()));
        let unread = serde_json::json!([{"__typename": "CheckRun", "name": 1}]);
        assert_eq!(rolled_up(Some(unread)), None);
    }

    #[test]
    fn only_a_pending_commit_status_is_what_no_event_tells_of() {
        let statuses_pending = |rollup| rolled_up(rollup).map(|rollup| rollup.statuses_pending);
        let ran = |status, conclusion| rollup(&[run("test", status, conclusion, 1)]);
        let stated = |state| rollup(&[status("ci", state), run("test", "COMPLETED", "SUCCESS", 1)]);
        assert_eq!(statuses_pending(Some(ran("IN_PROGRESS", ""))), Some(false));
        assert_eq!(
            statuses_pending(Some(ran("COMPLETED", "FAILURE"))),
            Some(false)
        );
        for state in ["PENDING", "EXPECTED"] {
            assert_eq!(
                statuses_pending(Some(stated(state))),
                Some(true),
                "{state} is pending"
            );
        }
        for state in ["SUCCESS", "FAILURE", "ERROR"] {
            assert_eq!(
                statuses_pending(Some(stated(state))),
                Some(false),
                "{state} is no longer pending"
            );
        }
        assert_eq!(statuses_pending(None), Some(false));
        assert_eq!(statuses_pending(Some(serde_json::Value::Null)), Some(false));
    }

    #[test]
    fn a_job_s_page_says_where_it_ran() {
        let job = |host: &str, repository: &str, id| {
            Some(Job {
                host: host.to_owned(),
                repository: repository.to_owned(),
                id,
            })
        };
        let page = "https://github.com/owner/repo/actions/runs/42/job/128712805531";
        assert_eq!(job_of(page), job("github.com", "owner/repo", 128712805531));
        let asked = job_of(&format!("{page}?pr=328"));
        assert_eq!(asked, job("github.com", "owner/repo", 128712805531));
        let enterprise = "https://git.example.com/team/repo/actions/runs/1/job/2";
        assert_eq!(job_of(enterprise), job("git.example.com", "team/repo", 2));
        let ran = job_of(page).unwrap();
        assert!(ran.ran_in("github.com/owner/repo") && ran.ran_in("github.com/Owner/Repo"));
        assert!(!ran.ran_in("github.com/owner/other") && !ran.ran_in("git.example.com/owner/repo"));
        for page in [
            "http://github.com/owner/repo/actions/runs/42/job/1",
            "https://github.com/owner/repo/actions/runs/42",
            "https://github.com/owner/repo/actions/runs/x/job/1",
            "https://github.com/owner/repo/actions/runs/42/job/-1",
            "https://github.com/owner/repo/actions/runs/42/job/1/x",
            "https://github.com/-R/repo/actions/runs/42/job/1",
            "https://github.com//repo/actions/runs/42/job/1",
            "https://ci.example.com/1",
        ] {
            assert_eq!(job_of(page), None, "{page}");
        }
    }

    #[test]
    fn a_log_is_kept_with_no_styles() {
        let styled = "\u{feff}2026 \u{1b}[36;1mnix develop\u{1b}[0m done";
        assert_eq!(plain(styled), "2026 nix develop done");
        assert_eq!(plain("\u{1b}[K\u{1b}[1A plain"), " plain");
        assert_eq!(plain("left \u{1b}] alone"), "left \u{1b}] alone");
        assert_eq!(plain("cut \u{1b}["), "cut ");
    }

    #[test]
    fn each_check_that_failed_keeps_its_log() {
        let root = tempfile::tempdir().unwrap();
        let runtime = root.path().join("lune");
        let now = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let checks = checks_of(Some(rollup(&[
            run("clippy", "COMPLETED", "SUCCESS", 1),
            run("test", "COMPLETED", "FAILURE", 2),
            status("ci/bad", "FAILURE"),
            run("mac", "COMPLETED", "FAILURE", 3),
            run("arm", "IN_PROGRESS", "", 4),
            run("empty", "COMPLETED", "FAILURE", 5),
            run("fork", "COMPLETED", "FAILURE", 6).replace("owner/repo", "fork/repo"),
            run("other", "COMPLETED", "FAILURE", 7).replace("owner/repo", "other/repo"),
        ])))
        .unwrap();
        let repositories = ["github.com/owner/repo", "github.com/fork/repo"];
        let log = b"\n\ntest\tRun\t\xef\xbb\xbfgo\ntest\tRun\t\x1b[31mfailed\x1b[0m\n";
        let fetch = |job: &Job| {
            assert_eq!(job.host, "github.com");
            match (job.repository.as_str(), job.id) {
                ("owner/repo", 2) => Ok((log.to_vec(), 0)),
                ("owner/repo", 3) => Err(Unfetched::Failed("gh: HTTP 404: Not Found".to_owned())),
                ("owner/repo", 5) => Ok((b"\n  \n".to_vec(), 0)),
                ("fork/repo", 6) => Ok((b"\nfailed\n".to_vec(), 40)),
                _ => panic!("fetched job {job:?}"),
            }
        };
        let failing = keep(
            &runtime,
            "abc".to_owned(),
            &checks,
            &repositories,
            fetch,
            now,
        );
        assert_eq!(
            (failing.head.as_str(), failing.pending, failing.passed),
            ("abc", 1, 1)
        );
        let names: Vec<&str> = failing
            .failed
            .iter()
            .map(|failed| failed.name.as_str())
            .collect();
        let all = [
            "ci / test",
            "ci/bad",
            "ci / mac",
            "ci / empty",
            "ci / fork",
            "ci / other",
        ];
        assert_eq!(names, all);
        let Log::Kept(Kept {
            file,
            lines: 2,
            left_out: 0,
        }) = &failing.failed[0].log
        else {
            panic!("{:?}", failing.failed[0].log);
        };
        let path = Path::new(file);
        let folder = path.parent().and_then(Path::file_name);
        assert_eq!(
            (path.extension(), folder),
            (Some("log".as_ref()), Some("checks".as_ref()))
        );
        assert_eq!(
            fs::read_to_string(file).unwrap(),
            "test\tRun\tgo\ntest\tRun\tfailed\n"
        );
        assert_eq!(
            failing.failed[1].link.as_deref(),
            Some("https://ci.example.com/1")
        );
        let unkept = |at: usize| match &failing.failed[at].log {
            Log::Unkept(why) => why.clone(),
            log @ (Log::Kept(_) | Log::NeverStarted(_)) => panic!("{log:?}"),
        };
        assert_eq!(unkept(1), NO_JOB);
        assert_eq!(unkept(2), "gh: HTTP 404: Not Found");
        assert_eq!(unkept(3), "gh fetched a log with nothing in it");
        let Log::Kept(Kept {
            lines: 1,
            left_out: 41,
            ..
        }) = &failing.failed[4].log
        else {
            panic!("{:?}", failing.failed[4].log);
        };
        let elsewhere = "its job ran in github.com/other/repo, which is neither the pull request's \
                         repository nor its head's";
        assert_eq!(unkept(5), elsewhere);

        let many: Vec<String> = (1..=LOGS_MAX as u64 + 1)
            .map(|job| run(&format!("m-{job}"), "COMPLETED", "FAILURE", job))
            .collect();
        let fetch = |job: &Job| {
            assert!(job.id <= LOGS_MAX as u64, "fetched job {}", job.id);
            Ok((b"failed\n".to_vec(), 0))
        };
        let many = checks_of(Some(rollup(&many))).unwrap();
        let failing = keep(&runtime, "abc".to_owned(), &many, &repositories, fetch, now);
        assert_eq!(failing.failed.len(), LOGS_MAX + 1);
        assert!(
            failing.failed[..LOGS_MAX]
                .iter()
                .all(|failed| matches!(failed.log, Log::Kept(_)))
        );
        let last = &failing.failed[LOGS_MAX].log;
        assert_eq!(
            last,
            &Log::Unkept(format!("lune fetches no more than {LOGS_MAX} logs"))
        );

        let mut first: Vec<String> = (0..LOGS_MAX)
            .map(|at| status(&format!("ext/{at}"), "FAILURE"))
            .collect();
        first.push(run("test", "COMPLETED", "FAILURE", 2));
        let fetch = |job: &Job| {
            assert_eq!(job.id, 2, "fetched job {}", job.id);
            Ok((b"failed\n".to_vec(), 0))
        };
        let first = checks_of(Some(rollup(&first))).unwrap();
        let failing = keep(
            &runtime,
            "abc".to_owned(),
            &first,
            &repositories,
            fetch,
            now,
        );
        let no_job = Log::Unkept(NO_JOB.to_owned());
        assert!(
            failing.failed[..LOGS_MAX]
                .iter()
                .all(|failed| failed.log == no_job)
        );
        assert!(matches!(failing.failed[LOGS_MAX].log, Log::Kept(_)));
    }

    fn said(text: &str) -> Said {
        Said::new(text.to_owned()).unwrap()
    }

    #[test]
    fn a_job_github_never_started_says_why_in_place_of_its_log() {
        let root = tempfile::tempdir().unwrap();
        let runtime = root.path().join("lune");
        let checks = checks_of(Some(rollup(&[
            run("clippy", "COMPLETED", "FAILURE", 1),
            run("test", "COMPLETED", "FAILURE", 2),
        ])))
        .unwrap();
        let fetch = |job: &Job| match job.id {
            1 => Err(Unfetched::NeverStarted(said("payments have failed"))),
            _ => Err(Unfetched::Failed("gh: HTTP 500".to_owned())),
        };
        let repositories = ["github.com/owner/repo"];
        let failing = keep(
            &runtime,
            "abc".to_owned(),
            &checks,
            &repositories,
            fetch,
            SystemTime::now(),
        );
        let logs: Vec<&Log> = failing.failed.iter().map(|failed| &failed.log).collect();
        assert_eq!(
            logs,
            [
                &Log::NeverStarted(said("payments have failed")),
                &Log::Unkept("gh: HTTP 500".to_owned()),
            ]
        );
    }

    #[test]
    fn a_job_with_no_steps_never_started_and_its_annotation_says_why() {
        let billing = "The job was not started because recent account payments have failed or \
                       your spending limit needs to be increased.";
        let annotations = serde_json::json!([
            { "annotation_level": "warning", "message": "Node 16 is deprecated" },
            { "annotation_level": "failure", "message": billing },
        ]);
        let annotations = || Some(serde_json::from_value(annotations.clone()).unwrap());
        let job = |json: &str| -> JobRan { serde_json::from_str(json).unwrap() };
        let unstarted = job(r#"{"status":"completed","conclusion":"failure","steps":[]}"#);
        assert_eq!(
            never_started_said(&unstarted, annotations),
            Some(said(billing.strip_suffix('.').unwrap()))
        );
        let dots = serde_json::json!([{ "annotation_level": "failure", "message": " ... " }]);
        let dots = || Some(serde_json::from_value(dots).unwrap());
        assert_eq!(never_started_said(&unstarted, dots), Some(said(NO_STEPS)));
        assert_eq!(
            never_started_said(&unstarted, || None),
            Some(said(NO_STEPS))
        );
        let ran = job(r#"{"status":"completed","conclusion":"failure","steps":[{"number":1}]}"#);
        let asked =
            || -> Option<Vec<Annotation>> { panic!("a job that ran has its own log to read") };
        assert_eq!(never_started_said(&ran, asked), None);
        let untold = job(r#"{"status":"completed","conclusion":"failure"}"#);
        let asked = || -> Option<Vec<Annotation>> {
            panic!("a job GitHub named no steps for may have run")
        };
        assert_eq!(never_started_said(&untold, asked), None);
        for conclusion in ["cancelled", "skipped"] {
            let unfailed = job(&format!(
                r#"{{"status":"completed","conclusion":"{conclusion}","steps":[]}}"#
            ));
            let asked = || -> Option<Vec<Annotation>> {
                panic!("a job that ended {conclusion} before it ran was not failed")
            };
            assert_eq!(never_started_said(&unfailed, asked), None);
        }
        let notice = serde_json::json!([{ "annotation_level": "notice", "message": "hello" }]);
        let notice = || Some(serde_json::from_value(notice).unwrap());
        assert_eq!(never_started_said(&unstarted, notice), Some(said(NO_STEPS)));

        let long =
            serde_json::json!([{ "annotation_level": "failure", "message": "é".repeat(400) }]);
        let long = serde_json::from_value(long).unwrap();
        let said = never_started_said(&unstarted, || Some(long)).unwrap();
        assert!(said.len() <= NEVER_STARTED_BYTES_MAX, "{}", said.len());
        assert!(said.len() > NEVER_STARTED_BYTES_MAX - 2);
    }

    #[test]
    fn a_long_log_keeps_its_last_lines() {
        let root = tempfile::tempdir().unwrap();
        let runtime = root.path().join("lune");
        let log: Vec<String> = (1..=TAIL + 5).map(|line| format!("line {line}")).collect();
        let log = log.join("\n");
        let kept = write(&runtime, log.as_bytes(), 0, SystemTime::now()).unwrap();
        assert_eq!((kept.lines, kept.left_out), (TAIL, 5));
        let text = fs::read_to_string(&kept.file).unwrap();
        assert!(text.starts_with("line 6\n") && text.ends_with(&format!("line {}\n", TAIL + 5)));
        let kept = write(&runtime, b"\n\nlast\n", 0, SystemTime::now()).unwrap();
        assert_eq!((kept.lines, kept.left_out), (1, 0));
        let kept = write(&runtime, b"\n\nlast\n", 7, SystemTime::now()).unwrap();
        assert_eq!((kept.lines, kept.left_out), (1, 9));
    }

    #[test]
    fn only_the_newest_run_of_each_check_is_counted() {
        let failed_title = serde_json::json!({
            "__typename": "CheckRun",
            "completedAt": "2026-12-07T11:25:13Z",
            "conclusion": "FAILURE",
            "detailsUrl": "https://github.com/lorenzolfm/lune/actions/runs/47809883753/job/146597238153",
            "name": "title",
            "startedAt": "2026-12-07T11:25:09Z",
            "status": "COMPLETED",
            "workflowName": "pr-title"
        });
        let passed_title = serde_json::json!({
            "__typename": "CheckRun",
            "completedAt": "2026-12-07T11:25:19Z",
            "conclusion": "SUCCESS",
            "detailsUrl": "https://github.com/lorenzolfm/lune/actions/runs/47809908162/job/146597316544",
            "name": "title",
            "startedAt": "2026-12-07T11:25:17Z",
            "status": "COMPLETED",
            "workflowName": "pr-title"
        });
        let clippy = serde_json::json!({
            "__typename": "CheckRun",
            "completedAt": "2026-12-07T11:30:11Z",
            "conclusion": "SUCCESS",
            "detailsUrl": "https://github.com/lorenzolfm/lune/actions/runs/47809883755/job/146597239001",
            "name": "clippy",
            "startedAt": "2026-12-07T11:25:10Z",
            "status": "COMPLETED",
            "workflowName": "ci"
        });
        let passed = Rollup {
            checks: Checks {
                pending: 0,
                failed: 0,
                passed: 2,
            },
            statuses_pending: false,
        };
        assert_eq!(
            rolled_up(Some(serde_json::json!([
                failed_title,
                passed_title,
                clippy,
            ]))),
            Some(passed)
        );
        assert_eq!(
            rolled_up(Some(serde_json::json!([
                passed_title,
                failed_title,
                clippy,
            ]))),
            Some(passed),
            "newer passing run before older failure still wins"
        );

        let rerunning = serde_json::json!({
            "__typename": "CheckRun",
            "completedAt": "",
            "conclusion": "",
            "detailsUrl": "https://github.com/lorenzolfm/lune/actions/runs/47809908200/job/146597317000",
            "name": "title",
            "startedAt": "2026-12-07T11:26:00Z",
            "status": "IN_PROGRESS",
            "workflowName": "pr-title"
        });
        assert_eq!(
            rolled_up(Some(serde_json::json!([failed_title, rerunning]))),
            Some(Rollup {
                checks: Checks {
                    pending: 1,
                    failed: 0,
                    passed: 0,
                },
                statuses_pending: false,
            }),
            "in-progress rerun supersedes earlier failure"
        );

        let completed_earlier = serde_json::json!({
            "__typename": "CheckRun",
            "completedAt": "2026-12-07T11:25:10Z",
            "conclusion": "FAILURE",
            "name": "lint",
            "startedAt": "0001-01-01T00:00:00Z",
            "status": "COMPLETED",
            "workflowName": "ci"
        });
        let completed_later = serde_json::json!({
            "__typename": "CheckRun",
            "completedAt": "2026-12-07T11:25:20Z",
            "conclusion": "SUCCESS",
            "name": "lint",
            "status": "COMPLETED",
            "workflowName": "ci"
        });
        assert_eq!(
            rolled_up(Some(serde_json::json!([
                completed_later,
                completed_earlier,
            ]))),
            Some(Rollup {
                checks: Checks {
                    pending: 0,
                    failed: 0,
                    passed: 1,
                },
                statuses_pending: false,
            }),
            "completedAt orders runs when startedAt is missing or zero"
        );
        let same_start_old = serde_json::json!({
            "__typename": "CheckRun",
            "completedAt": "2026-12-07T11:25:10Z",
            "conclusion": "FAILURE",
            "name": "lint",
            "startedAt": "2026-12-07T11:25:09Z",
            "status": "COMPLETED",
            "workflowName": "ci"
        });
        let same_start_new = serde_json::json!({
            "__typename": "CheckRun",
            "completedAt": "2026-12-07T11:25:15Z",
            "conclusion": "SUCCESS",
            "name": "lint",
            "startedAt": "2026-12-07T11:25:09Z",
            "status": "COMPLETED",
            "workflowName": "ci"
        });
        assert_eq!(
            rolled_up(Some(serde_json::json!([same_start_new, same_start_old]))),
            Some(Rollup {
                checks: Checks {
                    pending: 0,
                    failed: 0,
                    passed: 1,
                },
                statuses_pending: false,
            }),
            "completedAt breaks startedAt ties"
        );

        let distinct = serde_json::json!([
            {
                "__typename": "CheckRun",
                "name": "lint",
                "workflowName": "ci",
                "status": "COMPLETED",
                "conclusion": "FAILURE",
                "startedAt": "2026-12-07T11:25:09Z"
            },
            {
                "__typename": "CheckRun",
                "name": "lint",
                "workflowName": "docs",
                "status": "COMPLETED",
                "conclusion": "SUCCESS",
                "startedAt": "2026-12-07T11:25:15Z"
            },
            {
                "__typename": "CheckRun",
                "name": "lint",
                "workflowName": "",
                "status": "COMPLETED",
                "conclusion": "SUCCESS",
                "startedAt": "2026-12-07T11:25:20Z"
            },
            {
                "__typename": "StatusContext",
                "context": "lint",
                "state": "PENDING",
                "startedAt": "2026-12-07T11:25:25Z"
            }
        ]);
        assert_eq!(
            rolled_up(Some(distinct)),
            Some(Rollup {
                checks: Checks {
                    pending: 1,
                    failed: 1,
                    passed: 2,
                },
                statuses_pending: true,
            }),
            "distinct workflows and StatusContext do not collide"
        );

        let statuses = serde_json::json!([
            {
                "__typename": "StatusContext",
                "context": "ci/build",
                "state": "PENDING",
                "startedAt": "2026-12-07T11:25:09Z"
            },
            {
                "__typename": "StatusContext",
                "context": "ci/build",
                "state": "SUCCESS",
                "startedAt": "2026-12-07T11:25:30Z"
            },
            {
                "__typename": "StatusContext",
                "context": "ci/deploy",
                "state": "SUCCESS",
                "createdAt": "2026-12-07T11:25:30Z"
            },
            {
                "__typename": "StatusContext",
                "context": "ci/deploy",
                "state": "FAILURE",
                "createdAt": "2026-12-07T11:25:09Z"
            }
        ]);
        assert_eq!(
            rolled_up(Some(statuses)),
            Some(Rollup {
                checks: Checks {
                    pending: 0,
                    failed: 0,
                    passed: 2,
                },
                statuses_pending: false,
            }),
            "StatusContext keeps only the newest entry per context"
        );
    }

    #[test]
    fn failure_logs_are_fetched_only_for_checks_whose_newest_run_failed() {
        let root = tempfile::tempdir().unwrap();
        let runtime = root.path().join("lune");
        let now = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let rollup = serde_json::json!([
            {
                "__typename": "CheckRun",
                "completedAt": "2026-12-07T11:25:13Z",
                "conclusion": "FAILURE",
                "detailsUrl": "https://github.com/owner/repo/actions/runs/42/job/100",
                "name": "title",
                "startedAt": "2026-12-07T11:25:09Z",
                "status": "COMPLETED",
                "workflowName": "pr-title"
            },
            {
                "__typename": "CheckRun",
                "completedAt": "2026-12-07T11:25:19Z",
                "conclusion": "SUCCESS",
                "detailsUrl": "https://github.com/owner/repo/actions/runs/43/job/101",
                "name": "title",
                "startedAt": "2026-12-07T11:25:17Z",
                "status": "COMPLETED",
                "workflowName": "pr-title"
            },
            {
                "__typename": "CheckRun",
                "completedAt": "2026-12-07T11:25:20Z",
                "conclusion": "FAILURE",
                "detailsUrl": "https://github.com/owner/repo/actions/runs/44/job/200",
                "name": "test",
                "startedAt": "2026-12-07T11:25:10Z",
                "status": "COMPLETED",
                "workflowName": "ci"
            },
            {
                "__typename": "CheckRun",
                "completedAt": "2026-12-07T11:26:20Z",
                "conclusion": "FAILURE",
                "detailsUrl": "https://github.com/owner/repo/actions/runs/45/job/201",
                "name": "test",
                "startedAt": "2026-12-07T11:26:10Z",
                "status": "COMPLETED",
                "workflowName": "ci"
            },
            {
                "__typename": "StatusContext",
                "context": "ext/lint",
                "state": "FAILURE",
                "startedAt": "2026-12-07T11:25:00Z",
                "targetUrl": "https://ci.example.com/old"
            },
            {
                "__typename": "StatusContext",
                "context": "ext/lint",
                "state": "SUCCESS",
                "startedAt": "2026-12-07T11:26:00Z",
                "targetUrl": "https://ci.example.com/new"
            }
        ]);
        let checks = checks_of(Some(rollup)).unwrap();
        let repositories = ["github.com/owner/repo"];
        let fetched = std::sync::Mutex::new(Vec::new());
        let fetch = |job: &Job| {
            fetched.lock().unwrap().push(job.id);
            match job.id {
                201 => Ok((b"newest failure log\n".to_vec(), 0)),
                other => panic!("superseded job {other} should not be fetched"),
            }
        };
        let failing = keep(
            &runtime,
            "abc".to_owned(),
            &checks,
            &repositories,
            fetch,
            now,
        );
        assert_eq!(fetched.into_inner().unwrap(), [201]);
        assert_eq!((failing.pending, failing.passed), (0, 2));
        assert_eq!(failing.failed.len(), 1);
        assert_eq!(failing.failed[0].name, "ci / test");
        assert_eq!(
            failing.failed[0].link.as_deref(),
            Some("https://github.com/owner/repo/actions/runs/45/job/201")
        );
        assert!(matches!(failing.failed[0].log, Log::Kept(_)));
    }

    #[test]
    fn a_queued_or_same_second_in_progress_rerun_supersedes_an_earlier_failure() {
        let failed = serde_json::json!({
            "__typename": "CheckRun",
            "completedAt": "2026-12-07T11:25:13Z",
            "conclusion": "FAILURE",
            "name": "test",
            "startedAt": "2026-12-07T11:25:09Z",
            "status": "COMPLETED",
            "workflowName": "ci"
        });
        let queued = serde_json::json!({
            "__typename": "CheckRun",
            "completedAt": "",
            "conclusion": "",
            "name": "test",
            "startedAt": "0001-01-01T00:00:00Z",
            "status": "QUEUED",
            "workflowName": "ci"
        });
        let pending = Rollup {
            checks: Checks {
                pending: 1,
                failed: 0,
                passed: 0,
            },
            statuses_pending: false,
        };
        assert_eq!(
            rolled_up(Some(serde_json::json!([failed, queued]))),
            Some(pending),
            "queued rerun after failure is counted as pending"
        );
        assert_eq!(
            rolled_up(Some(serde_json::json!([queued, failed]))),
            Some(pending),
            "queued rerun before failure is still counted as pending"
        );

        let same_second_in_progress = serde_json::json!({
            "__typename": "CheckRun",
            "completedAt": "",
            "conclusion": "",
            "name": "test",
            "startedAt": "2026-12-07T11:25:09Z",
            "status": "IN_PROGRESS",
            "workflowName": "ci"
        });
        assert_eq!(
            rolled_up(Some(serde_json::json!([failed, same_second_in_progress]))),
            Some(pending),
            "in-progress rerun with matching startedAt supersedes completed failure"
        );
        assert_eq!(
            rolled_up(Some(serde_json::json!([same_second_in_progress, failed]))),
            Some(pending),
            "in-progress rerun with matching startedAt wins regardless of order"
        );
    }

    #[test]
    fn rollup_timestamps_with_offsets_order_against_utc_and_reject_invalid_values() {
        let older_utc = serde_json::json!({
            "__typename": "CheckRun",
            "completedAt": "2026-12-07T11:25:15Z",
            "conclusion": "FAILURE",
            "name": "lint",
            "startedAt": "2026-12-07T11:25:10Z",
            "status": "COMPLETED",
            "workflowName": "ci"
        });
        let newer_with_offset = serde_json::json!({
            "__typename": "CheckRun",
            "completedAt": "2026-12-07T14:25:25+03:00",
            "conclusion": "SUCCESS",
            "name": "lint",
            "startedAt": "2026-12-07T14:25:20+03:00",
            "status": "COMPLETED",
            "workflowName": "ci"
        });
        let passed = Rollup {
            checks: Checks {
                pending: 0,
                failed: 0,
                passed: 1,
            },
            statuses_pending: false,
        };
        assert_eq!(
            rolled_up(Some(serde_json::json!([newer_with_offset, older_utc]))),
            Some(passed),
            "positive numeric timezone offset converts to UTC before ordering"
        );

        let negative_offset = serde_json::json!({
            "__typename": "StatusContext",
            "context": "ci/deploy",
            "state": "SUCCESS",
            "createdAt": "2026-12-07T08:26:00-03:00"
        });
        let earlier_status = serde_json::json!({
            "__typename": "StatusContext",
            "context": "ci/deploy",
            "state": "FAILURE",
            "createdAt": "2026-12-07T11:25:59Z"
        });
        assert_eq!(
            rolled_up(Some(serde_json::json!([negative_offset, earlier_status]))),
            Some(passed),
            "negative numeric timezone offset converts to UTC before ordering"
        );

        assert_eq!(
            parse_rollup_timestamp(Some("2026-12-07T14:25:20+03:00")),
            parse_rollup_timestamp(Some("2026-12-07T11:25:20Z"))
        );
        assert_eq!(
            parse_rollup_timestamp(Some("2026-12-07T08:25:20-03:00")),
            parse_rollup_timestamp(Some("2026-12-07T11:25:20Z"))
        );
        for absent in [
            None,
            Some(""),
            Some("0001-01-01T00:00:00Z"),
            Some("0001-01-01T00:00:00+00:00"),
            Some("0001-01-01T00:00:00-00:00"),
        ] {
            assert_eq!(parse_rollup_timestamp(absent), Ok(None), "{absent:?}");
        }
        for invalid in [
            "2026-12-07T14:25:20+25:00",
            "2026-12-07T14:25:20+03:60",
            "1970-01-01T00:00:00+01:00",
            "2026-12-07T14:25:20.Z",
            "2026-12-07T14:25:20.abc+03:00",
            "not-a-timestamp",
        ] {
            assert_eq!(
                parse_rollup_timestamp(Some(invalid)),
                Err(InvalidTimestamp(invalid.to_owned())),
                "{invalid:?}"
            );
        }

        let unparseable_run = serde_json::json!([
            {
                "__typename": "CheckRun",
                "name": "lint",
                "workflowName": "ci",
                "status": "COMPLETED",
                "conclusion": "SUCCESS",
                "startedAt": "2026-12-07T11:25:10Z",
                "completedAt": "2026-12-07T11:25:15Z"
            },
            {
                "__typename": "CheckRun",
                "name": "lint",
                "workflowName": "ci",
                "status": "COMPLETED",
                "conclusion": "FAILURE",
                "startedAt": "not-a-timestamp",
                "completedAt": "not-a-timestamp"
            }
        ]);
        assert_eq!(
            rolled_up(Some(unparseable_run)),
            None,
            "unparseable CheckRun timestamp fails closed instead of demoting the run"
        );

        let unparseable_status = serde_json::json!([
            {
                "__typename": "StatusContext",
                "context": "ci/deploy",
                "state": "SUCCESS",
                "startedAt": "not-a-timestamp",
                "createdAt": "2026-12-07T11:25:59Z"
            }
        ]);
        assert_eq!(
            rolled_up(Some(unparseable_status)),
            None,
            "unparseable StatusContext startedAt fails closed instead of falling back"
        );

        let unparseable_status_created = serde_json::json!([
            {
                "__typename": "StatusContext",
                "context": "ci/deploy",
                "state": "SUCCESS",
                "startedAt": "2026-12-07T11:25:59Z",
                "createdAt": "not-a-timestamp"
            }
        ]);
        assert_eq!(
            rolled_up(Some(unparseable_status_created)),
            None,
            "unparseable StatusContext createdAt fails closed even when startedAt is valid"
        );
    }

    #[test]
    fn a_pending_run_ignores_stray_completed_at_and_empty_status_fails_closed() {
        let completed_later = serde_json::json!({
            "__typename": "CheckRun",
            "completedAt": "2026-12-07T11:25:20Z",
            "conclusion": "FAILURE",
            "name": "test",
            "startedAt": "2026-12-07T11:25:15Z",
            "status": "COMPLETED",
            "workflowName": "ci"
        });
        let queued_with_stray_completed = serde_json::json!({
            "__typename": "CheckRun",
            "completedAt": "2026-12-07T11:25:01Z",
            "conclusion": "",
            "name": "test",
            "startedAt": "0001-01-01T00:00:00Z",
            "status": "QUEUED",
            "workflowName": "ci"
        });
        assert_eq!(
            rolled_up(Some(serde_json::json!([
                completed_later,
                queued_with_stray_completed
            ]))),
            Some(Rollup {
                checks: Checks {
                    pending: 1,
                    failed: 0,
                    passed: 0,
                },
                statuses_pending: false,
            }),
            "queued run with no startedAt ignores stray completedAt and stays Queued"
        );

        let empty_status = serde_json::json!({
            "__typename": "CheckRun",
            "completedAt": "",
            "conclusion": "",
            "name": "test",
            "startedAt": "",
            "status": "",
            "workflowName": "ci"
        });
        assert_eq!(
            rolled_up(Some(serde_json::json!([completed_later, empty_status]))),
            None,
            "empty CheckRun status fails closed instead of becoming Queued"
        );
    }

    #[test]
    fn a_rollup_above_the_entry_limit_is_rejected() {
        let entry = serde_json::json!({
            "__typename": "CheckRun",
            "name": "test",
            "status": "COMPLETED",
            "conclusion": "SUCCESS",
            "startedAt": "2026-12-07T11:25:09Z",
            "workflowName": "ci"
        });
        let at_limit = serde_json::Value::Array(vec![entry.clone(); ROLLUP_CHECKS_MAX]);
        assert_eq!(
            rolled_up(Some(at_limit)),
            Some(Rollup {
                checks: Checks {
                    pending: 0,
                    failed: 0,
                    passed: 1,
                },
                statuses_pending: false,
            })
        );
        let over_limit = serde_json::Value::Array(vec![entry; ROLLUP_CHECKS_MAX + 1]);
        assert_eq!(rolled_up(Some(over_limit)), None);
    }

    #[test]
    fn a_suite_counts_as_pending_until_it_completes_unless_its_app_never_runs_here() {
        let suite = |slug: &str, id: u64, status: &str, runs: u32| {
            serde_json::json!({
                "id": 132_402_469_801_u64,
                "status": status,
                "conclusion": null,
                "latest_check_runs_count": runs,
                "app": { "id": id, "slug": slug },
            })
        };
        let actions = |status: &str, runs| suite(ACTIONS, 15368, status, runs);
        let unfinished = |suites: Vec<serde_json::Value>| {
            let said = serde_json::json!({ "total_count": suites.len(), "check_suites": suites });
            unfinished_suites(said.to_string().as_bytes())
        };
        assert_eq!(
            unfinished(vec![actions("completed", 1), actions("queued", 0)]),
            Ok(1),
            "a workflow GitHub has queued but not yet given a run is pending"
        );
        assert_eq!(unfinished(vec![actions("in_progress", 9)]), Ok(1));
        assert_eq!(
            unfinished(vec![actions("completed", 1), actions("completed", 11)]),
            Ok(0)
        );
        assert_eq!(unfinished(Vec::new()), Ok(0));
        let renovate = suite("renovate", 2740, "queued", 0);
        let codspeed = suite("codspeed", 34_563, "queued", 0);
        assert_eq!(
            unfinished(vec![
                actions("completed", 11),
                renovate.clone(),
                codspeed.clone()
            ]),
            Ok(0),
            "an app that leaves its suites queued with no runs is no check"
        );
        let codspeed_ran = suite("codspeed", 34_563, "completed", 2);
        assert_eq!(
            unfinished(vec![codspeed_ran, codspeed, renovate]),
            Ok(1),
            "an app that ran on this head will run its queued suite too"
        );
        let appless = serde_json::json!({
            "status": "queued", "latest_check_runs_count": 0, "app": null,
        });
        assert_eq!(unfinished(vec![appless]), Ok(0));
        let waiting = suite("ci-app", 7, "waiting", 3);
        assert_eq!(unfinished(vec![waiting]), Ok(1));
        let unstated = serde_json::json!({
            "status": null, "latest_check_runs_count": 2,
            "app": { "id": 7, "slug": "ci-app" },
        });
        assert_eq!(
            unfinished(vec![unstated]),
            Ok(1),
            "a suite with no status has not said it completed"
        );

        assert_eq!(unfinished(vec![actions("queued", 0); SUITES_MAX]), Ok(100));
        assert!(unfinished(vec![actions("queued", 0); SUITES_MAX + 1]).is_err());
        let paged = serde_json::json!({
            "total_count": SUITES_MAX + 1,
            "check_suites": vec![actions("completed", 1); SUITES_MAX],
        });
        assert!(
            unfinished_suites(paged.to_string().as_bytes()).is_err(),
            "suites past the first page could be unfinished"
        );
        assert!(unfinished_suites(b"{}").is_err());
        assert!(unfinished_suites(b"not json").is_err());
    }

    #[test]
    fn graphql_check_suites_matches_rest_unfinished_suites() {
        type SuiteCase<'a> = (Option<&'a str>, Option<u64>, Option<&'a str>, u32);
        let rest_suite = |slug: Option<&str>, id: Option<u64>, status: Option<&str>, runs: u32| {
            let app = id.map(|id| serde_json::json!({ "id": id, "slug": slug }));
            serde_json::json!({
                "status": status,
                "latest_check_runs_count": runs,
                "app": app,
            })
        };
        let gql_suite = |slug: Option<&str>, id: Option<u64>, status: Option<&str>, runs: u32| {
            let app = if id.is_some() || slug.is_some() {
                Some(serde_json::json!({ "databaseId": id, "slug": slug }))
            } else {
                None
            };
            serde_json::json!({
                "status": status.map(str::to_ascii_uppercase),
                "app": app,
                "checkRuns": { "totalCount": runs },
            })
        };
        let check_pair = |cases: &[SuiteCase<'_>], expected: Option<u32>| {
            let rest_items: Vec<serde_json::Value> = cases
                .iter()
                .map(|&(slug, id, status, runs)| rest_suite(slug, id, status, runs))
                .collect();
            let gql_items: Vec<serde_json::Value> = cases
                .iter()
                .map(|&(slug, id, status, runs)| gql_suite(slug, id, status, runs))
                .collect();
            let rest_payload = serde_json::json!({
                "total_count": rest_items.len(),
                "check_suites": rest_items,
            });
            let gql_payload = serde_json::json!({
                "totalCount": gql_items.len(),
                "pageInfo": { "hasNextPage": false },
                "nodes": gql_items,
            });
            let gql: GraphQlCheckSuites = serde_json::from_value(gql_payload).unwrap();
            let rest_result = unfinished_suites(rest_payload.to_string().as_bytes()).ok();
            let gql_result = unfinished_graphql_suites(gql);
            assert_eq!(rest_result, expected);
            assert_eq!(gql_result, rest_result);
        };

        check_pair(
            &[
                (Some(ACTIONS), Some(15368), Some("completed"), 1),
                (Some(ACTIONS), Some(15368), Some("queued"), 0),
            ],
            Some(1),
        );
        check_pair(
            &[(Some(ACTIONS), Some(15368), Some("in_progress"), 9)],
            Some(1),
        );
        check_pair(
            &[
                (Some(ACTIONS), Some(15368), Some("completed"), 1),
                (Some(ACTIONS), Some(15368), Some("completed"), 11),
            ],
            Some(0),
        );
        check_pair(&[], Some(0));
        check_pair(
            &[
                (Some(ACTIONS), Some(15368), Some("completed"), 11),
                (Some("renovate"), Some(2740), Some("queued"), 0),
                (Some("codspeed"), Some(34_563), Some("queued"), 0),
            ],
            Some(0),
        );
        check_pair(
            &[
                (Some("codspeed"), Some(34_563), Some("completed"), 2),
                (Some("codspeed"), Some(34_563), Some("queued"), 0),
                (Some("renovate"), Some(2740), Some("queued"), 0),
            ],
            Some(1),
        );
        check_pair(&[(None, None, Some("completed"), 0)], Some(0));
        check_pair(&[(Some("ci-app"), Some(7), Some("waiting"), 3)], Some(1));
        check_pair(&[(Some("ci-app"), Some(7), None, 2)], Some(1));
        check_pair(
            &[(Some(ACTIONS), Some(15368), Some("queued"), 0); SUITES_MAX],
            Some(100),
        );
        check_pair(
            &[(Some(ACTIONS), Some(15368), Some("queued"), 0); SUITES_MAX + 1],
            None,
        );

        let paged_gql: GraphQlCheckSuites = serde_json::from_value(serde_json::json!({
            "totalCount": 1,
            "pageInfo": { "hasNextPage": true },
            "nodes": [gql_suite(Some(ACTIONS), Some(15368), Some("completed"), 1)],
        }))
        .unwrap();
        assert_eq!(unfinished_graphql_suites(paged_gql), None);

        let over_total_gql: GraphQlCheckSuites = serde_json::from_value(serde_json::json!({
            "totalCount": SUITES_MAX + 1,
            "pageInfo": { "hasNextPage": false },
            "nodes": vec![gql_suite(Some(ACTIONS), Some(15368), Some("completed"), 1); SUITES_MAX],
        }))
        .unwrap();
        assert_eq!(unfinished_graphql_suites(over_total_gql), None);

        let null_node_gql: GraphQlCheckSuites = serde_json::from_value(serde_json::json!({
            "totalCount": 1,
            "pageInfo": { "hasNextPage": false },
            "nodes": [null],
        }))
        .unwrap();
        assert_eq!(unfinished_graphql_suites(null_node_gql), None);
    }
    #[test]
    fn incomplete_suite_connections_cannot_clear_pending_checks() {
        use serde_json::json;

        let page = json!({"hasNextPage": false});
        let queued = json!({"status": "QUEUED", "app": {"databaseId": 7, "slug": "ci"}});
        for payload in [
            json!({"totalCount": 0, "nodes": []}),
            json!({"totalCount": 0, "pageInfo": {}, "nodes": []}),
            json!({"totalCount": 0, "pageInfo": page, "nodes": null}),
            json!({"totalCount": 1, "pageInfo": page, "nodes": []}),
            json!({"totalCount": 1, "pageInfo": page, "nodes": [queued]}),
            json!({"totalCount": 1, "pageInfo": page, "nodes": [{
                "status": "QUEUED", "app": {"databaseId": 7, "slug": "ci"}, "checkRuns": null
            }]}),
        ] {
            let suites = serde_json::from_value(payload.clone()).unwrap();
            assert_eq!(unfinished_graphql_suites(suites), None, "{payload}");
        }
        assert!(unfinished_suites(br#"{"total_count":1,"check_suites":[]}"#).is_err());
    }

    #[test]
    fn hidden_graphql_apps_need_rest_only_when_their_identity_can_change_the_count() {
        use serde_json::{Value, json};

        let suite = |status: &str, app: Value, runs: u32| json!({"status": status, "app": app, "checkRuns": {"totalCount": runs}});
        let count = |nodes: Vec<Value>| {
            let suites = serde_json::from_value(json!({
                "totalCount": nodes.len(), "pageInfo": {"hasNextPage": false}, "nodes": nodes,
            }))
            .unwrap();
            unfinished_graphql_suites(suites)
        };
        let hidden_ran = suite("COMPLETED", Value::Null, 1);
        let ci = json!({"databaseId": 7, "slug": "ci"});
        let queued_ci = suite("QUEUED", ci.clone(), 0);
        assert_eq!(count(vec![suite("QUEUED", Value::Null, 0)]), None);
        assert_eq!(count(vec![queued_ci.clone(), hidden_ran.clone()]), None);
        assert_eq!(count(vec![suite("IN_PROGRESS", Value::Null, 1)]), Some(1));
        assert_eq!(count(vec![hidden_ran.clone()]), Some(0));
        assert_eq!(
            count(vec![queued_ci, hidden_ran, suite("COMPLETED", ci, 1)]),
            Some(1)
        );
    }
}

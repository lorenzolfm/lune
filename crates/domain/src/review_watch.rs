use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use lune_protocol::git::GitOid;
use lune_protocol::github::GitHubPullPage;
use lune_protocol::v1 as api;
use serde::{Deserialize, Serialize};

use crate::agent::{FlowHarness, Harness};
use crate::projects::Dir;

pub const WATCHED_REVIEWS_FILE: &str = "watched_reviews.json";

pub const WATCHED_PRS_MAX: usize = 64;

pub const QUIET_WINDOW_SECS: u64 = 180;

pub const WATCH_POLL_INTERVAL_SECS: u64 = 120;

pub const THREAD_ACTIVITIES_MAX: usize = 256;

pub const OTHER_EVENTS_MAX: usize = 512;

pub const DEBOUNCE_TRIGGERS_MAX: usize = 16;

pub const WATCH_JSON_BYTES_MAX: usize = 2 * 1024 * 1024;

pub const THREAD_ID_BYTES_MAX: usize = 128;

const _: () = assert!(WATCHED_PRS_MAX > 0);
const _: () = assert!(QUIET_WINDOW_SECS > 0);
const _: () = assert!(WATCH_POLL_INTERVAL_SECS > 0);
const _: () = assert!(THREAD_ACTIVITIES_MAX > 0);
const _: () = assert!(OTHER_EVENTS_MAX > 0);
const _: () = assert!(DEBOUNCE_TRIGGERS_MAX > 0);
const _: () = assert!(WATCH_JSON_BYTES_MAX > 0);
const _: () = assert!(THREAD_ID_BYTES_MAX > 0);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PullActivityState {
    Open,
    Merged,
    Closed,
}

impl PullActivityState {
    #[must_use]
    pub const fn is_open(self) -> bool {
        matches!(self, PullActivityState::Open)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThreadActivity {
    pub thread_id: String,
    pub root_comment_id: u64,
    pub is_resolved: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub resolved_by_viewer: bool,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub other_reply_ids: BTreeSet<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrActivitySnapshot {
    pub state: PullActivityState,
    #[serde(with = "crate::flows::git_oid")]
    pub head_sha: GitOid,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub user_threads: BTreeMap<u64, ThreadActivity>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub other_review_ids: BTreeSet<u64>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub other_comment_ids: BTreeSet<u64>,
}

impl PrActivitySnapshot {
    #[must_use]
    pub fn open(head_sha: GitOid) -> PrActivitySnapshot {
        PrActivitySnapshot {
            state: PullActivityState::Open,
            head_sha,
            user_threads: BTreeMap::new(),
            other_review_ids: BTreeSet::new(),
            other_comment_ids: BTreeSet::new(),
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.user_threads.len() > THREAD_ACTIVITIES_MAX {
            return Err(format!(
                "snapshot lists {} threads, exceeding limit of {THREAD_ACTIVITIES_MAX}",
                self.user_threads.len()
            ));
        }
        for (&key, thread) in &self.user_threads {
            if key != thread.root_comment_id {
                return Err(format!(
                    "thread key {key} disagrees with root_comment_id {}",
                    thread.root_comment_id
                ));
            }
            if thread.thread_id.len() > THREAD_ID_BYTES_MAX {
                return Err(format!("thread id exceeds {THREAD_ID_BYTES_MAX} bytes"));
            }
            if !thread.is_resolved && thread.resolved_by_viewer {
                return Err(format!(
                    "thread {key} cannot be resolved_by_viewer while unresolved"
                ));
            }
            if thread.other_reply_ids.len() > OTHER_EVENTS_MAX {
                return Err(format!(
                    "thread {key} lists {} replies, exceeding limit of {OTHER_EVENTS_MAX}",
                    thread.other_reply_ids.len()
                ));
            }
        }
        if self.other_review_ids.len() > OTHER_EVENTS_MAX {
            return Err(format!(
                "snapshot lists {} reviews, exceeding limit of {OTHER_EVENTS_MAX}",
                self.other_review_ids.len()
            ));
        }
        if self.other_comment_ids.len() > OTHER_EVENTS_MAX {
            return Err(format!(
                "snapshot lists {} comments, exceeding limit of {OTHER_EVENTS_MAX}",
                self.other_comment_ids.len()
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum ActivityTrigger {
    HeadChanged {
        #[serde(with = "crate::flows::git_oid")]
        from: GitOid,
        #[serde(with = "crate::flows::git_oid")]
        to: GitOid,
    },
    ThreadReply {
        root_comment_id: u64,
    },
    ThreadResolved {
        root_comment_id: u64,
    },
    ThreadUnresolved {
        root_comment_id: u64,
    },
    OtherReview {
        review_id: u64,
    },
    OtherComment {
        comment_id: u64,
    },
}

#[must_use]
pub fn diff_activity(
    baseline: &PrActivitySnapshot,
    latest: &PrActivitySnapshot,
) -> Vec<ActivityTrigger> {
    let mut triggers = Vec::new();
    if baseline.head_sha != latest.head_sha {
        triggers.push(ActivityTrigger::HeadChanged {
            from: baseline.head_sha.clone(),
            to: latest.head_sha.clone(),
        });
    }
    for (&root_id, latest_thread) in &latest.user_threads {
        if triggers.len() >= DEBOUNCE_TRIGGERS_MAX {
            break;
        }
        match baseline.user_threads.get(&root_id) {
            Some(base_thread) => {
                if latest_thread
                    .other_reply_ids
                    .iter()
                    .any(|id| !base_thread.other_reply_ids.contains(id))
                {
                    triggers.push(ActivityTrigger::ThreadReply {
                        root_comment_id: root_id,
                    });
                }
                if triggers.len() >= DEBOUNCE_TRIGGERS_MAX {
                    break;
                }
                if !base_thread.is_resolved
                    && latest_thread.is_resolved
                    && !latest_thread.resolved_by_viewer
                {
                    triggers.push(ActivityTrigger::ThreadResolved {
                        root_comment_id: root_id,
                    });
                } else if base_thread.is_resolved && !latest_thread.is_resolved {
                    triggers.push(ActivityTrigger::ThreadUnresolved {
                        root_comment_id: root_id,
                    });
                }
            }
            None => {
                if !latest_thread.other_reply_ids.is_empty() {
                    triggers.push(ActivityTrigger::ThreadReply {
                        root_comment_id: root_id,
                    });
                }
            }
        }
    }
    for &review_id in &latest.other_review_ids {
        if triggers.len() >= DEBOUNCE_TRIGGERS_MAX {
            break;
        }
        if !baseline.other_review_ids.contains(&review_id) {
            triggers.push(ActivityTrigger::OtherReview { review_id });
        }
    }
    for &comment_id in &latest.other_comment_ids {
        if triggers.len() >= DEBOUNCE_TRIGGERS_MAX {
            break;
        }
        if !baseline.other_comment_ids.contains(&comment_id) {
            triggers.push(ActivityTrigger::OtherComment { comment_id });
        }
    }
    assert!(triggers.len() <= DEBOUNCE_TRIGGERS_MAX);
    triggers
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ReplyCounts {
    reply_count: u32,
    comment_count: u32,
}

impl ReplyCounts {
    pub fn new(reply_count: u32, comment_count: u32) -> Result<ReplyCounts, String> {
        if reply_count == 0 && comment_count == 0 {
            return Err("reply step requires at least one drafted reply or comment".to_owned());
        }
        Ok(ReplyCounts {
            reply_count,
            comment_count,
        })
    }

    #[must_use]
    pub const fn reply_count(self) -> u32 {
        self.reply_count
    }

    #[must_use]
    pub const fn comment_count(self) -> u32 {
        self.comment_count
    }
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
enum CycleStepReadyOnDisk {
    Reply {
        reply_count: u32,
        comment_count: u32,
    },
    Ack,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "CycleStepReadyOnDisk", into = "CycleStepReadyOnDisk")]
pub enum CycleStepReady {
    Reply(ReplyCounts),
    Ack,
}

impl TryFrom<CycleStepReadyOnDisk> for CycleStepReady {
    type Error = String;

    fn try_from(raw: CycleStepReadyOnDisk) -> Result<CycleStepReady, String> {
        match raw {
            CycleStepReadyOnDisk::Reply {
                reply_count,
                comment_count,
            } => CycleStepReady::reply(reply_count, comment_count),
            CycleStepReadyOnDisk::Ack => Ok(CycleStepReady::Ack),
        }
    }
}

impl From<CycleStepReady> for CycleStepReadyOnDisk {
    fn from(step: CycleStepReady) -> CycleStepReadyOnDisk {
        match step {
            CycleStepReady::Reply(counts) => CycleStepReadyOnDisk::Reply {
                reply_count: counts.reply_count,
                comment_count: counts.comment_count,
            },
            CycleStepReady::Ack => CycleStepReadyOnDisk::Ack,
        }
    }
}

impl CycleStepReady {
    pub fn reply(reply_count: u32, comment_count: u32) -> Result<CycleStepReady, String> {
        Ok(CycleStepReady::Reply(ReplyCounts::new(
            reply_count,
            comment_count,
        )?))
    }

    #[must_use]
    pub fn notice_text(self, pr: &GitHubPullPage) -> String {
        let target = format!("{}#{}", pr.repository(), pr.number().get());
        match self {
            CycleStepReady::Ack => format!("ready to ACK {target}"),
            CycleStepReady::Reply(counts) => {
                let reply_count = counts.reply_count();
                let comment_count = counts.comment_count();
                let reply_word = if reply_count == 1 { "reply" } else { "replies" };
                let comment_word = if comment_count == 1 {
                    "comment"
                } else {
                    "comments"
                };
                match (reply_count, comment_count) {
                    (r, 0) => format!("{r} {reply_word} drafted on {target}"),
                    (0, c) => format!("{c} {comment_word} drafted on {target}"),
                    (r, c) => {
                        format!("{r} {reply_word}, {c} {comment_word} drafted on {target}")
                    }
                }
            }
        }
    }

    #[must_use]
    pub fn sidebar_badge(self) -> String {
        match self {
            CycleStepReady::Ack => "ready to ACK".to_owned(),
            CycleStepReady::Reply(counts) => {
                let reply_count = counts.reply_count();
                let comment_count = counts.comment_count();
                let reply_word = if reply_count == 1 { "reply" } else { "replies" };
                let comment_word = if comment_count == 1 {
                    "comment"
                } else {
                    "comments"
                };
                match (reply_count, comment_count) {
                    (r, 0) => format!("{r} {reply_word}"),
                    (0, c) => format!("{c} {comment_word}"),
                    (r, c) => format!("{r} {reply_word}, {c} {comment_word}"),
                }
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PendingActivity {
    pub first_event_at: u64,
    pub last_event_at: u64,
    pub latest_snapshot: PrActivitySnapshot,
    pub triggers: Vec<ActivityTrigger>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "phase", rename_all = "kebab-case", deny_unknown_fields)]
pub enum WatchPhase {
    Quiet,
    Debouncing {
        first_event_at: u64,
        last_event_at: u64,
        latest_snapshot: PrActivitySnapshot,
        triggers: Vec<ActivityTrigger>,
    },
    RunningCycle {
        #[serde(with = "crate::flows::git_oid")]
        target_head: GitOid,
        snapshot: PrActivitySnapshot,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pending: Option<Box<PendingActivity>>,
    },
    CycleReady {
        #[serde(with = "crate::flows::git_oid")]
        head_sha: GitOid,
        step: CycleStepReady,
    },
}

impl WatchPhase {
    #[must_use]
    pub fn ready_step(&self) -> Option<(&GitOid, CycleStepReady)> {
        match self {
            WatchPhase::CycleReady { head_sha, step } => Some((head_sha, *step)),
            WatchPhase::Quiet | WatchPhase::Debouncing { .. } | WatchPhase::RunningCycle { .. } => {
                None
            }
        }
    }

    #[must_use]
    pub const fn is_running(&self) -> bool {
        matches!(self, WatchPhase::RunningCycle { .. })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnwatchReason {
    Merged,
    Closed,
    UserRequested,
}

impl fmt::Display for UnwatchReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            UnwatchReason::Merged => f.write_str("merged"),
            UnwatchReason::Closed => f.write_str("closed"),
            UnwatchReason::UserRequested => f.write_str("unwatched by user"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WatchEffect {
    StartCycle {
        pr: GitHubPullPage,
        worktree_dir: Option<Dir>,
        harness: Option<FlowHarness>,
        previous_head: GitOid,
        target_head: GitOid,
    },
    Unwatched {
        pr: GitHubPullPage,
        reason: UnwatchReason,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetHiddenOutcome {
    Changed,
    Unchanged,
    NotWatched,
}

impl SetHiddenOutcome {
    #[must_use]
    pub const fn to_api(self) -> api::SetReviewHiddenOutcome {
        match self {
            SetHiddenOutcome::Changed => api::SetReviewHiddenOutcome::Changed,
            SetHiddenOutcome::Unchanged => api::SetReviewHiddenOutcome::Unchanged,
            SetHiddenOutcome::NotWatched => api::SetReviewHiddenOutcome::NotWatched,
        }
    }

    pub fn of_api(raw: i32) -> Result<SetHiddenOutcome, String> {
        let outcome = api::SetReviewHiddenOutcome::try_from(raw)
            .map_err(|_| format!("unknown set-review-hidden outcome {raw}"))?;
        match outcome {
            api::SetReviewHiddenOutcome::Changed => Ok(SetHiddenOutcome::Changed),
            api::SetReviewHiddenOutcome::Unchanged => Ok(SetHiddenOutcome::Unchanged),
            api::SetReviewHiddenOutcome::NotWatched => Ok(SetHiddenOutcome::NotWatched),
            api::SetReviewHiddenOutcome::Unspecified => {
                Err("set-review-hidden response omitted outcome".to_owned())
            }
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WatchedPrOnDisk {
    pr: String,
    #[serde(with = "crate::flows::git_oid")]
    last_reviewed_head: GitOid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    worktree_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    harness: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    baseline: Option<PrActivitySnapshot>,
    phase: WatchPhase,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    hidden: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "WatchedPrOnDisk", into = "WatchedPrOnDisk")]
pub struct WatchedPr {
    pr: GitHubPullPage,
    last_reviewed_head: GitOid,
    worktree_dir: Option<Dir>,
    harness: Option<FlowHarness>,
    baseline: Option<PrActivitySnapshot>,
    phase: WatchPhase,
    hidden: bool,
}

impl TryFrom<WatchedPrOnDisk> for WatchedPr {
    type Error = String;

    fn try_from(raw: WatchedPrOnDisk) -> Result<WatchedPr, String> {
        let pr = GitHubPullPage::parse(&raw.pr)?;
        let worktree_dir = raw.worktree_dir.map(|dir| Dir::parse(&dir)).transpose()?;
        let harness = raw
            .harness
            .as_deref()
            .map(|program| {
                let harness = Harness::from_program(program)
                    .ok_or_else(|| format!("unknown review watch harness {program:?}"))?;
                FlowHarness::of(harness)
            })
            .transpose()?;
        if let Some(baseline) = &raw.baseline {
            baseline.validate()?;
        }
        match &raw.phase {
            WatchPhase::Quiet | WatchPhase::CycleReady { .. } => {}
            WatchPhase::Debouncing {
                first_event_at,
                last_event_at,
                latest_snapshot,
                triggers,
            } => {
                if first_event_at > last_event_at {
                    return Err(
                        "debouncing phase has first_event_at after last_event_at".to_owned()
                    );
                }
                latest_snapshot.validate()?;
                if triggers.is_empty() || triggers.len() > DEBOUNCE_TRIGGERS_MAX {
                    return Err("debouncing phase has invalid trigger count".to_owned());
                }
            }
            WatchPhase::RunningCycle {
                snapshot, pending, ..
            } => {
                snapshot.validate()?;
                if let Some(pending) = pending {
                    if pending.first_event_at > pending.last_event_at {
                        return Err(
                            "running-cycle pending activity has first_event_at after last_event_at"
                                .to_owned(),
                        );
                    }
                    pending.latest_snapshot.validate()?;
                    if pending.triggers.is_empty() || pending.triggers.len() > DEBOUNCE_TRIGGERS_MAX
                    {
                        return Err(
                            "running-cycle pending activity has invalid trigger count".to_owned()
                        );
                    }
                }
            }
        }
        Ok(WatchedPr {
            pr,
            last_reviewed_head: raw.last_reviewed_head,
            worktree_dir,
            harness,
            baseline: raw.baseline,
            phase: raw.phase,
            hidden: raw.hidden,
        })
    }
}

impl From<WatchedPr> for WatchedPrOnDisk {
    fn from(watched: WatchedPr) -> WatchedPrOnDisk {
        WatchedPrOnDisk {
            pr: watched.pr.url().to_owned(),
            last_reviewed_head: watched.last_reviewed_head,
            worktree_dir: watched.worktree_dir.map(|dir| dir.as_str().to_owned()),
            harness: watched.harness.map(|harness| harness.program().to_owned()),
            baseline: watched.baseline,
            phase: watched.phase,
            hidden: watched.hidden,
        }
    }
}

impl WatchedPr {
    #[must_use]
    pub fn pr(&self) -> &GitHubPullPage {
        &self.pr
    }

    #[must_use]
    pub fn last_reviewed_head(&self) -> &GitOid {
        &self.last_reviewed_head
    }

    #[must_use]
    pub fn worktree_dir(&self) -> Option<&Dir> {
        self.worktree_dir.as_ref()
    }

    #[must_use]
    pub const fn harness(&self) -> Option<FlowHarness> {
        self.harness
    }

    #[must_use]
    pub fn baseline(&self) -> Option<&PrActivitySnapshot> {
        self.baseline.as_ref()
    }

    #[must_use]
    pub fn phase(&self) -> &WatchPhase {
        &self.phase
    }

    #[must_use]
    pub const fn is_hidden(&self) -> bool {
        self.hidden
    }

    #[must_use]
    pub fn needs_baseline(&self) -> bool {
        self.baseline.is_none()
    }

    #[must_use]
    pub fn to_api(&self) -> api::WatchedReview {
        let (state, ready_step) = match &self.phase {
            WatchPhase::Quiet => (api::WatchedReviewState::Quiet, None),
            WatchPhase::Debouncing { .. } => (api::WatchedReviewState::Debouncing, None),
            WatchPhase::RunningCycle { .. } => (api::WatchedReviewState::Running, None),
            WatchPhase::CycleReady { head_sha, step } => {
                let kind = match *step {
                    CycleStepReady::Reply(counts) => {
                        api::watched_review_step::Kind::Reply(api::watched_review_step::ReplyStep {
                            reply_count: counts.reply_count(),
                            comment_count: counts.comment_count(),
                        })
                    }
                    CycleStepReady::Ack => api::watched_review_step::Kind::Ack(()),
                };
                (
                    api::WatchedReviewState::Ready,
                    Some(api::WatchedReviewStep {
                        head_sha: head_sha.as_str().to_owned(),
                        kind: Some(kind),
                    }),
                )
            }
        };
        api::WatchedReview {
            pr_url: self.pr.url().to_owned(),
            last_reviewed_head: self.last_reviewed_head.as_str().to_owned(),
            worktree_dir: self.worktree_dir.as_ref().map(|d| d.as_str().to_owned()),
            state: state.into(),
            ready_step,
            hidden: self.hidden,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WatchedReviewRowState {
    Quiet,
    Debouncing,
    Running,
    Ready {
        head_sha: GitOid,
        step: CycleStepReady,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatchedReviewRow {
    pub pr: GitHubPullPage,
    pub last_reviewed_head: GitOid,
    pub worktree_dir: Option<Dir>,
    pub state: WatchedReviewRowState,
    pub hidden: bool,
}

impl WatchedReviewRow {
    #[must_use]
    pub fn ready_step(&self) -> Option<(&GitOid, CycleStepReady)> {
        match &self.state {
            WatchedReviewRowState::Ready { head_sha, step } => Some((head_sha, *step)),
            WatchedReviewRowState::Quiet
            | WatchedReviewRowState::Debouncing
            | WatchedReviewRowState::Running => None,
        }
    }

    pub fn of_api(said: &api::WatchedReview) -> Result<WatchedReviewRow, String> {
        let pr = GitHubPullPage::parse(&said.pr_url)?;
        let last_reviewed_head = GitOid::parse(&said.last_reviewed_head)?;
        let worktree_dir = said.worktree_dir.as_deref().map(Dir::parse).transpose()?;
        let api_state = api::WatchedReviewState::try_from(said.state)
            .map_err(|_| format!("unknown watched review state {}", said.state))?;
        let state = match (api_state, &said.ready_step) {
            (api::WatchedReviewState::Quiet, None) => WatchedReviewRowState::Quiet,
            (api::WatchedReviewState::Debouncing, None) => WatchedReviewRowState::Debouncing,
            (api::WatchedReviewState::Running, None) => WatchedReviewRowState::Running,
            (api::WatchedReviewState::Ready, Some(step)) => {
                let head_sha = GitOid::parse(&step.head_sha)?;
                let kind = match &step.kind {
                    Some(api::watched_review_step::Kind::Reply(reply)) => {
                        CycleStepReady::reply(reply.reply_count, reply.comment_count)?
                    }
                    Some(api::watched_review_step::Kind::Ack(())) => CycleStepReady::Ack,
                    None => return Err("watched review ready_step omitted kind".to_owned()),
                };
                WatchedReviewRowState::Ready {
                    head_sha,
                    step: kind,
                }
            }
            (api::WatchedReviewState::Ready, None) => {
                return Err("watched review in Ready state omitted ready_step".to_owned());
            }
            (
                api::WatchedReviewState::Quiet
                | api::WatchedReviewState::Debouncing
                | api::WatchedReviewState::Running,
                Some(_),
            ) => {
                return Err("watched review not in Ready state carried ready_step".to_owned());
            }
            (api::WatchedReviewState::Unspecified, _) => {
                return Err(format!("unknown watched review state {}", said.state));
            }
        };
        Ok(WatchedReviewRow {
            pr,
            last_reviewed_head,
            worktree_dir,
            state,
            hidden: said.hidden,
        })
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WatchRegistryOnDisk {
    watched: Vec<WatchedPr>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatchRegistry {
    watched: BTreeMap<String, WatchedPr>,
    quiet_window_secs: u64,
}

impl Default for WatchRegistry {
    fn default() -> WatchRegistry {
        WatchRegistry::with_quiet_window(QUIET_WINDOW_SECS)
    }
}

impl WatchRegistry {
    #[must_use]
    pub fn with_quiet_window(quiet_window_secs: u64) -> WatchRegistry {
        assert!(quiet_window_secs > 0, "quiet window must be positive");
        WatchRegistry {
            watched: BTreeMap::new(),
            quiet_window_secs,
        }
    }

    pub fn parse_json(raw: &str) -> Result<WatchRegistry, String> {
        if raw.len() > WATCH_JSON_BYTES_MAX {
            return Err(format!(
                "{WATCHED_REVIEWS_FILE} exceeds {WATCH_JSON_BYTES_MAX} bytes"
            ));
        }
        let disk: WatchRegistryOnDisk = serde_json::from_str(raw)
            .map_err(|error| format!("{WATCHED_REVIEWS_FILE}: {error}"))?;
        if disk.watched.len() > WATCHED_PRS_MAX {
            return Err(format!(
                "{WATCHED_REVIEWS_FILE} lists {} PRs, exceeding limit of {WATCHED_PRS_MAX}",
                disk.watched.len()
            ));
        }
        let mut map = BTreeMap::new();
        for mut item in disk.watched {
            if let WatchPhase::RunningCycle {
                snapshot, pending, ..
            } = item.phase
            {
                item.phase = if let Some(pending) = pending {
                    WatchPhase::Debouncing {
                        first_event_at: pending.first_event_at,
                        last_event_at: pending.last_event_at,
                        latest_snapshot: pending.latest_snapshot,
                        triggers: pending.triggers,
                    }
                } else {
                    item.baseline = Some(snapshot);
                    WatchPhase::Quiet
                };
            }
            let key = pr_key(&item.pr);
            if map.contains_key(&key) {
                return Err(format!(
                    "{WATCHED_REVIEWS_FILE} lists duplicate pull request {}",
                    item.pr.url()
                ));
            }
            map.insert(key, item);
        }
        assert!(map.len() <= WATCHED_PRS_MAX);
        Ok(WatchRegistry {
            watched: map,
            quiet_window_secs: QUIET_WINDOW_SECS,
        })
    }

    pub fn to_json(&self) -> Result<String, String> {
        assert!(self.watched.len() <= WATCHED_PRS_MAX);
        let disk = WatchRegistryOnDisk {
            watched: self.watched.values().cloned().collect(),
        };
        let encoded = serde_json::to_string_pretty(&disk)
            .map_err(|error| format!("{WATCHED_REVIEWS_FILE}: {error}"))?;
        let out = format!("{encoded}\n");
        if out.len() > WATCH_JSON_BYTES_MAX {
            return Err(format!(
                "{WATCHED_REVIEWS_FILE} exceeds {WATCH_JSON_BYTES_MAX} bytes"
            ));
        }
        Ok(out)
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.watched.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.watched.is_empty()
    }

    #[must_use]
    pub fn get(&self, pr: &GitHubPullPage) -> Option<&WatchedPr> {
        self.watched.get(&pr_key(pr))
    }

    pub fn iter(&self) -> impl Iterator<Item = &WatchedPr> {
        self.watched.values()
    }

    pub fn set_quiet_window_secs(&mut self, secs: u64) {
        assert!(secs > 0, "quiet window must be positive");
        self.quiet_window_secs = secs;
    }

    #[must_use]
    pub fn quiet_window_secs(&self) -> u64 {
        self.quiet_window_secs
    }

    pub fn on_user_posted(
        &mut self,
        pr: GitHubPullPage,
        reviewed_head: GitOid,
        worktree_dir: Option<Dir>,
        harness: Option<FlowHarness>,
    ) -> Result<(), String> {
        let key = pr_key(&pr);
        if let Some(existing) = self.watched.get_mut(&key) {
            existing.last_reviewed_head = reviewed_head;
            if let Some(dir) = worktree_dir {
                existing.worktree_dir = Some(dir);
            }
            existing.harness = existing.harness.or(harness);
            existing.baseline = None;
            existing.phase = WatchPhase::Quiet;
            existing.hidden = false;
            return Ok(());
        }
        if self.watched.len() >= WATCHED_PRS_MAX {
            return Err(format!(
                "already watching {WATCHED_PRS_MAX} pull requests; unwatch one first"
            ));
        }
        self.watched.insert(
            key,
            WatchedPr {
                pr,
                last_reviewed_head: reviewed_head,
                worktree_dir,
                harness,
                baseline: None,
                phase: WatchPhase::Quiet,
                hidden: false,
            },
        );
        assert!(self.watched.len() <= WATCHED_PRS_MAX);
        Ok(())
    }

    pub fn update_worktree_dir(&mut self, pr: &GitHubPullPage, dir: Dir) -> bool {
        let key = pr_key(pr);
        let Some(existing) = self.watched.get_mut(&key) else {
            return false;
        };
        if existing.worktree_dir.as_ref() == Some(&dir) {
            return false;
        }
        existing.worktree_dir = Some(dir);
        true
    }

    pub fn unwatch(&mut self, pr: &GitHubPullPage) -> bool {
        self.watched.remove(&pr_key(pr)).is_some()
    }

    pub fn set_hidden(&mut self, pr: &GitHubPullPage, hidden: bool) -> SetHiddenOutcome {
        let Some(existing) = self.watched.get_mut(&pr_key(pr)) else {
            return SetHiddenOutcome::NotWatched;
        };
        if existing.hidden == hidden {
            return SetHiddenOutcome::Unchanged;
        }
        existing.hidden = hidden;
        SetHiddenOutcome::Changed
    }

    pub fn observe_snapshot(
        &mut self,
        pr: &GitHubPullPage,
        snapshot: PrActivitySnapshot,
        now_secs: u64,
    ) -> (Vec<WatchEffect>, bool) {
        let key = pr_key(pr);
        if !self.watched.contains_key(&key) {
            return (Vec::new(), false);
        }
        match snapshot.state {
            PullActivityState::Merged => {
                let removed = self
                    .watched
                    .remove(&key)
                    .expect("checked presence before removal");
                return (
                    vec![WatchEffect::Unwatched {
                        pr: removed.pr,
                        reason: UnwatchReason::Merged,
                    }],
                    true,
                );
            }
            PullActivityState::Closed => {
                let removed = self
                    .watched
                    .remove(&key)
                    .expect("checked presence before removal");
                return (
                    vec![WatchEffect::Unwatched {
                        pr: removed.pr,
                        reason: UnwatchReason::Closed,
                    }],
                    true,
                );
            }
            PullActivityState::Open => {}
        }

        let item = self
            .watched
            .get_mut(&key)
            .expect("checked presence before mutation");

        let Some(baseline) = item.baseline.as_ref() else {
            if snapshot.head_sha == item.last_reviewed_head {
                item.baseline = Some(snapshot);
                item.phase = WatchPhase::Quiet;
            } else {
                let mut baseline = snapshot.clone();
                baseline.head_sha = item.last_reviewed_head.clone();
                let trigger = ActivityTrigger::HeadChanged {
                    from: item.last_reviewed_head.clone(),
                    to: snapshot.head_sha.clone(),
                };
                item.baseline = Some(baseline);
                item.phase = WatchPhase::Debouncing {
                    first_event_at: now_secs,
                    last_event_at: now_secs,
                    latest_snapshot: snapshot,
                    triggers: vec![trigger],
                };
            }
            return (Vec::new(), true);
        };

        let mut changed = false;
        match &mut item.phase {
            WatchPhase::Quiet | WatchPhase::CycleReady { .. } => {
                let triggers = diff_activity(baseline, &snapshot);
                if triggers.is_empty() {
                    if *baseline != snapshot {
                        item.baseline = Some(snapshot);
                        changed = true;
                    }
                    return (Vec::new(), changed);
                }
                item.phase = WatchPhase::Debouncing {
                    first_event_at: now_secs,
                    last_event_at: now_secs,
                    latest_snapshot: snapshot,
                    triggers,
                };
                changed = true;
            }
            WatchPhase::Debouncing {
                last_event_at,
                latest_snapshot,
                triggers,
                ..
            } => {
                let delta = diff_activity(latest_snapshot, &snapshot);
                if delta.is_empty() {
                    return (Vec::new(), false);
                }
                *last_event_at = (*last_event_at).max(now_secs);
                *latest_snapshot = snapshot;
                for trigger in delta {
                    if triggers.len() >= DEBOUNCE_TRIGGERS_MAX {
                        break;
                    }
                    if !triggers.contains(&trigger) {
                        triggers.push(trigger);
                    }
                }
                changed = true;
            }
            WatchPhase::RunningCycle {
                snapshot: cycle_snapshot,
                pending,
                ..
            } => {
                let compare_against = pending
                    .as_deref()
                    .map_or(&*cycle_snapshot, |p| &p.latest_snapshot);
                let delta = diff_activity(compare_against, &snapshot);
                if delta.is_empty() {
                    return (Vec::new(), false);
                }
                match pending {
                    Some(existing) => {
                        existing.last_event_at = existing.last_event_at.max(now_secs);
                        existing.latest_snapshot = snapshot;
                        for trigger in delta {
                            if existing.triggers.len() >= DEBOUNCE_TRIGGERS_MAX {
                                break;
                            }
                            if !existing.triggers.contains(&trigger) {
                                existing.triggers.push(trigger);
                            }
                        }
                    }
                    None => {
                        *pending = Some(Box::new(PendingActivity {
                            first_event_at: now_secs,
                            last_event_at: now_secs,
                            latest_snapshot: snapshot,
                            triggers: delta,
                        }));
                    }
                }
                changed = true;
            }
        }
        (Vec::new(), changed)
    }

    pub fn tick(&mut self, now_secs: u64) -> Vec<WatchEffect> {
        let mut effects = Vec::new();
        for item in self.watched.values_mut() {
            let ready = match &item.phase {
                WatchPhase::Debouncing { last_event_at, .. } => {
                    now_secs.saturating_sub(*last_event_at) >= self.quiet_window_secs
                }
                WatchPhase::Quiet
                | WatchPhase::RunningCycle { .. }
                | WatchPhase::CycleReady { .. } => false,
            };
            if !ready {
                continue;
            }
            let WatchPhase::Debouncing {
                latest_snapshot, ..
            } = std::mem::replace(&mut item.phase, WatchPhase::Quiet)
            else {
                unreachable!("matched Debouncing above");
            };
            let target_head = latest_snapshot.head_sha.clone();
            let previous_head = item.last_reviewed_head.clone();
            item.phase = WatchPhase::RunningCycle {
                target_head: target_head.clone(),
                snapshot: latest_snapshot,
                pending: None,
            };
            effects.push(WatchEffect::StartCycle {
                pr: item.pr.clone(),
                worktree_dir: item.worktree_dir.clone(),
                harness: item.harness,
                previous_head,
                target_head,
            });
        }
        effects
    }

    pub fn on_cycle_finished(
        &mut self,
        pr: &GitHubPullPage,
        reviewed_head: GitOid,
        step: Option<CycleStepReady>,
    ) -> bool {
        let Some(item) = self.watched.get_mut(&pr_key(pr)) else {
            return false;
        };
        if !matches!(
            &item.phase,
            WatchPhase::RunningCycle { target_head, .. } if *target_head == reviewed_head
        ) {
            return false;
        }
        let WatchPhase::RunningCycle {
            snapshot, pending, ..
        } = std::mem::replace(&mut item.phase, WatchPhase::Quiet)
        else {
            unreachable!("checked RunningCycle above");
        };
        item.baseline = Some(snapshot);
        item.last_reviewed_head = reviewed_head.clone();
        if let Some(pending) = pending {
            item.phase = WatchPhase::Debouncing {
                first_event_at: pending.first_event_at,
                last_event_at: pending.last_event_at,
                latest_snapshot: pending.latest_snapshot,
                triggers: pending.triggers,
            };
            return true;
        }
        item.phase = match step {
            Some(step) => {
                item.hidden = false;
                WatchPhase::CycleReady {
                    head_sha: reviewed_head,
                    step,
                }
            }
            None => WatchPhase::Quiet,
        };
        true
    }

    pub fn on_cycle_failed(&mut self, pr: &GitHubPullPage) -> bool {
        let Some(item) = self.watched.get_mut(&pr_key(pr)) else {
            return false;
        };
        if !item.phase.is_running() {
            return false;
        }
        let WatchPhase::RunningCycle {
            snapshot, pending, ..
        } = std::mem::replace(&mut item.phase, WatchPhase::Quiet)
        else {
            unreachable!("checked RunningCycle above");
        };
        item.baseline = Some(snapshot);
        if let Some(pending) = pending {
            item.phase = WatchPhase::Debouncing {
                first_event_at: pending.first_event_at,
                last_event_at: pending.last_event_at,
                latest_snapshot: pending.latest_snapshot,
                triggers: pending.triggers,
            };
        } else {
            item.phase = WatchPhase::Quiet;
        }
        true
    }

    #[must_use]
    pub fn next_deadline_secs(&self) -> Option<u64> {
        self.watched
            .values()
            .filter_map(|item| match &item.phase {
                WatchPhase::Debouncing { last_event_at, .. } => {
                    Some(last_event_at.saturating_add(self.quiet_window_secs))
                }
                WatchPhase::Quiet
                | WatchPhase::RunningCycle { .. }
                | WatchPhase::CycleReady { .. } => None,
            })
            .min()
    }
}

fn pr_key(pr: &GitHubPullPage) -> String {
    format!("{}#{}", pr.repository_key(), pr.number().get())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pr(number: u32) -> GitHubPullPage {
        GitHubPullPage::parse(&format!("https://github.com/cashubtc/cdk/pull/{number}")).unwrap()
    }

    fn sha(ch: char) -> GitOid {
        GitOid::parse(&ch.to_string().repeat(40)).unwrap()
    }

    fn thread(root: u64, resolved: bool, by_viewer: bool, replies: &[u64]) -> ThreadActivity {
        ThreadActivity {
            thread_id: format!("PRRT_{root}"),
            root_comment_id: root,
            is_resolved: resolved,
            resolved_by_viewer: by_viewer,
            other_reply_ids: replies.iter().copied().collect(),
        }
    }

    #[test]
    fn burst_of_pushes_and_replies_starts_one_cycle_after_quiet_window() {
        let mut reg = WatchRegistry::with_quiet_window(180);
        let page = pr(2736);
        reg.on_user_posted(page.clone(), sha('a'), None, Some(FlowHarness::Pi))
            .unwrap();

        let mut base = PrActivitySnapshot::open(sha('a'));
        base.user_threads.insert(10, thread(10, false, false, &[]));
        assert_eq!(
            reg.observe_snapshot(&page, base.clone(), 1000),
            (Vec::new(), true)
        );
        assert_eq!(reg.get(&page).unwrap().phase(), &WatchPhase::Quiet);

        let mut push1 = base.clone();
        push1.head_sha = sha('b');
        assert_eq!(
            reg.observe_snapshot(&page, push1.clone(), 1010),
            (Vec::new(), true)
        );
        assert_eq!(reg.next_deadline_secs(), Some(1190));

        let mut push2 = push1.clone();
        push2.head_sha = sha('c');
        push2
            .user_threads
            .insert(10, thread(10, true, false, &[101]));
        assert_eq!(
            reg.observe_snapshot(&page, push2.clone(), 1070),
            (Vec::new(), true)
        );
        assert_eq!(reg.next_deadline_secs(), Some(1250));

        assert_eq!(
            reg.observe_snapshot(&page, push2.clone(), 1200),
            (Vec::new(), false)
        );
        assert_eq!(reg.next_deadline_secs(), Some(1250));
        assert_eq!(reg.tick(1249), Vec::new());

        let effects = reg.tick(1250);
        assert_eq!(
            effects,
            vec![WatchEffect::StartCycle {
                pr: page.clone(),
                worktree_dir: None,
                harness: Some(FlowHarness::Pi),
                previous_head: sha('a'),
                target_head: sha('c'),
            }]
        );
        assert_eq!(reg.tick(1400), Vec::new());

        let step = CycleStepReady::reply(3, 0).unwrap();
        assert!(reg.on_cycle_finished(&page, sha('c'), Some(step)));
        assert_eq!(
            reg.get(&page).unwrap().phase(),
            &WatchPhase::CycleReady {
                head_sha: sha('c'),
                step,
            }
        );
        assert_eq!(
            step.notice_text(&page),
            "3 replies drafted on cashubtc/cdk#2736"
        );
        assert_eq!(
            CycleStepReady::Ack.notice_text(&page),
            "ready to ACK cashubtc/cdk#2736"
        );
    }

    #[test]
    fn posting_again_keeps_the_harness_the_watch_began_with() {
        let mut reg = WatchRegistry::with_quiet_window(180);
        let page = pr(61);
        let mut posted = |harness| {
            reg.on_user_posted(page.clone(), sha('a'), None, harness)
                .unwrap();
            reg.get(&page).unwrap().harness()
        };
        assert_eq!(posted(None), None);
        assert_eq!(posted(Some(FlowHarness::Pi)), Some(FlowHarness::Pi));
        assert_eq!(posted(Some(FlowHarness::Codex)), Some(FlowHarness::Pi));
        assert_eq!(posted(None), Some(FlowHarness::Pi));
        assert!(reg.unwatch(&page));
        reg.on_user_posted(page.clone(), sha('a'), None, Some(FlowHarness::Codex))
            .unwrap();
        assert_eq!(reg.get(&page).unwrap().harness(), Some(FlowHarness::Codex));
    }

    #[test]
    fn merged_or_closed_pr_is_unwatched_automatically() {
        let mut reg = WatchRegistry::with_quiet_window(180);
        let page = pr(42);
        reg.on_user_posted(page.clone(), sha('a'), None, None)
            .unwrap();
        assert_eq!(
            reg.observe_snapshot(&page, PrActivitySnapshot::open(sha('a')), 100),
            (Vec::new(), true)
        );

        let mut merged = PrActivitySnapshot::open(sha('a'));
        merged.state = PullActivityState::Merged;
        assert_eq!(
            reg.observe_snapshot(&page, merged, 200),
            (
                vec![WatchEffect::Unwatched {
                    pr: page.clone(),
                    reason: UnwatchReason::Merged,
                }],
                true
            )
        );
        assert!(reg.get(&page).is_none());

        let page2 = pr(43);
        reg.on_user_posted(page2.clone(), sha('a'), None, None)
            .unwrap();
        let mut closed = PrActivitySnapshot::open(sha('a'));
        closed.state = PullActivityState::Closed;
        assert_eq!(
            reg.observe_snapshot(&page2, closed, 300),
            (
                vec![WatchEffect::Unwatched {
                    pr: page2.clone(),
                    reason: UnwatchReason::Closed,
                }],
                true
            )
        );
        assert!(reg.is_empty());
    }

    #[test]
    fn viewer_resolving_own_thread_does_not_trigger_cycle() {
        let mut reg = WatchRegistry::with_quiet_window(180);
        let page = pr(99);
        reg.on_user_posted(page.clone(), sha('a'), None, None)
            .unwrap();

        let mut base = PrActivitySnapshot::open(sha('a'));
        base.user_threads.insert(10, thread(10, false, false, &[]));
        assert_eq!(
            reg.observe_snapshot(&page, base.clone(), 100),
            (Vec::new(), true)
        );

        let mut viewer_resolved = base.clone();
        viewer_resolved
            .user_threads
            .insert(10, thread(10, true, true, &[]));
        assert_eq!(
            reg.observe_snapshot(&page, viewer_resolved, 200),
            (Vec::new(), true)
        );
        assert_eq!(reg.get(&page).unwrap().phase(), &WatchPhase::Quiet);
        assert_eq!(reg.tick(1000), Vec::new());
    }

    #[test]
    fn events_during_running_cycle_queue_a_follow_up_debounce() {
        let mut reg = WatchRegistry::with_quiet_window(180);
        let page = pr(7);
        reg.on_user_posted(page.clone(), sha('a'), None, None)
            .unwrap();
        assert_eq!(
            reg.observe_snapshot(&page, PrActivitySnapshot::open(sha('a')), 100),
            (Vec::new(), true)
        );
        assert_eq!(
            reg.observe_snapshot(&page, PrActivitySnapshot::open(sha('b')), 200),
            (Vec::new(), true)
        );
        assert_eq!(reg.tick(380).len(), 1);

        assert_eq!(
            reg.observe_snapshot(&page, PrActivitySnapshot::open(sha('c')), 410),
            (Vec::new(), true)
        );
        assert!(reg.on_cycle_finished(&page, sha('b'), None));
        assert_eq!(reg.next_deadline_secs(), Some(590));
        assert_eq!(reg.tick(589), Vec::new());
        assert_eq!(
            reg.tick(590),
            vec![WatchEffect::StartCycle {
                pr: page.clone(),
                worktree_dir: None,
                harness: None,
                previous_head: sha('b'),
                target_head: sha('c'),
            }]
        );
    }

    #[test]
    fn json_round_trip_recovers_running_cycle_cleanly() {
        let mut reg = WatchRegistry::with_quiet_window(180);
        let page = pr(55);
        reg.on_user_posted(page.clone(), sha('a'), None, Some(FlowHarness::Pi))
            .unwrap();
        assert_eq!(
            reg.observe_snapshot(&page, PrActivitySnapshot::open(sha('a')), 10),
            (Vec::new(), true)
        );
        assert_eq!(
            reg.observe_snapshot(&page, PrActivitySnapshot::open(sha('b')), 20),
            (Vec::new(), true)
        );
        let _ = reg.tick(200);
        let encoded = reg.to_json().unwrap();
        let loaded = WatchRegistry::parse_json(&encoded).unwrap();
        assert_eq!(loaded.get(&page).unwrap().harness(), Some(FlowHarness::Pi));
        assert_eq!(loaded.get(&page).unwrap().phase(), &WatchPhase::Quiet);
        assert_eq!(
            loaded.get(&page).unwrap().baseline().unwrap().head_sha,
            sha('b')
        );

        let legacy_json = format!(
            r#"{{"watched":[{{"pr":"{}","last_reviewed_head":"{}","phase":{{"phase":"quiet"}}}}]}}"#,
            page.url(),
            sha('a')
        );
        let legacy = WatchRegistry::parse_json(&legacy_json).unwrap();
        assert_eq!(legacy.get(&page).unwrap().harness(), None);

        let codex_json = format!(
            r#"{{"watched":[{{"pr":"{}","last_reviewed_head":"{}","harness":"codex","phase":{{"phase":"quiet"}}}}]}}"#,
            page.url(),
            sha('a')
        );
        let codex = WatchRegistry::parse_json(&codex_json).unwrap();
        assert_eq!(
            codex.get(&page).unwrap().harness(),
            Some(FlowHarness::Codex)
        );

        let unknown_json = format!(
            r#"{{"watched":[{{"pr":"{}","last_reviewed_head":"{}","harness":"unknown","phase":{{"phase":"quiet"}}}}]}}"#,
            page.url(),
            sha('a')
        );
        assert!(WatchRegistry::parse_json(&unknown_json).is_err());
    }

    #[test]
    fn stray_cycle_notifications_preserve_debouncing_and_ready_phases() {
        let mut reg = WatchRegistry::with_quiet_window(180);
        let page = pr(77);
        reg.on_user_posted(page.clone(), sha('a'), None, None)
            .unwrap();
        let _ = reg.observe_snapshot(&page, PrActivitySnapshot::open(sha('a')), 100);
        let _ = reg.observe_snapshot(&page, PrActivitySnapshot::open(sha('b')), 200);
        let debouncing = reg.get(&page).unwrap().phase().clone();
        assert!(!reg.on_cycle_finished(&page, sha('b'), None));
        assert!(!reg.on_cycle_failed(&page));
        assert_eq!(reg.get(&page).unwrap().phase(), &debouncing);

        assert_eq!(reg.tick(380).len(), 1);
        assert!(!reg.on_cycle_finished(&page, sha('a'), None));
        assert!(reg.get(&page).unwrap().phase().is_running());

        let step = CycleStepReady::Ack;
        assert!(reg.on_cycle_finished(&page, sha('b'), Some(step)));
        let ready = reg.get(&page).unwrap().phase().clone();
        assert!(!reg.on_cycle_failed(&page));
        assert!(!reg.on_cycle_finished(&page, sha('b'), None));
        assert_eq!(reg.get(&page).unwrap().phase(), &ready);
    }

    #[test]
    fn head_moved_before_initial_baseline_starts_debouncing() {
        let mut reg = WatchRegistry::with_quiet_window(180);
        let page = pr(88);
        reg.on_user_posted(page.clone(), sha('a'), None, None)
            .unwrap();
        assert_eq!(
            reg.observe_snapshot(&page, PrActivitySnapshot::open(sha('b')), 100),
            (Vec::new(), true)
        );
        assert_eq!(reg.next_deadline_secs(), Some(280));
        assert_eq!(
            reg.tick(280),
            vec![WatchEffect::StartCycle {
                pr: page.clone(),
                worktree_dir: None,
                harness: None,
                previous_head: sha('a'),
                target_head: sha('b'),
            }]
        );
    }

    #[test]
    fn disk_validation_rejects_empty_pending_triggers_and_zero_reply_counts() {
        let sha_a = sha('a');
        let bad_pending = format!(
            r#"{{"watched":[{{"pr":"https://github.com/cashubtc/cdk/pull/1","last_reviewed_head":"{sha_a}","phase":{{"phase":"running-cycle","target_head":"{sha_a}","snapshot":{{"state":"open","head_sha":"{sha_a}"}},"pending":{{"first_event_at":10,"last_event_at":10,"latest_snapshot":{{"state":"open","head_sha":"{sha_a}"}},"triggers":[]}}}}}}]}}"#
        );
        assert!(WatchRegistry::parse_json(&bad_pending).is_err());

        let bad_step = format!(
            r#"{{"watched":[{{"pr":"https://github.com/cashubtc/cdk/pull/1","last_reviewed_head":"{sha_a}","phase":{{"phase":"cycle-ready","head_sha":"{sha_a}","step":{{"kind":"reply","reply_count":0,"comment_count":0}}}}}}]}}"#
        );
        assert!(WatchRegistry::parse_json(&bad_step).is_err());
    }

    #[test]
    fn hiding_persists_keeps_watching_and_auto_unhides_on_cycle_ready() {
        let mut reg = WatchRegistry::with_quiet_window(180);
        let page = pr(1594);
        let missing = pr(9999);

        assert_eq!(reg.set_hidden(&missing, true), SetHiddenOutcome::NotWatched);
        reg.on_user_posted(page.clone(), sha('a'), None, Some(FlowHarness::Pi))
            .unwrap();
        assert!(!reg.get(&page).unwrap().is_hidden());
        assert_eq!(reg.set_hidden(&page, false), SetHiddenOutcome::Unchanged);
        assert_eq!(reg.set_hidden(&page, true), SetHiddenOutcome::Changed);
        assert!(reg.get(&page).unwrap().is_hidden());
        assert_eq!(reg.set_hidden(&page, true), SetHiddenOutcome::Unchanged);

        let wire = reg.get(&page).unwrap().to_api();
        assert!(wire.hidden);
        let decoded = WatchedReviewRow::of_api(&wire).unwrap();
        assert!(decoded.hidden);

        let encoded = reg.to_json().unwrap();
        assert!(encoded.contains("\"hidden\": true"), "{encoded}");
        let mut reloaded = WatchRegistry::parse_json(&encoded).unwrap();
        reloaded.set_quiet_window_secs(180);
        assert!(reloaded.get(&page).unwrap().is_hidden());

        let legacy_json = format!(
            r#"{{"watched":[{{"pr":"{}","last_reviewed_head":"{}","phase":{{"phase":"quiet"}}}}]}}"#,
            page.url(),
            sha('a')
        );
        let legacy = WatchRegistry::parse_json(&legacy_json).unwrap();
        assert!(!legacy.get(&page).unwrap().is_hidden());

        assert_eq!(
            reloaded.observe_snapshot(&page, PrActivitySnapshot::open(sha('a')), 100),
            (Vec::new(), true)
        );
        assert_eq!(
            reloaded.observe_snapshot(&page, PrActivitySnapshot::open(sha('b')), 200),
            (Vec::new(), true)
        );
        assert_eq!(reloaded.tick(380).len(), 1);
        assert!(reloaded.on_cycle_finished(&page, sha('b'), None));
        assert!(
            reloaded.get(&page).unwrap().is_hidden(),
            "cycle finishing with no step keeps the review hidden"
        );

        assert_eq!(
            reloaded.observe_snapshot(&page, PrActivitySnapshot::open(sha('c')), 500),
            (Vec::new(), true)
        );
        assert_eq!(reloaded.tick(680).len(), 1);
        assert_eq!(
            reloaded.observe_snapshot(&page, PrActivitySnapshot::open(sha('d')), 700),
            (Vec::new(), true)
        );
        let step = CycleStepReady::reply(2, 1).unwrap();
        assert!(reloaded.on_cycle_finished(&page, sha('c'), Some(step)));
        assert!(
            reloaded.get(&page).unwrap().is_hidden(),
            "pending activity re-debounces before coming back"
        );
        assert_eq!(reloaded.tick(880).len(), 1);
        assert!(reloaded.on_cycle_finished(&page, sha('d'), Some(step)));
        assert!(
            !reloaded.get(&page).unwrap().is_hidden(),
            "cycle-ready brings a hidden review back"
        );
        assert_eq!(
            reloaded.get(&page).unwrap().phase(),
            &WatchPhase::CycleReady {
                head_sha: sha('d'),
                step,
            }
        );

        assert_eq!(reloaded.set_hidden(&page, true), SetHiddenOutcome::Changed);
        assert!(reloaded.get(&page).unwrap().is_hidden());
        reloaded
            .on_user_posted(page.clone(), sha('d'), None, None)
            .unwrap();
        assert!(!reloaded.get(&page).unwrap().is_hidden());

        assert_eq!(reloaded.set_hidden(&page, true), SetHiddenOutcome::Changed);
        let mut merged = PrActivitySnapshot::open(sha('d'));
        merged.state = PullActivityState::Merged;
        assert_eq!(
            reloaded.observe_snapshot(&page, merged, 900),
            (
                vec![WatchEffect::Unwatched {
                    pr: page.clone(),
                    reason: UnwatchReason::Merged,
                }],
                true
            )
        );
        assert!(reloaded.get(&page).is_none());
    }

    #[test]
    fn set_hidden_outcome_round_trips_and_rejects_unspecified_wire_values() {
        for outcome in [
            SetHiddenOutcome::Changed,
            SetHiddenOutcome::Unchanged,
            SetHiddenOutcome::NotWatched,
        ] {
            let wire = i32::from(outcome.to_api());
            assert_eq!(SetHiddenOutcome::of_api(wire), Ok(outcome));
        }
        assert!(
            SetHiddenOutcome::of_api(i32::from(api::SetReviewHiddenOutcome::Unspecified)).is_err()
        );
        assert!(SetHiddenOutcome::of_api(99).is_err());
    }
}

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::num::{NonZeroU32, NonZeroU64};
use std::path::{Path, PathBuf};

use lune_protocol::github::{
    Checks, GitHubIssuePage, GitHubPullPage, IssuePage, PULL_PAGE_BYTES_MAX, PullPage,
};
use lune_protocol::moonlight::Hue;
use lune_protocol::said::Said;
use lune_protocol::v1 as api;
use serde::{Deserialize, Serialize};

use crate::agent::{FlowHarness, Harness};
use crate::git::{OsDir, ShortBranch};
use crate::projects::{Dir, ProjectId, ViewId, WORKTREES_MAX, WorktreeId};
use crate::reviews::{FINDINGS_MAX, FindingId, ReviewArtifact, ReviewMode};

pub const STAGES_MAX: usize = 16;

pub const STAGE_SKILLS_MAX: usize = 8;

pub const FLOWS_MAX: usize = WORKTREES_MAX;

pub const LAND_BATCH_MAX: usize = 4;

pub const FLOW_NAME_DEFAULT: &str = "default";

pub const FLOW_NAME_REVIEW: &str = "review";

pub const FLOW_NAME_FIX: &str = "fix";

pub const REBASE_ATTEMPTS_MAX_DEFAULT: u32 = 3;

pub const FIX_CHECKS_ATTEMPTS_MAX_DEFAULT: u32 = 3;

pub const RETRY_ATTEMPTS_MAX: u32 = 10;

pub const STEP_TIMEOUT_SECS_DEFAULT: u64 = 3 * 3600;

pub const STEP_TIMEOUT_SECS_MIN: u64 = 30;

pub const STEP_TIMEOUT_SECS_MAX: u64 = 4 * 3600;

pub const STEP_IDLE_SECS_DEFAULT: u64 = 20 * 60;

pub const STEP_IDLE_SECS_MIN: u64 = 60;

pub const STEP_IDLE_SECS_MAX: u64 = STEP_TIMEOUT_SECS_MAX;

pub const CI_SETTLE_SECS_DEFAULT: u64 = 20;

pub const CI_SETTLE_SECS_MAX: u64 = 300;

pub const MERGE_RACE_REPOLL_MAX: u32 = 1;

pub const PR_INDEX_SECS_MAX: u64 = 600;

pub const PR_UNKNOWN_SNAPSHOTS_MIN: u32 = 6;

pub const PR_UNKNOWN_GAP_SECS_MAX: u64 = PR_INDEX_SECS_MAX / PR_UNKNOWN_SNAPSHOTS_MIN as u64;

pub const CHECKS_WAIT_SECS_MAX: u64 = STEP_TIMEOUT_SECS_MAX;

pub const NETWORK_WAIT_INITIAL_SECS: u64 = 5;

pub const NETWORK_WAIT_STEP_MAX_SECS: u64 = 60;

pub const NETWORK_WAIT_MAX_SECS: u64 = 15 * 60;

pub const NETWORK_RETRY_ATTEMPTS_MAX: u32 = 64;

pub const DAEMON_RESTART_RESUMES_MAX: u32 = 3;

pub const AGENT_QUOTA_RESUMES_MAX: u32 = 3;

pub const NAME_BYTES_MAX: usize = 64;

pub const PROMPT_BYTES_MAX: usize = 64 * 1024;

pub const STEP_PROMPT_BYTES_MAX: usize = 1024 * 1024;

pub const REASON_BYTES_MAX: usize = 512;

pub const HOLD_REASON_BYTES_MAX: usize = 256;

const HELD_MANUAL_DEFAULT_DETAIL: &str = "waiting before land; advance to land";

const PENDING_MANUAL_DEFAULT_DETAIL: &str = "manual hold before land";

pub const SESSION_ID_BYTES_MAX: usize = 512;

pub const STEP_SAID_BYTES_MAX: usize = REASON_BYTES_MAX;

pub const STEP_FAILURE_BYTES_MAX: usize = 8 * STEP_SAID_BYTES_MAX;

pub const STEP_SAID_NOTHING: &str = "it gave no reason";

pub const STEP_SUBJECT_ENV: &str = "LUNE_FLOW_STEP_SUBJECT";

pub const STEP_STAMP_ENV: &str = "LUNE_FLOW_STEP_STAMP";

pub const STEP_STAMP_BYTES_MAX: usize = 64;

pub const STEP_FILES_TRANSIENT_MAX: usize = 7;

pub const BADGE_BYTES_MAX: usize = NAME_BYTES_MAX + 32;

pub const PAST_STEPS_MAX: usize = 16;

pub const PAUSE_LABEL_BYTES_MAX: usize = 24;

const ADVICE_BYTES_MAX: usize = 64;

const ADVICE_LEAD: &str = "; ";

const PAGE_LEAD: &str = " · ";

const CONTINUE_ADVICE: &str = "resume to continue the same session, or retry to start over";

const RESOLVE_REBASE_ADVICE: &str = "once the rebase is complete, resume to verify and push it";

const REPEATED_ADVICE: &str = "resuming changed nothing; retry the step or take over";

const REPEAT_WINDOW_SECS: u64 = 60;

const WORKFLOW_SCOPE_ADVICE: &str = "run `gh auth refresh -s workflow`, then resume";

const WORKFLOW_SCOPE_RETRY_ADVICE: &str = "run `gh auth refresh -s workflow`, then retry the step";

const QUOTA_ADVICE: &str = "out of quota. Retry or resume with another harness";

const AGENT_QUOTA_SAID: [&str; 5] = [
    "quota",
    "usage limit",
    "rate_limit_error",
    "limit reached",
    "hit your limit",
];

const DISK_QUOTA_SAID: &str = "disk quota exceeded";

const REPORT_HINT: &str = "`lune flow report \"<why>\"` and stop";

const NUDGE_BYTES_MAX: usize = REASON_BYTES_MAX + 256;

const TAKEN_OVER_FAILED_ADVICE: &str = "resume once you finish, or retry to start over";
const TAKEN_OVER_LIMIT_ADVICE: &str = "resume once you finish and GitHub's rate limit resets";
const TAKEN_OVER_AGENT_QUOTA_ADVICE: &str = "resume once you finish and the agent quota resets";
const CONTINUE_AGENT_QUOTA_ADVICE: &str =
    "resume or switch harness; it resumes itself once quota resets";

const CONTINUE_REBASE_PROMPT: &str = "Continue resolving the rebase conflicts in this \
    worktree, run local tests and checks to verify, and complete the rebase with \
    `git rebase --continue`. Leave the working tree clean and do not push.";

const CONTINUE_FIX_CHECKS_PROMPT: &str = "Continue fixing the failing CI checks in this \
    worktree, verify locally with tests and linters, commit your changes cleanly, and do not push.";

const _: () = assert!(LAND_BATCH_MAX >= 2);
const _: () = assert!(LAND_BATCH_MAX <= FLOWS_MAX);

const _: () = assert!(STAGES_MAX >= 5);
const _: () = assert!(STAGE_SKILLS_MAX >= 3);
const _: () = assert!(STAGE_SKILLS_MAX < STAGES_MAX);
const _: () = assert!(FLOWS_MAX > 0);
const _: () = assert!(REBASE_ATTEMPTS_MAX_DEFAULT <= RETRY_ATTEMPTS_MAX);
const _: () = assert!(FIX_CHECKS_ATTEMPTS_MAX_DEFAULT <= RETRY_ATTEMPTS_MAX);
const _: () = assert!(STEP_TIMEOUT_SECS_MIN > 0);
const _: () = assert!(STEP_TIMEOUT_SECS_MIN <= STEP_TIMEOUT_SECS_DEFAULT);
const _: () = assert!(STEP_TIMEOUT_SECS_DEFAULT <= STEP_TIMEOUT_SECS_MAX);
const _: () = assert!(STEP_IDLE_SECS_MIN > 0);
const _: () = assert!(STEP_IDLE_SECS_MIN <= STEP_IDLE_SECS_DEFAULT);
const _: () = assert!(STEP_IDLE_SECS_DEFAULT <= STEP_IDLE_SECS_MAX);
const _: () = assert!(STEP_IDLE_SECS_DEFAULT < STEP_TIMEOUT_SECS_DEFAULT);
const _: () = assert!(CI_SETTLE_SECS_DEFAULT <= CI_SETTLE_SECS_MAX);
const _: () = assert!(MERGE_RACE_REPOLL_MAX > 0);
const _: () = assert!(CI_SETTLE_SECS_MAX < PR_INDEX_SECS_MAX);
const _: () = assert!(PR_INDEX_SECS_MAX < CHECKS_WAIT_SECS_MAX);
const _: () = assert!(PR_UNKNOWN_SNAPSHOTS_MIN > 1);
const _: () = assert!(PR_UNKNOWN_GAP_SECS_MAX > 0);
const _: () = assert!(PR_UNKNOWN_GAP_SECS_MAX < PR_INDEX_SECS_MAX);
const _: () = assert!(NETWORK_WAIT_INITIAL_SECS > 0);
const _: () = assert!(NETWORK_WAIT_INITIAL_SECS <= NETWORK_WAIT_STEP_MAX_SECS);
const _: () = assert!(NETWORK_WAIT_STEP_MAX_SECS < NETWORK_WAIT_MAX_SECS);
const _: () = assert!(NETWORK_RETRY_ATTEMPTS_MAX > 0);
const _: () = assert!(DAEMON_RESTART_RESUMES_MAX >= 1);
const _: () = assert!(AGENT_QUOTA_RESUMES_MAX >= 1);
const _: () = assert!(NAME_BYTES_MAX > 0);
const _: () = assert!(PROMPT_BYTES_MAX > 0);
const _: () = assert!(STEP_PROMPT_BYTES_MAX >= PROMPT_BYTES_MAX);
const _: () = assert!(REASON_BYTES_MAX > 0);
const _: () = assert!(HOLD_REASON_BYTES_MAX > 0);
const _: () = assert!(HOLD_REASON_BYTES_MAX <= REASON_BYTES_MAX);
const _: () = assert!(HELD_MANUAL_DEFAULT_DETAIL.len() <= REASON_BYTES_MAX);
const _: () =
    assert!("waiting for ".len() + PULL_PAGE_BYTES_MAX + " to merge".len() <= REASON_BYTES_MAX);
const _: () = assert!("waiting for ".len() + NAME_BYTES_MAX + " to land".len() <= REASON_BYTES_MAX);
const _: () =
    assert!(PULL_PAGE_BYTES_MAX + " was closed without merging".len() <= REASON_BYTES_MAX);
const _: () = assert!(NAME_BYTES_MAX + " was aborted".len() <= HOLD_REASON_BYTES_MAX);
const _: () = assert!(NAME_BYTES_MAX + " was removed".len() <= HOLD_REASON_BYTES_MAX);
const _: () =
    assert!(PULL_PAGE_BYTES_MAX + " merged; waiting for a free slot".len() <= REASON_BYTES_MAX);
const _: () =
    assert!(NAME_BYTES_MAX + " landed; waiting for a free slot".len() <= REASON_BYTES_MAX);
const _: () = assert!(SESSION_ID_BYTES_MAX > 0);
const _: () = assert!(STEP_SAID_BYTES_MAX > ELLIPSIS.len());
const _: () = assert!(STEP_SAID_BYTES_MAX >= STEP_SAID_NOTHING.len());
const _: () = assert!(STEP_FAILURE_BYTES_MAX >= 6 * STEP_SAID_BYTES_MAX + 64);
const _: () = assert!(STEP_SUBJECT_ENV.len() <= lune_protocol::MUX_ENV_NAME_BYTES_MAX);
const _: () = assert!(STEP_STAMP_ENV.len() <= lune_protocol::MUX_ENV_NAME_BYTES_MAX);
const _: () = assert!(STEP_STAMP_BYTES_MAX >= 10 + 1 + 20 + 1 + 20);
const _: () = assert!(BADGE_BYTES_MAX > NAME_BYTES_MAX);
const _: () = assert!(REASON_BYTES_MAX > ELLIPSIS.len());
const _: () = assert!(PAST_STEPS_MAX >= STAGES_MAX);
const _: () = assert!(PAUSE_LABEL_BYTES_MAX <= BADGE_BYTES_MAX);
const _: () = assert!(
    ADVICE_LEAD.len() + ADVICE_BYTES_MAX + PAGE_LEAD.len() + PULL_PAGE_BYTES_MAX + ELLIPSIS.len()
        < REASON_BYTES_MAX
);
const STEP_DIGITS_MAX: usize = STAGES_MAX.ilog10() as usize + 1;
const _: () = assert!(
    "you took over at step ".len()
        + STEP_DIGITS_MAX
        + "/".len()
        + STEP_DIGITS_MAX
        + " ".len()
        + NAME_BYTES_MAX
        + " (skill ".len()
        + NAME_BYTES_MAX
        + ")".len()
        + ADVICE_LEAD.len()
        + ADVICE_BYTES_MAX
        <= REASON_BYTES_MAX
);
const _: () = {
    let mut index = 0;
    while index < PauseReason::ALL.len() {
        let reason = PauseReason::ALL[index];
        assert!(reason.label().len() <= PAUSE_LABEL_BYTES_MAX);
        assert!(reason.remedy().1.len() <= ADVICE_BYTES_MAX);
        index += 1;
    }
};
const _: () = assert!(CONTINUE_ADVICE.len() <= ADVICE_BYTES_MAX);
const _: () = assert!(RESOLVE_REBASE_ADVICE.len() <= ADVICE_BYTES_MAX);
const _: () = assert!(TAKEN_OVER_FAILED_ADVICE.len() <= ADVICE_BYTES_MAX);
const _: () = assert!(TAKEN_OVER_LIMIT_ADVICE.len() <= ADVICE_BYTES_MAX);
const _: () = assert!(TAKEN_OVER_AGENT_QUOTA_ADVICE.len() <= ADVICE_BYTES_MAX);
const _: () = assert!(CONTINUE_AGENT_QUOTA_ADVICE.len() <= ADVICE_BYTES_MAX);
const _: () = assert!(REPEATED_ADVICE.len() <= ADVICE_BYTES_MAX);
const _: () = assert!(WORKFLOW_SCOPE_ADVICE.len() <= ADVICE_BYTES_MAX);
const _: () = assert!(QUOTA_ADVICE.len() <= ADVICE_BYTES_MAX);
const _: () = assert!(WORKFLOW_SCOPE_RETRY_ADVICE.len() <= ADVICE_BYTES_MAX);
const _: () = assert!(REPEAT_WINDOW_SECS > 0);

const ELLIPSIS: &str = "…";

pub use lune_protocol::git::GitOid;

mod ship_log;

pub use ship_log::{LOG_LINE_BYTES_MAX, LogLine, LogTone};

mod title;

pub use title::{FLOW_TITLE_CHARS_MAX, FlowTitle, PullNamed, PullTitle, TACKLE, issue_asked};

pub mod git_oid {
    use lune_protocol::git::GitOid;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(oid: &GitOid, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(oid.as_str())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<GitOid, D::Error> {
        let raw = String::deserialize(d)?;
        GitOid::parse(&raw).map_err(serde::de::Error::custom)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct SessionId(String);

impl SessionId {
    pub fn parse(raw: &str) -> Result<SessionId, String> {
        if raw.trim().is_empty() {
            return Err("session_id must not be empty".to_owned());
        }
        if raw.trim() != raw {
            return Err("session_id must not start or end with whitespace".to_owned());
        }
        if raw.len() > SESSION_ID_BYTES_MAX {
            return Err(format!("session_id exceeds {SESSION_ID_BYTES_MAX} bytes"));
        }
        if raw.chars().any(char::is_control) {
            return Err("session_id must not contain control characters".to_owned());
        }
        if raw.starts_with('-') {
            return Err("session_id must not start with '-', which reads as a flag".to_owned());
        }
        Ok(SessionId(raw.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for SessionId {
    type Error = String;

    fn try_from(raw: String) -> Result<SessionId, String> {
        SessionId::parse(&raw)
    }
}

impl From<SessionId> for String {
    fn from(id: SessionId) -> String {
        id.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct FlowLabel(String);

impl FlowLabel {
    pub fn parse(field: &str, value: &str) -> Result<FlowLabel, String> {
        validate_label(field, value)?;
        Ok(FlowLabel(value.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for FlowLabel {
    type Error = String;

    fn try_from(value: String) -> Result<FlowLabel, String> {
        FlowLabel::parse("label", &value)
    }
}

impl From<FlowLabel> for String {
    fn from(label: FlowLabel) -> String {
        label.0
    }
}

impl fmt::Display for FlowLabel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for FlowLabel {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ImplementPrompt(String);

impl ImplementPrompt {
    pub fn parse(raw: String) -> Result<ImplementPrompt, String> {
        validate_prompt(&raw)?;
        Ok(ImplementPrompt(raw))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for ImplementPrompt {
    type Error = String;

    fn try_from(raw: String) -> Result<ImplementPrompt, String> {
        ImplementPrompt::parse(raw)
    }
}

impl From<ImplementPrompt> for String {
    fn from(prompt: ImplementPrompt) -> String {
        prompt.0
    }
}

impl fmt::Display for ImplementPrompt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StepPromptText(String);

impl StepPromptText {
    pub fn parse(raw: String) -> Result<StepPromptText, String> {
        if raw.trim().is_empty() {
            return Err("prompt must not be empty".to_owned());
        }
        if raw.len() > STEP_PROMPT_BYTES_MAX {
            return Err(format!("prompt exceeds {STEP_PROMPT_BYTES_MAX} bytes"));
        }
        if raw.as_bytes().contains(&0) {
            return Err("prompt must not contain NUL bytes".to_owned());
        }
        Ok(StepPromptText(raw))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<ImplementPrompt> for StepPromptText {
    fn from(prompt: ImplementPrompt) -> StepPromptText {
        StepPromptText(prompt.0)
    }
}

pub const BUILTIN_CORRECTNESS_REVIEW: &str = "correctness-review";

pub const BUILTIN_STATE_INVARIANTS_REVIEW: &str = "state-invariants-review";

const BUILTIN_CORRECTNESS_REVIEW_MD: &str =
    include_str!("../../../skills/correctness-review/SKILL.md");

const BUILTIN_STATE_INVARIANTS_REVIEW_MD: &str =
    include_str!("../../../skills/state-invariants-review/SKILL.md");

const fn has_nul_byte(bytes: &[u8]) -> bool {
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == 0 {
            return true;
        }
        index += 1;
    }
    false
}

const _: () = assert!(
    !BUILTIN_CORRECTNESS_REVIEW_MD.is_empty(),
    "built-in correctness review prompt is non-empty"
);
const _: () = assert!(
    !BUILTIN_STATE_INVARIANTS_REVIEW_MD.is_empty(),
    "built-in state invariants review prompt is non-empty"
);
const _: () = assert!(!has_nul_byte(BUILTIN_CORRECTNESS_REVIEW_MD.as_bytes()));
const _: () = assert!(!has_nul_byte(BUILTIN_STATE_INVARIANTS_REVIEW_MD.as_bytes()));
const _: () = assert!(
    BUILTIN_CORRECTNESS_REVIEW_MD.len() + BUILTIN_STATE_INVARIANTS_REVIEW_MD.len()
        < STEP_PROMPT_BYTES_MAX
);

pub struct BuiltinReviewPrompt {
    pub description: &'static str,
    pub body: &'static str,
}

#[must_use]
pub fn builtin_review_prompt(skill: &str) -> Option<BuiltinReviewPrompt> {
    let raw = match skill {
        BUILTIN_CORRECTNESS_REVIEW => BUILTIN_CORRECTNESS_REVIEW_MD,
        BUILTIN_STATE_INVARIANTS_REVIEW => BUILTIN_STATE_INVARIANTS_REVIEW_MD,
        _ => return None,
    };
    let (header, body) = raw
        .split_once("\n---\n")
        .or_else(|| raw.split_once("\r\n---\r\n"))
        .expect("embedded skill has frontmatter");
    let description = header
        .lines()
        .find_map(|line| line.strip_prefix("description: "))
        .expect("embedded skill has a one-line description")
        .trim();
    let body = body.trim();
    assert_ne!(description, "");
    assert_ne!(body, "");
    Some(BuiltinReviewPrompt { description, body })
}

#[must_use]
pub fn default_skill_label(skill: &str) -> &str {
    match skill {
        BUILTIN_CORRECTNESS_REVIEW => "correctness",
        BUILTIN_STATE_INVARIANTS_REVIEW => "state-invariants",
        "make-illegal-states-unrepresentable" => "illegal-states",
        "thermo-nuclear-review" => "thermo-nuclear",
        other => other,
    }
}

#[must_use]
pub fn default_review_skills() -> ReviewSkills {
    let skill = |raw: &str| SkillName::parse(raw).expect("built-in review skill name");
    ReviewSkills::parse(
        skill(BUILTIN_CORRECTNESS_REVIEW),
        vec![skill(BUILTIN_STATE_INVARIANTS_REVIEW)],
    )
    .expect("built-in default review skills are unique and bounded")
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ShipReviewSkills {
    #[default]
    Default,
    Skip,
    Selected(ReviewSkills),
}

impl ShipReviewSkills {
    pub fn from_list(skills: Vec<SkillName>) -> Result<ShipReviewSkills, String> {
        if skills.is_empty() {
            return Ok(ShipReviewSkills::Skip);
        }
        ReviewSkills::from_list(skills).map(ShipReviewSkills::Selected)
    }

    pub fn parse_selection(raw: &[String]) -> Result<ShipReviewSkills, String> {
        let parsed = parse_skill_selection(raw)?;
        ShipReviewSkills::from_list(parsed)
    }

    #[must_use]
    pub fn to_api(&self) -> Option<api::ReviewSkillSelection> {
        match self {
            ShipReviewSkills::Default => None,
            ShipReviewSkills::Skip => Some(api::ReviewSkillSelection { skills: Vec::new() }),
            ShipReviewSkills::Selected(skills) => Some(api::ReviewSkillSelection {
                skills: skills.to_api(),
            }),
        }
    }
}

pub fn parse_skill_selection(raw: &[String]) -> Result<Vec<SkillName>, String> {
    if raw.len() > STAGE_SKILLS_MAX {
        return Err(format!(
            "review skills lists {} entries, exceeding limit of {STAGE_SKILLS_MAX}",
            raw.len()
        ));
    }
    let mut parsed = Vec::with_capacity(raw.len());
    for item in raw {
        let skill = SkillName::parse(item)?;
        if parsed.contains(&skill) {
            return Err(format!("duplicate review skill {:?}", skill.as_str()));
        }
        parsed.push(skill);
    }
    assert!(parsed.len() <= STAGE_SKILLS_MAX);
    Ok(parsed)
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct SkillName(String);

impl SkillName {
    pub fn parse(raw: &str) -> Result<SkillName, String> {
        if raw.trim().is_empty() {
            return Err("review skill must not be empty".to_owned());
        }
        if raw.len() > NAME_BYTES_MAX {
            return Err(format!("review skill exceeds {NAME_BYTES_MAX} bytes"));
        }
        if raw.starts_with('/') {
            return Err("review skill must not start with '/'".to_owned());
        }
        if raw
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, ',' | '`' | '\'' | '"'))
        {
            return Err(
                "review skill must not contain whitespace, control characters, commas, backticks, or quotes"
                    .to_owned(),
            );
        }
        Ok(SkillName(raw.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for SkillName {
    type Error = String;

    fn try_from(raw: String) -> Result<SkillName, String> {
        SkillName::parse(&raw)
    }
}

impl From<SkillName> for String {
    fn from(skill: SkillName) -> String {
        skill.0
    }
}

impl fmt::Display for SkillName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for SkillName {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "ReviewSkillsOnDisk", into = "ReviewSkillsOnDisk")]
pub struct ReviewSkills {
    primary: SkillName,
    extra: Vec<SkillName>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviewSkillsOnDisk {
    skill: SkillName,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    extra_skills: Vec<SkillName>,
}

impl TryFrom<ReviewSkillsOnDisk> for ReviewSkills {
    type Error = String;

    fn try_from(disk: ReviewSkillsOnDisk) -> Result<ReviewSkills, String> {
        ReviewSkills::parse(disk.skill, disk.extra_skills)
    }
}

impl From<ReviewSkills> for ReviewSkillsOnDisk {
    fn from(skills: ReviewSkills) -> ReviewSkillsOnDisk {
        ReviewSkillsOnDisk {
            skill: skills.primary,
            extra_skills: skills.extra,
        }
    }
}

impl ReviewSkills {
    #[must_use]
    pub fn single(skill: SkillName) -> ReviewSkills {
        ReviewSkills {
            primary: skill,
            extra: Vec::new(),
        }
    }

    pub fn parse(primary: SkillName, extra: Vec<SkillName>) -> Result<ReviewSkills, String> {
        let skills_count = 1 + extra.len();
        if skills_count > STAGE_SKILLS_MAX {
            return Err(format!(
                "review stage lists {skills_count} skills, exceeding limit of {STAGE_SKILLS_MAX}"
            ));
        }
        assert!(extra.len() < STAGE_SKILLS_MAX);
        for (index, item) in extra.iter().enumerate() {
            if item == &primary || extra[..index].contains(item) {
                return Err(format!(
                    "duplicate review skill {:?} in one stage",
                    item.as_str()
                ));
            }
        }
        Ok(ReviewSkills { primary, extra })
    }

    pub fn from_list(skills: Vec<SkillName>) -> Result<ReviewSkills, String> {
        let mut iter = skills.into_iter();
        let Some(primary) = iter.next() else {
            return Err("review stage must list at least one skill".to_owned());
        };
        ReviewSkills::parse(primary, iter.collect())
    }

    pub fn parse_selection(raw: &[String]) -> Result<ReviewSkills, String> {
        let parsed = parse_skill_selection(raw)?;
        if parsed.is_empty() {
            return Err("review flow requires at least one skill".to_owned());
        }
        ReviewSkills::from_list(parsed)
    }

    #[must_use]
    pub fn primary(&self) -> &SkillName {
        &self.primary
    }

    #[must_use]
    pub fn extra(&self) -> &[SkillName] {
        &self.extra
    }

    #[must_use]
    pub fn is_single(&self) -> bool {
        self.extra.is_empty()
    }

    #[must_use]
    pub fn single_skill(&self) -> Option<&SkillName> {
        self.extra.is_empty().then_some(&self.primary)
    }

    #[must_use]
    pub fn len(&self) -> usize {
        1 + self.extra.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        false
    }

    pub fn iter(&self) -> impl Iterator<Item = &SkillName> {
        std::iter::once(&self.primary).chain(self.extra.iter())
    }

    #[must_use]
    pub fn comma_separated(&self) -> String {
        if self.extra.is_empty() {
            return self.primary.as_str().to_owned();
        }
        let bytes = self.iter().map(|s| s.as_str().len()).sum::<usize>() + self.extra.len() * 2;
        let mut out = String::with_capacity(bytes);
        out.push_str(self.primary.as_str());
        for extra in &self.extra {
            out.push_str(", ");
            out.push_str(extra.as_str());
        }
        assert_eq!(out.len(), bytes);
        out
    }

    #[must_use]
    pub fn to_api(&self) -> Vec<String> {
        self.iter().map(|skill| skill.as_str().to_owned()).collect()
    }

    pub fn of_api(stage_skills: &[String]) -> Result<Option<ReviewSkills>, String> {
        if stage_skills.is_empty() {
            return Ok(None);
        }
        if stage_skills.len() > STAGE_SKILLS_MAX {
            return Err(format!(
                "flow lists {} stage skills, exceeding {STAGE_SKILLS_MAX}",
                stage_skills.len()
            ));
        }
        let mut parsed = Vec::with_capacity(stage_skills.len());
        for raw in stage_skills {
            parsed.push(SkillName::parse(raw)?);
        }
        let skills = ReviewSkills::from_list(parsed)?;
        Ok(Some(skills))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MergeMethod {
    Squash,
    Merge,
    Rebase,
}

impl MergeMethod {
    #[must_use]
    pub const fn gh_flag(self) -> &'static str {
        match self {
            MergeMethod::Squash => "--squash",
            MergeMethod::Merge => "--merge",
            MergeMethod::Rebase => "--rebase",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlowSpec {
    pub effort_override: Option<Effort>,
    pub name: String,
    pub stages: Vec<StageSpec>,
    pub policy: FlowPolicy,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlowPolicy {
    pub rebase_attempts_max: u32,
    pub fix_checks_attempts_max: u32,
    pub wait_for_all_checks: bool,
    #[serde(rename = "step_timeout_secs")]
    pub step_timeout: StepTimeout,
    #[serde(rename = "step_idle_secs", default = "StepIdle::default_limit")]
    pub step_idle: StepIdle,
    pub ci_settle_secs: u64,
    pub interactive_land: InteractiveLandPolicy,
    pub merge_method: MergeMethod,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "u64", into = "u64")]
pub struct StepTimeout(u64);

impl StepTimeout {
    pub const DEFAULT: StepTimeout = StepTimeout(STEP_TIMEOUT_SECS_DEFAULT);

    pub fn of(secs: u64) -> Result<StepTimeout, String> {
        if !(STEP_TIMEOUT_SECS_MIN..=STEP_TIMEOUT_SECS_MAX).contains(&secs) {
            return Err(format!(
                "step_timeout_secs {secs} must be in {STEP_TIMEOUT_SECS_MIN}..={STEP_TIMEOUT_SECS_MAX}"
            ));
        }
        Ok(StepTimeout(secs))
    }

    #[must_use]
    pub const fn secs(self) -> u64 {
        self.0
    }

    #[must_use]
    pub fn spoken(self) -> String {
        spoken_span(NonZeroU64::new(self.0).expect("a step timeout spans at least one second"))
    }
}

impl TryFrom<u64> for StepTimeout {
    type Error = String;

    fn try_from(secs: u64) -> Result<StepTimeout, String> {
        StepTimeout::of(secs)
    }
}

impl From<StepTimeout> for u64 {
    fn from(limit: StepTimeout) -> u64 {
        limit.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "u64", into = "u64")]
pub struct StepIdle(u64);

impl StepIdle {
    pub const DEFAULT: StepIdle = StepIdle(STEP_IDLE_SECS_DEFAULT);

    pub fn of(secs: u64) -> Result<StepIdle, String> {
        if !(STEP_IDLE_SECS_MIN..=STEP_IDLE_SECS_MAX).contains(&secs) {
            return Err(format!(
                "step_idle_secs {secs} must be in {STEP_IDLE_SECS_MIN}..={STEP_IDLE_SECS_MAX}"
            ));
        }
        Ok(StepIdle(secs))
    }

    #[must_use]
    pub const fn secs(self) -> u64 {
        self.0
    }

    #[must_use]
    pub fn spoken(self) -> String {
        spoken_span(NonZeroU64::new(self.0).expect("a step idle limit spans at least one second"))
    }

    const fn default_limit() -> StepIdle {
        StepIdle::DEFAULT
    }
}

impl TryFrom<u64> for StepIdle {
    type Error = String;

    fn try_from(secs: u64) -> Result<StepIdle, String> {
        StepIdle::of(secs)
    }
}

impl From<StepIdle> for u64 {
    fn from(limit: StepIdle) -> u64 {
        limit.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StepLimits {
    pub timeout: StepTimeout,
    pub idle: StepIdle,
}

impl StepLimits {
    #[must_use]
    pub const fn of(step_timeout: StepTimeout, step_idle: StepIdle) -> StepLimits {
        StepLimits {
            timeout: step_timeout,
            idle: step_idle,
        }
    }

    pub fn of_api(said: &api::FlowStepLimits) -> Result<StepLimits, String> {
        Ok(StepLimits {
            timeout: StepTimeout::of(said.timeout_secs)?,
            idle: StepIdle::of(said.idle_secs)?,
        })
    }

    #[must_use]
    pub const fn to_api(self) -> api::FlowStepLimits {
        api::FlowStepLimits {
            timeout_secs: self.timeout.secs(),
            idle_secs: self.idle.secs(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepLimitsUpdate {
    Timeout(StepTimeout),
    Idle(StepIdle),
    Both(StepLimits),
}

impl StepLimitsUpdate {
    pub fn of(
        timeout_secs: Option<u64>,
        idle_secs: Option<u64>,
    ) -> Result<StepLimitsUpdate, String> {
        match (timeout_secs, idle_secs) {
            (Some(timeout), Some(idle)) => Ok(StepLimitsUpdate::Both(StepLimits {
                timeout: StepTimeout::of(timeout)?,
                idle: StepIdle::of(idle)?,
            })),
            (Some(timeout), None) => Ok(StepLimitsUpdate::Timeout(StepTimeout::of(timeout)?)),
            (None, Some(idle)) => Ok(StepLimitsUpdate::Idle(StepIdle::of(idle)?)),
            (None, None) => Err("specify a step timeout or idle limit to change".to_owned()),
        }
    }

    #[must_use]
    pub const fn step_timeout(self) -> Option<StepTimeout> {
        match self {
            StepLimitsUpdate::Timeout(timeout)
            | StepLimitsUpdate::Both(StepLimits { timeout, .. }) => Some(timeout),
            StepLimitsUpdate::Idle(_) => None,
        }
    }

    #[must_use]
    pub const fn step_idle(self) -> Option<StepIdle> {
        match self {
            StepLimitsUpdate::Idle(idle) | StepLimitsUpdate::Both(StepLimits { idle, .. }) => {
                Some(idle)
            }
            StepLimitsUpdate::Timeout(_) => None,
        }
    }

    fn apply(self, policy: &mut FlowPolicy) {
        if let Some(timeout) = self.step_timeout() {
            policy.step_timeout = timeout;
            assert_eq!(policy.step_timeout, timeout);
        }
        if let Some(idle) = self.step_idle() {
            policy.step_idle = idle;
            assert_eq!(policy.step_idle, idle);
        }
    }
}

impl FlowPolicy {
    #[must_use]
    pub const fn step_limits(&self) -> StepLimits {
        StepLimits {
            timeout: self.step_timeout,
            idle: self.step_idle,
        }
    }

    #[must_use]
    pub const fn default_policy() -> FlowPolicy {
        FlowPolicy {
            rebase_attempts_max: REBASE_ATTEMPTS_MAX_DEFAULT,
            fix_checks_attempts_max: FIX_CHECKS_ATTEMPTS_MAX_DEFAULT,
            wait_for_all_checks: true,
            step_timeout: StepTimeout::DEFAULT,
            step_idle: StepIdle::DEFAULT,
            ci_settle_secs: CI_SETTLE_SECS_DEFAULT,
            interactive_land: InteractiveLandPolicy::CheckThenConfirmMerge,
            merge_method: MergeMethod::Squash,
        }
    }

    pub fn validate(&self, flow_name: &str) -> Result<(), String> {
        if self.rebase_attempts_max > RETRY_ATTEMPTS_MAX {
            return Err(format!(
                "flow {flow_name}: rebase_attempts_max {} exceeds {RETRY_ATTEMPTS_MAX}",
                self.rebase_attempts_max
            ));
        }
        if self.fix_checks_attempts_max > RETRY_ATTEMPTS_MAX {
            return Err(format!(
                "flow {flow_name}: fix_checks_attempts_max {} exceeds {RETRY_ATTEMPTS_MAX}",
                self.fix_checks_attempts_max
            ));
        }
        if self.ci_settle_secs > CI_SETTLE_SECS_MAX {
            return Err(format!(
                "flow {flow_name}: ci_settle_secs {} exceeds {CI_SETTLE_SECS_MAX}",
                self.ci_settle_secs
            ));
        }
        Ok(())
    }
}

impl FlowSpec {
    #[must_use]
    pub fn default_spec() -> FlowSpec {
        FlowSpec {
            effort_override: None,
            name: FLOW_NAME_DEFAULT.to_owned(),
            stages: vec![
                StageSpec {
                    effort: None,
                    label: "implement".to_owned(),
                    kind: StageKind::Implement,
                },
                StageSpec {
                    effort: None,
                    label: "review".to_owned(),
                    kind: StageKind::ReviewSkill(default_review_skills()),
                },
                StageSpec {
                    effort: None,
                    label: "land".to_owned(),
                    kind: StageKind::Land,
                },
            ],
            policy: FlowPolicy::default_policy(),
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        validate_label("flow name", &self.name)?;
        validate_stages(&self.name, &self.stages)?;
        self.policy.validate(&self.name)
    }

    #[must_use]
    pub fn default_review_skills(&self) -> Vec<SkillName> {
        let mut out = Vec::new();
        for stage in &self.stages {
            if let StageKind::ReviewSkill(skills) = &stage.kind {
                for skill in skills.iter() {
                    if !out.contains(skill) && out.len() < STAGE_SKILLS_MAX {
                        out.push(skill.clone());
                    }
                }
            }
        }
        assert!(out.len() <= STAGE_SKILLS_MAX);
        out
    }

    pub fn with_review_skills(&self, picked: &ShipReviewSkills) -> Result<FlowSpec, String> {
        self.validate()?;
        let mut stages = Vec::with_capacity(self.stages.len() + 1);
        match picked {
            ShipReviewSkills::Default => return Ok(self.clone()),
            ShipReviewSkills::Skip => {
                for stage in &self.stages {
                    if !matches!(stage.kind, StageKind::ReviewSkill(_)) {
                        stages.push(stage.clone());
                    }
                }
                if stages.is_empty() {
                    return Err(format!(
                        "flow {}: has no stages left after skipping review",
                        self.name
                    ));
                }
            }
            ShipReviewSkills::Selected(skills) => {
                let label = if skills.is_single() {
                    default_skill_label(skills.primary().as_str()).to_owned()
                } else {
                    "review".to_owned()
                };
                let replacement = StageSpec {
                    effort: None,
                    label,
                    kind: StageKind::ReviewSkill(skills.clone()),
                };
                let mut inserted = false;
                for stage in &self.stages {
                    match &stage.kind {
                        StageKind::ReviewSkill(_) => {
                            if !inserted {
                                stages.push(StageSpec {
                                    effort: stage.effort,
                                    ..replacement.clone()
                                });
                                inserted = true;
                            }
                        }
                        StageKind::Land => {
                            if !inserted {
                                stages.push(replacement.clone());
                                inserted = true;
                            }
                            stages.push(stage.clone());
                        }
                        StageKind::Implement => stages.push(stage.clone()),
                    }
                }
                if !inserted {
                    stages.push(replacement);
                }
            }
        }
        let updated = FlowSpec {
            effort_override: self.effort_override,
            name: self.name.clone(),
            stages,
            policy: self.policy.clone(),
        };
        updated.validate()?;
        match picked {
            ShipReviewSkills::Default => unreachable!("returned early above"),
            ShipReviewSkills::Skip => {
                assert!(
                    !updated
                        .stages
                        .iter()
                        .any(|stage| matches!(stage.kind, StageKind::ReviewSkill(_))),
                    "skipping review leaves no review stages"
                );
            }
            ShipReviewSkills::Selected(skills) => {
                let review_stages: Vec<&ReviewSkills> = updated
                    .stages
                    .iter()
                    .filter_map(|stage| match &stage.kind {
                        StageKind::ReviewSkill(s) => Some(s),
                        StageKind::Implement | StageKind::Land => None,
                    })
                    .collect();
                assert_eq!(review_stages, vec![skills]);
            }
        }
        Ok(updated)
    }

    pub fn effective_stages(&self, entry: FlowEntry) -> Result<Vec<RunStage>, String> {
        self.validate()?;
        let (implement, rest) = match self.stages.split_first() {
            Some((first, rest)) if first.kind == StageKind::Implement => (Some(first), rest),
            _ => (None, self.stages.as_slice()),
        };
        let mut stages = Vec::with_capacity(STAGES_MAX);
        if let FlowEntry::Implement { prompt, .. } = entry {
            let prompt = ImplementPrompt::parse(prompt)?;
            if implement.is_none() && self.stages.len() >= STAGES_MAX {
                return Err(format!(
                    "flow {}: cannot prepend implement stage past limit of {STAGES_MAX}",
                    self.name
                ));
            }
            let label = FlowLabel::parse(
                "stage label",
                implement.map_or("implement", |stage| stage.label.as_str()),
            )?;
            stages.push(RunStage {
                effort: self
                    .effort_override
                    .or_else(|| implement.and_then(|stage| stage.effort)),
                label,
                kind: RunStageKind::Agent(AgentStage::Implement {
                    prompt,
                    pr: PrOpening::Ready,
                }),
            });
        }
        for stage in rest {
            let kind = match &stage.kind {
                StageKind::Implement => unreachable!("validate_stages keeps implement first"),
                StageKind::ReviewSkill(skills) => {
                    RunStageKind::Agent(AgentStage::ReviewSkill(skills.clone()))
                }
                StageKind::Land => RunStageKind::Land,
            };
            stages.push(RunStage {
                effort: self.effort_override.or(stage.effort),
                label: FlowLabel::parse("stage label", &stage.label)?,
                kind,
            });
        }
        if stages.is_empty() {
            return Err(format!("flow {}: has no stages after implement", self.name));
        }
        validate_run_stages(&self.name, &stages, FlowKind::Ship)?;
        assert_ne!(stages.len(), 0);
        assert!(stages.len() <= STAGES_MAX);
        Ok(stages)
    }
}

fn validate_stages(flow_name: &str, stages: &[StageSpec]) -> Result<(), String> {
    assert_ne!(flow_name, "");
    if stages.is_empty() {
        return Err(format!("flow {flow_name}: must define at least one stage"));
    }
    if stages.len() > STAGES_MAX {
        return Err(format!(
            "flow {flow_name}: defines {} stages, exceeding limit of {STAGES_MAX}",
            stages.len()
        ));
    }
    assert_ne!(stages.len(), 0);
    assert!(stages.len() <= STAGES_MAX);
    for (index, stage) in stages.iter().enumerate() {
        validate_label("stage label", &stage.label)?;
        let last = index + 1 == stages.len();
        match &stage.kind {
            StageKind::Implement if index != 0 => {
                return Err(format!("flow {flow_name}: implement stage must come first"));
            }
            StageKind::Land if !last => {
                return Err(format!(
                    "flow {flow_name}: land stage may appear at most once and must be last"
                ));
            }
            StageKind::Implement | StageKind::ReviewSkill(_) | StageKind::Land => {}
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FlowKind {
    Ship,
    Review,
    ReviewFollowUp,
    ReviewFix,
}

#[must_use]
pub fn review_stages(skills: &ReviewSkills) -> Vec<RunStage> {
    review_stages_for(skills, true)
}

#[must_use]
pub fn review_stages_for(skills: &ReviewSkills, include_audits: bool) -> Vec<RunStage> {
    let mut stages = Vec::with_capacity(if include_audits { skills.len() + 1 } else { 1 });
    if include_audits {
        for skill in skills.iter() {
            let artifact = ReviewArtifact::new(skill.clone());
            let label = FlowLabel::parse("stage label", artifact.stage_label())
                .expect("valid skill name yields valid stage label");
            stages.push(RunStage {
                effort: None,
                label,
                kind: RunStageKind::Review(ReviewStage::Audit(artifact)),
            });
        }
    }
    stages.push(RunStage {
        effort: None,
        label: FlowLabel::parse("stage label", "triage").expect("built-in stage label"),
        kind: RunStageKind::Review(ReviewStage::Triage),
    });
    assert!(stages.len() <= STAGES_MAX);
    stages
}

#[must_use]
pub fn review_fix_stages() -> Vec<RunStage> {
    let label = FlowLabel::parse("stage label", "fix").expect("built-in stage label");
    vec![RunStage {
        effort: None,
        label,
        kind: RunStageKind::ReviewFix,
    }]
}

fn validate_run_stages(flow_name: &str, stages: &[RunStage], kind: FlowKind) -> Result<(), String> {
    assert_ne!(flow_name, "");
    if stages.is_empty() {
        return Err(format!("flow {flow_name}: runs no stage"));
    }
    if stages.len() > STAGES_MAX {
        return Err(format!(
            "flow {flow_name}: runs {} stages, exceeding limit of {STAGES_MAX}",
            stages.len()
        ));
    }
    assert_ne!(stages.len(), 0);
    assert!(stages.len() <= STAGES_MAX);
    let mut seen_audits: BTreeSet<SkillName> = BTreeSet::new();
    let mut saw_triage = false;
    let mut saw_fix = false;
    for (index, stage) in stages.iter().enumerate() {
        if kind != FlowKind::Ship && stage.effort.is_some() {
            return Err(format!("flow {flow_name}: only ship stages can set effort"));
        }
        let last = index + 1 == stages.len();
        match &stage.kind {
            RunStageKind::Review(_)
                if !matches!(kind, FlowKind::Review | FlowKind::ReviewFollowUp) =>
            {
                return Err(format!(
                    "flow {flow_name}: review stage requires a pull request review context"
                ));
            }
            RunStageKind::ReviewFix if kind != FlowKind::ReviewFix => {
                return Err(format!(
                    "flow {flow_name}: review fix stage requires a review fix context"
                ));
            }
            RunStageKind::Agent(_) | RunStageKind::Land if kind != FlowKind::Ship => {
                return Err(format!(
                    "flow {flow_name}: non-ship flow cannot run ship stage {:?}",
                    stage.label.as_str()
                ));
            }
            RunStageKind::Agent(AgentStage::Implement { .. }) if index != 0 => {
                return Err(format!("flow {flow_name}: implement stage must come first"));
            }
            RunStageKind::Agent(AgentStage::Implement {
                pr: PrOpening::Draft,
                ..
            }) if !stages
                .iter()
                .any(|stage| matches!(stage.kind, RunStageKind::Land)) =>
            {
                return Err(format!(
                    "flow {flow_name}: implement stage opens a draft pull request only when a land \
                     stage marks it ready"
                ));
            }
            RunStageKind::Land if !last => {
                return Err(format!(
                    "flow {flow_name}: land stage may appear at most once and must be last"
                ));
            }
            RunStageKind::Review(ReviewStage::Triage) if !last => {
                return Err(format!(
                    "flow {flow_name}: triage stage may appear at most once and must be last"
                ));
            }
            RunStageKind::Review(ReviewStage::Triage) => {
                saw_triage = true;
            }
            RunStageKind::Review(ReviewStage::Audit(artifact)) => {
                if !seen_audits.insert(artifact.skill().clone()) {
                    return Err(format!(
                        "flow {flow_name}: duplicate review audit skill {:?}",
                        artifact.skill_name()
                    ));
                }
            }
            RunStageKind::ReviewFix => {
                if saw_fix || stages.len() != 1 {
                    return Err(format!(
                        "flow {flow_name}: review fix flow must have exactly one fix stage"
                    ));
                }
                saw_fix = true;
            }
            RunStageKind::Agent(_) | RunStageKind::Land => {}
        }
    }
    if matches!(kind, FlowKind::Review | FlowKind::ReviewFollowUp) {
        if kind == FlowKind::Review && seen_audits.is_empty() {
            return Err(format!(
                "flow {flow_name}: pull request review flow must include at least one audit stage"
            ));
        }
        if seen_audits.len() > STAGE_SKILLS_MAX {
            return Err(format!(
                "flow {flow_name}: pull request review flow lists {} audit stages, exceeding {STAGE_SKILLS_MAX}",
                seen_audits.len()
            ));
        }
        if !saw_triage {
            return Err(format!(
                "flow {flow_name}: pull request review flow must end with a triage stage"
            ));
        }
    }
    if kind == FlowKind::ReviewFix && !saw_fix {
        return Err(format!(
            "flow {flow_name}: review fix flow must contain a fix stage"
        ));
    }
    Ok(())
}

fn validate_label(field: &str, value: &str) -> Result<(), String> {
    if value.trim().is_empty() {
        return Err(format!("{field} must not be empty"));
    }
    if value.trim() != value {
        return Err(format!("{field} must not start or end with whitespace"));
    }
    if value.len() > NAME_BYTES_MAX {
        return Err(format!("{field} exceeds {NAME_BYTES_MAX} bytes"));
    }
    if value.chars().any(char::is_control) {
        return Err(format!("{field} must not contain control characters"));
    }
    Ok(())
}

fn validate_prompt(prompt: &str) -> Result<(), String> {
    if prompt.trim().is_empty() {
        return Err("prompt must not be empty".to_owned());
    }
    if prompt.len() > PROMPT_BYTES_MAX {
        return Err(format!("prompt exceeds {PROMPT_BYTES_MAX} bytes"));
    }
    if prompt.as_bytes().contains(&0) {
        return Err("prompt must not contain NUL bytes".to_owned());
    }
    Ok(())
}

pub use crate::agent::Effort;

fn validate_efforts(harness: FlowHarness, stages: &[RunStage]) -> Result<(), String> {
    for stage in stages {
        if let Some(effort) = stage.effort {
            effort
                .validate(harness)
                .map_err(|why| format!("stage {}: {why}", stage.label))?;
        }
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<Effort>,
    pub label: String,
    pub kind: StageKind,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum StageKind {
    Implement,
    ReviewSkill(ReviewSkills),
    Land,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunStage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<Effort>,
    pub label: FlowLabel,
    pub kind: RunStageKind,
}

impl RunStage {
    #[must_use]
    pub fn skills(&self) -> Option<ReviewSkills> {
        match &self.kind {
            RunStageKind::Agent(AgentStage::ReviewSkill(skills)) => Some(skills.clone()),
            RunStageKind::Review(ReviewStage::Audit(artifact)) => {
                Some(ReviewSkills::single(artifact.skill().clone()))
            }
            RunStageKind::Agent(AgentStage::Implement { .. })
            | RunStageKind::Review(ReviewStage::Triage)
            | RunStageKind::ReviewFix
            | RunStageKind::Land => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RunStageKind {
    Agent(AgentStage),
    Review(ReviewStage),
    ReviewFix,
    Land,
}

impl RunStageKind {
    fn can_skip(&self) -> bool {
        matches!(self, Self::Agent(_) | Self::Review(ReviewStage::Audit(_)))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum AgentStage {
    Implement {
        prompt: ImplementPrompt,
        #[serde(default, skip_serializing_if = "PrOpening::is_ready")]
        pr: PrOpening,
    },
    ReviewSkill(ReviewSkills),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum PrOpening {
    #[default]
    Ready,
    Draft,
}

impl PrOpening {
    #[must_use]
    pub const fn is_ready(&self) -> bool {
        matches!(self, PrOpening::Ready)
    }

    fn for_run(asked: PrOpening, mode: FlowMode, stages: &[RunStage]) -> PrOpening {
        let lands = stages
            .iter()
            .any(|stage| matches!(stage.kind, RunStageKind::Land));
        match (asked, mode, lands) {
            (PrOpening::Draft, FlowMode::Unattended, true) => PrOpening::Draft,
            (PrOpening::Ready, _, _)
            | (PrOpening::Draft, FlowMode::Interactive, _)
            | (PrOpening::Draft, FlowMode::Unattended, false) => PrOpening::Ready,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReviewStage {
    Audit(ReviewArtifact),
    Triage,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum AuditOutcome {
    #[default]
    Pending,
    Produced,
    Skipped,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    try_from = "ReviewAuditOutcomesOnDisk",
    into = "ReviewAuditOutcomesOnDisk"
)]
pub struct ReviewAuditOutcomes {
    by_skill: BTreeMap<SkillName, AuditOutcome>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviewAuditOutcomesBySkillOnDisk {
    by_skill: BTreeMap<SkillName, AuditOutcome>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviewAuditOutcomesLegacyOnDisk {
    #[serde(default)]
    illegal_states: AuditOutcome,
    #[serde(default)]
    thermo_nuclear: AuditOutcome,
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum ReviewAuditOutcomesOnDisk {
    BySkill(ReviewAuditOutcomesBySkillOnDisk),
    Legacy(ReviewAuditOutcomesLegacyOnDisk),
}

impl TryFrom<ReviewAuditOutcomesOnDisk> for ReviewAuditOutcomes {
    type Error = String;

    fn try_from(disk: ReviewAuditOutcomesOnDisk) -> Result<ReviewAuditOutcomes, String> {
        match disk {
            ReviewAuditOutcomesOnDisk::BySkill(ReviewAuditOutcomesBySkillOnDisk {
                mut by_skill,
            }) => {
                if by_skill.len() > STAGE_SKILLS_MAX {
                    return Err(format!(
                        "review audit outcomes lists {} entries, exceeding {STAGE_SKILLS_MAX}",
                        by_skill.len()
                    ));
                }
                by_skill.retain(|_, outcome| *outcome != AuditOutcome::Pending);
                assert!(by_skill.len() <= STAGE_SKILLS_MAX);
                Ok(ReviewAuditOutcomes { by_skill })
            }
            ReviewAuditOutcomesOnDisk::Legacy(ReviewAuditOutcomesLegacyOnDisk {
                illegal_states,
                thermo_nuclear,
            }) => {
                let mut by_skill = BTreeMap::new();
                if illegal_states != AuditOutcome::Pending {
                    by_skill.insert(
                        SkillName::parse("make-illegal-states-unrepresentable")
                            .expect("built-in review skill name"),
                        illegal_states,
                    );
                }
                if thermo_nuclear != AuditOutcome::Pending {
                    by_skill.insert(
                        SkillName::parse("thermo-nuclear-review")
                            .expect("built-in review skill name"),
                        thermo_nuclear,
                    );
                }
                assert!(by_skill.len() <= STAGE_SKILLS_MAX);
                Ok(ReviewAuditOutcomes { by_skill })
            }
        }
    }
}

impl From<ReviewAuditOutcomes> for ReviewAuditOutcomesOnDisk {
    fn from(outcomes: ReviewAuditOutcomes) -> ReviewAuditOutcomesOnDisk {
        ReviewAuditOutcomesOnDisk::BySkill(ReviewAuditOutcomesBySkillOnDisk {
            by_skill: outcomes.by_skill,
        })
    }
}

impl ReviewAuditOutcomes {
    fn set(&mut self, artifact: &ReviewArtifact, outcome: AuditOutcome) {
        if outcome == AuditOutcome::Pending {
            self.by_skill.remove(artifact.skill());
        } else {
            self.by_skill.insert(artifact.skill().clone(), outcome);
        }
    }

    #[must_use]
    pub fn get(&self, artifact: &ReviewArtifact) -> AuditOutcome {
        self.by_skill
            .get(artifact.skill())
            .copied()
            .unwrap_or(AuditOutcome::Pending)
    }

    #[must_use]
    pub fn ordered_for(&self, stages: &[RunStage]) -> Vec<(ReviewArtifact, AuditOutcome)> {
        stages
            .iter()
            .filter_map(|stage| match &stage.kind {
                RunStageKind::Review(ReviewStage::Audit(artifact)) => {
                    Some((artifact.clone(), self.get(artifact)))
                }
                _ => None,
            })
            .collect()
    }
}

mod git_oid_opt {
    use lune_protocol::git::GitOid;
    use serde::{Deserialize, Deserializer, Serializer};

    #[expect(clippy::ref_option, reason = "serde with requires &Option<T>")]
    pub fn serialize<S>(oid: &Option<GitOid>, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match oid {
            Some(oid) => serializer.serialize_some(oid.as_str()),
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Option<GitOid>, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = Option::<String>::deserialize(deserializer)?;
        raw.map(|value| GitOid::parse(&value).map_err(serde::de::Error::custom))
            .transpose()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "ReviewContextOnDisk", into = "ReviewContextOnDisk")]
pub struct ReviewContext {
    pr: GitHubPullPage,
    head_sha: GitOid,
    since_head_sha: Option<GitOid>,
    mode: ReviewMode,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviewContextOnDisk {
    pr: String,
    #[serde(with = "git_oid")]
    head_sha: GitOid,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "git_oid_opt")]
    since_head_sha: Option<GitOid>,
    #[serde(default, skip_serializing_if = "is_others_review_mode")]
    mode: ReviewMode,
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde skip_serializing_if passes by reference"
)]
fn is_others_review_mode(mode: &ReviewMode) -> bool {
    mode.is_others_pr()
}

impl TryFrom<ReviewContextOnDisk> for ReviewContext {
    type Error = String;

    fn try_from(raw: ReviewContextOnDisk) -> Result<ReviewContext, String> {
        let pr = GitHubPullPage::parse(&raw.pr)?;
        Ok(ReviewContext {
            pr,
            head_sha: raw.head_sha,
            since_head_sha: raw.since_head_sha,
            mode: raw.mode,
        })
    }
}

impl From<ReviewContext> for ReviewContextOnDisk {
    fn from(ctx: ReviewContext) -> ReviewContextOnDisk {
        ReviewContextOnDisk {
            pr: ctx.pr.url().to_owned(),
            head_sha: ctx.head_sha,
            since_head_sha: ctx.since_head_sha,
            mode: ctx.mode,
        }
    }
}

impl ReviewContext {
    #[must_use]
    pub fn new(pr: GitHubPullPage, head_sha: GitOid) -> ReviewContext {
        ReviewContext {
            pr,
            head_sha,
            since_head_sha: None,
            mode: ReviewMode::OthersPr,
        }
    }

    #[must_use]
    pub fn with_mode(pr: GitHubPullPage, head_sha: GitOid, mode: ReviewMode) -> ReviewContext {
        ReviewContext {
            pr,
            head_sha,
            since_head_sha: None,
            mode,
        }
    }

    #[must_use]
    pub fn follow_up(
        pr: GitHubPullPage,
        head_sha: GitOid,
        since_head_sha: GitOid,
        mode: ReviewMode,
    ) -> ReviewContext {
        ReviewContext {
            pr,
            head_sha,
            since_head_sha: Some(since_head_sha),
            mode,
        }
    }

    #[must_use]
    pub fn pr(&self) -> &GitHubPullPage {
        &self.pr
    }

    #[must_use]
    pub fn head_sha(&self) -> &GitOid {
        &self.head_sha
    }

    #[must_use]
    pub fn since_head_sha(&self) -> Option<&GitOid> {
        self.since_head_sha.as_ref()
    }

    #[must_use]
    pub const fn is_follow_up(&self) -> bool {
        self.since_head_sha.is_some()
    }

    #[must_use]
    pub fn has_new_commits(&self) -> bool {
        self.since_head_sha
            .as_ref()
            .is_none_or(|prev| *prev != self.head_sha)
    }

    #[must_use]
    pub const fn mode(&self) -> ReviewMode {
        self.mode
    }

    #[must_use]
    pub(crate) fn dedup_key(&self) -> (String, u32, String) {
        (
            self.pr.repository_key(),
            self.pr.number().get().get(),
            self.head_sha.as_str().to_owned(),
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "ReviewFixContextOnDisk", into = "ReviewFixContextOnDisk")]
pub struct ReviewFixContext {
    pr: GitHubPullPage,
    reviewed_head_sha: GitOid,
    finding_ids: Vec<FindingId>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviewFixContextOnDisk {
    pr: String,
    #[serde(with = "git_oid")]
    reviewed_head_sha: GitOid,
    finding_ids: Vec<FindingId>,
}

impl TryFrom<ReviewFixContextOnDisk> for ReviewFixContext {
    type Error = String;

    fn try_from(raw: ReviewFixContextOnDisk) -> Result<ReviewFixContext, String> {
        let pr = GitHubPullPage::parse(&raw.pr)?;
        ReviewFixContext::new(pr, raw.reviewed_head_sha, raw.finding_ids)
    }
}

impl From<ReviewFixContext> for ReviewFixContextOnDisk {
    fn from(ctx: ReviewFixContext) -> ReviewFixContextOnDisk {
        ReviewFixContextOnDisk {
            pr: ctx.pr.url().to_owned(),
            reviewed_head_sha: ctx.reviewed_head_sha,
            finding_ids: ctx.finding_ids,
        }
    }
}

impl ReviewFixContext {
    pub fn new(
        pr: GitHubPullPage,
        reviewed_head_sha: GitOid,
        finding_ids: Vec<FindingId>,
    ) -> Result<ReviewFixContext, String> {
        if finding_ids.is_empty() {
            return Err("pick at least one finding before starting fixes".to_owned());
        }
        if finding_ids.len() > FINDINGS_MAX {
            return Err(format!(
                "review fix lists {} findings, exceeding limit of {FINDINGS_MAX}",
                finding_ids.len()
            ));
        }
        let mut seen = BTreeSet::new();
        for id in &finding_ids {
            if !seen.insert(id.as_str()) {
                return Err(format!(
                    "review fix contains duplicate finding id {:?}",
                    id.as_str()
                ));
            }
        }
        assert_ne!(finding_ids.len(), 0);
        assert!(finding_ids.len() <= FINDINGS_MAX);
        Ok(ReviewFixContext {
            pr,
            reviewed_head_sha,
            finding_ids,
        })
    }

    #[must_use]
    pub fn pr(&self) -> &GitHubPullPage {
        &self.pr
    }

    #[must_use]
    pub fn reviewed_head_sha(&self) -> &GitOid {
        &self.reviewed_head_sha
    }

    #[must_use]
    pub fn finding_ids(&self) -> &[FindingId] {
        &self.finding_ids
    }

    #[must_use]
    pub(crate) fn dedup_key(&self) -> (String, u32, String) {
        (
            self.pr.repository_key(),
            self.pr.number().get().get(),
            self.reviewed_head_sha.as_str().to_owned(),
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewRun {
    context: ReviewContext,
    #[serde(default)]
    outcomes: ReviewAuditOutcomes,
}

impl ReviewRun {
    #[must_use]
    fn new(context: ReviewContext) -> ReviewRun {
        ReviewRun {
            context,
            outcomes: ReviewAuditOutcomes::default(),
        }
    }

    #[must_use]
    pub fn context(&self) -> &ReviewContext {
        &self.context
    }

    #[must_use]
    pub fn outcomes(&self) -> &ReviewAuditOutcomes {
        &self.outcomes
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UnattendedStage {
    Ship(AgentStage),
    Review {
        review: ReviewContext,
        stage: ReviewStage,
        audits: Vec<(ReviewArtifact, AuditOutcome)>,
    },
    ReviewFix(ReviewFixContext),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FlowMode {
    Interactive,
    Unattended,
}

impl FlowMode {
    #[must_use]
    pub const fn to_api(self) -> api::FlowMode {
        match self {
            FlowMode::Interactive => api::FlowMode::Interactive,
            FlowMode::Unattended => api::FlowMode::Unattended,
        }
    }

    pub fn of_api(raw: i32) -> Result<FlowMode, String> {
        match api::FlowMode::try_from(raw) {
            Ok(api::FlowMode::Interactive) => Ok(FlowMode::Interactive),
            Ok(api::FlowMode::Unattended) => Ok(FlowMode::Unattended),
            Ok(api::FlowMode::Unspecified) | Err(_) => Err(format!(
                "flow mode {raw} is neither interactive nor unattended"
            )),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct HoldReason(String);

impl HoldReason {
    pub fn parse(raw: &str) -> Result<HoldReason, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("hold reason must not be empty".to_owned());
        }
        if trimmed.len() > HOLD_REASON_BYTES_MAX {
            return Err(format!("hold reason exceeds {HOLD_REASON_BYTES_MAX} bytes"));
        }
        if trimmed.chars().any(char::is_control) {
            return Err("hold reason must not contain control characters".to_owned());
        }
        Ok(HoldReason(trimmed.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for HoldReason {
    type Error = String;

    fn try_from(raw: String) -> Result<HoldReason, String> {
        HoldReason::parse(&raw)
    }
}

impl From<HoldReason> for String {
    fn from(reason: HoldReason) -> String {
        reason.0
    }
}

impl fmt::Display for HoldReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum LandAfter {
    PullRequest {
        #[serde(with = "pull_page")]
        pr: PullPage,
    },
    Worktree {
        #[serde(with = "worktree_id")]
        worktree: WorktreeId,
        label: FlowLabel,
    },
}

impl LandAfter {
    #[must_use]
    pub fn describe(&self) -> String {
        match self {
            LandAfter::PullRequest { pr } => pr.url().to_owned(),
            LandAfter::Worktree { label, .. } => label.as_str().to_owned(),
        }
    }

    #[must_use]
    pub fn waiting_detail(&self) -> String {
        match self {
            LandAfter::PullRequest { pr } => format!("waiting for {} to merge", pr.url()),
            LandAfter::Worktree { label, .. } => format!("waiting for {label} to land"),
        }
    }

    #[must_use]
    pub fn matches_pr(&self, page: &PullPage) -> bool {
        match self {
            LandAfter::PullRequest { pr } => same_pull(pr, page),
            LandAfter::Worktree { .. } => false,
        }
    }

    #[must_use]
    pub fn released_detail(&self) -> String {
        match self {
            LandAfter::PullRequest { pr } => format!("{} merged", pr.url()),
            LandAfter::Worktree { label, .. } => format!("{label} landed"),
        }
    }

    #[must_use]
    pub fn waiting_slot_detail(&self) -> String {
        match self {
            LandAfter::PullRequest { pr } => {
                format!("{} merged; waiting for a free slot", pr.url())
            }
            LandAfter::Worktree { label, .. } => format!("{label} landed; waiting for a free slot"),
        }
    }

    #[must_use]
    pub const fn worktree(&self) -> Option<WorktreeId> {
        match self {
            LandAfter::Worktree { worktree, .. } => Some(*worktree),
            LandAfter::PullRequest { .. } => None,
        }
    }

    #[must_use]
    pub const fn pr(&self) -> Option<&PullPage> {
        match self {
            LandAfter::PullRequest { pr } => Some(pr),
            LandAfter::Worktree { .. } => None,
        }
    }
}

#[must_use]
fn same_pull(left: &PullPage, right: &PullPage) -> bool {
    left.same_repository(right) && left.number() == right.number()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum HeldLand {
    Manual {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<HoldReason>,
    },
    After(LandAfter),
    WaitingSlot(LandAfter),
}

impl HeldLand {
    #[must_use]
    pub fn detail(&self) -> String {
        match self {
            HeldLand::Manual { reason: Some(why) } => why.as_str().to_owned(),
            HeldLand::Manual { reason: None } => HELD_MANUAL_DEFAULT_DETAIL.to_owned(),
            HeldLand::After(after) => after.waiting_detail(),
            HeldLand::WaitingSlot(after) => after.waiting_slot_detail(),
        }
    }

    #[must_use]
    pub const fn after(&self) -> Option<&LandAfter> {
        match self {
            HeldLand::After(after) => Some(after),
            HeldLand::Manual { .. } | HeldLand::WaitingSlot(_) => None,
        }
    }

    #[must_use]
    pub const fn waiting_slot(&self) -> Option<&LandAfter> {
        match self {
            HeldLand::WaitingSlot(after) => Some(after),
            HeldLand::Manual { .. } | HeldLand::After(_) => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LandHold {
    Manual { reason: Option<HoldReason> },
    After(LandAfter),
}

impl LandHold {
    #[must_use]
    pub const fn after_target(&self) -> Option<&LandAfter> {
        match self {
            LandHold::After(after) => Some(after),
            LandHold::Manual { .. } => None,
        }
    }

    #[must_use]
    pub fn describe_for_start(&self) -> String {
        match self {
            LandHold::Manual { reason: Some(why) } => {
                format!("held before land ({})", why.as_str())
            }
            LandHold::Manual { reason: None } => "held before land".to_owned(),
            LandHold::After(after) => format!("held before land until {}", after.describe()),
        }
    }

    fn into_pending(self) -> PendingLandHold {
        match self {
            LandHold::Manual { reason } => PendingLandHold::Manual { reason },
            LandHold::After(after) => PendingLandHold::After(after),
        }
    }
}

#[must_use]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LandHoldChange {
    Kept(Vec<FlowEffect>),
    Releases,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
enum PendingLandHold {
    Manual {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<HoldReason>,
    },
    After(LandAfter),
    AfterFailed {
        why: HoldReason,
    },
}

impl PendingLandHold {
    const fn after_target(&self) -> Option<&LandAfter> {
        match self {
            PendingLandHold::After(after) => Some(after),
            PendingLandHold::Manual { .. } | PendingLandHold::AfterFailed { .. } => None,
        }
    }

    #[must_use]
    fn detail(&self) -> String {
        match self {
            PendingLandHold::Manual { reason: Some(why) }
            | PendingLandHold::AfterFailed { why } => why.as_str().to_owned(),
            PendingLandHold::Manual { reason: None } => PENDING_MANUAL_DEFAULT_DETAIL.to_owned(),
            PendingLandHold::After(after) => after.waiting_detail(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StartLandHold {
    Manual(Option<HoldReason>),
    AfterPr(PullPage),
    AfterPrNumber(NonZeroU32),
    AfterWorktree(WorktreeId),
}

#[expect(
    clippy::too_many_arguments,
    reason = "maps all CLI start options onto one StartFlowRequest"
)]
#[must_use]
pub fn start_request(
    worktree: WorktreeId,
    mode: FlowMode,
    harness: FlowHarness,
    flow_name: Option<String>,
    prompt: Option<String>,
    review_skills: &ShipReviewSkills,
    effort: Option<Effort>,
    land_hold: Option<&StartLandHold>,
) -> api::StartFlowRequest {
    use api::start_flow_request::{Entry, HeldStart, ImplementWithEffort, ManualHold, held_start};
    let entry = match land_hold {
        None => match (prompt, effort) {
            (Some(prompt), None) => Entry::ImplementPrompt(prompt),
            (None, None) => Entry::PullRequest(()),
            (Some(prompt), Some(level)) => Entry::ImplementWithEffort(ImplementWithEffort {
                prompt,
                effort: level.as_str().to_owned(),
            }),
            (None, Some(level)) => Entry::PullRequestWithEffort(level.as_str().to_owned()),
        },
        Some(hold) => {
            let hold = match hold {
                StartLandHold::Manual(reason) => held_start::Hold::Manual(ManualHold {
                    reason: reason.as_ref().map(|why| why.as_str().to_owned()),
                }),
                StartLandHold::AfterPr(pr) => held_start::Hold::AfterPrUrl(pr.url().to_owned()),
                StartLandHold::AfterPrNumber(number) => {
                    held_start::Hold::AfterPrNumber(number.get())
                }
                StartLandHold::AfterWorktree(after_wt) => {
                    held_start::Hold::AfterWorktree(after_wt.get())
                }
            };
            Entry::HeldStart(HeldStart {
                implement_prompt: prompt,
                effort: effort.map(|level| level.as_str().to_owned()),
                hold: Some(hold),
            })
        }
    };
    api::StartFlowRequest {
        on: None,
        worktree: worktree.get(),
        flow_name,
        mode: mode.to_api().into(),
        harness: harness.harness().to_api().into(),
        entry: Some(entry),
        review_skills: review_skills.to_api(),
    }
}

#[must_use]
pub fn set_hold_request(
    worktree: WorktreeId,
    land_hold: Option<&StartLandHold>,
) -> api::SetFlowHoldRequest {
    use api::set_flow_hold_request::{Hold, ManualHold};
    let hold = match land_hold {
        None => Hold::Clear(()),
        Some(StartLandHold::Manual(reason)) => Hold::Manual(ManualHold {
            reason: reason.as_ref().map(|why| why.as_str().to_owned()),
        }),
        Some(StartLandHold::AfterPr(pr)) => Hold::AfterPrUrl(pr.url().to_owned()),
        Some(StartLandHold::AfterPrNumber(number)) => Hold::AfterPrNumber(number.get()),
        Some(StartLandHold::AfterWorktree(after_wt)) => Hold::AfterWorktree(after_wt.get()),
    };
    api::SetFlowHoldRequest {
        on: None,
        worktree: worktree.get(),
        hold: Some(hold),
    }
}

#[must_use]
pub fn start_review_request(
    worktree: WorktreeId,
    harness: FlowHarness,
    pr: &GitHubPullPage,
    expected_head_sha: Option<&GitOid>,
    review_skills: Option<&ReviewSkills>,
) -> api::StartReviewFlowRequest {
    api::StartReviewFlowRequest {
        on: None,
        worktree: worktree.get(),
        harness: harness.harness().to_api().into(),
        pr_url: pr.url().to_owned(),
        expected_head_sha: expected_head_sha.map(|oid| oid.as_str().to_owned()),
        review_skills: review_skills.map(|skills| api::ReviewSkillSelection {
            skills: skills.to_api(),
        }),
        since_head_sha: None,
    }
}

#[must_use]
pub fn start_review_fix_request(
    worktree: WorktreeId,
    harness: FlowHarness,
    fix: &ReviewFixContext,
) -> api::StartReviewFixFlowRequest {
    api::StartReviewFixFlowRequest {
        on: None,
        worktree: worktree.get(),
        harness: harness.harness().to_api().into(),
        pr_url: fix.pr().url().to_owned(),
        reviewed_head_sha: fix.reviewed_head_sha().as_str().to_owned(),
        finding_ids: fix
            .finding_ids()
            .iter()
            .map(|id| id.as_str().to_owned())
            .collect(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum InteractiveLandPolicy {
    #[serde(rename = "StopReadyToMerge")]
    StopWithPrOpen,
    CheckThenConfirmMerge,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FlowEntry {
    Implement {
        prompt: String,
        #[serde(default)]
        pr: PrOpening,
    },
    PullRequest,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FlowControl {
    Advance,
    AutoRest,
    Pause,
    Resume,
    RetryStep,
    SkipStep,
    TakeOver,
    DismissNotice,
    Abort,
}

impl FlowControl {
    pub const ALL: [FlowControl; 9] = [
        FlowControl::Advance,
        FlowControl::AutoRest,
        FlowControl::Pause,
        FlowControl::Resume,
        FlowControl::RetryStep,
        FlowControl::SkipStep,
        FlowControl::TakeOver,
        FlowControl::DismissNotice,
        FlowControl::Abort,
    ];

    #[must_use]
    pub const fn to_api(self) -> api::FlowControl {
        match self {
            FlowControl::Advance => api::FlowControl::Advance,
            FlowControl::AutoRest => api::FlowControl::AutoRest,
            FlowControl::Pause => api::FlowControl::Pause,
            FlowControl::Resume => api::FlowControl::Resume,
            FlowControl::RetryStep => api::FlowControl::RetryStep,
            FlowControl::SkipStep => api::FlowControl::SkipStep,
            FlowControl::TakeOver => api::FlowControl::TakeOver,
            FlowControl::DismissNotice => api::FlowControl::DismissNotice,
            FlowControl::Abort => api::FlowControl::Abort,
        }
    }

    pub fn of_api(raw: i32) -> Result<FlowControl, String> {
        match api::FlowControl::try_from(raw) {
            Ok(api::FlowControl::Advance) => Ok(FlowControl::Advance),
            Ok(api::FlowControl::AutoRest) => Ok(FlowControl::AutoRest),
            Ok(api::FlowControl::Pause) => Ok(FlowControl::Pause),
            Ok(api::FlowControl::Resume) => Ok(FlowControl::Resume),
            Ok(api::FlowControl::RetryStep) => Ok(FlowControl::RetryStep),
            Ok(api::FlowControl::SkipStep) => Ok(FlowControl::SkipStep),
            Ok(api::FlowControl::TakeOver) => Ok(FlowControl::TakeOver),
            Ok(api::FlowControl::DismissNotice) => Ok(FlowControl::DismissNotice),
            Ok(api::FlowControl::Abort) => Ok(FlowControl::Abort),
            Ok(api::FlowControl::Unspecified) | Err(_) => {
                Err(format!("flow control {raw} is not one lune knows"))
            }
        }
    }

    #[must_use]
    pub const fn awaits_idle(self) -> bool {
        match self {
            FlowControl::Advance
            | FlowControl::AutoRest
            | FlowControl::Resume
            | FlowControl::RetryStep
            | FlowControl::SkipStep
            | FlowControl::TakeOver => true,
            FlowControl::Pause | FlowControl::DismissNotice | FlowControl::Abort => false,
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            FlowControl::Advance => "Advance",
            FlowControl::AutoRest => "Auto the rest",
            FlowControl::Pause => "Pause",
            FlowControl::Resume => "Resume",
            FlowControl::RetryStep => "Retry step",
            FlowControl::SkipStep => "Skip step",
            FlowControl::TakeOver => "Take over",
            FlowControl::DismissNotice => "Dismiss notice",
            FlowControl::Abort => "Abort",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TerminalExit {
    Code(i32),
    Signal(i32),
    Unknown,
}

impl TerminalExit {
    #[must_use]
    pub const fn is_success(self) -> bool {
        matches!(self, TerminalExit::Code(0))
    }
}

impl fmt::Display for TerminalExit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TerminalExit::Code(code) => write!(f, "exit code {code}"),
            TerminalExit::Signal(signal) => write!(f, "signal {signal}"),
            TerminalExit::Unknown => f.write_str("unknown exit"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepFailure {
    TimedOut { limit_secs: NonZeroU64 },
    Idle { limit_secs: NonZeroU64 },
    Auth(StepSaid),
    TrustPrompt(StepSaid),
    Said(StepSaid),
    Reported(StepSaid),
}

impl StepFailure {
    #[must_use]
    pub fn auth(why: impl AsRef<str>) -> StepFailure {
        StepFailure::Auth(StepSaid::folded(why.as_ref()))
    }

    #[must_use]
    pub fn trust_prompt(why: impl AsRef<str>) -> StepFailure {
        StepFailure::TrustPrompt(StepSaid::folded(why.as_ref()))
    }

    #[must_use]
    pub fn said(why: impl AsRef<str>) -> StepFailure {
        StepFailure::Said(StepSaid::folded(why.as_ref()))
    }

    pub fn reported(why: impl AsRef<str>) -> Result<StepFailure, String> {
        StepSaid::parse(why.as_ref()).map(StepFailure::Reported)
    }

    #[must_use]
    pub const fn is_timeout(&self) -> bool {
        matches!(
            self,
            StepFailure::TimedOut { .. } | StepFailure::Idle { .. }
        )
    }

    #[must_use]
    pub const fn is_auth(&self) -> bool {
        matches!(self, StepFailure::Auth(_))
    }

    #[must_use]
    pub const fn is_trust_prompt(&self) -> bool {
        matches!(self, StepFailure::TrustPrompt(_))
    }

    #[must_use]
    pub fn is_agent_quota(&self) -> bool {
        matches!(self, StepFailure::Said(why) if names_an_agent_quota(why.as_str()))
    }

    #[must_use]
    pub fn encoded(&self) -> String {
        let encoded = serde_json::to_string(self).expect("a step failure encodes as JSON");
        assert!(
            encoded.len() <= STEP_FAILURE_BYTES_MAX,
            "a step failure fits the file luned reads"
        );
        assert_eq!(
            StepFailure::decode(&encoded).as_ref(),
            Ok(self),
            "luned reads back the step failure lune _step leaves"
        );
        encoded
    }

    pub fn decode(raw: &str) -> Result<StepFailure, String> {
        if raw.len() > STEP_FAILURE_BYTES_MAX {
            return Err(format!("exceeds {STEP_FAILURE_BYTES_MAX} bytes"));
        }
        serde_json::from_str(raw.trim()).map_err(|error| error.to_string())
    }

    #[must_use]
    pub fn of_step(&self, step: &str) -> String {
        assert!(!step.is_empty(), "a failure names the step it ended");
        match self {
            StepFailure::TimedOut { limit_secs } => {
                format!("{step} ran past its {} limit", spoken_span(*limit_secs))
            }
            StepFailure::Idle { limit_secs } => {
                format!(
                    "{step} was idle past its {} limit",
                    spoken_span(*limit_secs)
                )
            }
            StepFailure::Auth(why) => format!("{step} failed to authenticate: {}", why.as_str()),
            StepFailure::TrustPrompt(why) => {
                format!("{step} stopped at a trust prompt: {}", why.as_str())
            }
            StepFailure::Said(why) => format!("{step} failed: {}", why.as_str()),
            StepFailure::Reported(why) => format!("{step} reported: {}", why.as_str()),
        }
    }
}

impl fmt::Display for StepFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StepFailure::TimedOut { limit_secs } => {
                write!(
                    f,
                    "the step ran past its {} limit",
                    spoken_span(*limit_secs)
                )
            }
            StepFailure::Idle { limit_secs } => {
                write!(
                    f,
                    "the step was idle past its {} limit",
                    spoken_span(*limit_secs)
                )
            }
            StepFailure::Auth(why)
            | StepFailure::TrustPrompt(why)
            | StepFailure::Said(why)
            | StepFailure::Reported(why) => f.write_str(why.as_str()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct StepSaid(String);

impl StepSaid {
    pub fn parse(raw: &str) -> Result<StepSaid, String> {
        if raw.trim().is_empty() {
            return Err("says nothing".to_owned());
        }
        Ok(StepSaid::folded(raw))
    }

    #[must_use]
    pub fn folded(why: &str) -> StepSaid {
        let words: Vec<&str> = why.split_whitespace().collect();
        let joined: String = words
            .join(" ")
            .chars()
            .map(|c| if c.is_control() { '\u{FFFD}' } else { c })
            .collect();
        let said = if joined.is_empty() {
            STEP_SAID_NOTHING.to_owned()
        } else {
            clamp_bytes(&joined, STEP_SAID_BYTES_MAX)
        };
        assert_ne!(said, "");
        assert!(said.len() <= STEP_SAID_BYTES_MAX);
        StepSaid(said)
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for StepSaid {
    type Error = String;

    fn try_from(raw: String) -> Result<StepSaid, String> {
        StepSaid::parse(&raw)
    }
}

impl From<StepSaid> for String {
    fn from(said: StepSaid) -> String {
        said.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StepReport {
    reported: StepSaid,
}

impl StepReport {
    #[must_use]
    pub const fn new(reported: StepSaid) -> StepReport {
        StepReport { reported }
    }

    #[must_use]
    pub fn as_said(&self) -> &StepSaid {
        &self.reported
    }

    #[must_use]
    pub fn into_said(self) -> StepSaid {
        self.reported
    }

    #[must_use]
    pub fn encoded(&self) -> String {
        let encoded = serde_json::to_string(self).expect("a step report encodes as JSON");
        assert!(
            encoded.len() <= STEP_FAILURE_BYTES_MAX,
            "a step report fits the file luned writes"
        );
        assert_eq!(
            StepReport::decode(&encoded).as_ref(),
            Ok(self),
            "lune _step reads back the step report luned writes"
        );
        encoded
    }

    pub fn decode(raw: &str) -> Result<StepReport, String> {
        if raw.len() > STEP_FAILURE_BYTES_MAX {
            return Err(format!("exceeds {STEP_FAILURE_BYTES_MAX} bytes"));
        }
        serde_json::from_str(raw.trim()).map_err(|error| error.to_string())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StepStamp(String);

impl StepStamp {
    #[must_use]
    pub fn for_step(pid: u32, worktree: WorktreeId, opened: u64) -> StepStamp {
        let raw = format!("{pid}-{}-{opened}", worktree.get());
        assert!(raw.len() <= STEP_STAMP_BYTES_MAX);
        StepStamp(raw)
    }

    pub fn parse(raw: &str) -> Result<StepStamp, String> {
        if raw.is_empty() {
            return Err("step stamp must not be empty".to_owned());
        }
        if raw.len() > STEP_STAMP_BYTES_MAX {
            return Err(format!("step stamp exceeds {STEP_STAMP_BYTES_MAX} bytes"));
        }
        let mut parts = raw.split('-');
        let (Some(pid), Some(worktree), Some(opened), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(format!("step stamp {raw:?} is malformed"));
        };
        let valid_digits =
            |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
        if !valid_digits(pid) || !valid_digits(worktree) || !valid_digits(opened) {
            return Err(format!("step stamp {raw:?} is malformed"));
        }
        pid.parse::<u32>()
            .map_err(|_| format!("step stamp {raw:?} has invalid pid"))?;
        let worktree = worktree
            .parse::<u64>()
            .ok()
            .and_then(WorktreeId::of)
            .ok_or_else(|| format!("step stamp {raw:?} has invalid worktree"))?;
        let _ = worktree;
        opened
            .parse::<u64>()
            .map_err(|_| format!("step stamp {raw:?} has invalid counter"))?;
        Ok(StepStamp(raw.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for StepStamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StepFiles {
    pub prompt: PathBuf,
    pub session_out: PathBuf,
    pub failure_out: PathBuf,
    pub report_file: PathBuf,
    pub stop: PathBuf,
    pub output: PathBuf,
    pub exit: PathBuf,
    pub text_out: Option<PathBuf>,
}

impl StepFiles {
    #[must_use]
    pub fn in_run_dir(run_dir: &Path, stamp: &StepStamp, capture_text: bool) -> StepFiles {
        assert!(
            !run_dir.as_os_str().is_empty(),
            "step run directory is non-empty"
        );
        StepFiles {
            prompt: run_dir.join(format!("prompt-{stamp}.txt")),
            session_out: run_dir.join(format!("session-{stamp}.id")),
            failure_out: run_dir.join(format!("failure-{stamp}.json")),
            report_file: run_dir.join(format!("report-{stamp}.json")),
            stop: run_dir.join(format!("stop-{stamp}")),
            output: run_dir.join(format!("output-{stamp}.txt")),
            exit: run_dir.join(format!("exit-{stamp}.json")),
            text_out: capture_text.then(|| run_dir.join(format!("text-{stamp}.md"))),
        }
    }

    #[must_use]
    pub fn transient(&self) -> Vec<PathBuf> {
        let mut files = Vec::with_capacity(STEP_FILES_TRANSIENT_MAX);
        files.push(self.prompt.clone());
        files.push(self.session_out.clone());
        files.push(self.failure_out.clone());
        files.push(self.report_file.clone());
        files.push(self.output.clone());
        files.push(self.exit.clone());
        if let Some(text_out) = &self.text_out {
            files.push(text_out.clone());
        }
        if self.text_out.is_some() {
            assert_eq!(files.len(), STEP_FILES_TRANSIENT_MAX);
        } else {
            assert_eq!(files.len(), STEP_FILES_TRANSIENT_MAX - 1);
        }
        files
    }
}

#[must_use]
pub fn spoken_span(secs: NonZeroU64) -> String {
    let secs = secs.get();
    let parts = [(secs / 3600, "h"), (secs / 60 % 60, "m"), (secs % 60, "s")];
    let mut spoken = String::new();
    for (count, unit) in parts {
        if count > 0 {
            spoken.push_str(&count.to_string());
            spoken.push_str(unit);
        }
    }
    assert_ne!(spoken, "");
    spoken
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PrState {
    Open,
    Draft,
    Merged,
    Closed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Mergeable {
    Mergeable,
    Conflicting,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MergeStateStatus {
    Clean,
    HasHooks,
    Blocked(Blocker),
    Behind,
    Dirty,
    Unstable,
    Draft,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Blocker {
    ReviewRequired,
    ChangesRequested,
    Unsaid,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrSnapshot {
    pub location: CheckoutLocation,
    pub url: PullPage,
    pub state: PrState,
    pub head_oid: GitOid,
    pub base_name: String,
    pub mergeable: Mergeable,
    pub merge_state: MergeStateStatus,
    pub checks: Option<Checks>,
}

impl PrSnapshot {
    fn matches_checkout(&self, checkout: &LandingCheckout) -> bool {
        self.location == checkout.location && self.head_oid == checkout.head
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StageGatePass {
    Clean,
    DraftPullRequest(PullPage),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StageGateFailure {
    DirtyTree,
    NoOpenPr,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FixChecksGateFailure {
    DirtyTree,
    HeadUnchanged,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FetchedChecks {
    Fixable { prompt: Said },
    NeverStarted { detail: Said },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FixedChecks {
    Committed { new_head: GitOid },
    OnGitHub,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RebaseOutcome {
    Already,
    Clean {
        new_head: GitOid,
    },
    Stopped {
        onto: String,
        prompt: String,
    },
    Diverged {
        local_head: GitOid,
        remote_head: GitOid,
    },
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MergeOutcome {
    Merged,
    BaseUpdatedRace,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubmittedMerge {
    #[serde(with = "pull_page")]
    pub pr: PullPage,
    #[serde(with = "git_oid")]
    pub head: GitOid,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckoutLocation {
    #[serde(with = "checkout_folder")]
    pub folder: Dir,
    pub common_dir: OsDir,
    pub branch: ShortBranch,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LandingCheckout {
    pub location: CheckoutLocation,
    #[serde(with = "git_oid")]
    pub head: GitOid,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MergedCleanup {
    Confirm {
        checkout: LandingCheckout,
        submitted: SubmittedMerge,
    },
    Remove(LandingCheckout),
    DeleteBranch(LandingCheckout),
    CloseRow(#[serde(with = "checkout_folder")] Dir),
}

impl MergedCleanup {
    #[must_use]
    pub fn folder(&self) -> &Dir {
        match self {
            Self::Confirm { checkout, .. }
            | Self::Remove(checkout)
            | Self::DeleteBranch(checkout) => &checkout.location.folder,
            Self::CloseRow(folder) => folder,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BatchStackOutcome {
    Stacked {
        stack_head: GitOid,
        leader_checkout: LandingCheckout,
        included: Vec<(StackedMember, LandingCheckout)>,
        excluded: Vec<WorktreeId>,
    },
    LeaderConflict,
    SoloFallback,
    Failed(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
pub enum LateView {
    HeldByPause,
    Unheld,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteHeadOutcome {
    MatchesLocal,
    Adopted { new_head: GitOid },
    Diverged { remote_head: GitOid },
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FlowEvent {
    ViewOpened {
        view: ViewId,
    },
    ViewOpenFailed {
        why: String,
    },
    StepAuthFailed {
        why: StepSaid,
    },
    TrustPromptDetected {
        view: ViewId,
        why: StepSaid,
    },
    SessionCaptured {
        view: ViewId,
        session_id: String,
    },
    TerminalExited {
        view: ViewId,
        exit: TerminalExit,
        failure: Option<StepFailure>,
    },
    StagePostConditionsChecked(Result<StageGatePass, StageGateFailure>),
    PushFinished {
        result: Result<LandingCheckout, String>,
        now_secs: u64,
    },
    LeasePushFinished {
        result: Result<LandingCheckout, String>,
        now_secs: u64,
    },
    RemoteHeadReconciled {
        outcome: RemoteHeadOutcome,
        now_secs: u64,
    },
    PrSnapshot {
        snapshot: PrSnapshot,
        now_secs: u64,
    },
    RebaseFinished(RebaseOutcome),
    RebasePostConditionsChecked(Result<GitOid, String>),
    BatchStacked {
        outcome: BatchStackOutcome,
        now_secs: u64,
    },
    ChecksFetched(Result<FetchedChecks, String>),
    FixChecksPostConditionsChecked(Result<FixedChecks, FixChecksGateFailure>),
    MergeFinished {
        outcome: MergeOutcome,
        now_secs: u64,
    },
    PrMissing,
    TakeOverOpened(TakeOverConfirmed),
    TakeOverFailed {
        why: Option<String>,
    },
    WorkerFailed {
        why: String,
    },
    GitHubLimitRead {
        resets_at_secs: u64,
    },
    AgentQuotaLimitRead {
        resets_at_secs: u64,
    },
    LandAfterChecked {
        pr: PullPage,
        state: PrState,
    },
    LandAfterMissing {
        pr: PullPage,
    },
    DaemonRestarted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TakeOverConfirmed {
    PausedView(ViewId),
    Agent,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TakeOverTarget {
    Stage,
    Rebase { onto: String },
    FixChecks,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepAccess {
    Standard,
    ReviewOnly,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TakeOverOpens {
    PausedView(ViewId),
    Agent {
        view_name: String,
        harness: FlowHarness,
        session_id: Option<SessionId>,
        after_stopping: Option<ViewId>,
        access: StepAccess,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FlowEffect {
    OpenInteractiveStage {
        worktree: WorktreeId,
        view_name: String,
        harness: FlowHarness,
        stage: AgentStage,
        replaces: Option<ViewId>,
    },
    OpenUnattendedStage {
        worktree: WorktreeId,
        view_name: String,
        harness: FlowHarness,
        stage: UnattendedStage,
        limits: StepLimits,
        resume: Option<StageResume>,
        handoff: Option<Handoff>,
        replaces: Option<ViewId>,
    },
    OpenUnattendedHelper {
        worktree: WorktreeId,
        view_name: String,
        harness: FlowHarness,
        prompt: String,
        limits: StepLimits,
        resume_session: Option<SessionId>,
        replaces: Option<ViewId>,
    },
    CloseStepView {
        worktree: WorktreeId,
        view: ViewId,
    },
    OpenTakeOver {
        worktree: WorktreeId,
        opens: TakeOverOpens,
    },
    CheckStagePostConditions {
        worktree: WorktreeId,
        require_open_pr: bool,
    },
    CheckReviewStage {
        worktree: WorktreeId,
        review: ReviewContext,
        stage: ReviewStage,
    },
    CheckReviewFix {
        worktree: WorktreeId,
        fix: ReviewFixContext,
    },
    OpenFindingsView {
        worktree: WorktreeId,
    },
    ClearReviewArtifact {
        worktree: WorktreeId,
        review: ReviewContext,
        artifact: ReviewArtifact,
    },
    PushIfAhead {
        worktree: WorktreeId,
        mark_ready: Option<PullPage>,
    },
    PushForceWithLease {
        worktree: WorktreeId,
        expected_head: GitOid,
    },
    ReconcileRemoteHead {
        worktree: WorktreeId,
        expected_head: GitOid,
        base_name: String,
    },
    PollPr {
        worktree: WorktreeId,
    },
    CheckLandAfter {
        worktree: WorktreeId,
        pr: PullPage,
    },
    RunRebase {
        worktree: WorktreeId,
    },
    CheckRebasePostConditions {
        worktree: WorktreeId,
        onto: String,
    },
    StackBatch {
        worktree: WorktreeId,
        pr_url: PullPage,
        riders: Vec<BatchMember>,
        replacing_head: Option<GitOid>,
    },
    KeepChecks {
        worktree: WorktreeId,
        pr_url: PullPage,
    },
    CheckFixChecksPostConditions {
        worktree: WorktreeId,
        previous_head: GitOid,
    },
    MergePr {
        worktree: WorktreeId,
        pr_url: PullPage,
        merge_method: MergeMethod,
        expected_head: GitOid,
    },
    MergeBatch {
        worktree: WorktreeId,
        pr_url: PullPage,
        merge_method: MergeMethod,
        expected_head: GitOid,
        riders: Vec<StackedMember>,
    },
    StopStep {
        worktree: WorktreeId,
        view: ViewId,
    },
    Alert {
        worktree: WorktreeId,
        title: String,
        detail: String,
        urgent: bool,
        about: Alerted,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Alerted {
    Paused(PauseReason),
    Resumed,
    Done(FlowDone),
    Notice,
}

impl FlowEffect {
    #[must_use]
    pub const fn worktree(&self) -> WorktreeId {
        match self {
            FlowEffect::OpenInteractiveStage { worktree, .. }
            | FlowEffect::OpenUnattendedStage { worktree, .. }
            | FlowEffect::OpenUnattendedHelper { worktree, .. }
            | FlowEffect::CloseStepView { worktree, .. }
            | FlowEffect::OpenTakeOver { worktree, .. }
            | FlowEffect::CheckStagePostConditions { worktree, .. }
            | FlowEffect::CheckReviewStage { worktree, .. }
            | FlowEffect::CheckReviewFix { worktree, .. }
            | FlowEffect::OpenFindingsView { worktree }
            | FlowEffect::ClearReviewArtifact { worktree, .. }
            | FlowEffect::PushIfAhead { worktree, .. }
            | FlowEffect::PushForceWithLease { worktree, .. }
            | FlowEffect::ReconcileRemoteHead { worktree, .. }
            | FlowEffect::PollPr { worktree }
            | FlowEffect::CheckLandAfter { worktree, .. }
            | FlowEffect::RunRebase { worktree }
            | FlowEffect::CheckRebasePostConditions { worktree, .. }
            | FlowEffect::StackBatch { worktree, .. }
            | FlowEffect::KeepChecks { worktree, .. }
            | FlowEffect::CheckFixChecksPostConditions { worktree, .. }
            | FlowEffect::MergePr { worktree, .. }
            | FlowEffect::MergeBatch { worktree, .. }
            | FlowEffect::StopStep { worktree, .. }
            | FlowEffect::Alert { worktree, .. } => *worktree,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActiveStep {
    #[serde(with = "opt_view_id")]
    pub view: Option<ViewId>,
    pub view_name: String,
    pub session_id: Option<SessionId>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReportStepEffect {
    Recorded,
    AlreadyRecorded,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReportedStep {
    pub step_name: FlowLabel,
    pub effect: ReportStepEffect,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum StepProgress {
    Working,
    Reported(StepSaid),
}

impl StepProgress {
    fn reported(&self) -> Option<&StepSaid> {
        match self {
            StepProgress::Working => None,
            StepProgress::Reported(why) => Some(why),
        }
    }

    fn into_reported(self) -> Option<StepSaid> {
        match self {
            StepProgress::Working => None,
            StepProgress::Reported(why) => Some(why),
        }
    }

    fn report(&mut self, why: StepSaid) -> Result<ReportStepEffect, &StepSaid> {
        match self {
            StepProgress::Working => {
                *self = StepProgress::Reported(why);
                Ok(ReportStepEffect::Recorded)
            }
            StepProgress::Reported(existing) if *existing == why => {
                Ok(ReportStepEffect::AlreadyRecorded)
            }
            StepProgress::Reported(existing) => Err(existing),
        }
    }

    fn revert(&mut self) {
        assert!(
            matches!(self, StepProgress::Reported(_)),
            "only a recorded step report can be reverted"
        );
        *self = StepProgress::Working;
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RunningStepOnDisk {
    #[serde(with = "opt_view_id")]
    view: Option<ViewId>,
    view_name: FlowLabel,
    session_id: Option<SessionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reported: Option<StepSaid>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "RunningStepOnDisk", into = "RunningStepOnDisk")]
pub struct RunningStep {
    view: Option<ViewId>,
    view_name: FlowLabel,
    session_id: Option<SessionId>,
    progress: StepProgress,
}

impl From<RunningStepOnDisk> for RunningStep {
    fn from(disk: RunningStepOnDisk) -> RunningStep {
        RunningStep {
            view: disk.view,
            view_name: disk.view_name,
            session_id: disk.session_id,
            progress: match disk.reported {
                Some(why) => StepProgress::Reported(why),
                None => StepProgress::Working,
            },
        }
    }
}

impl From<RunningStep> for RunningStepOnDisk {
    fn from(step: RunningStep) -> RunningStepOnDisk {
        RunningStepOnDisk {
            view: step.view,
            view_name: step.view_name,
            session_id: step.session_id,
            reported: step.progress.into_reported(),
        }
    }
}

impl RunningStep {
    #[must_use]
    pub const fn view(&self) -> Option<ViewId> {
        self.view
    }

    #[must_use]
    pub fn view_name(&self) -> &FlowLabel {
        &self.view_name
    }

    #[must_use]
    pub fn session_id(&self) -> Option<&SessionId> {
        self.session_id.as_ref()
    }

    #[must_use]
    pub fn reported(&self) -> Option<&StepSaid> {
        self.progress.reported()
    }

    fn fresh(view_name: FlowLabel) -> RunningStep {
        RunningStep {
            view: None,
            view_name,
            session_id: None,
            progress: StepProgress::Working,
        }
    }

    fn resuming(view_name: FlowLabel, session_id: SessionId) -> RunningStep {
        RunningStep {
            view: None,
            view_name,
            session_id: Some(session_id),
            progress: StepProgress::Working,
        }
    }

    fn report(&mut self, why: StepSaid) -> Result<ReportStepEffect, &StepSaid> {
        self.progress.report(why)
    }

    fn revert_report(&mut self) {
        self.progress.revert();
    }

    fn split(self) -> (ActiveStep, Option<StepSaid>) {
        let active = ActiveStep {
            view: self.view,
            view_name: self.view_name.as_str().to_owned(),
            session_id: self.session_id,
        };
        (active, self.progress.into_reported())
    }

    fn into_continuing_unreported(self) -> Option<ContinuingStep> {
        let (active, reported) = self.split();
        assert!(
            reported.is_none(),
            "a reported step restarts rather than continuing its timed-out session"
        );
        active.into_continuing()
    }

    fn paused_restart_or_reported(self, reason: PauseReason, detail: String) -> PauseState {
        let (active, reported) = self.split();
        let (reason, detail) = match reported {
            Some(reported) => (
                PauseReason::StepFailed,
                StepFailure::Reported(reported).of_step(&active.view_name),
            ),
            None => (reason, detail),
        };
        active.paused_restart(reason, detail)
    }

    fn paused_resolve_rebase_or_reported(
        self,
        reason: PauseReason,
        detail: String,
        onto: String,
    ) -> PauseState {
        let (active, reported) = self.split();
        let (reason, detail) = match reported {
            Some(reported) => (
                PauseReason::StepFailed,
                StepFailure::Reported(reported).of_step(&active.view_name),
            ),
            None => (reason, detail),
        };
        active.paused_resolve_rebase(reason, detail, onto)
    }

    fn paused_restart_discarding_report(self, reason: PauseReason, detail: String) -> PauseState {
        let (active, _reported) = self.split();
        active.paused_restart(reason, detail)
    }

    fn paused_resolve_rebase_discarding_report(
        self,
        reason: PauseReason,
        detail: String,
        onto: String,
    ) -> PauseState {
        let (active, _reported) = self.split();
        active.paused_resolve_rebase(reason, detail, onto)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContinuingStep {
    #[serde(with = "opt_view_id")]
    pub view: Option<ViewId>,
    pub view_name: String,
    pub session_id: SessionId,
}

impl ContinuingStep {
    fn into_paused(self) -> PausedStep {
        PausedStep {
            view: match self.view {
                Some(view) => PausedView::FlowOwned(view),
                None => PausedView::None,
            },
            view_name: self.view_name,
            session_id: Some(self.session_id),
        }
    }
}

impl ActiveStep {
    fn fresh(view_name: String) -> ActiveStep {
        ActiveStep {
            view: None,
            view_name,
            session_id: None,
        }
    }

    fn into_continuing(self) -> Option<ContinuingStep> {
        Some(ContinuingStep {
            view: self.view,
            view_name: self.view_name,
            session_id: self.session_id?,
        })
    }

    fn paused_restart(self, reason: PauseReason, detail: String) -> PauseState {
        PauseState::stopped(
            reason,
            detail,
            StoppedResumes::Restart {
                step: Some(PausedStep::from_active(self)),
            },
        )
    }

    fn paused_check_stage(self, reason: PauseReason, detail: String) -> PauseState {
        PauseState::stopped(
            reason,
            detail,
            StoppedResumes::CheckStage {
                step: Some(PausedStep::from_active(self)),
            },
        )
    }

    fn paused_resolve_rebase(
        self,
        reason: PauseReason,
        detail: String,
        onto: String,
    ) -> PauseState {
        PauseState::stopped(
            reason,
            detail,
            StoppedResumes::ResolveRebase {
                onto,
                step: PausedStep::from_active(self),
            },
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnTicket {
    #[serde(with = "pull_page")]
    pub pr: PullPage,
    pub since_secs: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum WaitTurn {
    Unasked,
    Placed(TurnTicket),
    InLine(TurnTicket),
    Held(TurnTicket),
}

impl WaitTurn {
    #[must_use]
    pub fn ticket(&self) -> Option<&TurnTicket> {
        match self {
            WaitTurn::Unasked => None,
            WaitTurn::Placed(ticket) | WaitTurn::InLine(ticket) | WaitTurn::Held(ticket) => {
                Some(ticket)
            }
        }
    }

    fn since_secs(&self) -> Option<u64> {
        self.ticket().map(|ticket| ticket.since_secs)
    }

    fn holds(&self) -> bool {
        matches!(self, WaitTurn::Held(_))
    }

    fn awaits(&self) -> bool {
        matches!(self, WaitTurn::InLine(_))
    }

    fn into_push(self) -> PushTurn {
        match self {
            WaitTurn::Unasked => PushTurn::Unasked,
            WaitTurn::Placed(ticket) | WaitTurn::InLine(ticket) => PushTurn::Placed(ticket),
            WaitTurn::Held(ticket) => PushTurn::Held(ticket),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum PushTurn {
    #[default]
    Unasked,
    Placed(TurnTicket),
    Held(TurnTicket),
}

impl PushTurn {
    #[must_use]
    pub fn ticket(&self) -> Option<&TurnTicket> {
        match self {
            PushTurn::Unasked => None,
            PushTurn::Placed(ticket) | PushTurn::Held(ticket) => Some(ticket),
        }
    }

    fn from_place(place: Option<TurnTicket>) -> PushTurn {
        match place {
            Some(ticket) => PushTurn::Placed(ticket),
            None => PushTurn::Unasked,
        }
    }

    fn into_wait(self) -> WaitTurn {
        match self {
            PushTurn::Unasked => WaitTurn::Unasked,
            PushTurn::Placed(ticket) => WaitTurn::Placed(ticket),
            PushTurn::Held(ticket) => WaitTurn::Held(ticket),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RebaseResume {
    Rebase,
    ResolveRebase {
        onto: String,
        step: ActiveStep,
    },
    ContinueRebase {
        onto: String,
        step: ContinuingStep,
        #[serde(default = "Nudge::rebase_stopped_unsaid")]
        nudge: Nudge,
    },
    PushRebase {
        #[serde(with = "git_oid")]
        expected_head: GitOid,
    },
}

impl RebaseResume {
    fn into_pause(self, reason: PauseReason, detail: String) -> PauseState {
        match self {
            RebaseResume::Rebase => PauseState::stopped(reason, detail, StoppedResumes::Rebase),
            RebaseResume::ResolveRebase { onto, step } => {
                step.paused_resolve_rebase(reason, detail, onto)
            }
            RebaseResume::ContinueRebase { onto, step, .. } => {
                PauseState::continuing(reason, detail, step, PauseContinuation::Rebase { onto })
            }
            RebaseResume::PushRebase { expected_head } => {
                PauseState::stopped(reason, detail, StoppedResumes::PushRebase { expected_head })
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum LineReadiness {
    #[default]
    Solo,
    Batchable,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchMember {
    #[serde(with = "worktree_id")]
    pub worktree: WorktreeId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<TurnTicket>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackedMember {
    #[serde(with = "worktree_id")]
    pub worktree: WorktreeId,
    #[serde(with = "pull_page")]
    pub pr: PullPage,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PushPlace {
    Unplaced {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        since_secs: Option<u64>,
    },
    Placed(TurnTicket),
}

impl PushPlace {
    fn ticket(&self) -> Option<&TurnTicket> {
        match self {
            PushPlace::Unplaced { .. } => None,
            PushPlace::Placed(ticket) => Some(ticket),
        }
    }

    fn since_secs(&self) -> Option<u64> {
        match self {
            PushPlace::Unplaced { since_secs } => *since_secs,
            PushPlace::Placed(ticket) => Some(ticket.since_secs),
        }
    }

    fn line_key(&self, order: u64, worktree: WorktreeId) -> (bool, u64, WorktreeId) {
        match self.since_secs() {
            Some(since) => (false, since, worktree),
            None => (true, order, worktree),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BatchMergeRiders {
    Intact(Vec<StackedMember>),
    Detached { remaining: Vec<StackedMember> },
}

impl BatchMergeRiders {
    fn as_slice(&self) -> &[StackedMember] {
        match self {
            BatchMergeRiders::Intact(riders) => riders.as_slice(),
            BatchMergeRiders::Detached { remaining } => remaining.as_slice(),
        }
    }

    fn is_empty(&self) -> bool {
        self.as_slice().is_empty()
    }

    fn len(&self) -> usize {
        self.as_slice().len()
    }

    fn detach(&mut self, rider_wt: WorktreeId) -> bool {
        match self {
            BatchMergeRiders::Intact(riders) => {
                let before = riders.len();
                riders.retain(|member| member.worktree != rider_wt);
                if riders.len() == before {
                    return false;
                }
                let remaining = std::mem::take(riders);
                *self = BatchMergeRiders::Detached { remaining };
                true
            }
            BatchMergeRiders::Detached { remaining } => {
                let before = remaining.len();
                remaining.retain(|member| member.worktree != rider_wt);
                remaining.len() != before
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BatchPlace {
    InLine {
        #[serde(with = "git_oid")]
        expected_head: GitOid,
        pushed_at_secs: u64,
        settle_skipped: bool,
        turn: TurnTicket,
    },
    WaitingPush {
        order: u64,
        place: PushPlace,
    },
}

impl BatchPlace {
    fn ticket(&self) -> Option<&TurnTicket> {
        match self {
            BatchPlace::InLine { turn, .. } => Some(turn),
            BatchPlace::WaitingPush { place, .. } => place.ticket(),
        }
    }

    fn into_land_state(self) -> LandState {
        match self {
            BatchPlace::InLine {
                expected_head,
                pushed_at_secs,
                settle_skipped,
                turn,
            } => LandState::WaitingPr {
                expected_head,
                pushed_at_secs,
                settle_skipped,
                unknown_streak: None,
                checked_remote_head: None,
                turn: WaitTurn::InLine(turn),
                readiness: LineReadiness::Batchable,
            },
            BatchPlace::WaitingPush { order, place } => LandState::WaitingPush { order, place },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum LandState {
    Pushing {
        turn: PushTurn,
    },
    WaitingPush {
        order: u64,
        place: PushPlace,
    },
    WaitingPr {
        #[serde(with = "git_oid")]
        expected_head: GitOid,
        pushed_at_secs: u64,
        settle_skipped: bool,
        #[serde(default)]
        unknown_streak: Option<UnknownStreak>,
        #[serde(default, with = "git_oid_opt", skip_serializing_if = "Option::is_none")]
        checked_remote_head: Option<GitOid>,
        turn: WaitTurn,
        #[serde(default)]
        readiness: LineReadiness,
    },
    ReconcilingRemoteHead {
        #[serde(with = "git_oid")]
        expected_head: GitOid,
        #[serde(with = "git_oid")]
        observed_head: GitOid,
        pushed_at_secs: u64,
        settle_skipped: bool,
        #[serde(default)]
        unknown_streak: Option<UnknownStreak>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        base_name: Option<String>,
        turn: PushTurn,
    },
    WaitingTurn {
        resumes: RebaseResume,
        turn: TurnTicket,
    },
    Rebasing {
        turn: TurnTicket,
    },
    ResolvingRebase {
        onto: String,
        step: RunningStep,
        turn: TurnTicket,
    },
    CheckingRebase {
        onto: String,
        step: ActiveStep,
        turn: TurnTicket,
    },
    PushingRebase {
        #[serde(with = "git_oid")]
        expected_head: GitOid,
        turn: TurnTicket,
    },
    StackingBatch {
        turn: TurnTicket,
        riders: Vec<BatchMember>,
    },
    WaitingBatchPr {
        #[serde(with = "git_oid")]
        expected_head: GitOid,
        pushed_at_secs: u64,
        settle_skipped: bool,
        #[serde(default)]
        unknown_streak: Option<UnknownStreak>,
        turn: TurnTicket,
        riders: Vec<StackedMember>,
    },
    MergingBatch {
        #[serde(with = "git_oid")]
        expected_head: GitOid,
        turn: TurnTicket,
        riders: BatchMergeRiders,
    },
    InBatch {
        #[serde(with = "worktree_id")]
        leader: WorktreeId,
        place: BatchPlace,
    },
    FetchingChecks {
        #[serde(with = "git_oid")]
        expected_head: GitOid,
        #[serde(default)]
        place: Option<TurnTicket>,
    },
    FixingChecks {
        #[serde(with = "git_oid")]
        expected_head: GitOid,
        step: RunningStep,
        #[serde(default)]
        place: Option<TurnTicket>,
    },
    CheckingFixChecks {
        #[serde(with = "git_oid")]
        expected_head: GitOid,
        step: ActiveStep,
        #[serde(default)]
        place: Option<TurnTicket>,
    },
    Merging {
        #[serde(with = "git_oid")]
        expected_head: GitOid,
        turn: TurnTicket,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TurnAccess {
    Free,
    Taken,
}

enum LandPush {
    Standard(PushTurn),
    Rebase {
        expected_head: GitOid,
        turn: TurnTicket,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "UnknownStreakOnDisk")]
pub struct UnknownStreak {
    since_secs: u64,
    heard_secs: u64,
    snapshots: u32,
}

#[derive(Deserialize)]
struct UnknownStreakOnDisk {
    since_secs: u64,
    heard_secs: u64,
    snapshots: u32,
}

impl TryFrom<UnknownStreakOnDisk> for UnknownStreak {
    type Error = String;

    fn try_from(said: UnknownStreakOnDisk) -> Result<UnknownStreak, String> {
        if said.snapshots == 0 {
            return Err("an unknown merge state streak counts no snapshot".to_owned());
        }
        if said.snapshots > PR_UNKNOWN_SNAPSHOTS_MIN {
            return Err(format!(
                "an unknown merge state streak counts {} snapshots, more than {PR_UNKNOWN_SNAPSHOTS_MIN}",
                said.snapshots
            ));
        }
        if said.heard_secs < said.since_secs {
            return Err(format!(
                "an unknown merge state streak was last heard at {}s, before it began at {}s",
                said.heard_secs, said.since_secs
            ));
        }
        if said.snapshots == 1 && said.heard_secs != said.since_secs {
            return Err(
                "an unknown merge state streak of one snapshot was heard after it began".to_owned(),
            );
        }
        Ok(UnknownStreak {
            since_secs: said.since_secs,
            heard_secs: said.heard_secs,
            snapshots: said.snapshots,
        })
    }
}

impl UnknownStreak {
    fn heard(stored: Option<UnknownStreak>, now_secs: u64) -> (UnknownStreak, Option<u64>) {
        let streak = match stored {
            Some(streak)
                if streak.heard_secs <= now_secs
                    && now_secs - streak.heard_secs <= PR_UNKNOWN_GAP_SECS_MAX =>
            {
                assert!(streak.snapshots > 0);
                assert!(streak.snapshots <= PR_UNKNOWN_SNAPSHOTS_MIN);
                assert!(streak.since_secs <= streak.heard_secs);
                UnknownStreak {
                    since_secs: streak.since_secs,
                    heard_secs: now_secs,
                    snapshots: (streak.snapshots + 1).min(PR_UNKNOWN_SNAPSHOTS_MIN),
                }
            }
            Some(_) | None => UnknownStreak {
                since_secs: now_secs,
                heard_secs: now_secs,
                snapshots: 1,
            },
        };
        assert!(streak.since_secs <= streak.heard_secs);
        assert_eq!(streak.heard_secs, now_secs);
        let unknown_secs = now_secs - streak.since_secs;
        let timed_out =
            streak.snapshots == PR_UNKNOWN_SNAPSHOTS_MIN && unknown_secs >= PR_INDEX_SECS_MAX;
        (streak, timed_out.then_some(unknown_secs))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Heals {
    #[serde(default)]
    went_quiet: bool,
    #[serde(default)]
    no_pull_request: bool,
}

impl Heals {
    #[expect(
        clippy::trivially_copy_pass_by_ref,
        reason = "serde skip_serializing_if passes by reference"
    )]
    const fn is_unused(&self) -> bool {
        !self.went_quiet && !self.no_pull_request
    }

    fn take(&mut self, heal: Heal) -> bool {
        let used = match heal {
            Heal::WentQuiet => &mut self.went_quiet,
            Heal::NoPullRequest => &mut self.no_pull_request,
        };
        let free = !*used;
        *used = true;
        free
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Resumed {
    reason: PauseReason,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
    at_secs: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Heal {
    WentQuiet,
    NoPullRequest,
}

impl Heal {
    fn nudge(self) -> Nudge {
        match self {
            Heal::WentQuiet => Nudge::WentQuiet,
            Heal::NoPullRequest => Nudge::NoPullRequest,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Nudge {
    WentQuiet,
    NoPullRequest,
    Stopped(String),
}

impl Nudge {
    fn rebase_stopped_unsaid() -> Nudge {
        Nudge::Stopped("the rebase step ended before it finished".to_owned())
    }

    fn validate(&self) -> Result<(), String> {
        match self {
            Nudge::WentQuiet | Nudge::NoPullRequest => Ok(()),
            Nudge::Stopped(why) if why.len() <= REASON_BYTES_MAX => Ok(()),
            Nudge::Stopped(why) => Err(format!(
                "a nudge says why a run stopped in at most {REASON_BYTES_MAX} bytes, not {}",
                why.len()
            )),
        }
    }

    #[must_use]
    pub fn lead(&self) -> String {
        let lead = match self {
            Nudge::WentQuiet => format!(
                "You went quiet past the step's idle limit. Continue, or say what blocks you \
                 with {REPORT_HINT}."
            ),
            Nudge::NoPullRequest => format!(
                "Your run ended without an open pull request. Open it as this prompt asks, or \
                 say what blocks it with {REPORT_HINT}."
            ),
            Nudge::Stopped(why) => format!(
                "Your previous run stopped: {}. If something you cannot fix blocks you, say \
                 what with {REPORT_HINT}.",
                why.trim_end_matches('.')
            ),
        };
        assert!(
            lead.len() <= NUDGE_BYTES_MAX,
            "a nudge fits a prompt's lead"
        );
        lead
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StageResume {
    pub session: SessionId,
    pub nudge: Nudge,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OpeningFailure {
    StepFailed,
    AuthFailed,
}

impl OpeningFailure {
    const fn pause_reason(self) -> PauseReason {
        match self {
            OpeningFailure::StepFailed => PauseReason::StepFailed,
            OpeningFailure::AuthFailed => PauseReason::AuthFailed,
        }
    }
}

const GITHUB_RATE_LIMIT_MARKERS: [&str; 4] = [
    "api rate limit exceeded",
    "api rate limit already exceeded",
    "secondary rate limit",
    "abuse detection mechanism",
];

const NETWORK_FAILURE_EXCLUSIONS: [&str; 28] = [
    "permission denied",
    "publickey",
    "authentication failed",
    "bad credentials",
    "not logged in",
    "gh auth login",
    "host key verification failed",
    "could not read username",
    "terminal prompts disabled",
    "repository not found",
    "without `workflow` scope",
    "without workflow scope",
    "http 401",
    "http 403",
    "returned error: 401",
    "returned error: 403",
    "401 unauthorized",
    "403 forbidden",
    "! [rejected]",
    "! [remote rejected]",
    "(stale info)",
    "(fetch first)",
    "(non-fast-forward)",
    "no pull requests found",
    "could not resolve to a pullrequest",
    "no such pull request",
    "git status ",
    "git rev-parse ",
];

const LOCAL_GIT_EXCLUSIONS: [&str; 8] = [
    "git merge-tree ",
    "git merge-base ",
    "git diff-tree ",
    "git update-ref ",
    "git commit-tree ",
    "git config ",
    "git branch ",
    "git rebase ",
];

const NETWORK_FAILURE_MARKERS: [&str; 35] = [
    "did not answer in time",
    "connection refused",
    "connection reset",
    "connection timed out",
    "operation timed out",
    "connection closed",
    "connection aborted",
    "network is unreachable",
    "network is down",
    "no route to host",
    "host is unreachable",
    "host is down",
    "failed to connect to ",
    "couldn't connect to server",
    "could not connect to server",
    "error connecting to ",
    "could not resolve host",
    "temporary failure in name resolution",
    "no such host",
    "name or service not known",
    "nodename nor servname provided",
    "no address associated with hostname",
    "could not resolve proxy",
    "server misbehaving",
    "tls handshake timeout",
    "i/o timeout",
    "context deadline exceeded",
    "client.timeout",
    "broken pipe",
    "unexpected disconnect",
    "the remote end hung up unexpectedly",
    "unexpected eof",
    "early eof",
    "ssl_connect",
    "ssl_read",
];

fn has_transport_eof(lower: &str) -> bool {
    lower.ends_with(": eof")
        || lower.contains(": eof\n")
        || lower.contains(": eof;")
        || lower.contains(": eof)")
}

#[must_use]
pub fn is_github_rate_limit(said: &str) -> bool {
    let said = said.to_ascii_lowercase();
    GITHUB_RATE_LIMIT_MARKERS
        .iter()
        .any(|marker| said.contains(marker))
}

fn remote_head_differs(remote_head: &GitOid, local_head: &GitOid) -> String {
    format!("remote head {remote_head} differs from local head {local_head}")
}

#[must_use]
pub fn is_network_failure(said: &str) -> bool {
    if is_github_rate_limit(said) {
        return false;
    }
    let lower = said.to_ascii_lowercase();
    if NETWORK_FAILURE_EXCLUSIONS
        .iter()
        .chain(LOCAL_GIT_EXCLUSIONS.iter())
        .any(|marker| lower.contains(marker))
    {
        return false;
    }
    if lower.contains("gnutls recv error") || has_transport_eof(&lower) {
        return true;
    }
    NETWORK_FAILURE_MARKERS
        .iter()
        .any(|marker| lower.contains(marker))
}

#[must_use]
pub const fn network_wait_delay_secs(attempts: u32) -> u64 {
    assert!(attempts >= 1, "network wait counts from its first failure");
    let shift = attempts.saturating_sub(1);
    let capped_shift = if shift > 6 { 6 } else { shift };
    let doubled = NETWORK_WAIT_INITIAL_SECS.saturating_mul(1u64 << capped_shift);
    let delay = if doubled > NETWORK_WAIT_STEP_MAX_SECS {
        NETWORK_WAIT_STEP_MAX_SECS
    } else {
        doubled
    };
    assert!(delay >= NETWORK_WAIT_INITIAL_SECS);
    assert!(delay <= NETWORK_WAIT_STEP_MAX_SECS);
    delay
}

#[must_use]
pub fn format_wait_duration(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        let mins = secs / 60;
        let rem = secs % 60;
        if rem == 0 {
            format!("{mins}m")
        } else {
            format!("{mins}m {rem}s")
        }
    } else {
        let hours = secs / 3600;
        let mins = (secs % 3600) / 60;
        if mins == 0 {
            format!("{hours}h")
        } else {
            format!("{hours}h {mins}m")
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "NetworkWaitOnDisk")]
pub struct NetworkWait {
    started_at_secs: u64,
    retry_at_secs: u64,
    attempts: u32,
    why: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NetworkWaitOnDisk {
    started_at_secs: u64,
    retry_at_secs: u64,
    attempts: u32,
    why: String,
}

impl TryFrom<NetworkWaitOnDisk> for NetworkWait {
    type Error = String;

    fn try_from(said: NetworkWaitOnDisk) -> Result<NetworkWait, String> {
        if said.attempts == 0 || said.attempts > NETWORK_RETRY_ATTEMPTS_MAX {
            return Err(format!(
                "a network wait counts {} attempts, outside 1..={NETWORK_RETRY_ATTEMPTS_MAX}",
                said.attempts
            ));
        }
        if said.retry_at_secs < said.started_at_secs {
            return Err(format!(
                "a network wait retries at {}s, before it started at {}s",
                said.retry_at_secs, said.started_at_secs
            ));
        }
        if said.retry_at_secs - said.started_at_secs > NETWORK_WAIT_MAX_SECS {
            return Err(format!(
                "a network wait retries {}s after it started, exceeding {NETWORK_WAIT_MAX_SECS}s",
                said.retry_at_secs - said.started_at_secs
            ));
        }
        if said.why.trim().is_empty() {
            return Err("a network wait gives no reason".to_owned());
        }
        if said.why.len() > REASON_BYTES_MAX {
            return Err(format!(
                "a network wait reason is {} bytes, exceeding {REASON_BYTES_MAX}",
                said.why.len()
            ));
        }
        Ok(NetworkWait {
            started_at_secs: said.started_at_secs,
            retry_at_secs: said.retry_at_secs,
            attempts: said.attempts,
            why: said.why,
        })
    }
}

impl NetworkWait {
    #[must_use]
    pub const fn started_at_secs(&self) -> u64 {
        self.started_at_secs
    }

    #[must_use]
    pub const fn retry_at_secs(&self) -> u64 {
        self.retry_at_secs
    }

    #[must_use]
    pub const fn attempts(&self) -> u32 {
        self.attempts
    }

    #[must_use]
    pub fn why(&self) -> &str {
        &self.why
    }

    #[must_use]
    pub const fn is_due(&self, now_secs: u64) -> bool {
        now_secs >= self.retry_at_secs
    }
}

#[must_use]
pub fn utc_clock(unix_secs: u64) -> String {
    const DAY_SECS: u64 = 24 * 60 * 60;
    let of_day = unix_secs % DAY_SECS;
    let clock = format!("{:02}:{:02}", of_day / 3600, of_day % 3600 / 60);
    assert_eq!(clock.len(), "HH:MM".len());
    clock
}

#[must_use]
pub fn utc_day_clock(unix_secs: u64) -> String {
    const DAY_SECS: u64 = 24 * 60 * 60;
    const DAYS_FROM_EPOCH: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    let epoch_day = unix_secs / DAY_SECS;
    let weekday = usize::try_from(epoch_day % 7).expect("a weekday fits usize");
    format!("{} {}", DAYS_FROM_EPOCH[weekday], utc_clock(unix_secs))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PauseReason {
    UserPaused,
    DaemonRestarted,
    StepFailed,
    AuthFailed,
    DirtyTree,
    NoPullRequest,
    PullRequestClosed,
    PullRequestDraft,
    PullRequestBlocked,
    PullRequestUnstable,
    PullRequestHeadMismatch,
    PullRequestStateUnknown,
    ChecksTimedOut,
    RebaseFailed,
    RebasePostConditionFailed,
    RebaseAttemptsExhausted,
    ChecksFetchFailed,
    ChecksNeverStarted,
    ChecksUnchangedHead,
    FixChecksAttemptsExhausted,
    PushFailed,
    MergeFailed,
    GitHubRateLimited,
    TrustPrompt,
    NetworkFailed,
    DaemonRestartAttemptsExhausted,
    AgentQuotaLimited,
    LandAfterFailed,
}

impl PauseReason {
    pub const ALL: [PauseReason; 28] = [
        PauseReason::UserPaused,
        PauseReason::DaemonRestarted,
        PauseReason::StepFailed,
        PauseReason::AuthFailed,
        PauseReason::DirtyTree,
        PauseReason::NoPullRequest,
        PauseReason::PullRequestClosed,
        PauseReason::PullRequestDraft,
        PauseReason::PullRequestBlocked,
        PauseReason::PullRequestUnstable,
        PauseReason::PullRequestHeadMismatch,
        PauseReason::PullRequestStateUnknown,
        PauseReason::ChecksTimedOut,
        PauseReason::RebaseFailed,
        PauseReason::RebasePostConditionFailed,
        PauseReason::RebaseAttemptsExhausted,
        PauseReason::ChecksFetchFailed,
        PauseReason::ChecksNeverStarted,
        PauseReason::ChecksUnchangedHead,
        PauseReason::FixChecksAttemptsExhausted,
        PauseReason::PushFailed,
        PauseReason::MergeFailed,
        PauseReason::GitHubRateLimited,
        PauseReason::TrustPrompt,
        PauseReason::NetworkFailed,
        PauseReason::DaemonRestartAttemptsExhausted,
        PauseReason::AgentQuotaLimited,
        PauseReason::LandAfterFailed,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            PauseReason::UserPaused => "paused",
            PauseReason::DaemonRestarted => "luned restarted",
            PauseReason::StepFailed => "step failed",
            PauseReason::AuthFailed => "auth failed",
            PauseReason::DirtyTree => "uncommitted changes",
            PauseReason::NoPullRequest => "no pull request",
            PauseReason::PullRequestClosed => "pull request closed",
            PauseReason::PullRequestDraft => "pull request is a draft",
            PauseReason::PullRequestBlocked => "pull request blocked",
            PauseReason::PullRequestUnstable => "pull request unstable",
            PauseReason::PullRequestHeadMismatch => "remote head differs",
            PauseReason::PullRequestStateUnknown => "GitHub state unknown",
            PauseReason::ChecksTimedOut => "checks still pending",
            PauseReason::RebaseFailed => "rebase failed",
            PauseReason::RebasePostConditionFailed => "rebase incomplete",
            PauseReason::RebaseAttemptsExhausted => "rebase limit reached",
            PauseReason::ChecksFetchFailed => "checks unreadable",
            PauseReason::ChecksNeverStarted => "check never started",
            PauseReason::ChecksUnchangedHead => "CI fix made no commit",
            PauseReason::FixChecksAttemptsExhausted => "CI fix limit reached",
            PauseReason::PushFailed => "push failed",
            PauseReason::MergeFailed => "merge failed",
            PauseReason::GitHubRateLimited => "GitHub rate limit",
            PauseReason::TrustPrompt => "trust prompt",
            PauseReason::NetworkFailed => "network failed",
            PauseReason::DaemonRestartAttemptsExhausted => "restart limit reached",
            PauseReason::AgentQuotaLimited => "agent quota limit",
            PauseReason::LandAfterFailed => "dependency closed",
        }
    }

    #[must_use]
    pub const fn remedy(self) -> (Remedy, &'static str) {
        match self {
            PauseReason::UserPaused => (Remedy::Resume, "resume when ready"),
            PauseReason::DaemonRestarted => (Remedy::Resume, "resume to pick it up again"),
            PauseReason::StepFailed => (
                Remedy::RetryStep,
                "retry the step, or take over to see what went wrong",
            ),
            PauseReason::AuthFailed => (
                Remedy::RetryStep,
                "sign in to the agent or check its API key, then retry",
            ),
            PauseReason::DirtyTree => (
                Remedy::TakeOver,
                "take over to commit or drop them, then resume",
            ),
            PauseReason::NoPullRequest => (
                Remedy::TakeOver,
                "take over, since the agent may have asked a question",
            ),
            PauseReason::PullRequestClosed => (
                Remedy::Resume,
                "reopen it, then resume; it resumes itself once open",
            ),
            PauseReason::PullRequestDraft => (
                Remedy::Resume,
                "mark it ready, then resume; it resumes itself then",
            ),
            PauseReason::PullRequestBlocked => (
                Remedy::Resume,
                "resume once it can merge; it resumes itself then",
            ),
            PauseReason::PullRequestUnstable => (
                Remedy::Resume,
                "resume once GitHub settles; it resumes itself then",
            ),
            PauseReason::PullRequestHeadMismatch | PauseReason::PullRequestStateUnknown => {
                (Remedy::Resume, "resume to ask GitHub again")
            }
            PauseReason::ChecksTimedOut => (
                Remedy::Resume,
                "resume to keep waiting; it resumes itself once they end",
            ),
            PauseReason::RebaseFailed => {
                (Remedy::TakeOver, "take over to rebase by hand, then resume")
            }
            PauseReason::RebasePostConditionFailed => (
                Remedy::TakeOver,
                "take over to finish the rebase, then resume",
            ),
            PauseReason::RebaseAttemptsExhausted => {
                (Remedy::Resume, "resume to allow more attempts")
            }
            PauseReason::ChecksFetchFailed => (Remedy::Resume, "resume to fetch them again"),
            PauseReason::ChecksNeverStarted => (
                Remedy::Resume,
                "rerun it on GitHub once it can start, then resume",
            ),
            PauseReason::ChecksUnchangedHead => {
                (Remedy::TakeOver, "take over to see why, or retry")
            }
            PauseReason::FixChecksAttemptsExhausted => {
                (Remedy::TakeOver, "take over to fix them, then resume")
            }
            PauseReason::PushFailed => (Remedy::Resume, "resume to push again"),
            PauseReason::MergeFailed => (Remedy::Resume, "resume to try the merge again"),
            PauseReason::GitHubRateLimited => (
                Remedy::Resume,
                "resume to try now, or it resumes itself once the limit resets",
            ),
            PauseReason::TrustPrompt => (
                Remedy::TakeOver,
                "take over to answer the trust prompt, or retry",
            ),
            PauseReason::NetworkFailed => (Remedy::Resume, "resume once the network is back"),
            PauseReason::DaemonRestartAttemptsExhausted => {
                (Remedy::Resume, "resume to allow more tries")
            }
            PauseReason::AgentQuotaLimited => (
                Remedy::RetryStep,
                "retry or switch harness; it resumes itself once quota resets",
            ),
            PauseReason::LandAfterFailed => (Remedy::Resume, "resume to land anyway, or abort"),
        }
    }

    #[must_use]
    pub const fn watches_github(self) -> bool {
        matches!(
            self,
            PauseReason::PullRequestClosed
                | PauseReason::PullRequestDraft
                | PauseReason::PullRequestBlocked
                | PauseReason::PullRequestUnstable
                | PauseReason::ChecksTimedOut
        )
    }

    #[must_use]
    pub fn cleared(self, snapshot: &PrSnapshot) -> Option<&'static str> {
        assert!(self.watches_github(), "only a GitHub wait clears on GitHub");
        if snapshot.state == PrState::Merged {
            return Some("the pull request was merged");
        }
        let open =
            snapshot.state == PrState::Open && snapshot.merge_state != MergeStateStatus::Draft;
        let settled = open && snapshot.merge_state != MergeStateStatus::Unknown;
        let cleared = match self {
            PauseReason::PullRequestClosed | PauseReason::PullRequestDraft => open,
            PauseReason::PullRequestBlocked => {
                settled && !matches!(snapshot.merge_state, MergeStateStatus::Blocked(_))
            }
            PauseReason::PullRequestUnstable => {
                settled && snapshot.merge_state != MergeStateStatus::Unstable
            }
            PauseReason::ChecksTimedOut => {
                open && snapshot
                    .checks
                    .as_ref()
                    .is_some_and(|checks| checks.pending == 0)
            }
            _ => unreachable!("{self:?} does not watch GitHub"),
        };
        cleared.then_some(match self {
            PauseReason::PullRequestClosed => "the pull request was reopened",
            PauseReason::PullRequestDraft => "the pull request is ready for review",
            PauseReason::PullRequestBlocked => "GitHub no longer blocks the merge",
            PauseReason::PullRequestUnstable => "GitHub settled the merge state",
            _ => "the pending checks finished",
        })
    }

    #[must_use]
    pub const fn to_api(self) -> api::FlowPauseReason {
        match self {
            PauseReason::UserPaused => api::FlowPauseReason::UserPaused,
            PauseReason::DaemonRestarted => api::FlowPauseReason::DaemonRestarted,
            PauseReason::StepFailed => api::FlowPauseReason::StepFailed,
            PauseReason::AuthFailed => api::FlowPauseReason::AuthFailed,
            PauseReason::DirtyTree => api::FlowPauseReason::DirtyTree,
            PauseReason::NoPullRequest => api::FlowPauseReason::NoPullRequest,
            PauseReason::PullRequestClosed => api::FlowPauseReason::PullRequestClosed,
            PauseReason::PullRequestDraft => api::FlowPauseReason::PullRequestDraft,
            PauseReason::PullRequestBlocked => api::FlowPauseReason::PullRequestBlocked,
            PauseReason::PullRequestUnstable => api::FlowPauseReason::PullRequestUnstable,
            PauseReason::PullRequestHeadMismatch => api::FlowPauseReason::PullRequestHeadMismatch,
            PauseReason::PullRequestStateUnknown => api::FlowPauseReason::PullRequestStateUnknown,
            PauseReason::ChecksTimedOut => api::FlowPauseReason::ChecksTimedOut,
            PauseReason::RebaseFailed => api::FlowPauseReason::RebaseFailed,
            PauseReason::RebasePostConditionFailed => {
                api::FlowPauseReason::RebasePostConditionFailed
            }
            PauseReason::RebaseAttemptsExhausted => api::FlowPauseReason::RebaseAttemptsExhausted,
            PauseReason::ChecksFetchFailed => api::FlowPauseReason::ChecksFetchFailed,
            PauseReason::ChecksNeverStarted => api::FlowPauseReason::ChecksNeverStarted,
            PauseReason::ChecksUnchangedHead => api::FlowPauseReason::ChecksUnchangedHead,
            PauseReason::FixChecksAttemptsExhausted => {
                api::FlowPauseReason::FixChecksAttemptsExhausted
            }
            PauseReason::PushFailed => api::FlowPauseReason::PushFailed,
            PauseReason::MergeFailed => api::FlowPauseReason::MergeFailed,
            PauseReason::GitHubRateLimited => api::FlowPauseReason::GithubRateLimited,
            PauseReason::TrustPrompt => api::FlowPauseReason::TrustPrompt,
            PauseReason::NetworkFailed => api::FlowPauseReason::NetworkFailed,
            PauseReason::DaemonRestartAttemptsExhausted => {
                api::FlowPauseReason::DaemonRestartAttemptsExhausted
            }
            PauseReason::AgentQuotaLimited => api::FlowPauseReason::AgentQuotaLimited,
            PauseReason::LandAfterFailed => api::FlowPauseReason::LandAfterFailed,
        }
    }

    pub fn of_api(raw: i32) -> Result<PauseReason, String> {
        let said = api::FlowPauseReason::try_from(raw)
            .map_err(|_| format!("flow pause reason {raw} is not one lune knows"))?;
        PauseReason::ALL
            .into_iter()
            .find(|reason| reason.to_api() == said)
            .ok_or_else(|| format!("flow pause reason {raw} is unspecified"))
    }

    #[must_use]
    pub fn from_label(label: &str) -> Option<PauseReason> {
        PauseReason::ALL
            .into_iter()
            .find(|reason| reason.label() == label)
    }

    #[must_use]
    pub const fn needs_user_to_clear(self) -> bool {
        match self {
            PauseReason::UserPaused
            | PauseReason::DaemonRestarted
            | PauseReason::PullRequestUnstable
            | PauseReason::PullRequestHeadMismatch
            | PauseReason::PullRequestStateUnknown
            | PauseReason::ChecksTimedOut
            | PauseReason::ChecksFetchFailed
            | PauseReason::GitHubRateLimited
            | PauseReason::AgentQuotaLimited => false,
            PauseReason::StepFailed
            | PauseReason::AuthFailed
            | PauseReason::DirtyTree
            | PauseReason::NoPullRequest
            | PauseReason::PullRequestClosed
            | PauseReason::PullRequestDraft
            | PauseReason::PullRequestBlocked
            | PauseReason::RebaseFailed
            | PauseReason::RebasePostConditionFailed
            | PauseReason::RebaseAttemptsExhausted
            | PauseReason::ChecksNeverStarted
            | PauseReason::ChecksUnchangedHead
            | PauseReason::FixChecksAttemptsExhausted
            | PauseReason::PushFailed
            | PauseReason::MergeFailed
            | PauseReason::TrustPrompt
            | PauseReason::NetworkFailed
            | PauseReason::DaemonRestartAttemptsExhausted
            | PauseReason::LandAfterFailed => true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Remedy {
    Resume,
    RetryStep,
    TakeOver,
}

impl Remedy {
    #[must_use]
    pub const fn control(self) -> FlowControl {
        match self {
            Remedy::Resume => FlowControl::Resume,
            Remedy::RetryStep => FlowControl::RetryStep,
            Remedy::TakeOver => FlowControl::TakeOver,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum ResumesOnDisk {
    Restart,
    ContinueStage,
    CheckStage,
    WaitInteractive,
    Rebase,
    ResolveRebase {
        onto: String,
    },
    ContinueRebase {
        onto: String,
    },
    PushRebase {
        #[serde(with = "git_oid")]
        expected_head: GitOid,
    },
    ContinueFixChecks {
        #[serde(with = "git_oid")]
        expected_head: GitOid,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PausedViewId {
    FlowOwned(ViewId),
    TakenOver(ViewId),
}

impl PausedViewId {
    #[must_use]
    pub const fn id(self) -> ViewId {
        match self {
            PausedViewId::FlowOwned(view) | PausedViewId::TakenOver(view) => view,
        }
    }

    #[must_use]
    pub const fn is_taken_over(self) -> bool {
        matches!(self, PausedViewId::TakenOver(_))
    }

    #[must_use]
    pub const fn into_paused_view(self) -> PausedView {
        match self {
            PausedViewId::FlowOwned(view) => PausedView::FlowOwned(view),
            PausedViewId::TakenOver(view) => PausedView::TakenOver(view),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PausedView {
    None,
    FlowOwned(ViewId),
    TakenOver(ViewId),
}

impl PausedView {
    #[must_use]
    pub const fn id(self) -> Option<ViewId> {
        match self {
            PausedView::None => None,
            PausedView::FlowOwned(view) | PausedView::TakenOver(view) => Some(view),
        }
    }

    #[must_use]
    pub const fn is_taken_over(self) -> bool {
        matches!(self, PausedView::TakenOver(_))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PausedStep {
    pub view: PausedView,
    pub view_name: String,
    pub session_id: Option<SessionId>,
}

impl PausedStep {
    fn from_active(step: ActiveStep) -> PausedStep {
        PausedStep {
            view: match step.view {
                Some(view) => PausedView::FlowOwned(view),
                None => PausedView::None,
            },
            view_name: step.view_name,
            session_id: step.session_id,
        }
    }

    fn into_active(self) -> ActiveStep {
        ActiveStep {
            view: self.view.id(),
            view_name: self.view_name,
            session_id: self.session_id,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PauseDetail {
    TookOverHere,
    Because(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PauseContinuation {
    Stage,
    Rebase { onto: String },
    FixChecks { expected_head: GitOid },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StoppedResumes {
    Restart {
        step: Option<PausedStep>,
    },
    CheckStage {
        step: Option<PausedStep>,
    },
    WaitInteractive {
        view: PausedViewId,
        view_name: String,
        session_id: Option<SessionId>,
    },
    Rebase,
    ResolveRebase {
        onto: String,
        step: PausedStep,
    },
    PushRebase {
        expected_head: GitOid,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PauseBody {
    Continuing {
        detail: String,
        step: ContinuingStep,
        target: PauseContinuation,
    },
    Stopped {
        detail: PauseDetail,
        resumes: StoppedResumes,
        taken_over_agent: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "PauseStateOnDisk", into = "PauseStateOnDisk")]
pub struct PauseState {
    reason: PauseReason,
    body: PauseBody,
    notice_dismissed: bool,
    repeated: bool,
    limit_resets_at_secs: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GitHubLimit {
    Unread,
    Resets { at_secs: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentQuotaLimit {
    Unread,
    Resets { at_secs: u64 },
}

impl PauseState {
    fn continuing(
        reason: PauseReason,
        detail: String,
        step: ContinuingStep,
        target: PauseContinuation,
    ) -> PauseState {
        PauseState {
            reason,
            body: PauseBody::Continuing {
                detail,
                step,
                target,
            },
            notice_dismissed: false,
            repeated: false,
            limit_resets_at_secs: None,
        }
    }

    fn stopped(reason: PauseReason, detail: String, resumes: StoppedResumes) -> PauseState {
        PauseState {
            reason,
            body: PauseBody::Stopped {
                detail: PauseDetail::Because(detail),
                resumes,
                taken_over_agent: false,
            },
            notice_dismissed: false,
            repeated: false,
            limit_resets_at_secs: None,
        }
    }

    fn bare_restart(reason: PauseReason, detail: String) -> PauseState {
        PauseState::stopped(reason, detail, StoppedResumes::Restart { step: None })
    }

    fn took_over_from_running(resumes: StoppedResumes) -> PauseState {
        PauseState {
            reason: PauseReason::UserPaused,
            body: PauseBody::Stopped {
                detail: PauseDetail::TookOverHere,
                resumes,
                taken_over_agent: true,
            },
            notice_dismissed: false,
            repeated: false,
            limit_resets_at_secs: None,
        }
    }

    #[must_use]
    pub const fn reason(&self) -> PauseReason {
        self.reason
    }

    #[must_use]
    pub fn body(&self) -> &PauseBody {
        &self.body
    }

    #[must_use]
    pub fn detail(&self) -> Option<&str> {
        match &self.body {
            PauseBody::Continuing { detail, .. }
            | PauseBody::Stopped {
                detail: PauseDetail::Because(detail),
                ..
            } => Some(detail.as_str()),
            PauseBody::Stopped {
                detail: PauseDetail::TookOverHere,
                ..
            } => None,
        }
    }

    #[must_use]
    pub fn paused_view(&self) -> Option<PausedView> {
        match &self.body {
            PauseBody::Continuing { step, .. } => Some(match step.view {
                Some(view) => PausedView::FlowOwned(view),
                None => PausedView::None,
            }),
            PauseBody::Stopped { resumes, .. } => match resumes {
                StoppedResumes::Restart { step } | StoppedResumes::CheckStage { step } => {
                    step.as_ref().map(|step| step.view)
                }
                StoppedResumes::WaitInteractive { view, .. } => Some(view.into_paused_view()),
                StoppedResumes::ResolveRebase { step, .. } => Some(step.view),
                StoppedResumes::Rebase | StoppedResumes::PushRebase { .. } => None,
            },
        }
    }

    #[must_use]
    pub fn remedy(&self) -> (Remedy, &'static str) {
        let scope = self.detail().is_some_and(lacks_workflow_scope);
        match (scope, self.repeated) {
            (true, true) => return (Remedy::RetryStep, WORKFLOW_SCOPE_RETRY_ADVICE),
            (true, false) => return (Remedy::Resume, WORKFLOW_SCOPE_ADVICE),
            (false, true) => return (Remedy::RetryStep, REPEATED_ADVICE),
            (false, false) => {}
        }
        let failed = matches!(
            self.reason,
            PauseReason::StepFailed | PauseReason::AuthFailed
        );
        if failed && !self.is_taken_over() && self.detail().is_some_and(names_an_agent_quota) {
            return (Remedy::RetryStep, QUOTA_ADVICE);
        }
        match &self.body {
            PauseBody::Continuing { .. } if self.reason == PauseReason::AuthFailed => (
                Remedy::Resume,
                "sign in to the agent or check its API key, then resume",
            ),
            PauseBody::Continuing { .. } if self.reason == PauseReason::AgentQuotaLimited => {
                (Remedy::Resume, CONTINUE_AGENT_QUOTA_ADVICE)
            }
            PauseBody::Continuing { .. } => (Remedy::Resume, CONTINUE_ADVICE),
            PauseBody::Stopped { .. }
                if self.is_taken_over()
                    && matches!(
                        self.reason,
                        PauseReason::StepFailed
                            | PauseReason::AuthFailed
                            | PauseReason::TrustPrompt
                    ) =>
            {
                (Remedy::Resume, TAKEN_OVER_FAILED_ADVICE)
            }
            PauseBody::Stopped { .. }
                if self.is_taken_over() && self.reason == PauseReason::GitHubRateLimited =>
            {
                (Remedy::Resume, TAKEN_OVER_LIMIT_ADVICE)
            }
            PauseBody::Stopped { .. }
                if self.is_taken_over() && self.reason == PauseReason::AgentQuotaLimited =>
            {
                (Remedy::Resume, TAKEN_OVER_AGENT_QUOTA_ADVICE)
            }
            PauseBody::Stopped {
                resumes: StoppedResumes::ResolveRebase { .. },
                ..
            } if self.reason == PauseReason::StepFailed => (Remedy::Resume, RESOLVE_REBASE_ADVICE),
            PauseBody::Stopped { .. } => self.reason.remedy(),
        }
    }

    #[must_use]
    pub fn is_taken_over(&self) -> bool {
        self.taken_over_agent() || self.holds_paused_view()
    }

    #[must_use]
    pub fn taken_over_agent(&self) -> bool {
        matches!(
            self.body,
            PauseBody::Stopped {
                taken_over_agent: true,
                ..
            }
        )
    }

    #[must_use]
    pub fn holds_paused_view(&self) -> bool {
        self.paused_view().is_some_and(PausedView::is_taken_over)
    }

    #[must_use]
    pub fn leaves_step_to_the_user(&self) -> bool {
        self.holds_paused_view() || self.waits_for_the_user()
    }

    const fn waits_for_the_user(&self) -> bool {
        matches!(
            &self.body,
            PauseBody::Stopped {
                resumes: StoppedResumes::WaitInteractive { .. },
                ..
            }
        )
    }

    #[must_use]
    pub const fn is_notice_dismissed(&self) -> bool {
        self.notice_dismissed
    }

    #[must_use]
    pub const fn is_repeated(&self) -> bool {
        self.repeated
    }

    #[must_use]
    pub fn github_limit(&self) -> Option<GitHubLimit> {
        if self.reason != PauseReason::GitHubRateLimited || self.is_taken_over() {
            return None;
        }
        Some(match self.limit_resets_at_secs {
            None => GitHubLimit::Unread,
            Some(at_secs) => GitHubLimit::Resets { at_secs },
        })
    }

    #[must_use]
    pub fn agent_quota_limit(&self) -> Option<AgentQuotaLimit> {
        if self.reason != PauseReason::AgentQuotaLimited || self.is_taken_over() {
            return None;
        }
        Some(match self.limit_resets_at_secs {
            None => AgentQuotaLimit::Unread,
            Some(at_secs) => AgentQuotaLimit::Resets { at_secs },
        })
    }

    fn hits_github_limit(&self) -> bool {
        let PauseBody::Stopped {
            detail: PauseDetail::Because(text),
            taken_over_agent: false,
            ..
        } = &self.body
        else {
            return false;
        };
        let bidden = matches!(
            self.reason,
            PauseReason::UserPaused
                | PauseReason::DaemonRestarted
                | PauseReason::AuthFailed
                | PauseReason::TrustPrompt
                | PauseReason::GitHubRateLimited
                | PauseReason::AgentQuotaLimited
                | PauseReason::NetworkFailed
                | PauseReason::DaemonRestartAttemptsExhausted
                | PauseReason::LandAfterFailed
        );
        !bidden && !self.holds_paused_view() && is_github_rate_limit(text)
    }

    fn into_github_limit_wait(self) -> PauseState {
        assert!(
            self.hits_github_limit(),
            "only a GitHub rate limit waits for one"
        );
        PauseState {
            reason: PauseReason::GitHubRateLimited,
            limit_resets_at_secs: None,
            ..self
        }
    }

    fn into_agent_quota_wait(self) -> PauseState {
        assert_eq!(
            self.reason,
            PauseReason::StepFailed,
            "only a failed step waits for its agent's quota"
        );
        assert!(!self.is_taken_over(), "a taken-over step waits for you");
        PauseState {
            reason: PauseReason::AgentQuotaLimited,
            limit_resets_at_secs: None,
            ..self
        }
    }

    fn read_github_limit(&mut self, resets_at_secs: u64) {
        if self.github_limit() == Some(GitHubLimit::Unread) {
            self.limit_resets_at_secs = Some(resets_at_secs);
        }
    }

    fn read_agent_quota_limit(&mut self, resets_at_secs: u64) {
        if self.agent_quota_limit() == Some(AgentQuotaLimit::Unread) {
            self.limit_resets_at_secs = Some(resets_at_secs);
        }
    }

    fn cancel_agent_quota_wait(self, detail: String) -> PauseState {
        assert!(
            self.agent_quota_limit().is_some(),
            "only an agent quota wait is cancelled"
        );
        let body = match self.body {
            PauseBody::Continuing { step, target, .. } => PauseBody::Continuing {
                detail,
                step,
                target,
            },
            PauseBody::Stopped { resumes, .. } => PauseBody::Stopped {
                detail: PauseDetail::Because(detail),
                resumes,
                taken_over_agent: false,
            },
        };
        PauseState {
            reason: PauseReason::UserPaused,
            body,
            notice_dismissed: self.notice_dismissed,
            repeated: false,
            limit_resets_at_secs: None,
        }
    }

    fn said_waiting(&self, text: &str) -> String {
        let (what, clock): (_, fn(u64) -> String) = match self.reason {
            PauseReason::GitHubRateLimited => ("GitHub's rate limit", utc_clock),
            PauseReason::AgentQuotaLimited => ("agent quota", utc_day_clock),
            other => unreachable!("said_waiting called for {other:?}"),
        };
        match self.limit_resets_at_secs {
            None => format!("waiting for {what}: {text}"),
            Some(at_secs) => format!("waiting for {what} until {} UTC: {text}", clock(at_secs)),
        }
    }

    fn dismiss_notice(&mut self) {
        assert!(
            !self.notice_dismissed,
            "Dismiss notice is only offered while the notice is shown"
        );
        self.notice_dismissed = true;
    }

    fn revert_dismiss_notice(&mut self) {
        assert!(
            self.notice_dismissed,
            "only a dismissed notice can be reverted"
        );
        self.notice_dismissed = false;
    }

    fn is_rebase_resume(&self) -> bool {
        match &self.body {
            PauseBody::Continuing { target, .. } => {
                matches!(target, PauseContinuation::Rebase { .. })
            }
            PauseBody::Stopped { resumes, .. } => matches!(
                resumes,
                StoppedResumes::Rebase
                    | StoppedResumes::ResolveRebase { .. }
                    | StoppedResumes::PushRebase { .. }
            ),
        }
    }

    fn held_step(&self) -> Option<HeldStep<'_>> {
        match &self.body {
            PauseBody::Continuing { step, .. } => Some(HeldStep {
                view: step.view,
                view_name: &step.view_name,
                session_id: Some(&step.session_id),
                owned: true,
            }),
            PauseBody::Stopped { resumes, .. } => match resumes {
                StoppedResumes::Restart { step } | StoppedResumes::CheckStage { step } => {
                    step.as_ref().map(|step| HeldStep {
                        view: step.view.id(),
                        view_name: &step.view_name,
                        session_id: step.session_id.as_ref(),
                        owned: !step.view.is_taken_over(),
                    })
                }
                StoppedResumes::WaitInteractive {
                    view,
                    view_name,
                    session_id,
                } => Some(HeldStep {
                    view: Some(view.id()),
                    view_name,
                    session_id: session_id.as_ref(),
                    owned: !view.is_taken_over(),
                }),
                StoppedResumes::ResolveRebase { step, .. } => Some(HeldStep {
                    view: step.view.id(),
                    view_name: &step.view_name,
                    session_id: step.session_id.as_ref(),
                    owned: !step.view.is_taken_over(),
                }),
                StoppedResumes::Rebase | StoppedResumes::PushRebase { .. } => None,
            },
        }
    }

    fn let_go_of_session(&mut self) -> Option<(String, SessionId)> {
        let (body, held) = match self.body.clone() {
            PauseBody::Continuing {
                detail,
                step,
                target,
            } => {
                let held = (step.view_name.clone(), step.session_id.clone());
                let mut paused = step.into_paused();
                paused.session_id = None;
                let resumes = match target {
                    PauseContinuation::Stage | PauseContinuation::FixChecks { .. } => {
                        StoppedResumes::Restart { step: Some(paused) }
                    }
                    PauseContinuation::Rebase { onto } => {
                        StoppedResumes::ResolveRebase { onto, step: paused }
                    }
                };
                let body = PauseBody::Stopped {
                    detail: PauseDetail::Because(detail),
                    resumes,
                    taken_over_agent: false,
                };
                (body, Some(held))
            }
            PauseBody::Stopped {
                detail,
                mut resumes,
                taken_over_agent,
            } => {
                let held = match &mut resumes {
                    StoppedResumes::Restart { step: Some(step) }
                    | StoppedResumes::CheckStage { step: Some(step) }
                    | StoppedResumes::ResolveRebase { step, .. } => step
                        .session_id
                        .take()
                        .map(|session| (step.view_name.clone(), session)),
                    StoppedResumes::WaitInteractive {
                        view_name,
                        session_id,
                        ..
                    } => session_id
                        .take()
                        .map(|session| (view_name.clone(), session)),
                    StoppedResumes::Restart { step: None }
                    | StoppedResumes::CheckStage { step: None }
                    | StoppedResumes::Rebase
                    | StoppedResumes::PushRebase { .. } => None,
                };
                let body = PauseBody::Stopped {
                    detail,
                    resumes,
                    taken_over_agent,
                };
                (body, held)
            }
        };
        self.body = body;
        assert!(
            self.held_step()
                .is_none_or(|step| step.session_id.is_none()),
            "a pause let go of its session holds none"
        );
        held
    }

    fn clamp_detail(self) -> PauseState {
        let body = match self.body {
            PauseBody::Continuing {
                detail,
                step,
                target,
            } => PauseBody::Continuing {
                detail: clamp_reason(&detail),
                step,
                target,
            },
            PauseBody::Stopped {
                detail,
                resumes,
                taken_over_agent,
            } => PauseBody::Stopped {
                detail: match detail {
                    PauseDetail::TookOverHere => PauseDetail::TookOverHere,
                    PauseDetail::Because(text) => PauseDetail::Because(clamp_reason(&text)),
                },
                resumes,
                taken_over_agent,
            },
        };
        PauseState {
            reason: self.reason,
            body,
            notice_dismissed: self.notice_dismissed,
            repeated: self.repeated,
            limit_resets_at_secs: self.limit_resets_at_secs,
        }
    }

    fn on_late_view_opened(&mut self, view: ViewId, view_name: &str) -> LateView {
        match &mut self.body {
            PauseBody::Continuing { step, .. } => {
                if step.view.is_some() || step.view_name != view_name {
                    return LateView::Unheld;
                }
                step.view = Some(view);
                LateView::HeldByPause
            }
            PauseBody::Stopped { resumes, .. } => match resumes {
                StoppedResumes::Restart { step: Some(step) }
                | StoppedResumes::CheckStage { step: Some(step) }
                | StoppedResumes::ResolveRebase { step, .. } => {
                    if step.view.id().is_some() || step.view_name != view_name {
                        return LateView::Unheld;
                    }
                    step.view = PausedView::FlowOwned(view);
                    LateView::HeldByPause
                }
                StoppedResumes::Restart { step: None }
                | StoppedResumes::CheckStage { step: None }
                | StoppedResumes::WaitInteractive { .. }
                | StoppedResumes::Rebase
                | StoppedResumes::PushRebase { .. } => LateView::Unheld,
            },
        }
    }

    fn on_session_captured(&mut self, view: ViewId, session_id: SessionId) {
        match &mut self.body {
            PauseBody::Continuing { step, .. } if step.view == Some(view) => {
                step.session_id = session_id;
            }
            PauseBody::Stopped { resumes, .. } => match resumes {
                StoppedResumes::Restart { step: Some(step) }
                | StoppedResumes::CheckStage { step: Some(step) }
                | StoppedResumes::ResolveRebase { step, .. }
                    if step.view.id() == Some(view) =>
                {
                    step.session_id = Some(session_id);
                }
                StoppedResumes::WaitInteractive {
                    view: active,
                    session_id: slot,
                    ..
                } if active.id() == view => {
                    *slot = Some(session_id);
                }
                _ => {}
            },
            PauseBody::Continuing { .. } => {}
        }
    }

    fn on_take_over_opened(&mut self, confirmed: TakeOverConfirmed, landing: bool) {
        self.repeated = false;
        let body = std::mem::replace(
            &mut self.body,
            PauseBody::Stopped {
                detail: PauseDetail::Because(String::new()),
                resumes: StoppedResumes::Rebase,
                taken_over_agent: false,
            },
        );
        self.body = match body {
            PauseBody::Continuing {
                detail,
                step,
                target,
            } => {
                assert_eq!(
                    confirmed,
                    TakeOverConfirmed::Agent,
                    "a continuing pause always holds a session, so take-over opens an agent"
                );
                let paused_step = step.into_paused();
                let resumes = match target {
                    PauseContinuation::Stage => {
                        assert!(!landing, "a stage continuation cannot occur on land");
                        StoppedResumes::CheckStage {
                            step: Some(paused_step),
                        }
                    }
                    PauseContinuation::Rebase { onto } => {
                        assert!(landing, "a rebase continuation only occurs on land");
                        StoppedResumes::ResolveRebase {
                            onto,
                            step: paused_step,
                        }
                    }
                    PauseContinuation::FixChecks { .. } => {
                        assert!(landing, "a CI fix continuation only occurs on land");
                        StoppedResumes::Restart {
                            step: Some(paused_step),
                        }
                    }
                };
                PauseBody::Stopped {
                    detail: PauseDetail::Because(detail),
                    resumes,
                    taken_over_agent: true,
                }
            }
            PauseBody::Stopped {
                detail,
                resumes,
                mut taken_over_agent,
            } => {
                let mut resumes = match (landing, resumes) {
                    (false, StoppedResumes::Restart { step }) => {
                        StoppedResumes::CheckStage { step }
                    }
                    (_, other) => other,
                };
                match confirmed {
                    TakeOverConfirmed::Agent => {
                        taken_over_agent = true;
                    }
                    TakeOverConfirmed::PausedView(view) => match &mut resumes {
                        StoppedResumes::Restart { step: Some(step) }
                        | StoppedResumes::CheckStage { step: Some(step) }
                        | StoppedResumes::ResolveRebase { step, .. } => {
                            assert_eq!(
                                step.view.id(),
                                Some(view),
                                "a take-over focuses the view its pause holds"
                            );
                            step.view = PausedView::TakenOver(view);
                        }
                        StoppedResumes::WaitInteractive { view: active, .. } => {
                            assert_eq!(
                                active.id(),
                                view,
                                "a take-over focuses the view its pause holds"
                            );
                            *active = PausedViewId::TakenOver(view);
                        }
                        StoppedResumes::Restart { step: None }
                        | StoppedResumes::CheckStage { step: None }
                        | StoppedResumes::Rebase
                        | StoppedResumes::PushRebase { .. } => {
                            unreachable!("a take-over focuses the view its pause holds");
                        }
                    },
                }
                PauseBody::Stopped {
                    detail,
                    resumes,
                    taken_over_agent,
                }
            }
        };
        assert!(
            self.is_taken_over(),
            "a confirmed take-over marks the pause taken over"
        );
    }

    fn name_unnamed_step(
        &mut self,
        landing: bool,
        stage_label: &str,
        rebase_attempts: u32,
        fix_checks_attempts: u32,
    ) -> Result<(), String> {
        let unnamed = || {
            Err(
                "a landing pause saved before steps were named holds a view or session \
                 that no rebase or CI fix attempt accounts for"
                    .to_owned(),
            )
        };
        match &mut self.body {
            PauseBody::Continuing { step, target, .. } => {
                if !step.view_name.is_empty() {
                    return Ok(());
                }
                step.view_name = if landing {
                    match target {
                        PauseContinuation::Rebase { .. } if rebase_attempts >= 1 => {
                            rebase_view_name(rebase_attempts).as_str().to_owned()
                        }
                        PauseContinuation::FixChecks { .. } if fix_checks_attempts >= 1 => {
                            fix_checks_view_name(fix_checks_attempts)
                                .as_str()
                                .to_owned()
                        }
                        PauseContinuation::Stage
                        | PauseContinuation::Rebase { .. }
                        | PauseContinuation::FixChecks { .. } => return unnamed(),
                    }
                } else {
                    stage_label.to_owned()
                };
                Ok(())
            }
            PauseBody::Stopped { resumes, .. } => match resumes {
                StoppedResumes::Restart { step: Some(step) } => {
                    if !step.view_name.is_empty() {
                        return Ok(());
                    }
                    step.view_name = if landing {
                        if fix_checks_attempts >= 1 {
                            fix_checks_view_name(fix_checks_attempts)
                                .as_str()
                                .to_owned()
                        } else {
                            return unnamed();
                        }
                    } else {
                        stage_label.to_owned()
                    };
                    Ok(())
                }
                StoppedResumes::CheckStage { step: Some(step) } => {
                    if !step.view_name.is_empty() {
                        return Ok(());
                    }
                    if landing {
                        return unnamed();
                    }
                    stage_label.clone_into(&mut step.view_name);
                    Ok(())
                }
                StoppedResumes::WaitInteractive { view_name, .. } => {
                    if !view_name.is_empty() {
                        return Ok(());
                    }
                    if landing {
                        return unnamed();
                    }
                    stage_label.clone_into(view_name);
                    Ok(())
                }
                StoppedResumes::ResolveRebase { step, .. } => {
                    if !step.view_name.is_empty() {
                        return Ok(());
                    }
                    if landing && rebase_attempts >= 1 {
                        rebase_view_name(rebase_attempts)
                            .as_str()
                            .clone_into(&mut step.view_name);
                        Ok(())
                    } else {
                        unnamed()
                    }
                }
                StoppedResumes::Restart { step: None }
                | StoppedResumes::CheckStage { step: None }
                | StoppedResumes::Rebase
                | StoppedResumes::PushRebase { .. } => Ok(()),
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum PauseTakeOverOnDisk {
    Agent,
    PausedView,
    PausedViewAndAgent,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PauseStateOnDisk {
    reason: PauseReason,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    took_over_here: bool,
    resume_session: Option<SessionId>,
    #[serde(with = "opt_view_id")]
    view: Option<ViewId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    view_name: Option<String>,
    resumes: ResumesOnDisk,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    take_over: Option<PauseTakeOverOnDisk>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    notice_dismissed: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    repeated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    limit_resets_at_secs: Option<u64>,
}

impl TryFrom<PauseStateOnDisk> for PauseState {
    type Error = String;

    fn try_from(said: PauseStateOnDisk) -> Result<PauseState, String> {
        let detail = match (said.took_over_here, said.detail) {
            (true, None) => PauseDetail::TookOverHere,
            (false, Some(text)) => PauseDetail::Because(text),
            (true, Some(_)) => {
                return Err("a pause cannot carry both took_over_here and detail".to_owned());
            }
            (false, None) => {
                return Err("a pause must carry either detail or took_over_here".to_owned());
            }
        };
        let (holds_paused_view, taken_over_agent) = match said.take_over {
            None => (false, false),
            Some(PauseTakeOverOnDisk::PausedView) => (true, false),
            Some(PauseTakeOverOnDisk::Agent) => (false, true),
            Some(PauseTakeOverOnDisk::PausedViewAndAgent) => (true, true),
        };
        if said.took_over_here && !holds_paused_view && !taken_over_agent {
            return Err("a pause marked took_over_here is not taken over".to_owned());
        }
        let paused_view = match (said.view, holds_paused_view) {
            (Some(view), true) => PausedView::TakenOver(view),
            (Some(view), false) => PausedView::FlowOwned(view),
            (None, false) => PausedView::None,
            (None, true) => {
                return Err("a pause taken over in its step's view holds no view".to_owned());
            }
        };
        let build_continuing = |target: PauseContinuation,
                                detail: PauseDetail,
                                view: Option<ViewId>,
                                view_name: Option<String>,
                                resume_session: Option<SessionId>|
         -> Result<PauseBody, String> {
            if holds_paused_view || taken_over_agent {
                return Err("a taken-over pause cannot continue an unattended session".to_owned());
            }
            let PauseDetail::Because(detail) = detail else {
                unreachable!("non-taken-over pause cannot carry took_over_here");
            };
            let session_id = resume_session
                .ok_or_else(|| "a pause that continues a step holds no session".to_owned())?;
            let step = ContinuingStep {
                view,
                view_name: view_name.unwrap_or_default(),
                session_id,
            };
            Ok(PauseBody::Continuing {
                detail,
                step,
                target,
            })
        };
        let body = match said.resumes {
            ResumesOnDisk::ContinueStage => build_continuing(
                PauseContinuation::Stage,
                detail,
                said.view,
                said.view_name,
                said.resume_session,
            )?,
            ResumesOnDisk::ContinueRebase { onto } => build_continuing(
                PauseContinuation::Rebase { onto },
                detail,
                said.view,
                said.view_name,
                said.resume_session,
            )?,
            ResumesOnDisk::ContinueFixChecks { expected_head } => build_continuing(
                PauseContinuation::FixChecks { expected_head },
                detail,
                said.view,
                said.view_name,
                said.resume_session,
            )?,
            ResumesOnDisk::Restart => {
                let step = if said.view_name.is_some()
                    || said.view.is_some()
                    || said.resume_session.is_some()
                {
                    Some(PausedStep {
                        view: paused_view,
                        view_name: said.view_name.unwrap_or_default(),
                        session_id: said.resume_session,
                    })
                } else {
                    None
                };
                PauseBody::Stopped {
                    detail,
                    resumes: StoppedResumes::Restart { step },
                    taken_over_agent,
                }
            }
            ResumesOnDisk::CheckStage => {
                let step = if said.view_name.is_some()
                    || said.view.is_some()
                    || said.resume_session.is_some()
                {
                    Some(PausedStep {
                        view: paused_view,
                        view_name: said.view_name.unwrap_or_default(),
                        session_id: said.resume_session,
                    })
                } else {
                    None
                };
                PauseBody::Stopped {
                    detail,
                    resumes: StoppedResumes::CheckStage { step },
                    taken_over_agent,
                }
            }
            ResumesOnDisk::WaitInteractive => {
                let view = match paused_view {
                    PausedView::FlowOwned(view) => PausedViewId::FlowOwned(view),
                    PausedView::TakenOver(view) => PausedViewId::TakenOver(view),
                    PausedView::None => {
                        return Err("an interactive wait pauses with no view to wait in".to_owned());
                    }
                };
                PauseBody::Stopped {
                    detail,
                    resumes: StoppedResumes::WaitInteractive {
                        view,
                        view_name: said.view_name.unwrap_or_default(),
                        session_id: said.resume_session,
                    },
                    taken_over_agent,
                }
            }
            ResumesOnDisk::Rebase => {
                if said.view.is_some() || said.resume_session.is_some() || said.view_name.is_some()
                {
                    return Err("a bare rebase pause cannot carry a step".to_owned());
                }
                PauseBody::Stopped {
                    detail,
                    resumes: StoppedResumes::Rebase,
                    taken_over_agent,
                }
            }
            ResumesOnDisk::ResolveRebase { onto } => PauseBody::Stopped {
                detail,
                resumes: StoppedResumes::ResolveRebase {
                    onto,
                    step: PausedStep {
                        view: paused_view,
                        view_name: said.view_name.unwrap_or_default(),
                        session_id: said.resume_session,
                    },
                },
                taken_over_agent,
            },
            ResumesOnDisk::PushRebase { expected_head } => {
                if said.view.is_some() || said.resume_session.is_some() || said.view_name.is_some()
                {
                    return Err("a rebase push pause cannot carry a step".to_owned());
                }
                PauseBody::Stopped {
                    detail,
                    resumes: StoppedResumes::PushRebase { expected_head },
                    taken_over_agent,
                }
            }
        };
        if said.limit_resets_at_secs.is_some()
            && !matches!(
                said.reason,
                PauseReason::GitHubRateLimited | PauseReason::AgentQuotaLimited
            )
        {
            return Err(format!(
                "a pause for {:?} cannot wait for a limit reset",
                said.reason
            ));
        }
        Ok(PauseState {
            reason: said.reason,
            body,
            notice_dismissed: said.notice_dismissed,
            repeated: said.repeated,
            limit_resets_at_secs: said.limit_resets_at_secs,
        })
    }
}

impl From<PauseState> for PauseStateOnDisk {
    fn from(paused: PauseState) -> PauseStateOnDisk {
        let holds_paused_view = paused.holds_paused_view();
        let taken_over_agent = paused.taken_over_agent();
        let take_over = match (holds_paused_view, taken_over_agent) {
            (false, false) => None,
            (true, false) => Some(PauseTakeOverOnDisk::PausedView),
            (false, true) => Some(PauseTakeOverOnDisk::Agent),
            (true, true) => Some(PauseTakeOverOnDisk::PausedViewAndAgent),
        };
        match paused.body {
            PauseBody::Continuing {
                detail,
                step,
                target,
            } => PauseStateOnDisk {
                reason: paused.reason,
                detail: Some(detail),
                took_over_here: false,
                resume_session: Some(step.session_id),
                view: step.view,
                view_name: Some(step.view_name),
                resumes: match target {
                    PauseContinuation::Stage => ResumesOnDisk::ContinueStage,
                    PauseContinuation::Rebase { onto } => ResumesOnDisk::ContinueRebase { onto },
                    PauseContinuation::FixChecks { expected_head } => {
                        ResumesOnDisk::ContinueFixChecks { expected_head }
                    }
                },
                take_over: None,
                notice_dismissed: paused.notice_dismissed,
                repeated: paused.repeated,
                limit_resets_at_secs: paused.limit_resets_at_secs,
            },
            PauseBody::Stopped {
                detail, resumes, ..
            } => {
                let (detail, took_over_here) = match detail {
                    PauseDetail::TookOverHere => (None, true),
                    PauseDetail::Because(text) => (Some(text), false),
                };
                let (view, view_name, resume_session, resumes) = match resumes {
                    StoppedResumes::Restart { step } => match step {
                        Some(step) => (
                            step.view.id(),
                            Some(step.view_name),
                            step.session_id,
                            ResumesOnDisk::Restart,
                        ),
                        None => (None, None, None, ResumesOnDisk::Restart),
                    },
                    StoppedResumes::CheckStage { step } => match step {
                        Some(step) => (
                            step.view.id(),
                            Some(step.view_name),
                            step.session_id,
                            ResumesOnDisk::CheckStage,
                        ),
                        None => (None, None, None, ResumesOnDisk::CheckStage),
                    },
                    StoppedResumes::WaitInteractive {
                        view,
                        view_name,
                        session_id,
                    } => (
                        Some(view.id()),
                        Some(view_name),
                        session_id,
                        ResumesOnDisk::WaitInteractive,
                    ),
                    StoppedResumes::Rebase => (None, None, None, ResumesOnDisk::Rebase),
                    StoppedResumes::ResolveRebase { onto, step } => (
                        step.view.id(),
                        Some(step.view_name),
                        step.session_id,
                        ResumesOnDisk::ResolveRebase { onto },
                    ),
                    StoppedResumes::PushRebase { expected_head } => (
                        None,
                        None,
                        None,
                        ResumesOnDisk::PushRebase { expected_head },
                    ),
                };
                PauseStateOnDisk {
                    reason: paused.reason,
                    detail,
                    took_over_here,
                    resume_session,
                    view,
                    view_name,
                    resumes,
                    take_over,
                    notice_dismissed: paused.notice_dismissed,
                    repeated: paused.repeated,
                    limit_resets_at_secs: paused.limit_resets_at_secs,
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FlowDone {
    Merged,
    #[serde(rename = "ReadyToMerge")]
    PrOpen,
    Reviewed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum FlowPhase {
    Queued {
        order: u64,
    },
    OpeningInteractive {
        view_name: FlowLabel,
    },
    RunningStage(RunningStep),
    CheckingStage(ActiveStep),
    StoppingForTakeOver {
        step: ActiveStep,
        target: TakeOverTarget,
    },
    WaitingInteractive {
        #[serde(with = "view_id")]
        view: ViewId,
        session_id: Option<SessionId>,
    },
    Landing(LandState),
    HeldLand {
        hold: HeldLand,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        notice_dismissed: bool,
    },
    ConfirmingMerge {
        turn: TurnTicket,
        #[serde(with = "git_oid")]
        expected_head: GitOid,
    },
    Paused(PauseState),
    Done(FlowDone),
}

impl FlowPhase {
    #[must_use]
    pub fn held_turn(&self) -> Option<&TurnTicket> {
        match self {
            FlowPhase::ConfirmingMerge { turn, .. } => Some(turn),
            FlowPhase::Landing(land) => match land {
                LandState::Pushing {
                    turn: PushTurn::Held(turn),
                }
                | LandState::WaitingPr {
                    turn: WaitTurn::Held(turn),
                    ..
                }
                | LandState::ReconcilingRemoteHead {
                    turn: PushTurn::Held(turn),
                    ..
                }
                | LandState::Rebasing { turn }
                | LandState::ResolvingRebase { turn, .. }
                | LandState::CheckingRebase { turn, .. }
                | LandState::PushingRebase { turn, .. }
                | LandState::StackingBatch { turn, .. }
                | LandState::WaitingBatchPr { turn, .. }
                | LandState::MergingBatch { turn, .. }
                | LandState::Merging { turn, .. } => Some(turn),
                LandState::Pushing { .. }
                | LandState::WaitingPush { .. }
                | LandState::WaitingPr { .. }
                | LandState::ReconcilingRemoteHead { .. }
                | LandState::WaitingTurn { .. }
                | LandState::InBatch { .. }
                | LandState::FetchingChecks { .. }
                | LandState::FixingChecks { .. }
                | LandState::CheckingFixChecks { .. } => None,
            },
            FlowPhase::Queued { .. }
            | FlowPhase::OpeningInteractive { .. }
            | FlowPhase::RunningStage(_)
            | FlowPhase::CheckingStage(_)
            | FlowPhase::StoppingForTakeOver { .. }
            | FlowPhase::WaitingInteractive { .. }
            | FlowPhase::HeldLand { .. }
            | FlowPhase::Paused(_)
            | FlowPhase::Done(_) => None,
        }
    }

    #[must_use]
    pub fn in_line_turn(&self) -> Option<&TurnTicket> {
        match self {
            FlowPhase::Landing(
                LandState::WaitingPr {
                    turn: WaitTurn::InLine(turn),
                    ..
                }
                | LandState::WaitingTurn { turn, .. }
                | LandState::WaitingPush {
                    place: PushPlace::Placed(turn),
                    ..
                },
            ) => Some(turn),
            _ => None,
        }
    }

    #[must_use]
    pub fn awaits_push(&self) -> bool {
        matches!(self, FlowPhase::Landing(LandState::WaitingPush { .. }))
    }

    #[must_use]
    pub fn is_in_batch(&self) -> bool {
        matches!(self, FlowPhase::Landing(LandState::InBatch { .. }))
    }

    #[must_use]
    pub fn batch_leader(&self) -> Option<WorktreeId> {
        match self {
            FlowPhase::Landing(LandState::InBatch { leader, .. }) => Some(*leader),
            _ => None,
        }
    }

    #[must_use]
    pub fn turn_ticket(&self) -> Option<&TurnTicket> {
        match self {
            FlowPhase::ConfirmingMerge { turn, .. } => Some(turn),
            FlowPhase::Landing(land) => match land {
                LandState::Pushing { turn } | LandState::ReconcilingRemoteHead { turn, .. } => {
                    turn.ticket()
                }
                LandState::WaitingPush { place, .. } => place.ticket(),
                LandState::FetchingChecks { place, .. }
                | LandState::FixingChecks { place, .. }
                | LandState::CheckingFixChecks { place, .. } => place.as_ref(),
                LandState::WaitingPr { turn, .. } => turn.ticket(),
                LandState::WaitingTurn { turn, .. }
                | LandState::Rebasing { turn }
                | LandState::ResolvingRebase { turn, .. }
                | LandState::CheckingRebase { turn, .. }
                | LandState::PushingRebase { turn, .. }
                | LandState::StackingBatch { turn, .. }
                | LandState::WaitingBatchPr { turn, .. }
                | LandState::MergingBatch { turn, .. }
                | LandState::Merging { turn, .. } => Some(turn),
                LandState::InBatch { place, .. } => place.ticket(),
            },
            FlowPhase::Queued { .. }
            | FlowPhase::OpeningInteractive { .. }
            | FlowPhase::RunningStage(_)
            | FlowPhase::CheckingStage(_)
            | FlowPhase::StoppingForTakeOver { .. }
            | FlowPhase::WaitingInteractive { .. }
            | FlowPhase::HeldLand { .. }
            | FlowPhase::Paused(_)
            | FlowPhase::Done(_) => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FlowBadgeKind {
    Queued,
    Running,
    WaitingInteractive,
    Held,
    ConfirmMerge,
    Paused,
    Merged,
    PrOpen,
    Reviewed,
}

impl FlowBadgeKind {
    #[must_use]
    pub const fn hue(self) -> Hue {
        match self {
            FlowBadgeKind::Queued => Hue::Mute,
            FlowBadgeKind::Running => Hue::Cyan,
            FlowBadgeKind::WaitingInteractive => Hue::Accent,
            FlowBadgeKind::Held
            | FlowBadgeKind::ConfirmMerge
            | FlowBadgeKind::PrOpen
            | FlowBadgeKind::Reviewed => Hue::Green,
            FlowBadgeKind::Paused => Hue::Red,
            FlowBadgeKind::Merged => Hue::Mauve,
        }
    }

    const fn needs_you(self) -> bool {
        match self {
            FlowBadgeKind::WaitingInteractive
            | FlowBadgeKind::Held
            | FlowBadgeKind::ConfirmMerge
            | FlowBadgeKind::Paused => true,
            FlowBadgeKind::Queued
            | FlowBadgeKind::Running
            | FlowBadgeKind::Merged
            | FlowBadgeKind::PrOpen
            | FlowBadgeKind::Reviewed => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlowStatus {
    Queued,
    Running,
    StoppingForTakeOver,
    WaitingInteractive,
    Held {
        notice_dismissed: bool,
    },
    ConfirmMerge,
    Paused {
        reason: PauseReason,
        taken_over: bool,
        notice_dismissed: bool,
    },
    Merged,
    PrOpen,
    Reviewed,
}

impl FlowStatus {
    #[must_use]
    pub const fn kind(self) -> FlowBadgeKind {
        match self {
            FlowStatus::Queued => FlowBadgeKind::Queued,
            FlowStatus::Running | FlowStatus::StoppingForTakeOver => FlowBadgeKind::Running,
            FlowStatus::WaitingInteractive => FlowBadgeKind::WaitingInteractive,
            FlowStatus::Held { .. } => FlowBadgeKind::Held,
            FlowStatus::ConfirmMerge => FlowBadgeKind::ConfirmMerge,
            FlowStatus::Paused { .. } => FlowBadgeKind::Paused,
            FlowStatus::Merged => FlowBadgeKind::Merged,
            FlowStatus::PrOpen => FlowBadgeKind::PrOpen,
            FlowStatus::Reviewed => FlowBadgeKind::Reviewed,
        }
    }

    #[must_use]
    pub const fn hue(self) -> Hue {
        if self.waits_for_limit() {
            return Hue::Mute;
        }
        match self {
            FlowStatus::Paused {
                notice_dismissed: true,
                ..
            }
            | FlowStatus::Held {
                notice_dismissed: true,
            } => Hue::Mute,
            _ => self.kind().hue(),
        }
    }

    #[must_use]
    pub const fn needs_you(self) -> bool {
        if self.waits_for_limit() {
            return false;
        }
        match self {
            FlowStatus::Paused {
                notice_dismissed: true,
                ..
            }
            | FlowStatus::Held {
                notice_dismissed: true,
            } => false,
            _ => self.kind().needs_you(),
        }
    }

    #[must_use]
    pub const fn waits_for_github_limit(self) -> bool {
        matches!(
            self,
            FlowStatus::Paused {
                reason: PauseReason::GitHubRateLimited,
                taken_over: false,
                ..
            }
        )
    }

    #[must_use]
    pub const fn waits_for_agent_quota(self) -> bool {
        matches!(
            self,
            FlowStatus::Paused {
                reason: PauseReason::AgentQuotaLimited,
                taken_over: false,
                ..
            }
        )
    }

    #[must_use]
    pub const fn waits_for_limit(self) -> bool {
        self.waits_for_github_limit() || self.waits_for_agent_quota()
    }

    #[must_use]
    pub const fn pause_reason(self) -> Option<PauseReason> {
        match self {
            FlowStatus::Paused { reason, .. } => Some(reason),
            FlowStatus::Queued
            | FlowStatus::Running
            | FlowStatus::StoppingForTakeOver
            | FlowStatus::WaitingInteractive
            | FlowStatus::Held { .. }
            | FlowStatus::ConfirmMerge
            | FlowStatus::Merged
            | FlowStatus::PrOpen
            | FlowStatus::Reviewed => None,
        }
    }

    #[must_use]
    pub const fn is_taken_over(self) -> bool {
        matches!(
            self,
            FlowStatus::Paused {
                taken_over: true,
                ..
            }
        )
    }

    #[must_use]
    pub const fn is_notice_dismissed(self) -> bool {
        matches!(
            self,
            FlowStatus::Paused {
                notice_dismissed: true,
                ..
            } | FlowStatus::Held {
                notice_dismissed: true,
            }
        )
    }

    #[must_use]
    pub const fn is_stopping_for_take_over(self) -> bool {
        matches!(self, FlowStatus::StoppingForTakeOver)
    }

    #[must_use]
    pub fn to_api_status(self) -> api::flow_summary::Status {
        self.to_api_status_with_waits(None, None)
    }

    #[must_use]
    pub fn to_api_status_with_waits(
        self,
        limit_resets_at_secs: Option<u64>,
        awaiting_idle: Option<&str>,
    ) -> api::flow_summary::Status {
        assert!(
            limit_resets_at_secs.is_none() || self.waits_for_limit(),
            "only a limit-waiting pause carries a reset timestamp"
        );
        assert!(
            awaiting_idle.is_none() || matches!(self, FlowStatus::Paused { .. }),
            "only a paused flow awaits idle"
        );
        match self {
            FlowStatus::Queued => api::flow_summary::Status::Queued(()),
            FlowStatus::Running => api::flow_summary::Status::Running(()),
            FlowStatus::StoppingForTakeOver => api::flow_summary::Status::StoppingTakeOver(()),
            FlowStatus::WaitingInteractive => api::flow_summary::Status::WaitingInteractive(()),
            FlowStatus::Held { notice_dismissed } => {
                api::flow_summary::Status::Held(api::FlowHeldStatus { notice_dismissed })
            }
            FlowStatus::ConfirmMerge => api::flow_summary::Status::ConfirmMerge(()),
            FlowStatus::Paused {
                reason,
                taken_over,
                notice_dismissed,
            } => api::flow_summary::Status::Paused(api::FlowPausedStatus {
                reason: reason.to_api() as i32,
                taken_over,
                notice_dismissed,
                limit_resets_at_secs,
                awaiting_idle: awaiting_idle.map(str::to_owned),
            }),
            FlowStatus::Merged => api::flow_summary::Status::Merged(()),
            FlowStatus::PrOpen => api::flow_summary::Status::PrOpen(()),
            FlowStatus::Reviewed => api::flow_summary::Status::Reviewed(()),
        }
    }

    pub fn of_api_summary(said: &api::FlowSummary) -> Result<FlowStatus, String> {
        let Some(status) = &said.status else {
            return Err("flow has no status".to_owned());
        };
        match status {
            api::flow_summary::Status::Queued(()) => Ok(FlowStatus::Queued),
            api::flow_summary::Status::Running(()) => Ok(FlowStatus::Running),
            api::flow_summary::Status::StoppingTakeOver(()) => Ok(FlowStatus::StoppingForTakeOver),
            api::flow_summary::Status::WaitingInteractive(()) => Ok(FlowStatus::WaitingInteractive),
            api::flow_summary::Status::Held(held) => Ok(FlowStatus::Held {
                notice_dismissed: held.notice_dismissed,
            }),
            api::flow_summary::Status::ConfirmMerge(()) => Ok(FlowStatus::ConfirmMerge),
            api::flow_summary::Status::Paused(paused) => Ok(FlowStatus::Paused {
                reason: PauseReason::of_api(paused.reason)?,
                taken_over: paused.taken_over,
                notice_dismissed: paused.notice_dismissed,
            }),
            api::flow_summary::Status::Merged(()) => Ok(FlowStatus::Merged),
            api::flow_summary::Status::PrOpen(()) => Ok(FlowStatus::PrOpen),
            api::flow_summary::Status::Reviewed(()) => Ok(FlowStatus::Reviewed),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PastStep {
    pub name: FlowLabel,
    pub session_id: SessionId,
    #[serde(
        default,
        with = "opt_harness_serde",
        skip_serializing_if = "Option::is_none"
    )]
    pub harness: Option<FlowHarness>,
}

impl PastStep {
    pub fn list_of_api(said: &[api::FlowPastStep]) -> Result<Vec<PastStep>, String> {
        if said.len() > PAST_STEPS_MAX {
            return Err(format!(
                "flow lists {} past steps, more than {PAST_STEPS_MAX}",
                said.len()
            ));
        }
        said.iter()
            .map(|step| {
                let harness = match step.harness {
                    Some(said) => Some(FlowHarness::of(Harness::said(Some(said))?)?),
                    None => None,
                };
                Ok(PastStep {
                    name: FlowLabel::parse("past step name", &step.name)?,
                    session_id: SessionId::parse(&step.session_id)?,
                    harness,
                })
            })
            .collect()
    }

    #[must_use]
    pub fn ran_on(&self, run_harness: FlowHarness) -> FlowHarness {
        self.harness.unwrap_or(run_harness)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SwitchedHarness {
    pub switch: HarnessSwitch,
    pub controlled: bool,
    pub effects: Vec<FlowEffect>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HarnessSwitch {
    Kept,
    Now { from: FlowHarness },
    AtNextStep { from: FlowHarness },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Handoff {
    #[serde(with = "harness_serde")]
    from: FlowHarness,
    stage_index: u32,
    detail: Option<String>,
}

impl Handoff {
    fn validate(&self, stages: usize) -> Result<(), String> {
        let within = usize::try_from(self.stage_index).is_ok_and(|index| index < stages);
        if !within {
            return Err(format!(
                "a handoff names stage {} of {stages}",
                self.stage_index
            ));
        }
        if self
            .detail
            .as_ref()
            .is_some_and(|detail| detail.len() > REASON_BYTES_MAX)
        {
            return Err(format!(
                "a handoff says why the last step stopped in at most {REASON_BYTES_MAX} bytes"
            ));
        }
        Ok(())
    }

    #[must_use]
    pub const fn from(&self) -> FlowHarness {
        self.from
    }

    #[must_use]
    pub fn lead(&self) -> String {
        let stopped = match &self.detail {
            Some(detail) => format!(
                "The last step on {} stopped: {}.",
                self.from.program(),
                detail.trim_end_matches('.')
            ),
            None => format!("The last step on {} stopped.", self.from.program()),
        };
        let lead = format!(
            "You pick up a step that already ran on another agent and stopped before it \
             finished. {stopped} Its work so far is in this worktree: read `git status`, \
             `git diff` and the branch's `git log` before you change anything, keep what is \
             there, and finish the step rather than start it over."
        );
        assert!(
            lead.len() <= NUDGE_BYTES_MAX + REASON_BYTES_MAX,
            "a handoff fits a prompt's lead"
        );
        lead
    }
}

struct ShownStep {
    view: ViewId,
    name: String,
    session_id: Option<SessionId>,
    harness: FlowHarness,
    owned: bool,
}

struct HeldStep<'a> {
    view: Option<ViewId>,
    view_name: &'a str,
    session_id: Option<&'a SessionId>,
    owned: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StepAt {
    number: u32,
    total: u32,
}

impl StepAt {
    pub fn of(number: u32, total: u32) -> Result<StepAt, String> {
        let within = usize::try_from(total).is_ok_and(|total| total <= STAGES_MAX);
        if total == 0 || !within {
            return Err(format!(
                "flow step_total {total} must be in 1..={STAGES_MAX}"
            ));
        }
        if number == 0 || number > total {
            return Err(format!("flow step_number {number} must be in 1..={total}"));
        }
        Ok(StepAt { number, total })
    }

    #[must_use]
    pub const fn number(self) -> u32 {
        self.number
    }

    #[must_use]
    pub const fn total(self) -> u32 {
        self.total
    }
}

impl fmt::Display for StepAt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.number, self.total)
    }
}

#[must_use]
pub fn step_and_skill(
    step: StepAt,
    stage_label: &FlowLabel,
    stage_skills: Option<&ReviewSkills>,
) -> String {
    match stage_skills {
        Some(skills) if skills.is_single() => {
            format!("step {step} {stage_label} (skill {})", skills.primary())
        }
        Some(skills) => {
            format!(
                "step {step} {stage_label} (skills {})",
                skills.comma_separated()
            )
        }
        None => format!("step {step} {stage_label}"),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlowSummary {
    pub effort: Option<Effort>,
    pub worktree: WorktreeId,
    pub flow_name: FlowLabel,
    pub mode: FlowMode,
    pub harness: FlowHarness,
    pub harness_next: Option<FlowHarness>,
    pub step: StepAt,
    pub stage_label: FlowLabel,
    pub stage_skills: Option<ReviewSkills>,
    pub badge: String,
    pub status: FlowStatus,
    pub detail: Option<String>,
    pub awaiting_idle: Option<String>,
    pub limit_resets_at_secs: Option<u64>,
    pub active_view: Option<ViewId>,
    pub resume_session: Option<SessionId>,
    pub controls: Vec<FlowControl>,
    pub past_steps: Vec<PastStep>,
    pub step_limits: StepLimits,
    pub landing: bool,
    pub overnight: bool,
    pub pending_land_hold: Option<String>,
    pub land_hold_editable: bool,
    pub title: Option<FlowTitle>,
}

impl FlowSummary {
    #[must_use]
    pub fn waiting_for_github(mut self, detail: &str) -> FlowSummary {
        let badge = format!("{} waiting for GitHub", self.step);
        assert!(badge.len() <= BADGE_BYTES_MAX, "a badge fits its bound");
        self.badge = badge;
        self.detail = Some(clamp_reason(detail));
        self
    }

    #[must_use]
    pub fn waiting_for_network(mut self, detail: &str) -> FlowSummary {
        let badge = format!("{} waiting for network", self.step);
        assert!(badge.len() <= BADGE_BYTES_MAX, "a badge fits its bound");
        let clamped = clamp_reason(detail);
        assert!(
            clamped.len() <= REASON_BYTES_MAX,
            "a summary detail fits its bound"
        );
        self.badge = badge;
        self.detail = Some(clamped);
        self
    }

    #[must_use]
    pub fn awaiting_idle(mut self, why: &str) -> FlowSummary {
        assert!(
            matches!(self.status, FlowStatus::Paused { .. }),
            "only a paused flow awaits idle"
        );
        let why = why.trim();
        assert!(!why.is_empty(), "a busy wait says what it waits for");
        self.controls.retain(|control| !control.awaits_idle());
        let note = clamp_reason(why);
        assert!(
            !note.is_empty(),
            "an awaiting-idle summary explains what it waits for"
        );
        assert!(
            note.len() <= REASON_BYTES_MAX,
            "an awaiting-idle note fits its bound"
        );
        assert!(
            self.controls.iter().all(|control| !control.awaits_idle()),
            "an awaiting-idle summary withholds idle-awaiting controls"
        );
        self.awaiting_idle = Some(note);
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum FlowContext {
    Ship,
    Review(ReviewRun),
    ReviewFix(ReviewFixContext),
}

impl FlowContext {
    fn kind(&self) -> FlowKind {
        match self {
            FlowContext::Ship => FlowKind::Ship,
            FlowContext::Review(review) if review.context().has_new_commits() => FlowKind::Review,
            FlowContext::Review(_) => FlowKind::ReviewFollowUp,
            FlowContext::ReviewFix(_) => FlowKind::ReviewFix,
        }
    }

    fn review_dir_dedup_key(&self) -> Option<((String, u32, String), &GitHubPullPage, &GitOid)> {
        match self {
            FlowContext::Ship => None,
            FlowContext::Review(review) => Some((
                review.context().dedup_key(),
                review.context().pr(),
                review.context().head_sha(),
            )),
            FlowContext::ReviewFix(fix) => {
                Some((fix.dedup_key(), fix.pr(), fix.reviewed_head_sha()))
            }
        }
    }
}

impl Serialize for FlowContext {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap as _;
        match self {
            FlowContext::Ship => serializer.serialize_map(Some(0))?.end(),
            FlowContext::Review(review) => {
                let mut map = serializer.serialize_map(Some(1))?;
                map.serialize_entry("review", review)?;
                map.end()
            }
            FlowContext::ReviewFix(fix) => {
                let mut map = serializer.serialize_map(Some(1))?;
                map.serialize_entry("review_fix", fix)?;
                map.end()
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Overnight {
    #[serde(with = "overnight_issue")]
    issue: GitHubIssuePage,
    retried: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "FlowRunOnDisk")]
pub struct FlowRun {
    #[serde(with = "worktree_id")]
    worktree: WorktreeId,
    flow_name: FlowLabel,
    policy: FlowPolicy,
    stages: Vec<RunStage>,
    stage_index: u32,
    mode: FlowMode,
    #[serde(with = "harness_serde")]
    harness: FlowHarness,
    phase: FlowPhase,
    rebase_attempts: u32,
    fix_checks_attempts: u32,
    merge_race_repolls: u32,
    #[serde(with = "opt_pull_page")]
    last_pr_url: Option<PullPage>,
    #[serde(flatten)]
    context: FlowContext,
    #[serde(default)]
    past_steps: Vec<PastStep>,
    #[serde(default, skip_serializing_if = "Heals::is_unused")]
    heals: Heals,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    overnight: Option<Overnight>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    resumed: Option<Resumed>,
    #[serde(default, with = "git_oid_opt", skip_serializing_if = "Option::is_none")]
    batch_pushed_head: Option<GitOid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    local_checkout: Option<LandingCheckout>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    merged_cleanup: Option<MergedCleanup>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    network_wait: Option<NetworkWait>,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    daemon_restart_attempts: u32,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    agent_quota_attempts: u32,
    #[serde(
        default,
        with = "opt_pull_page",
        skip_serializing_if = "Option::is_none"
    )]
    opened_draft: Option<PullPage>,
    #[serde(
        default,
        with = "opt_harness_serde",
        skip_serializing_if = "Option::is_none"
    )]
    harness_next: Option<FlowHarness>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    handoff: Option<Handoff>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    land_hold: Option<PendingLandHold>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    issue_title: Option<FlowTitle>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pull_title: Option<PullTitle>,
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde skip_serializing_if passes a reference"
)]
fn is_zero_u32(value: &u32) -> bool {
    *value == 0
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FlowRunOnDisk {
    #[serde(with = "worktree_id")]
    worktree: WorktreeId,
    flow_name: FlowLabel,
    policy: FlowPolicy,
    stages: Vec<RunStage>,
    stage_index: u32,
    mode: FlowMode,
    #[serde(with = "harness_serde")]
    harness: FlowHarness,
    phase: FlowPhase,
    rebase_attempts: u32,
    fix_checks_attempts: u32,
    merge_race_repolls: u32,
    #[serde(with = "opt_pull_page")]
    last_pr_url: Option<PullPage>,
    #[serde(default)]
    review: Option<ReviewRun>,
    #[serde(default)]
    review_fix: Option<ReviewFixContext>,
    #[serde(default)]
    past_steps: Vec<PastStep>,
    #[serde(default)]
    heals: Heals,
    #[serde(default)]
    overnight: Option<Overnight>,
    #[serde(default)]
    resumed: Option<Resumed>,
    #[serde(default, with = "git_oid_opt")]
    batch_pushed_head: Option<GitOid>,
    #[serde(default)]
    local_checkout: Option<LandingCheckout>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    merged_cleanup: Option<MergedCleanup>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    network_wait: Option<NetworkWait>,
    #[serde(default)]
    daemon_restart_attempts: u32,
    #[serde(default)]
    agent_quota_attempts: u32,
    #[serde(default, with = "opt_pull_page")]
    opened_draft: Option<PullPage>,
    #[serde(default, with = "opt_harness_serde")]
    harness_next: Option<FlowHarness>,
    #[serde(default)]
    handoff: Option<Handoff>,
    #[serde(default)]
    land_hold: Option<PendingLandHold>,
    #[serde(default)]
    issue_title: Option<FlowTitle>,
    #[serde(default)]
    pull_title: Option<PullTitle>,
    #[serde(default, rename = "landing_checkout")]
    _unlocated_checkout: Option<serde::de::IgnoredAny>,
}

impl TryFrom<FlowRunOnDisk> for FlowRun {
    type Error = String;

    fn try_from(said: FlowRunOnDisk) -> Result<FlowRun, String> {
        let offset = usize::try_from(said.stage_index)
            .map_err(|_| format!("flow stage_index {} out of range", said.stage_index))?;
        if offset >= said.stages.len() {
            return Err(format!(
                "flow stage_index {} out of bounds for {} stages",
                said.stage_index,
                said.stages.len()
            ));
        }
        let phase = match said.phase {
            FlowPhase::RunningStage(step) if said.mode == FlowMode::Interactive => {
                if step.view.is_some() {
                    return Err(
                        "an interactive stage with an open view waits in WaitingInteractive"
                            .to_owned(),
                    );
                }
                if step.reported().is_some() {
                    return Err(
                        "an interactive stage cannot carry an unattended step report".to_owned(),
                    );
                }
                if step.session_id.is_some() {
                    return Err(
                        "an opening interactive stage cannot carry a captured session".to_owned(),
                    );
                }
                FlowPhase::OpeningInteractive {
                    view_name: step.view_name,
                }
            }
            other => other,
        };
        let context = match (said.review, said.review_fix) {
            (Some(_), Some(_)) => {
                return Err("a flow cannot carry both review and review_fix contexts".to_owned());
            }
            (Some(review), None) => FlowContext::Review(review),
            (None, Some(fix)) => FlowContext::ReviewFix(fix),
            (None, None) => FlowContext::Ship,
        };
        let mut run = FlowRun {
            worktree: said.worktree,
            flow_name: said.flow_name,
            policy: said.policy,
            stages: said.stages,
            stage_index: said.stage_index,
            mode: said.mode,
            harness: said.harness,
            phase,
            rebase_attempts: said.rebase_attempts,
            fix_checks_attempts: said.fix_checks_attempts,
            merge_race_repolls: said.merge_race_repolls,
            last_pr_url: said.last_pr_url,
            context,
            past_steps: said.past_steps,
            heals: said.heals,
            overnight: said.overnight,
            resumed: said.resumed,
            batch_pushed_head: said.batch_pushed_head,
            local_checkout: said.local_checkout,
            merged_cleanup: said.merged_cleanup,
            network_wait: said.network_wait,
            daemon_restart_attempts: said.daemon_restart_attempts,
            agent_quota_attempts: said.agent_quota_attempts,
            opened_draft: said.opened_draft,
            harness_next: said.harness_next,
            handoff: said.handoff,
            land_hold: said.land_hold,
            issue_title: said.issue_title,
            pull_title: said.pull_title,
        };
        run.name_paused_step_saved_unnamed()?;
        run.validate()?;
        Ok(run)
    }
}

struct Entering<'a> {
    worktree: WorktreeId,
    stages: &'a [RunStage],
    mode: FlowMode,
    harness: FlowHarness,
    policy: &'a FlowPolicy,
    context: &'a FlowContext,
    opened_draft: Option<&'a PullPage>,
    handoff: Option<Handoff>,
}

impl Entering<'_> {
    fn phase(&self, offset: usize, effects: &mut Vec<FlowEffect>) -> FlowPhase {
        assert!(offset < self.stages.len(), "a stage is entered in bounds");
        let stage = &self.stages[offset];
        let effect = match &stage.kind {
            RunStageKind::Land => return self.land(effects),
            RunStageKind::Agent(agent) => match self.mode {
                FlowMode::Interactive => FlowEffect::OpenInteractiveStage {
                    worktree: self.worktree,
                    view_name: stage.label.as_str().to_owned(),
                    harness: self.harness,
                    stage: agent.clone(),
                    replaces: None,
                },
                FlowMode::Unattended => FlowEffect::OpenUnattendedStage {
                    worktree: self.worktree,
                    view_name: stage.label.as_str().to_owned(),
                    harness: self.harness,
                    stage: UnattendedStage::Ship(agent.clone()),
                    limits: self.policy.step_limits(),
                    resume: None,
                    handoff: self.handoff.clone(),
                    replaces: None,
                },
            },
            RunStageKind::Review(review_stage) => {
                assert_eq!(self.mode, FlowMode::Unattended);
                let FlowContext::Review(review) = self.context else {
                    unreachable!("a review stage belongs to a review flow");
                };
                FlowEffect::OpenUnattendedStage {
                    worktree: self.worktree,
                    view_name: stage.label.as_str().to_owned(),
                    harness: self.harness,
                    stage: UnattendedStage::Review {
                        review: review.context().clone(),
                        stage: review_stage.clone(),
                        audits: review.outcomes().ordered_for(self.stages),
                    },
                    limits: self.policy.step_limits(),
                    resume: None,
                    handoff: self.handoff.clone(),
                    replaces: None,
                }
            }
            RunStageKind::ReviewFix => {
                assert_eq!(self.mode, FlowMode::Unattended);
                let FlowContext::ReviewFix(fix) = self.context else {
                    unreachable!("a review fix stage belongs to a review fix flow");
                };
                FlowEffect::OpenUnattendedStage {
                    worktree: self.worktree,
                    view_name: stage.label.as_str().to_owned(),
                    harness: self.harness,
                    stage: UnattendedStage::ReviewFix(fix.clone()),
                    limits: self.policy.step_limits(),
                    resume: None,
                    handoff: self.handoff.clone(),
                    replaces: None,
                }
            }
        };
        effects.push(effect);
        match self.mode {
            FlowMode::Interactive => FlowPhase::OpeningInteractive {
                view_name: stage.label.clone(),
            },
            FlowMode::Unattended => {
                FlowPhase::RunningStage(RunningStep::fresh(stage.label.clone()))
            }
        }
    }

    fn land(&self, effects: &mut Vec<FlowEffect>) -> FlowPhase {
        assert_eq!(self.context.kind(), FlowKind::Ship);
        if self.mode == FlowMode::Interactive
            && self.policy.interactive_land == InteractiveLandPolicy::StopWithPrOpen
        {
            assert!(
                self.opened_draft.is_none(),
                "an interactive flow never opens its own draft pull request"
            );
            effects.push(FlowEffect::Alert {
                worktree: self.worktree,
                title: "Flow left its pull request open".to_owned(),
                detail: "Review stages finished; interactive_land = stop leaves the merge to you"
                    .to_owned(),
                urgent: false,
                about: Alerted::Done(FlowDone::PrOpen),
            });
            return FlowPhase::Done(FlowDone::PrOpen);
        }
        effects.push(FlowEffect::PushIfAhead {
            worktree: self.worktree,
            mark_ready: self.opened_draft.cloned(),
        });
        FlowPhase::Landing(LandState::Pushing {
            turn: PushTurn::Unasked,
        })
    }
}

impl FlowRun {
    #[expect(
        clippy::too_many_arguments,
        reason = "one constructor for every kind of flow"
    )]
    fn queued_with(
        worktree: WorktreeId,
        flow_name: FlowLabel,
        policy: FlowPolicy,
        stages: Vec<RunStage>,
        mode: FlowMode,
        harness: FlowHarness,
        context: FlowContext,
        order: u64,
    ) -> FlowRun {
        let run = FlowRun {
            worktree,
            flow_name,
            policy,
            stages,
            stage_index: 0,
            mode,
            harness,
            phase: FlowPhase::Queued { order },
            rebase_attempts: 0,
            fix_checks_attempts: 0,
            merge_race_repolls: 0,
            last_pr_url: None,
            context,
            past_steps: Vec::new(),
            heals: Heals::default(),
            overnight: None,
            resumed: None,
            batch_pushed_head: None,
            local_checkout: None,
            merged_cleanup: None,
            network_wait: None,
            daemon_restart_attempts: 0,
            agent_quota_attempts: 0,
            opened_draft: None,
            harness_next: None,
            handoff: None,
            land_hold: None,
            issue_title: None,
            pull_title: None,
        };
        run.assert_invariants();
        run
    }

    fn queued(
        worktree: WorktreeId,
        spec: FlowSpec,
        mode: FlowMode,
        harness: FlowHarness,
        entry: FlowEntry,
        order: u64,
        land_hold: Option<LandHold>,
    ) -> Result<FlowRun, String> {
        let asked = match &entry {
            FlowEntry::Implement { pr, .. } => *pr,
            FlowEntry::PullRequest => PrOpening::Ready,
        };
        let mut stages = spec.effective_stages(entry)?;
        validate_efforts(harness, &stages)?;
        let has_land = stages
            .iter()
            .any(|stage| matches!(stage.kind, RunStageKind::Land));
        if let Some(hold) = &land_hold {
            if !has_land {
                return Err(format!("flow {}: has no land stage to hold", spec.name));
            }
            if mode == FlowMode::Interactive
                && spec.policy.interactive_land == InteractiveLandPolicy::StopWithPrOpen
            {
                return Err(format!(
                    "flow {}: interactive_land = stop leaves the pull request open and has no land to hold",
                    spec.name
                ));
            }
            if hold.after_target().and_then(LandAfter::worktree) == Some(worktree) {
                return Err("a flow cannot land after itself".to_owned());
            }
        }
        let opening = PrOpening::for_run(asked, mode, &stages);
        if let Some(RunStage {
            kind: RunStageKind::Agent(AgentStage::Implement { pr, .. }),
            ..
        }) = stages.first_mut()
        {
            *pr = opening;
        }
        let FlowSpec { name, policy, .. } = spec;
        let flow_name = FlowLabel::parse("flow name", &name)?;
        let mut run = FlowRun::queued_with(
            worktree,
            flow_name,
            policy,
            stages,
            mode,
            harness,
            FlowContext::Ship,
            order,
        );
        run.land_hold = land_hold.map(LandHold::into_pending);
        run.validate()?;
        run.assert_invariants();
        Ok(run)
    }

    fn queued_review(
        worktree: WorktreeId,
        policy: FlowPolicy,
        harness: FlowHarness,
        review: ReviewContext,
        skills: &ReviewSkills,
        order: u64,
    ) -> Result<FlowRun, String> {
        policy.validate(FLOW_NAME_REVIEW)?;
        let include_audits = review.has_new_commits();
        let stages = review_stages_for(skills, include_audits);
        let kind = if include_audits {
            FlowKind::Review
        } else {
            FlowKind::ReviewFollowUp
        };
        validate_run_stages(FLOW_NAME_REVIEW, &stages, kind)?;
        let flow_name = FlowLabel::parse("flow name", FLOW_NAME_REVIEW)?;
        Ok(FlowRun::queued_with(
            worktree,
            flow_name,
            policy,
            stages,
            FlowMode::Unattended,
            harness,
            FlowContext::Review(ReviewRun::new(review)),
            order,
        ))
    }

    fn queued_review_fix(
        worktree: WorktreeId,
        policy: FlowPolicy,
        harness: FlowHarness,
        fix: ReviewFixContext,
        order: u64,
    ) -> Result<FlowRun, String> {
        policy.validate(FLOW_NAME_FIX)?;
        let stages = review_fix_stages();
        validate_run_stages(FLOW_NAME_FIX, &stages, FlowKind::ReviewFix)?;
        let flow_name = FlowLabel::parse("flow name", FLOW_NAME_FIX)?;
        Ok(FlowRun::queued_with(
            worktree,
            flow_name,
            policy,
            stages,
            FlowMode::Unattended,
            harness,
            FlowContext::ReviewFix(fix),
            order,
        ))
    }

    fn leave_queue(&mut self) -> Vec<FlowEffect> {
        assert!(
            matches!(self.phase, FlowPhase::Queued { .. }),
            "only a queued flow leaves the queue"
        );
        assert_eq!(self.stage_index, 0, "a queued flow has not entered a stage");
        let mut effects = Vec::new();
        self.settle_harness_at_step();
        if matches!(self.stages[0].kind, RunStageKind::Land) {
            self.enter_land(&mut effects);
        } else {
            let handoff = self
                .handoff
                .take()
                .filter(|handoff| handoff.stage_index == 0);
            self.phase = self.entering(handoff).phase(0, &mut effects);
        }
        self.assert_invariants();
        effects
    }

    #[cfg(test)]
    fn start(
        worktree: WorktreeId,
        spec: FlowSpec,
        mode: FlowMode,
        harness: FlowHarness,
        entry: FlowEntry,
    ) -> Result<(FlowRun, Vec<FlowEffect>), String> {
        let mut run = FlowRun::queued(worktree, spec, mode, harness, entry, 0, None)?;
        let effects = run.leave_queue();
        Ok((run, effects))
    }

    #[cfg(test)]
    fn start_review(
        worktree: WorktreeId,
        policy: FlowPolicy,
        harness: FlowHarness,
        review: ReviewContext,
        skills: &ReviewSkills,
    ) -> Result<(FlowRun, Vec<FlowEffect>), String> {
        let mut run = FlowRun::queued_review(worktree, policy, harness, review, skills, 0)?;
        let effects = run.leave_queue();
        Ok((run, effects))
    }

    #[cfg(test)]
    fn start_review_fix(
        worktree: WorktreeId,
        policy: FlowPolicy,
        harness: FlowHarness,
        fix: ReviewFixContext,
    ) -> Result<(FlowRun, Vec<FlowEffect>), String> {
        let mut run = FlowRun::queued_review_fix(worktree, policy, harness, fix, 0)?;
        let effects = run.leave_queue();
        Ok((run, effects))
    }

    #[must_use]
    pub fn is_ship(&self) -> bool {
        matches!(self.context, FlowContext::Ship)
    }

    #[must_use]
    pub fn review(&self) -> Option<&ReviewContext> {
        match &self.context {
            FlowContext::Review(review) => Some(review.context()),
            FlowContext::Ship | FlowContext::ReviewFix(_) => None,
        }
    }

    #[must_use]
    pub fn review_fix(&self) -> Option<&ReviewFixContext> {
        match &self.context {
            FlowContext::ReviewFix(fix) => Some(fix),
            FlowContext::Ship | FlowContext::Review(_) => None,
        }
    }

    #[must_use]
    pub fn harness(&self) -> FlowHarness {
        self.harness
    }

    #[must_use]
    pub fn past_steps(&self) -> &[PastStep] {
        &self.past_steps
    }

    #[must_use]
    pub fn phase(&self) -> &FlowPhase {
        &self.phase
    }

    #[must_use]
    pub fn network_wait(&self) -> Option<&NetworkWait> {
        self.network_wait.as_ref()
    }

    #[must_use]
    pub fn is_waiting_for_network(&self) -> bool {
        self.network_wait.is_some()
    }

    fn phase_can_wait_for_network(&self) -> bool {
        match &self.phase {
            FlowPhase::CheckingStage(_) => matches!(
                self.current_stage().kind,
                RunStageKind::Agent(AgentStage::Implement { .. })
            ),
            FlowPhase::Landing(
                LandState::Pushing { .. }
                | LandState::PushingRebase { .. }
                | LandState::Rebasing { .. }
                | LandState::StackingBatch { .. }
                | LandState::CheckingFixChecks { .. }
                | LandState::Merging { .. }
                | LandState::MergingBatch {
                    riders: BatchMergeRiders::Intact(_),
                    ..
                },
            ) => true,
            FlowPhase::Landing(LandState::ReconcilingRemoteHead { base_name, .. }) => base_name
                .as_deref()
                .is_some_and(|name| !name.trim().is_empty()),
            FlowPhase::Landing(LandState::FetchingChecks { .. }) => self.last_pr_url.is_some(),
            _ => false,
        }
    }

    #[must_use]
    pub fn network_retry_effect(&self, now_secs: u64) -> Option<FlowEffect> {
        let wait = self.network_wait.as_ref()?;
        if !wait.is_due(now_secs) {
            return None;
        }
        Some(match &self.phase {
            FlowPhase::CheckingStage(_) => FlowEffect::CheckStagePostConditions {
                worktree: self.worktree,
                require_open_pr: matches!(
                    self.current_stage().kind,
                    RunStageKind::Agent(AgentStage::Implement { .. })
                ),
            },
            FlowPhase::Landing(LandState::Pushing { .. }) => self.push_if_ahead(),
            FlowPhase::Landing(LandState::PushingRebase { expected_head, .. }) => {
                FlowEffect::PushForceWithLease {
                    worktree: self.worktree,
                    expected_head: expected_head.clone(),
                }
            }
            FlowPhase::Landing(LandState::ReconcilingRemoteHead {
                expected_head,
                base_name,
                ..
            }) => FlowEffect::ReconcileRemoteHead {
                worktree: self.worktree,
                expected_head: expected_head.clone(),
                base_name: base_name
                    .clone()
                    .expect("a reconciling network wait keeps its base branch"),
            },
            FlowPhase::Landing(LandState::Rebasing { .. }) => FlowEffect::RunRebase {
                worktree: self.worktree,
            },
            FlowPhase::Landing(LandState::StackingBatch { turn, riders }) => {
                FlowEffect::StackBatch {
                    worktree: self.worktree,
                    pr_url: turn.pr.clone(),
                    riders: riders.clone(),
                    replacing_head: self.batch_pushed_head.clone(),
                }
            }
            FlowPhase::Landing(LandState::FetchingChecks { .. }) => FlowEffect::KeepChecks {
                worktree: self.worktree,
                pr_url: self
                    .last_pr_url
                    .clone()
                    .expect("a check-fetch network wait knows its pull request"),
            },
            FlowPhase::Landing(LandState::CheckingFixChecks { expected_head, .. }) => {
                FlowEffect::CheckFixChecksPostConditions {
                    worktree: self.worktree,
                    previous_head: expected_head.clone(),
                }
            }
            FlowPhase::Landing(LandState::Merging {
                expected_head,
                turn,
            }) => FlowEffect::MergePr {
                worktree: self.worktree,
                pr_url: turn.pr.clone(),
                merge_method: self.policy.merge_method,
                expected_head: expected_head.clone(),
            },
            FlowPhase::Landing(LandState::MergingBatch {
                expected_head,
                turn,
                riders,
            }) => FlowEffect::MergeBatch {
                worktree: self.worktree,
                pr_url: turn.pr.clone(),
                merge_method: self.policy.merge_method,
                expected_head: expected_head.clone(),
                riders: riders.as_slice().to_vec(),
            },
            _ => unreachable!("only a network-retryable phase holds a network wait"),
        })
    }

    #[must_use]
    pub fn last_pr_url(&self) -> Option<&PullPage> {
        self.phase
            .turn_ticket()
            .map(|ticket| &ticket.pr)
            .or(self.last_pr_url.as_ref())
            .or_else(|| match &self.context {
                FlowContext::Ship => None,
                FlowContext::Review(review) => Some(review.context().pr().as_pull_page()),
                FlowContext::ReviewFix(fix) => Some(fix.pr().as_pull_page()),
            })
    }

    fn name_paused_step_saved_unnamed(&mut self) -> Result<(), String> {
        let landing = self.landing();
        let stage_label = self.current_stage().label.as_str().to_owned();
        let rebase_attempts = self.rebase_attempts;
        let fix_checks_attempts = self.fix_checks_attempts;
        if let FlowPhase::Paused(paused) = &mut self.phase {
            paused.name_unnamed_step(
                landing,
                &stage_label,
                rebase_attempts,
                fix_checks_attempts,
            )?;
        }
        Ok(())
    }

    pub fn validate(&self) -> Result<(), String> {
        if let Some(order) = &self.overnight {
            let Some(RunStageKind::Agent(AgentStage::Implement { prompt, .. })) =
                self.stages.first().map(|stage| &stage.kind)
            else {
                return Err("an overnight flow must implement an issue".to_owned());
            };
            if !self.is_ship()
                || self.mode != FlowMode::Unattended
                || self.is_queued()
                || [Some(self.harness), self.harness_next]
                    .into_iter()
                    .flatten()
                    .any(|harness| !harness.allowed_for_overnight())
                || prompt.as_str() != format!("{TACKLE} {}", order.issue.url())
            {
                return Err("invalid overnight ship flow for this issue".to_owned());
            }
        }
        self.policy.validate(self.flow_name.as_str())?;
        let kind = self.context.kind();
        validate_run_stages(self.flow_name.as_str(), &self.stages, kind)?;
        validate_efforts(self.harness, &self.stages)?;
        if let Some(next) = self.harness_next {
            if next == self.harness {
                return Err(format!(
                    "a flow on {} cannot switch to {} again",
                    self.harness.program(),
                    next.program()
                ));
            }
            if matches!(self.phase, FlowPhase::Done(_)) {
                return Err("a finished flow switches to no other harness".to_owned());
            }
            validate_efforts(next, &self.stages)?;
        }
        if let Some(handoff) = &self.handoff {
            if !matches!(self.phase, FlowPhase::Paused(_)) {
                return Err("a handoff waits only in a pause".to_owned());
            }
            handoff.validate(self.stages.len())?;
        }
        let expected_name = match kind {
            FlowKind::Ship => None,
            FlowKind::Review | FlowKind::ReviewFollowUp => Some(FLOW_NAME_REVIEW),
            FlowKind::ReviewFix => Some(FLOW_NAME_FIX),
        };
        if let Some(expected_name) = expected_name {
            if self.flow_name.as_str() != expected_name {
                return Err(format!(
                    "a review flow must be named {expected_name:?}, not {:?}",
                    self.flow_name.as_str()
                ));
            }
            if self.mode != FlowMode::Unattended {
                return Err("a review or fix flow must run unattended".to_owned());
            }
            if self.last_pr_url.is_some() {
                return Err(
                    "a review or fix flow stores its pull request in its context, not last_pr_url"
                        .to_owned(),
                );
            }
            if self.rebase_attempts != 0
                || self.fix_checks_attempts != 0
                || self.merge_race_repolls != 0
            {
                return Err(
                    "a review or fix flow cannot carry ship landing attempt counters".to_owned(),
                );
            }
            if let FlowContext::Review(review) = &self.context {
                if review.outcomes.by_skill.len() > STAGE_SKILLS_MAX {
                    return Err(format!(
                        "a pull request review flow records {} audit outcomes, exceeding {STAGE_SKILLS_MAX}",
                        review.outcomes.by_skill.len()
                    ));
                }
                for skill in review.outcomes.by_skill.keys() {
                    let known = self.stages.iter().any(|stage| {
                        matches!(
                            &stage.kind,
                            RunStageKind::Review(ReviewStage::Audit(artifact)) if artifact.skill() == skill
                        )
                    });
                    if !known {
                        return Err(format!(
                            "a pull request review flow records outcome for unknown audit skill {:?}",
                            skill.as_str()
                        ));
                    }
                }
            }
        }
        let offset = usize::try_from(self.stage_index)
            .map_err(|_| format!("flow stage_index {} out of range", self.stage_index))?;
        if offset >= self.stages.len() {
            return Err(format!(
                "flow stage_index {} out of bounds for {} stages",
                self.stage_index,
                self.stages.len()
            ));
        }
        if self.rebase_attempts > self.policy.rebase_attempts_max {
            return Err(format!(
                "flow rebase_attempts {} exceeds limit {}",
                self.rebase_attempts, self.policy.rebase_attempts_max
            ));
        }
        if self.fix_checks_attempts > self.policy.fix_checks_attempts_max {
            return Err(format!(
                "flow fix_checks_attempts {} exceeds limit {}",
                self.fix_checks_attempts, self.policy.fix_checks_attempts_max
            ));
        }
        if self.past_steps.len() > PAST_STEPS_MAX {
            return Err(format!(
                "flow keeps {} past steps, more than {PAST_STEPS_MAX}",
                self.past_steps.len()
            ));
        }
        if self.opened_draft.is_some() && !self.opens_draft() {
            return Err(
                "only a flow whose implement stage opens a draft pull request marks one ready"
                    .to_owned(),
            );
        }
        if self.merge_race_repolls > MERGE_RACE_REPOLL_MAX {
            return Err(format!(
                "flow merge_race_repolls {} exceeds {MERGE_RACE_REPOLL_MAX}",
                self.merge_race_repolls
            ));
        }
        if self.daemon_restart_attempts > DAEMON_RESTART_RESUMES_MAX {
            return Err(format!(
                "flow daemon_restart_attempts {} exceeds {DAEMON_RESTART_RESUMES_MAX}",
                self.daemon_restart_attempts
            ));
        }
        if self.agent_quota_attempts > AGENT_QUOTA_RESUMES_MAX {
            return Err(format!(
                "flow agent_quota_attempts {} exceeds {AGENT_QUOTA_RESUMES_MAX}",
                self.agent_quota_attempts
            ));
        }
        if self.merged_cleanup.is_some() && (!self.landing() || self.last_pr_url.is_none()) {
            return Err(
                "merged cleanup requires a landing stage and a known pull request".to_owned(),
            );
        }
        if matches!(self.phase, FlowPhase::Done(FlowDone::Merged)) {
            if self.local_checkout.is_some() {
                return Err("a merged flow still holds a pre-merge checkout".to_owned());
            }
        } else if self.merged_cleanup.is_some() {
            return Err("only a merged flow can remove a checkout or close its row".to_owned());
        }
        self.validate_phase()
    }

    #[must_use]
    fn awaits_turn(&self) -> bool {
        self.phase.in_line_turn().is_some() || self.phase.awaits_push()
    }

    #[cfg(test)]
    #[must_use]
    fn holds_turn(&self) -> bool {
        self.phase.held_turn().is_some()
    }

    #[must_use]
    pub fn merged_cleanup(&self) -> Option<&MergedCleanup> {
        self.merged_cleanup.as_ref()
    }

    #[must_use]
    pub fn recovers_missing_worktree(&self) -> bool {
        matches!(
            self.merged_cleanup,
            Some(MergedCleanup::Remove(_) | MergedCleanup::DeleteBranch(_))
        )
    }

    #[must_use]
    pub fn batch_pushed_head(&self) -> Option<&GitOid> {
        self.batch_pushed_head.as_ref()
    }

    #[must_use]
    pub fn watched_pull_page(&self) -> Option<(PullPage, bool)> {
        if !(self.expects_pr_snapshots() || self.waits_on_github()) {
            return None;
        }
        let page = self
            .phase
            .turn_ticket()
            .map(|ticket| ticket.pr.clone())
            .or_else(|| self.last_pr_url.clone())?;
        let active = self.expects_pr_snapshots() && !self.awaits_turn();
        Some((page, active))
    }

    #[must_use]
    pub fn is_settling_pr_wait(&self, now_secs: u64) -> bool {
        match &self.phase {
            FlowPhase::Landing(
                LandState::WaitingPr {
                    pushed_at_secs,
                    unknown_streak,
                    ..
                }
                | LandState::WaitingBatchPr {
                    pushed_at_secs,
                    unknown_streak,
                    ..
                },
            ) => {
                self.last_pr_url.is_none()
                    || unknown_streak.is_some()
                    || now_secs.saturating_sub(*pushed_at_secs) < 30
            }
            _ => false,
        }
    }

    fn set_waiting_turn(&mut self, next: WaitTurn) {
        let FlowPhase::Landing(LandState::WaitingPr {
            turn, readiness, ..
        }) = &mut self.phase
        else {
            unreachable!("only a PR wait updates its waiting turn");
        };
        if !next.awaits() {
            *readiness = LineReadiness::Solo;
        }
        *turn = next;
    }

    fn set_waiting_in_line(&mut self, ticket: TurnTicket, next_readiness: LineReadiness) {
        let FlowPhase::Landing(LandState::WaitingPr {
            turn, readiness, ..
        }) = &mut self.phase
        else {
            unreachable!("only a PR wait updates its waiting turn");
        };
        *turn = WaitTurn::InLine(ticket);
        *readiness = next_readiness;
    }

    fn validate_phase(&self) -> Result<(), String> {
        if let Some(ticket) = self.phase.turn_ticket()
            && self.last_pr_url.as_ref() != Some(&ticket.pr)
        {
            return Err("flow pull request disagrees with its landing turn".to_owned());
        }
        let landing = self.landing();
        let interactive = self.mode == FlowMode::Interactive;
        if let Some(step) = self.held_step() {
            validate_label("step name", step.view_name)?;
        }
        if self.network_wait.is_some() && !self.phase_can_wait_for_network() {
            return Err("only a network operation phase can wait for the network".to_owned());
        }
        if let Some(hold) = &self.land_hold {
            if hold.after_target().and_then(LandAfter::worktree) == Some(self.worktree) {
                return Err("a flow cannot land after itself".to_owned());
            }
            if self.is_held() {
                return Err("a held flow has no other land hold pending".to_owned());
            }
            if let Some(why) = self.land_hold_refusal() {
                return Err(why.to_owned());
            }
        }
        match &self.phase {
            FlowPhase::Queued { .. } => self.validate_queued(),
            FlowPhase::OpeningInteractive { .. }
            | FlowPhase::RunningStage(_)
            | FlowPhase::CheckingStage(_)
                if landing =>
            {
                Err("a stage phase is on the land stage".to_owned())
            }
            FlowPhase::OpeningInteractive { .. } if !interactive => {
                Err("an interactive opening is in an unattended flow".to_owned())
            }
            FlowPhase::RunningStage(_) if interactive => {
                Err("an interactive stage opens in OpeningInteractive, not RunningStage".to_owned())
            }
            FlowPhase::StoppingForTakeOver { target, .. } => match target {
                TakeOverTarget::Stage if landing => {
                    Err("a stage take-over stop is on the land stage".to_owned())
                }
                TakeOverTarget::Stage if interactive => Err(
                    "an interactive stage does not stop an unattended step for take-over"
                        .to_owned(),
                ),
                TakeOverTarget::Rebase { .. } | TakeOverTarget::FixChecks if !landing => {
                    Err("a land take-over stop is on a stage that does not land".to_owned())
                }
                TakeOverTarget::Rebase { .. } if self.last_pr_url.is_none() => {
                    Err("a rebase take-over stop knows no pull request".to_owned())
                }
                TakeOverTarget::Rebase { onto } => {
                    validate_onto(onto)?;
                    self.validate_rebase_attempted()
                }
                TakeOverTarget::FixChecks => self.validate_fix_checks_attempted(),
                TakeOverTarget::Stage => Ok(()),
            },
            FlowPhase::WaitingInteractive { .. } if landing => {
                Err("an interactive wait is on the land stage".to_owned())
            }
            FlowPhase::WaitingInteractive { .. } if !interactive => {
                Err("an interactive wait is in an unattended flow".to_owned())
            }
            FlowPhase::Landing(_) if !landing => {
                Err("a land phase is on a stage that does not land".to_owned())
            }
            FlowPhase::Landing(land) => self.validate_land(land),
            FlowPhase::HeldLand { .. } if !landing => {
                Err("a held land is on a stage that does not land".to_owned())
            }
            FlowPhase::HeldLand { .. } if self.context.kind() != FlowKind::Ship => {
                Err("only a ship flow can be held before land".to_owned())
            }
            FlowPhase::HeldLand { hold, .. }
                if hold.after().and_then(LandAfter::worktree) == Some(self.worktree) =>
            {
                Err("a flow cannot land after itself".to_owned())
            }
            FlowPhase::ConfirmingMerge { .. } if !landing => {
                Err("a merge confirmation is on a stage that does not land".to_owned())
            }
            FlowPhase::ConfirmingMerge { .. } if !interactive => {
                Err("a merge confirmation is in an unattended flow".to_owned())
            }
            FlowPhase::Paused(paused) => self.validate_pause(paused, landing),
            FlowPhase::Done(FlowDone::Reviewed) if self.context.kind() == FlowKind::Ship => {
                Err("a non-review flow cannot finish as reviewed".to_owned())
            }
            FlowPhase::Done(FlowDone::Merged | FlowDone::PrOpen)
                if self.context.kind() != FlowKind::Ship =>
            {
                Err(
                    "a pull request review or fix flow cannot finish as merged or with an open pull request"
                        .to_owned(),
                )
            }
            FlowPhase::OpeningInteractive { .. }
            | FlowPhase::RunningStage(_)
            | FlowPhase::CheckingStage(_)
            | FlowPhase::WaitingInteractive { .. }
            | FlowPhase::HeldLand { .. }
            | FlowPhase::ConfirmingMerge { .. }
            | FlowPhase::Done(_) => Ok(()),
        }
    }

    fn validate_queued(&self) -> Result<(), String> {
        if self.stage_index != 0 {
            return Err("a queued flow has not entered a stage yet".to_owned());
        }
        if self.last_pr_url.is_some() || !self.past_steps.is_empty() || self.resumed.is_some() {
            return Err("a queued flow has not run a step yet".to_owned());
        }
        if self.rebase_attempts != 0
            || self.fix_checks_attempts != 0
            || self.merge_race_repolls != 0
            || self.daemon_restart_attempts != 0
            || self.agent_quota_attempts != 0
        {
            return Err("a queued flow has not tried to land or restart yet".to_owned());
        }
        if self.heals != Heals::default() {
            return Err("a queued flow has not been healed yet".to_owned());
        }
        if self.batch_pushed_head.is_some() {
            return Err("a queued flow has not pushed a batch yet".to_owned());
        }
        if self.network_wait.is_some() {
            return Err("a queued flow has not waited for the network yet".to_owned());
        }
        Ok(())
    }

    fn validate_stacked_riders(
        &self,
        turn: &TurnTicket,
        riders: &[StackedMember],
    ) -> Result<(), String> {
        let mut seen_worktrees = BTreeSet::new();
        let mut seen_prs = BTreeSet::new();
        seen_prs.insert(turn.pr.number());
        for member in riders {
            if member.worktree == self.worktree {
                return Err("a batch leader cannot list itself as a rider".to_owned());
            }
            if !seen_worktrees.insert(member.worktree) {
                return Err(format!(
                    "a batch leader cannot list rider {} more than once",
                    member.worktree
                ));
            }
            if !member.pr.same_repository(&turn.pr) || !seen_prs.insert(member.pr.number()) {
                return Err(
                    "a batch rider must target a distinct pull request in the same repository"
                        .to_owned(),
                );
            }
        }
        Ok(())
    }

    fn validate_land(&self, land: &LandState) -> Result<(), String> {
        match land {
            LandState::Pushing { .. }
            | LandState::WaitingPush { .. }
            | LandState::Merging { .. } => Ok(()),
            LandState::WaitingPr {
                expected_head,
                checked_remote_head,
                turn,
                readiness,
                ..
            } => {
                if checked_remote_head.as_ref() == Some(expected_head) {
                    return Err("checked remote head must differ from expected head".to_owned());
                }
                if !turn.awaits() && *readiness != LineReadiness::Solo {
                    return Err("only a flow waiting in line can be batchable".to_owned());
                }
                Ok(())
            }
            LandState::ReconcilingRemoteHead {
                expected_head,
                observed_head,
                base_name,
                ..
            } => {
                if expected_head == observed_head {
                    return Err(
                        "remote head reconciliation requires a differing observed head".to_owned(),
                    );
                }
                if base_name
                    .as_deref()
                    .is_some_and(|name| name.trim().is_empty())
                {
                    return Err(
                        "a remote head reconciliation names an empty base branch".to_owned()
                    );
                }
                if self.network_wait.is_some() && base_name.is_none() {
                    return Err("a reconciling network wait must record its base branch".to_owned());
                }
                Ok(())
            }
            LandState::StackingBatch { turn, riders } => {
                if self.mode != FlowMode::Unattended {
                    return Err("only an unattended flow can lead a landing batch".to_owned());
                }
                if riders.is_empty() || riders.len() >= LAND_BATCH_MAX {
                    return Err(format!(
                        "a landing batch must carry 1..{} riders, not {}",
                        LAND_BATCH_MAX,
                        riders.len()
                    ));
                }
                let mut seen_worktrees = BTreeSet::new();
                let mut seen_prs = BTreeSet::new();
                seen_prs.insert(turn.pr.number());
                for member in riders {
                    if member.worktree == self.worktree {
                        return Err("a batch leader cannot list itself as a rider".to_owned());
                    }
                    if !seen_worktrees.insert(member.worktree) {
                        return Err(format!(
                            "a batch leader cannot list rider {} more than once",
                            member.worktree
                        ));
                    }
                    if let Some(ticket) = &member.turn
                        && (!ticket.pr.same_repository(&turn.pr)
                            || !seen_prs.insert(ticket.pr.number()))
                    {
                        return Err(
                            "a batch rider must target a distinct pull request in the same repository"
                                .to_owned(),
                        );
                    }
                }
                Ok(())
            }
            LandState::WaitingBatchPr {
                expected_head,
                turn,
                riders,
                ..
            } => {
                if self.mode != FlowMode::Unattended {
                    return Err("only an unattended flow can lead a landing batch".to_owned());
                }
                if self.batch_pushed_head.as_ref() != Some(expected_head) {
                    return Err("a waiting batch must record its pushed stack head".to_owned());
                }
                if riders.is_empty() || riders.len() >= LAND_BATCH_MAX {
                    return Err(format!(
                        "a landing batch must carry 1..{} riders, not {}",
                        LAND_BATCH_MAX,
                        riders.len()
                    ));
                }
                self.validate_stacked_riders(turn, riders)
            }
            LandState::MergingBatch {
                expected_head,
                turn,
                riders,
            } => {
                if self.mode != FlowMode::Unattended {
                    return Err("only an unattended flow can lead a landing batch".to_owned());
                }
                if self.batch_pushed_head.as_ref() != Some(expected_head) {
                    return Err("a merging batch must record its pushed stack head".to_owned());
                }
                match riders {
                    BatchMergeRiders::Intact(riders) => {
                        if riders.is_empty() || riders.len() >= LAND_BATCH_MAX {
                            return Err(format!(
                                "a landing batch must carry 1..{} riders, not {}",
                                LAND_BATCH_MAX,
                                riders.len()
                            ));
                        }
                        self.validate_stacked_riders(turn, riders)
                    }
                    BatchMergeRiders::Detached { remaining } => {
                        if self.network_wait.is_some() {
                            return Err(
                                "a detached batch merge cannot wait for the network".to_owned()
                            );
                        }
                        if remaining.len() >= LAND_BATCH_MAX - 1 {
                            return Err(format!(
                                "a detached batch merge must carry fewer than {} riders, not {}",
                                LAND_BATCH_MAX - 1,
                                remaining.len()
                            ));
                        }
                        self.validate_stacked_riders(turn, remaining)
                    }
                }
            }
            LandState::InBatch { leader, .. } => {
                if self.mode != FlowMode::Unattended {
                    return Err("only an unattended flow can ride in a landing batch".to_owned());
                }
                if *leader == self.worktree {
                    return Err("a flow cannot ride in its own landing batch".to_owned());
                }
                Ok(())
            }
            LandState::WaitingTurn { resumes, .. } => match resumes {
                RebaseResume::ResolveRebase { onto, .. } => {
                    validate_onto(onto)?;
                    self.validate_rebase_attempted()
                }
                RebaseResume::ContinueRebase { onto, nudge, .. } => {
                    validate_onto(onto)?;
                    nudge.validate()?;
                    self.validate_rebase_attempted()
                }
                RebaseResume::Rebase | RebaseResume::PushRebase { .. } => {
                    self.validate_rebase_attempted()
                }
            },
            LandState::Rebasing { .. } | LandState::PushingRebase { .. } => {
                self.validate_rebase_attempted()
            }
            LandState::ResolvingRebase { onto, .. } | LandState::CheckingRebase { onto, .. } => {
                validate_onto(onto)?;
                self.validate_rebase_attempted()
            }
            LandState::FetchingChecks { .. } => {
                if self.network_wait.is_some() && self.last_pr_url.is_none() {
                    return Err(
                        "a check-fetch network wait must record its pull request".to_owned()
                    );
                }
                self.validate_fix_checks_attempted()
            }
            LandState::FixingChecks { .. } | LandState::CheckingFixChecks { .. } => {
                self.validate_fix_checks_attempted()
            }
        }
    }

    fn validate_rebase_attempted(&self) -> Result<(), String> {
        if self.rebase_attempts == 0 {
            return Err("a rebase phase is entered with no rebase attempt counted".to_owned());
        }
        Ok(())
    }

    fn validate_fix_checks_attempted(&self) -> Result<(), String> {
        if self.fix_checks_attempts == 0 {
            return Err("a CI fix phase is entered with no CI fix attempt counted".to_owned());
        }
        Ok(())
    }

    fn validate_pause(&self, paused: &PauseState, landing: bool) -> Result<(), String> {
        match &paused.body {
            PauseBody::Continuing { target, .. } => match target {
                PauseContinuation::Stage if landing => {
                    Err("a stage pause is on the land stage".to_owned())
                }
                PauseContinuation::Stage if self.mode == FlowMode::Interactive => {
                    Err("an interactive flow cannot continue an unattended step".to_owned())
                }
                PauseContinuation::Stage => Ok(()),
                PauseContinuation::Rebase { .. } if !landing => {
                    Err("a rebase pause is on a stage that does not land".to_owned())
                }
                PauseContinuation::Rebase { .. } if self.last_pr_url.is_none() => {
                    Err("a rebase pause knows no pull request".to_owned())
                }
                PauseContinuation::Rebase { onto } => {
                    validate_onto(onto)?;
                    self.validate_rebase_attempted()
                }
                PauseContinuation::FixChecks { .. } if !landing => {
                    Err("a CI fix pause is on a stage that does not land".to_owned())
                }
                PauseContinuation::FixChecks { .. } => self.validate_fix_checks_attempted(),
            },
            PauseBody::Stopped {
                detail, resumes, ..
            } => {
                if *detail == PauseDetail::TookOverHere && !paused.is_taken_over() {
                    return Err("a pause marked took_over_here is not taken over".to_owned());
                }
                match resumes {
                    StoppedResumes::CheckStage { .. } | StoppedResumes::WaitInteractive { .. }
                        if landing =>
                    {
                        Err("a stage pause is on the land stage".to_owned())
                    }
                    StoppedResumes::WaitInteractive { .. }
                        if self.mode != FlowMode::Interactive =>
                    {
                        Err("an interactive wait pause is in an unattended flow".to_owned())
                    }
                    StoppedResumes::Rebase
                    | StoppedResumes::ResolveRebase { .. }
                    | StoppedResumes::PushRebase { .. }
                        if !landing =>
                    {
                        Err("a rebase pause is on a stage that does not land".to_owned())
                    }
                    StoppedResumes::Rebase
                    | StoppedResumes::ResolveRebase { .. }
                    | StoppedResumes::PushRebase { .. }
                        if self.last_pr_url.is_none() =>
                    {
                        Err("a rebase pause knows no pull request".to_owned())
                    }
                    StoppedResumes::ResolveRebase { onto, .. } => {
                        validate_onto(onto)?;
                        self.validate_rebase_attempted()
                    }
                    StoppedResumes::Rebase | StoppedResumes::PushRebase { .. } => {
                        self.validate_rebase_attempted()
                    }
                    StoppedResumes::Restart { .. }
                    | StoppedResumes::CheckStage { .. }
                    | StoppedResumes::WaitInteractive { .. } => Ok(()),
                }
            }
        }
    }

    fn assert_invariants(&self) {
        assert!(!self.stages.is_empty(), "flow has at least one stage");
        assert!(self.stages.len() <= STAGES_MAX);
        assert!(self.stage_offset() < self.stages.len());
        assert!(self.rebase_attempts <= self.policy.rebase_attempts_max);
        assert!(self.fix_checks_attempts <= self.policy.fix_checks_attempts_max);
        assert!(self.merge_race_repolls <= MERGE_RACE_REPOLL_MAX);
        assert!(self.daemon_restart_attempts <= DAEMON_RESTART_RESUMES_MAX);
        assert!(self.agent_quota_attempts <= AGENT_QUOTA_RESUMES_MAX);
        assert!(self.past_steps.len() <= PAST_STEPS_MAX);
        assert_ne!(
            self.harness_next,
            Some(self.harness),
            "a pending switch names another harness"
        );
        assert!(
            self.harness_next.is_none() || !matches!(self.phase, FlowPhase::Done(_)),
            "a finished flow holds no pending switch"
        );
        if self.overnight.is_some() {
            assert!(
                self.harness.allowed_for_overnight(),
                "an overnight flow runs on an overnight-allowed harness"
            );
            if let Some(next) = self.harness_next {
                assert!(
                    next.allowed_for_overnight(),
                    "an overnight flow switches only to an overnight-allowed harness"
                );
            }
        }
        assert!(
            self.opened_draft.is_none() || self.opens_draft(),
            "only a flow that opens a draft pull request marks one ready"
        );
        match &self.context {
            FlowContext::Ship => {}
            FlowContext::Review(_) => {
                assert_eq!(self.flow_name.as_str(), FLOW_NAME_REVIEW);
                assert_eq!(self.mode, FlowMode::Unattended);
                assert!(self.last_pr_url.is_none());
                assert_eq!(self.rebase_attempts, 0);
                assert_eq!(self.fix_checks_attempts, 0);
                assert_eq!(self.merge_race_repolls, 0);
            }
            FlowContext::ReviewFix(_) => {
                assert_eq!(self.flow_name.as_str(), FLOW_NAME_FIX);
                assert_eq!(self.mode, FlowMode::Unattended);
                assert!(self.last_pr_url.is_none());
                assert_eq!(self.rebase_attempts, 0);
                assert_eq!(self.fix_checks_attempts, 0);
                assert_eq!(self.merge_race_repolls, 0);
            }
        }
        if let FlowPhase::Paused(paused) = &self.phase
            && paused.limit_resets_at_secs.is_some()
        {
            assert!(
                matches!(
                    paused.reason,
                    PauseReason::GitHubRateLimited | PauseReason::AgentQuotaLimited
                ),
                "only a rate limit or agent quota wait keeps a reset"
            );
        }
        let phase = self.validate_phase();
        assert!(phase.is_ok(), "flow phase invariant broken: {phase:?}");
    }

    fn stage_offset(&self) -> usize {
        usize::try_from(self.stage_index).expect("STAGES_MAX fits usize")
    }

    fn landing(&self) -> bool {
        matches!(self.current_stage().kind, RunStageKind::Land)
    }

    #[must_use]
    pub fn has_land_stage(&self) -> bool {
        self.stages
            .iter()
            .any(|stage| matches!(stage.kind, RunStageKind::Land))
    }

    #[must_use]
    pub fn can_land(&self) -> bool {
        self.is_ship()
            && self.has_land_stage()
            && !(self.mode == FlowMode::Interactive
                && self.policy.interactive_land == InteractiveLandPolicy::StopWithPrOpen)
    }

    fn land_hold_refusal(&self) -> Option<&'static str> {
        if self.context.kind() != FlowKind::Ship {
            return Some("only a ship flow can hold land");
        }
        if !self.has_land_stage() {
            return Some("a flow without a land stage cannot hold land");
        }
        if !self.can_land() {
            return Some("an interactive flow with interactive_land = stop cannot hold land");
        }
        if matches!(self.phase, FlowPhase::Done(_)) {
            return Some("cannot change land hold after the flow has finished");
        }
        let before_land = !self.landing()
            || matches!(
                self.phase,
                FlowPhase::Queued { .. } | FlowPhase::HeldLand { .. }
            );
        if !before_land {
            return Some("cannot change land hold because landing has already started");
        }
        None
    }

    #[must_use]
    pub fn is_held(&self) -> bool {
        matches!(self.phase, FlowPhase::HeldLand { .. })
    }

    #[must_use]
    pub fn is_waiting_slot_after_hold(&self) -> bool {
        matches!(
            &self.phase,
            FlowPhase::HeldLand {
                hold: HeldLand::WaitingSlot(_),
                ..
            }
        )
    }

    #[must_use]
    pub fn held_land(&self) -> Option<&HeldLand> {
        match &self.phase {
            FlowPhase::HeldLand { hold, .. } => Some(hold),
            _ => None,
        }
    }

    #[must_use]
    pub fn land_after_worktree(&self) -> Option<WorktreeId> {
        if let FlowPhase::HeldLand { hold, .. } = &self.phase {
            return hold.after().and_then(LandAfter::worktree);
        }
        self.land_hold
            .as_ref()
            .and_then(PendingLandHold::after_target)
            .and_then(LandAfter::worktree)
    }

    fn opens_draft(&self) -> bool {
        matches!(
            self.stages.first().map(|stage| &stage.kind),
            Some(RunStageKind::Agent(AgentStage::Implement {
                pr: PrOpening::Draft,
                ..
            }))
        )
    }

    #[must_use]
    pub fn opened_draft(&self) -> Option<&PullPage> {
        self.opened_draft.as_ref()
    }

    fn push_if_ahead(&self) -> FlowEffect {
        FlowEffect::PushIfAhead {
            worktree: self.worktree,
            mark_ready: self.opened_draft.clone(),
        }
    }

    fn entering(&self, handoff: Option<Handoff>) -> Entering<'_> {
        Entering {
            worktree: self.worktree,
            stages: &self.stages,
            mode: self.mode,
            harness: self.harness,
            policy: &self.policy,
            context: &self.context,
            opened_draft: self.opened_draft.as_ref(),
            handoff,
        }
    }

    #[must_use]
    pub fn overnight_retry(&self) -> Option<PauseReason> {
        let order = self.overnight.as_ref()?;
        if !self.landing() || self.batch_pushed_head.is_some() {
            return None;
        }
        self.local_checkout.as_ref()?;
        let FlowPhase::Paused(pause) = &self.phase else {
            return None;
        };
        if order.retried
            || pause.is_repeated()
            || pause.is_taken_over()
            || pause.is_notice_dismissed()
            || self.mode != FlowMode::Unattended
            || !matches!(
                pause.reason(),
                PauseReason::ChecksFetchFailed | PauseReason::PullRequestStateUnknown
            )
        {
            return None;
        }
        Some(pause.reason())
    }

    #[must_use]
    pub fn overnight_issue(&self) -> Option<&str> {
        self.overnight.as_ref().map(|order| order.issue.url())
    }

    fn prompt(&self) -> Option<&ImplementPrompt> {
        match &self.stages.first()?.kind {
            RunStageKind::Agent(AgentStage::Implement { prompt, .. }) => Some(prompt),
            RunStageKind::Agent(_)
            | RunStageKind::Review(_)
            | RunStageKind::ReviewFix
            | RunStageKind::Land => None,
        }
    }

    #[must_use]
    pub fn asked_issue(&self) -> Option<IssuePage> {
        issue_asked(self.prompt()?.as_str())
    }

    #[must_use]
    pub fn untitled_issue(&self) -> Option<IssuePage> {
        if !self.is_active() || self.issue_title.is_some() || self.pull_title().is_some() {
            return None;
        }
        self.asked_issue()
    }

    fn pull_title(&self) -> Option<&PullTitle> {
        let named = self.pull_title.as_ref()?;
        self.last_pr_url()
            .is_none_or(|known| named.names(known))
            .then_some(named)
    }

    #[must_use]
    pub fn title(&self) -> Option<FlowTitle> {
        self.pull_title()
            .map(PullTitle::title)
            .or(self.issue_title.as_ref())
            .cloned()
            .or_else(|| self.typed_title())
    }

    fn typed_title(&self) -> Option<FlowTitle> {
        let prompt = self.prompt()?.as_str();
        match issue_asked(prompt) {
            Some(_) => None,
            None => FlowTitle::of_prompt(prompt),
        }
    }

    fn name_issue(&mut self, issue: &IssuePage, title: FlowTitle) -> bool {
        if self.asked_issue().as_ref() != Some(issue) || self.issue_title.as_ref() == Some(&title) {
            return false;
        }
        self.issue_title = Some(title);
        true
    }

    fn name_pull(&mut self, named: &PullNamed) -> bool {
        let of_this_flow = match (self.last_pr_url(), &self.pull_title) {
            (Some(known), _) => named.title.names(known),
            (None, Some(kept)) if kept.names_same_pull(&named.title) => true,
            (None, _) => named.open && self.is_active(),
        };
        if !of_this_flow || self.pull_title.as_ref() == Some(&named.title) {
            return false;
        }
        self.pull_title = Some(named.title.clone());
        true
    }

    #[must_use]
    pub fn is_active(&self) -> bool {
        !matches!(self.phase, FlowPhase::Done(_))
    }

    #[must_use]
    pub fn is_queued(&self) -> bool {
        matches!(self.phase, FlowPhase::Queued { .. })
    }

    #[must_use]
    pub fn holds_slot(&self) -> bool {
        match &self.phase {
            FlowPhase::Queued { .. } | FlowPhase::HeldLand { .. } | FlowPhase::Done(_) => false,
            FlowPhase::Paused(paused) => !paused.notice_dismissed,
            FlowPhase::OpeningInteractive { .. }
            | FlowPhase::RunningStage(_)
            | FlowPhase::CheckingStage(_)
            | FlowPhase::StoppingForTakeOver { .. }
            | FlowPhase::WaitingInteractive { .. }
            | FlowPhase::Landing(_)
            | FlowPhase::ConfirmingMerge { .. } => true,
        }
    }

    fn queue_order(&self) -> Option<u64> {
        match self.phase {
            FlowPhase::Queued { order } => Some(order),
            _ => None,
        }
    }

    #[must_use]
    pub fn current_stage(&self) -> &RunStage {
        let offset = self.stage_offset();
        assert!(offset < self.stages.len());
        &self.stages[offset]
    }

    #[must_use]
    pub fn current_step(&self) -> StepAt {
        let step_total = u32::try_from(self.stages.len()).expect("STAGES_MAX fits u32");
        StepAt::of(self.stage_index + 1, step_total)
            .expect("a run's stage index is within its stages")
    }

    #[must_use]
    fn current_step_and_skill(&self) -> String {
        let stage = self.current_stage();
        let skills = stage.skills();
        step_and_skill(self.current_step(), &stage.label, skills.as_ref())
    }

    fn held_step(&self) -> Option<HeldStep<'_>> {
        match &self.phase {
            FlowPhase::OpeningInteractive { view_name } => Some(HeldStep {
                view: None,
                view_name: view_name.as_str(),
                session_id: None,
                owned: true,
            }),
            FlowPhase::RunningStage(step)
            | FlowPhase::Landing(
                LandState::ResolvingRebase { step, .. } | LandState::FixingChecks { step, .. },
            ) => Some(HeldStep {
                view: step.view,
                view_name: step.view_name.as_str(),
                session_id: step.session_id.as_ref(),
                owned: true,
            }),
            FlowPhase::CheckingStage(step)
            | FlowPhase::StoppingForTakeOver { step, .. }
            | FlowPhase::Landing(
                LandState::WaitingTurn {
                    resumes: RebaseResume::ResolveRebase { step, .. },
                    ..
                }
                | LandState::CheckingRebase { step, .. }
                | LandState::CheckingFixChecks { step, .. },
            ) => Some(HeldStep {
                view: step.view,
                view_name: &step.view_name,
                session_id: step.session_id.as_ref(),
                owned: true,
            }),
            FlowPhase::Landing(LandState::WaitingTurn {
                resumes: RebaseResume::ContinueRebase { step, .. },
                ..
            }) => Some(HeldStep {
                view: step.view,
                view_name: &step.view_name,
                session_id: Some(&step.session_id),
                owned: true,
            }),
            FlowPhase::Paused(paused) => paused.held_step(),
            FlowPhase::Queued { .. }
            | FlowPhase::WaitingInteractive { .. }
            | FlowPhase::Landing(_)
            | FlowPhase::HeldLand { .. }
            | FlowPhase::ConfirmingMerge { .. }
            | FlowPhase::Done(_) => None,
        }
    }

    #[must_use]
    pub fn active_view(&self) -> Option<ViewId> {
        if let FlowPhase::WaitingInteractive { view, .. } = &self.phase {
            return Some(*view);
        }
        self.held_step().and_then(|step| step.view)
    }

    #[must_use]
    pub fn log_view(&self) -> Option<ViewId> {
        let for_the_user = match &self.phase {
            FlowPhase::WaitingInteractive { .. } | FlowPhase::OpeningInteractive { .. } => true,
            FlowPhase::Paused(paused) => paused.leaves_step_to_the_user(),
            _ => false,
        };
        let steps_print = self.mode == FlowMode::Unattended || self.landing();
        self.active_view()
            .filter(|_| self.is_ship() && steps_print && !for_the_user)
    }

    fn view_to_take_over(&self) -> Option<ViewId> {
        match (self.resume_session(), self.active_view()) {
            (None, Some(view)) if self.log_view().is_none() => Some(view),
            _ => None,
        }
    }

    #[must_use]
    pub fn active_trust_check_view(&self) -> Option<ViewId> {
        if self.harness == FlowHarness::Pi {
            return None;
        }
        match &self.phase {
            FlowPhase::WaitingInteractive {
                view,
                session_id: None,
            } => Some(*view),
            FlowPhase::RunningStage(step)
            | FlowPhase::Landing(
                LandState::FixingChecks { step, .. } | LandState::ResolvingRebase { step, .. },
            ) if step.session_id.is_none() => step.view,
            _ => None,
        }
    }

    #[must_use]
    pub fn resume_session(&self) -> Option<&SessionId> {
        if let FlowPhase::WaitingInteractive { session_id, .. } = &self.phase {
            return session_id.as_ref();
        }
        self.held_step().and_then(|step| step.session_id)
    }

    #[must_use]
    pub fn github_limit(&self) -> Option<GitHubLimit> {
        match &self.phase {
            FlowPhase::Paused(paused) => paused.github_limit(),
            _ => None,
        }
    }

    #[must_use]
    pub fn agent_quota_limit(&self) -> Option<AgentQuotaLimit> {
        match &self.phase {
            FlowPhase::Paused(paused) => paused.agent_quota_limit(),
            _ => None,
        }
    }

    #[must_use]
    pub const fn agent_quota_attempts(&self) -> u32 {
        self.agent_quota_attempts
    }

    #[must_use]
    pub fn waits_on_github(&self) -> bool {
        let FlowPhase::Paused(paused) = &self.phase else {
            return false;
        };
        paused.reason.watches_github()
            && self.landing()
            && matches!(
                paused.body,
                PauseBody::Stopped {
                    resumes: StoppedResumes::Restart { step: None },
                    taken_over_agent: false,
                    ..
                }
            )
    }

    #[must_use]
    pub fn expects_pr_snapshots(&self) -> bool {
        matches!(
            self.phase,
            FlowPhase::Landing(
                LandState::WaitingPr { .. }
                    | LandState::WaitingTurn { .. }
                    | LandState::WaitingPush { .. }
                    | LandState::WaitingBatchPr { .. }
            ) | FlowPhase::ConfirmingMerge { .. }
        )
    }

    #[must_use]
    pub fn available_controls(&self) -> Vec<FlowControl> {
        if self.network_wait.is_some() {
            let controls = vec![
                FlowControl::RetryStep,
                FlowControl::Pause,
                FlowControl::Abort,
            ];
            assert!(controls.len() <= FlowControl::ALL.len());
            return controls;
        }
        let controls = match &self.phase {
            FlowPhase::Done(_) => Vec::new(),
            FlowPhase::WaitingInteractive { .. } => vec![
                FlowControl::Advance,
                FlowControl::AutoRest,
                FlowControl::Pause,
                FlowControl::RetryStep,
                FlowControl::SkipStep,
                FlowControl::Abort,
            ],
            FlowPhase::ConfirmingMerge { .. } => vec![
                FlowControl::Advance,
                FlowControl::AutoRest,
                FlowControl::Resume,
                FlowControl::Abort,
            ],
            FlowPhase::HeldLand {
                notice_dismissed, ..
            } => {
                let mut controls = vec![FlowControl::Advance];
                if !notice_dismissed {
                    controls.push(FlowControl::DismissNotice);
                }
                controls.push(FlowControl::Abort);
                controls
            }
            FlowPhase::OpeningInteractive { .. } => vec![FlowControl::Pause, FlowControl::Abort],
            FlowPhase::RunningStage(_)
            | FlowPhase::Landing(
                LandState::ResolvingRebase { .. } | LandState::FixingChecks { .. },
            ) => {
                let mut controls = vec![FlowControl::Pause];
                if self.active_view().is_some() {
                    controls.push(FlowControl::TakeOver);
                }
                controls.push(FlowControl::Abort);
                controls
            }
            FlowPhase::Landing(
                LandState::WaitingPr { .. }
                | LandState::WaitingTurn { .. }
                | LandState::WaitingPush { .. }
                | LandState::WaitingBatchPr { .. }
                | LandState::InBatch { .. },
            ) => {
                vec![FlowControl::Pause, FlowControl::Abort]
            }
            FlowPhase::Queued { .. }
            | FlowPhase::CheckingStage(_)
            | FlowPhase::StoppingForTakeOver { .. }
            | FlowPhase::Landing(
                LandState::Pushing { .. }
                | LandState::ReconcilingRemoteHead { .. }
                | LandState::Rebasing { .. }
                | LandState::CheckingRebase { .. }
                | LandState::PushingRebase { .. }
                | LandState::StackingBatch { .. }
                | LandState::MergingBatch { .. }
                | LandState::FetchingChecks { .. }
                | LandState::CheckingFixChecks { .. }
                | LandState::Merging { .. },
            ) => vec![FlowControl::Abort],
            FlowPhase::Paused(paused) => {
                let (remedy, _) = paused.remedy();
                let interactive = self.mode == FlowMode::Interactive;
                let resumes = !paused.repeated;
                let mut controls = vec![remedy.control()];
                let rest = [
                    resumes.then_some(FlowControl::Resume),
                    (interactive && resumes).then_some(FlowControl::AutoRest),
                    Some(FlowControl::RetryStep),
                    paused
                        .agent_quota_limit()
                        .is_some()
                        .then_some(FlowControl::Pause),
                    self.current_stage()
                        .kind
                        .can_skip()
                        .then_some(FlowControl::SkipStep),
                    Some(FlowControl::TakeOver),
                    (!paused.notice_dismissed).then_some(FlowControl::DismissNotice),
                    Some(FlowControl::Abort),
                ];
                for control in rest.into_iter().flatten() {
                    if !controls.contains(&control) {
                        controls.push(control);
                    }
                }
                assert_eq!(
                    controls.contains(&FlowControl::DismissNotice),
                    !paused.notice_dismissed,
                    "Dismiss notice is offered exactly while the notice is shown"
                );
                assert_eq!(
                    controls.contains(&FlowControl::Resume),
                    resumes,
                    "Resume is offered unless resuming just led back to the same pause"
                );
                controls
            }
        };
        assert!(controls.len() <= FlowControl::ALL.len());
        controls
    }

    #[must_use]
    fn summary(&self) -> FlowSummary {
        self.assert_invariants();
        let step = self.current_step();
        let stage = self.current_stage();
        let stage_label = stage.label.clone();
        let stage_skills = stage.skills();
        let pending_land_hold = self
            .land_hold
            .as_ref()
            .map(|hold| clamp_reason(&hold.detail()));
        assert!(
            pending_land_hold
                .as_ref()
                .is_none_or(|text| text.len() <= REASON_BYTES_MAX),
            "a pending land hold fits its bound"
        );
        if let Some(wait) = &self.network_wait {
            let badge = format!("{step} waiting for network");
            assert!(badge.len() <= BADGE_BYTES_MAX, "a badge fits its bound");
            let detail = clamp_reason(&format!("waiting for network: {}", wait.why));
            assert!(
                detail.len() <= REASON_BYTES_MAX,
                "a summary detail fits its bound"
            );
            return FlowSummary {
                worktree: self.worktree,
                flow_name: self.flow_name.clone(),
                mode: self.mode,
                harness: self.harness,
                harness_next: self.harness_next,
                step,
                stage_label,
                stage_skills,
                badge,
                status: FlowStatus::Running,
                detail: Some(detail),
                awaiting_idle: None,
                limit_resets_at_secs: None,
                active_view: self.active_view(),
                resume_session: self.resume_session().cloned(),
                controls: self.available_controls(),
                past_steps: self.past_steps.clone(),
                effort: stage.effort,
                step_limits: self.policy.step_limits(),
                landing: matches!(self.phase, FlowPhase::Landing(_)),
                overnight: self.overnight.is_some(),
                pending_land_hold,
                land_hold_editable: self.land_hold_refusal().is_none(),
                title: self.title(),
            };
        }
        let (badge, status, detail) = match &self.phase {
            FlowPhase::Queued { .. } => ("queued".to_owned(), FlowStatus::Queued, None),
            FlowPhase::Done(FlowDone::Merged) => ("merged".to_owned(), FlowStatus::Merged, None),
            FlowPhase::Done(FlowDone::PrOpen) => ("pr open".to_owned(), FlowStatus::PrOpen, None),
            FlowPhase::Done(FlowDone::Reviewed) => {
                let badge = match self.context {
                    FlowContext::ReviewFix(_) => "fixed",
                    FlowContext::Review(_) => "reviewed",
                    FlowContext::Ship => unreachable!("ship flow cannot finish as reviewed"),
                };
                (badge.to_owned(), FlowStatus::Reviewed, None)
            }
            FlowPhase::ConfirmingMerge { turn, .. } => (
                format!("{step} merge?"),
                FlowStatus::ConfirmMerge,
                Some(clamp_reason(&format!(
                    "the pull request is clean and ready to merge · {}",
                    turn.pr.url()
                ))),
            ),
            FlowPhase::HeldLand {
                hold,
                notice_dismissed,
            } => (
                "held".to_owned(),
                FlowStatus::Held {
                    notice_dismissed: *notice_dismissed,
                },
                Some(clamp_reason(&hold.detail())),
            ),
            FlowPhase::Paused(paused) => (
                paused.reason.label().to_owned(),
                FlowStatus::Paused {
                    reason: paused.reason,
                    taken_over: paused.is_taken_over(),
                    notice_dismissed: paused.notice_dismissed,
                },
                Some(self.pause_said(paused)),
            ),
            FlowPhase::WaitingInteractive { .. } => (
                format!("{step} {stage_label}"),
                FlowStatus::WaitingInteractive,
                None,
            ),
            FlowPhase::OpeningInteractive { .. } | FlowPhase::CheckingStage(_) => {
                (format!("{step} {stage_label}"), FlowStatus::Running, None)
            }
            FlowPhase::RunningStage(running) => {
                let detail = running.reported().map(|reported| {
                    clamp_reason(
                        &StepFailure::Reported(reported.clone())
                            .of_step(running.view_name().as_str()),
                    )
                });
                (format!("{step} {stage_label}"), FlowStatus::Running, detail)
            }
            FlowPhase::StoppingForTakeOver { .. } => (
                format!("{step} takeover"),
                FlowStatus::StoppingForTakeOver,
                Some(clamp_reason(&format!(
                    "stopping {} for takeover",
                    self.current_step_and_skill()
                ))),
            ),
            FlowPhase::Landing(land) => {
                let tag = match land {
                    LandState::Rebasing { .. }
                    | LandState::ResolvingRebase { .. }
                    | LandState::CheckingRebase { .. }
                    | LandState::PushingRebase { .. } => "rebase",
                    LandState::StackingBatch { .. } | LandState::InBatch { .. } => "batch",
                    LandState::WaitingBatchPr { .. } => "batch CI",
                    LandState::FetchingChecks { .. }
                    | LandState::FixingChecks { .. }
                    | LandState::CheckingFixChecks { .. } => "fix CI",
                    LandState::Merging { .. } | LandState::MergingBatch { .. } => "merging",
                    LandState::WaitingTurn { .. } | LandState::WaitingPush { .. } => "in line",
                    LandState::WaitingPr { turn, .. } if turn.awaits() => "in line",
                    LandState::Pushing { .. }
                    | LandState::WaitingPr { .. }
                    | LandState::ReconcilingRemoteHead { .. } => "CI",
                };
                let detail = match land {
                    LandState::ResolvingRebase { step: running, .. }
                    | LandState::FixingChecks { step: running, .. } => {
                        running.reported().map(|reported| {
                            clamp_reason(
                                &StepFailure::Reported(reported.clone())
                                    .of_step(running.view_name().as_str()),
                            )
                        })
                    }
                    LandState::StackingBatch { riders, .. } => Some(clamp_reason(&format!(
                        "stacking {} PRs together",
                        riders.len() + 1
                    ))),
                    LandState::WaitingBatchPr { riders, .. } => Some(clamp_reason(&format!(
                        "running CI for {} PRs together",
                        riders.len() + 1
                    ))),
                    LandState::MergingBatch { riders, .. } if !riders.is_empty() => Some(
                        clamp_reason(&format!("merging batch of {} PRs", riders.len() + 1)),
                    ),
                    _ => None,
                };
                (format!("{step} {tag}"), FlowStatus::Running, detail)
            }
        };
        assert!(badge.len() <= BADGE_BYTES_MAX, "a badge fits its bound");
        assert!(
            detail
                .as_ref()
                .is_none_or(|text| text.len() <= REASON_BYTES_MAX),
            "a summary detail fits its bound"
        );
        let limit_resets_at_secs = match &self.phase {
            FlowPhase::Paused(paused) if !paused.is_taken_over() => paused.limit_resets_at_secs,
            _ => None,
        };
        assert!(
            limit_resets_at_secs.is_none() || status.waits_for_limit(),
            "only a limit-waiting summary carries a reset timestamp"
        );
        FlowSummary {
            worktree: self.worktree,
            flow_name: self.flow_name.clone(),
            mode: self.mode,
            harness: self.harness,
            harness_next: self.harness_next,
            step,
            stage_label,
            stage_skills,
            badge,
            status,
            detail,
            awaiting_idle: None,
            limit_resets_at_secs,
            active_view: self.active_view(),
            resume_session: self.resume_session().cloned(),
            controls: self.available_controls(),
            past_steps: self.past_steps.clone(),
            effort: stage.effort,
            step_limits: self.policy.step_limits(),
            landing: matches!(self.phase, FlowPhase::Landing(_)),
            overnight: self.overnight.is_some(),
            pending_land_hold,
            land_hold_editable: self.land_hold_refusal().is_none(),
            title: self.title(),
        }
    }

    fn handle(&mut self, event: FlowEvent) -> Vec<FlowEffect> {
        let now_secs = match &event {
            FlowEvent::PushFinished { now_secs, .. }
            | FlowEvent::LeasePushFinished { now_secs, .. }
            | FlowEvent::RemoteHeadReconciled { now_secs, .. }
            | FlowEvent::PrSnapshot { now_secs, .. }
            | FlowEvent::BatchStacked { now_secs, .. }
            | FlowEvent::MergeFinished { now_secs, .. } => *now_secs,
            _ => 0,
        };
        self.handle_in_line(event, now_secs, TurnAccess::Free)
    }

    #[cfg(test)]
    fn handle_at(&mut self, event: FlowEvent, now_secs: u64) -> Vec<FlowEffect> {
        self.handle_in_line(event, now_secs, TurnAccess::Free)
    }

    fn handle_in_line(
        &mut self,
        event: FlowEvent,
        now_secs: u64,
        turn_access: TurnAccess,
    ) -> Vec<FlowEffect> {
        self.assert_invariants();
        let shown = self.shown_step();
        let mut effects = Vec::new();
        match event {
            FlowEvent::ViewOpened { view } => self.on_view_opened(view),
            FlowEvent::ViewOpenFailed { why } => self.on_view_open_failed(&why, &mut effects),
            FlowEvent::StepAuthFailed { why } => self.on_step_auth_failed(&why, &mut effects),
            FlowEvent::TrustPromptDetected { view, why } => {
                self.on_trust_prompt_detected(view, &why, &mut effects);
            }
            FlowEvent::SessionCaptured { view, session_id } => {
                self.on_session_captured(view, &session_id, &mut effects);
            }
            FlowEvent::TerminalExited {
                view,
                exit,
                failure,
            } => {
                self.on_terminal_exited(view, exit, failure.as_ref(), &mut effects);
            }
            FlowEvent::StagePostConditionsChecked(result) => {
                self.on_stage_post_conditions(result, now_secs, &mut effects);
            }
            FlowEvent::PushFinished {
                result,
                now_secs: pushed_at,
            } => {
                if let FlowPhase::Landing(LandState::Pushing { turn }) = &self.phase {
                    let push = LandPush::Standard(turn.clone());
                    self.on_land_push_finished(push, result, pushed_at, &mut effects);
                }
            }
            FlowEvent::LeasePushFinished {
                result,
                now_secs: pushed_at,
            } => {
                if let FlowPhase::Landing(LandState::PushingRebase {
                    expected_head,
                    turn,
                }) = &self.phase
                {
                    let push = LandPush::Rebase {
                        expected_head: expected_head.clone(),
                        turn: turn.clone(),
                    };
                    self.on_land_push_finished(push, result, pushed_at, &mut effects);
                }
            }
            FlowEvent::RemoteHeadReconciled {
                outcome,
                now_secs: reconciled_at,
            } => {
                self.on_remote_head_reconciled(outcome, reconciled_at, &mut effects);
            }
            FlowEvent::PrSnapshot {
                snapshot,
                now_secs: snap_at,
            } => {
                self.on_pr_snapshot(snapshot, snap_at, turn_access, &mut effects);
            }
            FlowEvent::RebaseFinished(outcome) => {
                self.on_rebase_finished(outcome, now_secs, &mut effects);
            }
            FlowEvent::RebasePostConditionsChecked(result) => {
                self.on_rebase_post_conditions(result, &mut effects);
            }
            FlowEvent::BatchStacked { .. } => {}
            FlowEvent::ChecksFetched(result) => {
                self.on_checks_fetched(result, now_secs, &mut effects);
            }
            FlowEvent::FixChecksPostConditionsChecked(result) => {
                self.on_fix_checks_post_conditions(result, now_secs, &mut effects);
            }
            FlowEvent::MergeFinished {
                outcome,
                now_secs: merged_at,
            } => {
                self.on_merge_finished(outcome, merged_at, &mut effects);
            }
            FlowEvent::PrMissing => self.on_pr_missing(&mut effects),
            FlowEvent::TakeOverOpened(confirmed) => self.on_take_over_opened(confirmed),
            FlowEvent::TakeOverFailed { why } => self.on_take_over_failed(why.as_deref()),
            FlowEvent::WorkerFailed { why } => self.on_worker_failed(&why, &mut effects),
            FlowEvent::GitHubLimitRead { resets_at_secs } => {
                if let FlowPhase::Paused(paused) = &mut self.phase {
                    paused.read_github_limit(resets_at_secs);
                }
            }
            FlowEvent::AgentQuotaLimitRead { resets_at_secs } => {
                if let FlowPhase::Paused(paused) = &mut self.phase {
                    paused.read_agent_quota_limit(resets_at_secs);
                }
            }
            FlowEvent::LandAfterChecked { pr, state } => {
                self.on_land_after_checked(&pr, state, &mut effects);
            }
            FlowEvent::LandAfterMissing { pr } => {
                self.on_land_after_missing(&pr, &mut effects);
            }
            FlowEvent::DaemonRestarted => self.on_daemon_restarted(&mut effects),
        }
        self.retire_shown(shown, &mut effects);
        self.settle_harness();
        self.assert_invariants();
        effects
    }

    fn mark_repeated(&mut self, now_secs: u64, effects: &mut [FlowEffect]) {
        let FlowPhase::Paused(paused) = &self.phase else {
            return;
        };
        let Some(resumed) = self.resumed.take() else {
            return;
        };
        let unbidden = !matches!(
            paused.reason,
            PauseReason::UserPaused | PauseReason::DaemonRestarted
        );
        let heals_itself = paused.reason.watches_github()
            || matches!(
                paused.reason,
                PauseReason::GitHubRateLimited | PauseReason::AgentQuotaLimited
            );
        let same = paused.reason == resumed.reason && paused.detail() == resumed.detail.as_deref();
        let soon = now_secs.saturating_sub(resumed.at_secs) <= REPEAT_WINDOW_SECS;
        if !(unbidden && !heals_itself && same && soon) {
            return;
        }
        let mut paused = paused.clone();
        paused.repeated = true;
        let said = self.pause_said(&paused);
        self.phase = FlowPhase::Paused(paused);
        for effect in effects {
            if let FlowEffect::Alert {
                worktree,
                detail,
                urgent: true,
                ..
            } = effect
                && *worktree == self.worktree
            {
                detail.clone_from(&said);
            }
        }
    }

    fn shown_step(&self) -> Option<ShownStep> {
        if let FlowPhase::WaitingInteractive { view, session_id } = &self.phase {
            return Some(ShownStep {
                view: *view,
                name: self.current_stage().label.as_str().to_owned(),
                session_id: session_id.clone(),
                harness: self.harness,
                owned: true,
            });
        }
        let step = self.held_step()?;
        Some(ShownStep {
            view: step.view?,
            name: step.view_name.to_owned(),
            session_id: step.session_id.cloned(),
            harness: self.harness,
            owned: step.owned,
        })
    }

    fn view_taken_over(&self) -> bool {
        matches!(
            &self.phase,
            FlowPhase::Paused(paused) if paused.holds_paused_view()
        )
    }

    fn remember_past_step(&mut self, name: &str, session_id: SessionId, harness: FlowHarness) {
        if self.past_steps.len() == PAST_STEPS_MAX {
            self.past_steps.remove(0);
        }
        let name =
            FlowLabel::parse("past step name", name).expect("a held step's name was validated");
        self.past_steps.push(PastStep {
            name,
            session_id,
            harness: Some(harness),
        });
        assert!(self.past_steps.len() <= PAST_STEPS_MAX);
    }

    fn retire_shown(&mut self, shown: Option<ShownStep>, effects: &mut Vec<FlowEffect>) {
        let Some(shown) = shown else {
            return;
        };
        if self.active_view() == Some(shown.view) {
            return;
        }
        let closed_already = effects.iter().any(|effect| {
            matches!(effect, FlowEffect::CloseStepView { view, .. } if *view == shown.view)
        });
        assert!(!closed_already, "a step's view closes once");
        if let Some(session_id) = shown.session_id
            && self.resume_session() != Some(&session_id)
        {
            self.remember_past_step(&shown.name, session_id, shown.harness);
        }
        assert!(self.past_steps.len() <= PAST_STEPS_MAX);
        if !shown.owned {
            return;
        }
        let opening = effects.iter_mut().find_map(|effect| match effect {
            FlowEffect::OpenInteractiveStage { replaces, .. }
            | FlowEffect::OpenUnattendedStage { replaces, .. }
            | FlowEffect::OpenUnattendedHelper { replaces, .. } => Some(replaces),
            _ => None,
        });
        match opening {
            Some(replaces) => {
                assert!(
                    replaces.is_none(),
                    "a step's view replaces one view at most"
                );
                *replaces = Some(shown.view);
            }
            None => effects.push(FlowEffect::CloseStepView {
                worktree: self.worktree,
                view: shown.view,
            }),
        }
    }

    fn switch_harness(&mut self, to: FlowHarness) -> Result<HarnessSwitch, String> {
        self.assert_invariants();
        let from = self.harness;
        if matches!(self.phase, FlowPhase::Done(_)) {
            return Err(format!(
                "the flow is {}, with no step left to run on {}",
                self.summary().badge,
                to.program()
            ));
        }
        if to == from {
            self.harness_next = None;
            self.assert_invariants();
            return Ok(HarnessSwitch::Kept);
        }
        if self.overnight.is_some() && !to.allowed_for_overnight() {
            return Err(format!(
                "an overnight flow runs on claude or agy, whose quota Talk checks, not on {}",
                to.program()
            ));
        }
        validate_efforts(to, &self.stages)
            .map_err(|why| format!("the flow stays on {}: {why}", from.program()))?;
        self.harness_next = Some(to);
        let switch = if self.settle_harness() {
            HarnessSwitch::Now { from }
        } else {
            HarnessSwitch::AtNextStep { from }
        };
        self.assert_invariants();
        Ok(switch)
    }

    fn switches_now(&self) -> bool {
        match &self.phase {
            FlowPhase::Queued { .. } | FlowPhase::HeldLand { .. } => true,
            FlowPhase::Paused(paused) => {
                !paused.holds_paused_view()
                    && !matches!(
                        paused.body,
                        PauseBody::Stopped {
                            resumes: StoppedResumes::WaitInteractive { .. },
                            ..
                        }
                    )
            }
            _ => false,
        }
    }

    fn settle_harness(&mut self) -> bool {
        if !matches!(self.phase, FlowPhase::Paused(_)) {
            self.handoff = None;
        }
        if self.harness_next.is_none() || !self.switches_now() {
            return false;
        }
        let from = self.harness;
        if let FlowPhase::Paused(paused) = &mut self.phase {
            let detail = paused.detail().map(clamp_reason);
            let held = paused.let_go_of_session();
            if let Some((name, session_id)) = held {
                self.remember_past_step(&name, session_id, from);
            }
            let handoff = match self.handoff.take() {
                Some(earlier) if earlier.stage_index == self.stage_index => earlier,
                _ => Handoff {
                    from,
                    stage_index: self.stage_index,
                    detail,
                },
            };
            self.handoff = Some(handoff);
        }
        self.settle_harness_at_step();
        true
    }

    fn settle_harness_at_step(&mut self) {
        let Some(to) = self.harness_next.take() else {
            return;
        };
        let from = self.harness;
        assert_ne!(from, to, "a pending switch names another harness");
        for step in &mut self.past_steps {
            step.harness.get_or_insert(from);
        }
        self.harness = to;
        self.agent_quota_attempts = 0;
    }

    #[must_use]
    pub const fn harness_next(&self) -> Option<FlowHarness> {
        self.harness_next
    }

    #[must_use]
    pub const fn handoff(&self) -> Option<&Handoff> {
        self.handoff.as_ref()
    }

    fn available(&self, control: FlowControl) -> Result<(), String> {
        if self.available_controls().contains(&control) {
            return Ok(());
        }
        Err(format!(
            "{} is not available while the flow is {}",
            control.label(),
            self.summary().badge
        ))
    }

    #[cfg(test)]
    fn control(&mut self, control: FlowControl) -> Result<Vec<FlowEffect>, String> {
        self.control_at(control, 0, TurnAccess::Free)
    }

    fn control_at(
        &mut self,
        control: FlowControl,
        now_secs: u64,
        turn_access: TurnAccess,
    ) -> Result<Vec<FlowEffect>, String> {
        self.assert_invariants();
        self.available(control)?;
        let before = self.phase.clone();
        let network_retry = control == FlowControl::RetryStep && self.network_wait.is_some();
        let shown = self.shown_step();
        let mut effects = Vec::new();
        self.on_control(control, now_secs, turn_access, &mut effects);
        if control == FlowControl::Abort
            && !self.view_taken_over()
            && let Some(view) = self.active_view()
        {
            effects.push(FlowEffect::CloseStepView {
                worktree: self.worktree,
                view,
            });
        }
        self.retire_shown(shown, &mut effects);
        if network_retry {
            assert_eq!(
                self.phase, before,
                "a network retry keeps the current phase"
            );
            assert_eq!(effects.len(), 1, "a network retry emits its retry effect");
        } else if !matches!(control, FlowControl::TakeOver | FlowControl::Abort) {
            assert_ne!(self.phase, before, "an available control moves the flow");
        }
        self.settle_harness();
        self.assert_invariants();
        Ok(effects)
    }

    fn running_unattended_step(&self) -> Option<&RunningStep> {
        match &self.phase {
            FlowPhase::RunningStage(step)
            | FlowPhase::Landing(
                LandState::ResolvingRebase { step, .. } | LandState::FixingChecks { step, .. },
            ) => Some(step),
            _ => None,
        }
    }

    fn running_unattended_step_mut(&mut self) -> Option<&mut RunningStep> {
        match &mut self.phase {
            FlowPhase::RunningStage(step)
            | FlowPhase::Landing(
                LandState::ResolvingRebase { step, .. } | LandState::FixingChecks { step, .. },
            ) => Some(step),
            _ => None,
        }
    }

    fn running_headless_view(&self) -> Option<ViewId> {
        self.running_unattended_step().and_then(|step| step.view)
    }

    fn stop_running_step(&self, effects: &mut Vec<FlowEffect>) {
        if let Some(view) = self.running_headless_view() {
            effects.push(FlowEffect::StopStep {
                worktree: self.worktree,
                view,
            });
        }
    }

    fn enter_stage(&mut self, index: u32, effects: &mut Vec<FlowEffect>) {
        self.network_wait = None;
        let offset = usize::try_from(index).expect("STAGES_MAX fits usize");
        if offset >= self.stages.len() {
            self.daemon_restart_attempts = 0;
            self.agent_quota_attempts = 0;
            self.handoff = None;
            self.harness_next = None;
            match self.context {
                FlowContext::Review(_) => {
                    self.phase = FlowPhase::Done(FlowDone::Reviewed);
                    effects.push(FlowEffect::OpenFindingsView {
                        worktree: self.worktree,
                    });
                    effects.push(FlowEffect::Alert {
                        worktree: self.worktree,
                        title: "Review complete".to_owned(),
                        detail: "Findings ready".to_owned(),
                        urgent: false,
                        about: Alerted::Done(FlowDone::Reviewed),
                    });
                }
                FlowContext::ReviewFix(_) => {
                    self.phase = FlowPhase::Done(FlowDone::Reviewed);
                    effects.push(FlowEffect::OpenFindingsView {
                        worktree: self.worktree,
                    });
                    effects.push(FlowEffect::Alert {
                        worktree: self.worktree,
                        title: "Fixes complete".to_owned(),
                        detail: "Fix outcomes saved to findings".to_owned(),
                        urgent: false,
                        about: Alerted::Done(FlowDone::Reviewed),
                    });
                }
                FlowContext::Ship => {
                    assert!(
                        self.opened_draft.is_none(),
                        "a ship flow with no land stage never opens its own draft pull request"
                    );
                    self.phase = FlowPhase::Done(FlowDone::PrOpen);
                    effects.push(FlowEffect::Alert {
                        worktree: self.worktree,
                        title: "Flow complete".to_owned(),
                        detail:
                            "All stages finished; with no land stage, the pull request stays open"
                                .to_owned(),
                        urgent: false,
                        about: Alerted::Done(FlowDone::PrOpen),
                    });
                }
            }
            return;
        }
        if matches!(self.stages[offset].kind, RunStageKind::Land) {
            self.merge_race_repolls = 0;
        }
        if index != self.stage_index {
            self.daemon_restart_attempts = 0;
            self.agent_quota_attempts = 0;
        }
        self.settle_harness_at_step();
        if matches!(self.stages[offset].kind, RunStageKind::Land) {
            self.stage_index = index;
            self.heals = Heals::default();
            self.enter_land(effects);
            return;
        }
        let handoff = self
            .handoff
            .take()
            .filter(|handoff| handoff.stage_index == index);
        let phase = self.entering(handoff).phase(offset, effects);
        self.stage_index = index;
        self.phase = phase;
        self.heals = Heals::default();
    }

    fn enter_land(&mut self, effects: &mut Vec<FlowEffect>) {
        assert!(self.landing(), "enter_land runs only on the land stage");
        self.network_wait = None;
        self.merge_race_repolls = 0;
        match self.land_hold.take() {
            Some(PendingLandHold::Manual { reason }) => {
                let hold = HeldLand::Manual { reason };
                let detail = clamp_reason(&hold.detail());
                self.phase = FlowPhase::HeldLand {
                    hold,
                    notice_dismissed: false,
                };
                effects.push(FlowEffect::Alert {
                    worktree: self.worktree,
                    title: "Flow held before land".to_owned(),
                    detail,
                    urgent: false,
                    about: Alerted::Notice,
                });
            }
            Some(PendingLandHold::After(after)) => {
                if let Some(pr) = after.pr() {
                    effects.push(FlowEffect::CheckLandAfter {
                        worktree: self.worktree,
                        pr: pr.clone(),
                    });
                }
                let hold = HeldLand::After(after);
                let detail = clamp_reason(&hold.detail());
                self.phase = FlowPhase::HeldLand {
                    hold,
                    notice_dismissed: false,
                };
                effects.push(FlowEffect::Alert {
                    worktree: self.worktree,
                    title: "Flow held before land".to_owned(),
                    detail,
                    urgent: false,
                    about: Alerted::Notice,
                });
            }
            Some(PendingLandHold::AfterFailed { why }) => {
                let paused = PauseState::bare_restart(PauseReason::LandAfterFailed, why.into());
                self.pause(paused, effects, true);
            }
            None => {
                self.phase = self.entering(None).land(effects);
            }
        }
    }

    fn release_held_land(&mut self, detail: &str, effects: &mut Vec<FlowEffect>) {
        assert!(
            matches!(self.phase, FlowPhase::HeldLand { .. }),
            "only a held land flow can be released"
        );
        assert!(self.land_hold.is_none());
        effects.push(FlowEffect::Alert {
            worktree: self.worktree,
            title: "Flow released into land".to_owned(),
            detail: clamp_reason(detail),
            urgent: false,
            about: Alerted::Resumed,
        });
        self.enter_stage(self.stage_index, effects);
    }

    fn wait_for_slot_after_merge(&mut self) {
        let FlowPhase::HeldLand {
            hold: HeldLand::After(target),
            ..
        } = &self.phase
        else {
            return;
        };
        let target = target.clone();
        self.phase = FlowPhase::HeldLand {
            hold: HeldLand::WaitingSlot(target),
            notice_dismissed: true,
        };
        self.assert_invariants();
    }

    fn on_land_after_checked(
        &mut self,
        pr: &PullPage,
        state: PrState,
        effects: &mut Vec<FlowEffect>,
    ) {
        let FlowPhase::HeldLand {
            hold: HeldLand::After(target),
            ..
        } = &self.phase
        else {
            return;
        };
        if matches!(target, LandAfter::PullRequest { .. }) && !target.matches_pr(pr) {
            return;
        }
        match state {
            PrState::Merged => {
                let detail = format!("{} merged", pr.url());
                self.release_held_land(&detail, effects);
            }
            PrState::Closed => {
                let detail = format!("{} was closed without merging", pr.url());
                let paused = PauseState::bare_restart(PauseReason::LandAfterFailed, detail);
                self.pause(paused, effects, true);
            }
            PrState::Open | PrState::Draft => {}
        }
    }

    fn on_land_after_missing(&mut self, pr: &PullPage, effects: &mut Vec<FlowEffect>) {
        let FlowPhase::HeldLand {
            hold: HeldLand::After(target),
            ..
        } = &self.phase
        else {
            return;
        };
        if matches!(target, LandAfter::PullRequest { .. }) && !target.matches_pr(pr) {
            return;
        }
        let detail = format!("{} was not found on GitHub", pr.url());
        let paused = PauseState::bare_restart(PauseReason::LandAfterFailed, detail);
        self.pause(paused, effects, true);
    }

    fn confirm_merge(
        &mut self,
        turn: TurnTicket,
        expected_head: GitOid,
        effects: &mut Vec<FlowEffect>,
    ) {
        self.network_wait = None;
        let pr_url = turn.pr.clone();
        self.phase = FlowPhase::Landing(LandState::Merging {
            expected_head: expected_head.clone(),
            turn,
        });
        effects.push(FlowEffect::MergePr {
            worktree: self.worktree,
            pr_url,
            merge_method: self.policy.merge_method,
            expected_head,
        });
    }

    fn pause(&mut self, paused: PauseState, effects: &mut Vec<FlowEffect>, urgent: bool) {
        let (paused, title, urgent) = if paused.hits_github_limit() {
            let title = "Flow waits for GitHub's rate limit".to_owned();
            (paused.into_github_limit_wait(), title, false)
        } else {
            let title = format!("Flow paused: {}", paused.reason.label());
            (paused, title, urgent)
        };
        self.enter_pause(paused, title, effects, urgent);
    }

    fn pause_failed_step(
        &mut self,
        paused: PauseState,
        failure: Option<&StepFailure>,
        effects: &mut Vec<FlowEffect>,
    ) {
        let waits_for_quota = failure.is_some_and(StepFailure::is_agent_quota)
            && !paused.hits_github_limit()
            && self.harness_next.is_none()
            && self.agent_quota_attempts < AGENT_QUOTA_RESUMES_MAX;
        if !waits_for_quota {
            self.pause(paused, effects, true);
            return;
        }
        self.agent_quota_attempts += 1;
        assert!(self.agent_quota_attempts <= AGENT_QUOTA_RESUMES_MAX);
        let title = "Flow waits for agent quota".to_owned();
        self.enter_pause(paused.into_agent_quota_wait(), title, effects, false);
    }

    fn enter_pause(
        &mut self,
        paused: PauseState,
        title: String,
        effects: &mut Vec<FlowEffect>,
        urgent: bool,
    ) {
        self.network_wait = None;
        let paused = paused.clamp_detail();
        let detail = self.pause_said(&paused);
        let about = Alerted::Paused(paused.reason);
        let fetching = matches!(
            self.phase,
            FlowPhase::Landing(LandState::FetchingChecks { .. })
        );
        self.phase = FlowPhase::Paused(paused);
        if fetching && self.overnight_retry() == Some(PauseReason::ChecksFetchFailed) {
            assert!(self.fix_checks_attempts > 0);
            self.fix_checks_attempts -= 1;
        }
        effects.push(FlowEffect::Alert {
            worktree: self.worktree,
            title,
            detail,
            urgent,
            about,
        });
    }

    fn set_step_limits(&mut self, update: StepLimitsUpdate) -> Result<StepLimits, String> {
        self.assert_invariants();
        if !matches!(self.phase, FlowPhase::Paused(_)) {
            return Err(format!(
                "step limits can only be changed while the flow is paused, not {}",
                self.summary().badge
            ));
        }
        update.apply(&mut self.policy);
        self.assert_invariants();
        Ok(self.policy.step_limits())
    }

    fn set_land_hold(&mut self, hold: Option<LandHold>) -> Result<LandHoldChange, String> {
        self.assert_invariants();
        if let Some(why) = self.land_hold_refusal() {
            return Err(why.to_owned());
        }
        if let Some(LandHold::After(after)) = &hold {
            assert_ne!(after.worktree(), Some(self.worktree));
            if self
                .last_pr_url
                .as_ref()
                .is_some_and(|own| after.matches_pr(own))
            {
                return Err("a flow cannot land after its own pull request".to_owned());
            }
        }
        if let FlowPhase::HeldLand {
            hold: held,
            notice_dismissed,
        } = &mut self.phase
        {
            let Some(hold) = hold else {
                return Ok(LandHoldChange::Releases);
            };
            *held = match hold {
                LandHold::Manual { reason } => HeldLand::Manual { reason },
                LandHold::After(after) => HeldLand::After(after),
            };
            *notice_dismissed = false;
        } else {
            self.land_hold = hold.map(LandHold::into_pending);
        }
        self.assert_invariants();
        Ok(LandHoldChange::Kept(Vec::new()))
    }

    fn report_step(&mut self, why: StepSaid) -> Result<ReportedStep, String> {
        self.assert_invariants();
        let Some(step) = self.running_unattended_step_mut() else {
            return Err(format!(
                "no unattended step is running on this flow (currently {})",
                self.summary().badge
            ));
        };
        let step_name = step.view_name.clone();
        let effect = step.report(why).map_err(|existing| {
            format!(
                "step {} already reported: {}",
                step_name.as_str(),
                existing.as_str()
            )
        })?;
        self.assert_invariants();
        Ok(ReportedStep { step_name, effect })
    }

    pub fn revert_report_step(&mut self) {
        self.assert_invariants();
        let step = self
            .running_unattended_step_mut()
            .expect("only a running unattended step can revert its report");
        step.revert_report();
        self.assert_invariants();
    }

    fn pause_said(&self, paused: &PauseState) -> String {
        let (_, advice) = paused.remedy();
        let page = self.last_pr_url.as_ref().filter(|_| self.landing());
        let tail = match page {
            Some(page) => format!("{ADVICE_LEAD}{advice}{PAGE_LEAD}{}", page.url()),
            None => format!("{ADVICE_LEAD}{advice}"),
        };
        assert!(
            tail.len() + ELLIPSIS.len() < REASON_BYTES_MAX,
            "a pause's advice and page leave room for what happened"
        );
        let room = REASON_BYTES_MAX - tail.len();
        let body = match paused.detail() {
            None => format!("you took over at {}", self.current_step_and_skill()),
            Some(text) if paused.is_taken_over() => {
                format!("{}: {text}", self.current_step_and_skill())
            }
            Some(text)
                if matches!(
                    paused.reason,
                    PauseReason::GitHubRateLimited | PauseReason::AgentQuotaLimited
                ) =>
            {
                paused.said_waiting(text)
            }
            Some(text) => text.to_owned(),
        };
        let said = format!("{}{tail}", clamp_bytes(&body, room));
        assert!(
            said.len() <= REASON_BYTES_MAX,
            "a pause's text fits its bound"
        );
        assert!(
            said.ends_with(&tail),
            "a pause's advice and page stay whole"
        );
        said
    }

    fn on_view_opened(&mut self, view: ViewId) {
        match &mut self.phase {
            FlowPhase::OpeningInteractive { .. } => {
                self.phase = FlowPhase::WaitingInteractive {
                    view,
                    session_id: None,
                };
            }
            FlowPhase::RunningStage(step)
            | FlowPhase::Landing(
                LandState::ResolvingRebase { step, .. } | LandState::FixingChecks { step, .. },
            ) if step.view.is_none() => {
                step.view = Some(view);
            }
            _ => {}
        }
    }

    pub fn late_view_opened(&mut self, view: ViewId, view_name: &str) -> LateView {
        self.assert_invariants();
        let FlowPhase::Paused(paused) = &mut self.phase else {
            return LateView::Unheld;
        };
        let late = paused.on_late_view_opened(view, view_name);
        self.assert_invariants();
        late
    }

    fn on_view_open_failed(&mut self, why: &str, effects: &mut Vec<FlowEffect>) {
        let detail = format!("the step's view did not open: {why}");
        self.pause_opening_step(OpeningFailure::StepFailed, detail, effects);
    }

    fn on_step_auth_failed(&mut self, why: &StepSaid, effects: &mut Vec<FlowEffect>) {
        self.pause_opening_step(OpeningFailure::AuthFailed, why.as_str().to_owned(), effects);
    }

    fn on_trust_prompt_detected(
        &mut self,
        view: ViewId,
        why: &StepSaid,
        effects: &mut Vec<FlowEffect>,
    ) {
        let reason = PauseReason::TrustPrompt;
        let detail = why.as_str().to_owned();
        let paused = match &self.phase {
            FlowPhase::RunningStage(step) if step.view == Some(view) => step
                .clone()
                .paused_restart_discarding_report(reason, detail),
            FlowPhase::Landing(LandState::FixingChecks { step, .. }) if step.view == Some(view) => {
                step.clone()
                    .paused_restart_discarding_report(reason, detail)
            }
            FlowPhase::Landing(LandState::ResolvingRebase { onto, step, .. })
                if step.view == Some(view) =>
            {
                step.clone()
                    .paused_resolve_rebase_discarding_report(reason, detail, onto.clone())
            }
            FlowPhase::WaitingInteractive {
                view: active,
                session_id,
            } if *active == view => PauseState::stopped(
                reason,
                detail,
                StoppedResumes::WaitInteractive {
                    view: PausedViewId::FlowOwned(*active),
                    view_name: self.current_stage().label.as_str().to_owned(),
                    session_id: session_id.clone(),
                },
            ),
            _ => return,
        };
        self.stop_running_step(effects);
        self.pause(paused, effects, true);
    }

    fn pause_opening_step(
        &mut self,
        failure: OpeningFailure,
        detail: String,
        effects: &mut Vec<FlowEffect>,
    ) {
        let reason = failure.pause_reason();
        assert_ne!(detail, "", "a pause detail is non-empty");
        let paused = match &self.phase {
            FlowPhase::OpeningInteractive { view_name } => {
                ActiveStep::fresh(view_name.as_str().to_owned()).paused_restart(reason, detail)
            }
            FlowPhase::RunningStage(step) if step.view.is_none() => {
                let step = step.clone();
                if step.reported().is_some() {
                    step.paused_restart_or_reported(reason, detail)
                } else if let Some(continuing) = step.clone().into_continuing_unreported() {
                    PauseState::continuing(reason, detail, continuing, PauseContinuation::Stage)
                } else {
                    step.paused_restart_or_reported(reason, detail)
                }
            }
            FlowPhase::Landing(LandState::FixingChecks {
                expected_head,
                step,
                ..
            }) if step.view.is_none() => {
                let (expected_head, step) = (expected_head.clone(), step.clone());
                if step.reported().is_some() {
                    step.paused_restart_or_reported(reason, detail)
                } else if let Some(continuing) = step.clone().into_continuing_unreported() {
                    PauseState::continuing(
                        reason,
                        detail,
                        continuing,
                        PauseContinuation::FixChecks { expected_head },
                    )
                } else {
                    step.paused_restart_or_reported(reason, detail)
                }
            }
            FlowPhase::Landing(LandState::ResolvingRebase { onto, step, .. })
                if step.view.is_none() =>
            {
                let (onto, step) = (onto.clone(), step.clone());
                if step.reported().is_some() {
                    step.paused_resolve_rebase_or_reported(reason, detail, onto)
                } else if let Some(continuing) = step.clone().into_continuing_unreported() {
                    PauseState::continuing(
                        reason,
                        detail,
                        continuing,
                        PauseContinuation::Rebase { onto },
                    )
                } else {
                    step.paused_resolve_rebase_or_reported(reason, detail, onto)
                }
            }
            _ => return,
        };
        self.pause(paused, effects, true);
    }

    fn on_worker_failed(&mut self, why: &str, effects: &mut Vec<FlowEffect>) {
        let why = why.to_owned();
        let paused = match &self.phase {
            FlowPhase::Queued { .. }
            | FlowPhase::Done(_)
            | FlowPhase::Paused(_)
            | FlowPhase::WaitingInteractive { .. }
            | FlowPhase::HeldLand { .. }
            | FlowPhase::ConfirmingMerge { .. } => {
                return;
            }
            FlowPhase::OpeningInteractive { view_name } => {
                ActiveStep::fresh(view_name.as_str().to_owned())
                    .paused_restart(PauseReason::StepFailed, why)
            }
            FlowPhase::RunningStage(step) => step
                .clone()
                .paused_restart_or_reported(PauseReason::StepFailed, why),
            FlowPhase::CheckingStage(step) => step
                .clone()
                .paused_check_stage(PauseReason::StepFailed, why),
            FlowPhase::StoppingForTakeOver { step, target } => match target {
                TakeOverTarget::Stage | TakeOverTarget::FixChecks => {
                    step.clone().paused_restart(PauseReason::StepFailed, why)
                }
                TakeOverTarget::Rebase { onto } => {
                    step.clone()
                        .paused_resolve_rebase(PauseReason::StepFailed, why, onto.clone())
                }
            },
            FlowPhase::Landing(land) => match land {
                LandState::Pushing { .. } => PauseState::bare_restart(PauseReason::PushFailed, why),
                LandState::PushingRebase { expected_head, .. } => PauseState::stopped(
                    PauseReason::PushFailed,
                    why,
                    StoppedResumes::PushRebase {
                        expected_head: expected_head.clone(),
                    },
                ),
                LandState::WaitingPr { .. }
                | LandState::ReconcilingRemoteHead { .. }
                | LandState::WaitingPush { .. }
                | LandState::WaitingBatchPr { .. }
                | LandState::InBatch { .. } => {
                    PauseState::bare_restart(PauseReason::StepFailed, why)
                }
                LandState::StackingBatch { .. } => {
                    PauseState::bare_restart(PauseReason::RebaseFailed, why)
                }
                LandState::WaitingTurn { resumes, .. } => {
                    resumes.clone().into_pause(PauseReason::StepFailed, why)
                }
                LandState::Rebasing { .. } => {
                    PauseState::stopped(PauseReason::RebaseFailed, why, StoppedResumes::Rebase)
                }
                LandState::ResolvingRebase { onto, step, .. } => step
                    .clone()
                    .paused_resolve_rebase_or_reported(PauseReason::StepFailed, why, onto.clone()),
                LandState::CheckingRebase { onto, step, .. } => {
                    step.clone()
                        .paused_resolve_rebase(PauseReason::StepFailed, why, onto.clone())
                }
                LandState::FetchingChecks { .. } => {
                    PauseState::bare_restart(PauseReason::ChecksFetchFailed, why)
                }
                LandState::FixingChecks { step, .. } => step
                    .clone()
                    .paused_restart_or_reported(PauseReason::StepFailed, why),
                LandState::CheckingFixChecks { step, .. } => {
                    step.clone().paused_restart(PauseReason::StepFailed, why)
                }
                LandState::Merging { .. } | LandState::MergingBatch { .. } => {
                    PauseState::bare_restart(PauseReason::MergeFailed, why)
                }
            },
        };
        self.pause(paused, effects, true);
    }

    fn on_session_captured(&mut self, view: ViewId, raw: &str, effects: &mut Vec<FlowEffect>) {
        let session_id = match SessionId::parse(raw) {
            Ok(session_id) => session_id,
            Err(why) => {
                effects.push(FlowEffect::Alert {
                    worktree: self.worktree,
                    title: "Flow ignored a session id".to_owned(),
                    detail: clamp_reason(&format!(
                        "view {view} reported an unusable session id ({why}); Take over starts a fresh session"
                    )),
                    urgent: false,
                    about: Alerted::Notice,
                });
                return;
            }
        };
        match &mut self.phase {
            FlowPhase::WaitingInteractive {
                view: active,
                session_id: slot,
            } if *active == view => {
                *slot = Some(session_id);
            }
            FlowPhase::RunningStage(step)
            | FlowPhase::Landing(
                LandState::ResolvingRebase { step, .. } | LandState::FixingChecks { step, .. },
            ) if step.view == Some(view) => {
                step.session_id = Some(session_id);
            }
            FlowPhase::CheckingStage(step)
            | FlowPhase::StoppingForTakeOver { step, .. }
            | FlowPhase::Landing(
                LandState::WaitingTurn {
                    resumes: RebaseResume::ResolveRebase { step, .. },
                    ..
                }
                | LandState::CheckingRebase { step, .. }
                | LandState::CheckingFixChecks { step, .. },
            ) if step.view == Some(view) => {
                step.session_id = Some(session_id);
            }
            FlowPhase::Landing(LandState::WaitingTurn {
                resumes: RebaseResume::ContinueRebase { step, .. },
                ..
            }) if step.view == Some(view) => {
                step.session_id = session_id;
            }
            FlowPhase::Paused(paused) => {
                paused.on_session_captured(view, session_id);
            }
            _ => {}
        }
    }

    fn on_terminal_exited(
        &mut self,
        view: ViewId,
        exit: TerminalExit,
        failure: Option<&StepFailure>,
        effects: &mut Vec<FlowEffect>,
    ) {
        if exit.is_success() {
            assert!(failure.is_none(), "a step that succeeded leaves no failure");
        }
        let failed = |view_name: &str| match failure {
            Some(failure) => failure.of_step(view_name),
            None => format!("{view_name} ended with {exit}"),
        };
        let reason = if failure.is_some_and(StepFailure::is_auth) {
            PauseReason::AuthFailed
        } else if failure.is_some_and(StepFailure::is_trust_prompt) {
            PauseReason::TrustPrompt
        } else {
            PauseReason::StepFailed
        };
        let went_quiet = matches!(failure, Some(StepFailure::Idle { .. }));
        match &self.phase {
            FlowPhase::RunningStage(step) if step.view == Some(view) => {
                let step = step.clone();
                if step.reported().is_some() {
                    let paused =
                        step.paused_restart_or_reported(PauseReason::StepFailed, String::new());
                    self.pause(paused, effects, true);
                    return;
                }
                if !exit.is_success() {
                    let detail = failed(step.view_name.as_str());
                    let paused = if reason == PauseReason::StepFailed
                        && let Some(continuing) = step.clone().into_continuing_unreported()
                    {
                        if went_quiet && self.heals_once(Heal::WentQuiet, &detail, effects) {
                            self.continue_stage(
                                continuing.session_id,
                                Heal::WentQuiet.nudge(),
                                effects,
                            );
                            return;
                        }
                        PauseState::continuing(
                            PauseReason::StepFailed,
                            detail,
                            continuing,
                            PauseContinuation::Stage,
                        )
                    } else {
                        step.paused_restart_or_reported(reason, detail)
                    };
                    self.pause_failed_step(paused, failure, effects);
                    return;
                }
                let (active, reported) = step.split();
                assert!(reported.is_none());
                self.check_stage(active, effects);
            }
            FlowPhase::Landing(LandState::ResolvingRebase { onto, step, turn })
                if step.view == Some(view) =>
            {
                let (onto, step, turn) = (onto.clone(), step.clone(), turn.clone());
                if step.reported().is_some() {
                    let paused = step.paused_resolve_rebase_or_reported(
                        PauseReason::StepFailed,
                        String::new(),
                        onto,
                    );
                    self.pause(paused, effects, true);
                    return;
                }
                if !exit.is_success() {
                    let detail = failed(step.view_name.as_str());
                    let paused = if reason == PauseReason::StepFailed
                        && let Some(continuing) = step.clone().into_continuing_unreported()
                    {
                        if went_quiet && self.heals_once(Heal::WentQuiet, &detail, effects) {
                            self.start_rebase_resume(
                                RebaseResume::ContinueRebase {
                                    onto,
                                    step: continuing,
                                    nudge: Heal::WentQuiet.nudge(),
                                },
                                turn,
                                effects,
                            );
                            return;
                        }
                        PauseState::continuing(
                            PauseReason::StepFailed,
                            detail,
                            continuing,
                            PauseContinuation::Rebase { onto },
                        )
                    } else {
                        step.paused_resolve_rebase_or_reported(reason, detail, onto)
                    };
                    self.pause_failed_step(paused, failure, effects);
                    return;
                }
                let (active, reported) = step.split();
                assert!(reported.is_none());
                self.phase = FlowPhase::Landing(LandState::CheckingRebase {
                    onto: onto.clone(),
                    step: active,
                    turn,
                });
                effects.push(FlowEffect::CheckRebasePostConditions {
                    worktree: self.worktree,
                    onto,
                });
            }
            FlowPhase::Landing(LandState::FixingChecks {
                expected_head,
                step,
                place,
            }) if step.view == Some(view) => {
                let (expected_head, step, place) =
                    (expected_head.clone(), step.clone(), place.clone());
                if step.reported().is_some() {
                    let paused =
                        step.paused_restart_or_reported(PauseReason::StepFailed, String::new());
                    self.pause(paused, effects, true);
                    return;
                }
                if !exit.is_success() {
                    let detail = failed(step.view_name.as_str());
                    let paused = if reason == PauseReason::StepFailed
                        && let Some(continuing) = step.clone().into_continuing_unreported()
                    {
                        if went_quiet && self.heals_once(Heal::WentQuiet, &detail, effects) {
                            self.continue_fix_checks(
                                expected_head,
                                continuing,
                                &Heal::WentQuiet.nudge(),
                                effects,
                            );
                            return;
                        }
                        PauseState::continuing(
                            PauseReason::StepFailed,
                            detail,
                            continuing,
                            PauseContinuation::FixChecks { expected_head },
                        )
                    } else {
                        step.paused_restart_or_reported(reason, detail)
                    };
                    self.pause_failed_step(paused, failure, effects);
                    return;
                }
                let (active, reported) = step.split();
                assert!(reported.is_none());
                self.phase = FlowPhase::Landing(LandState::CheckingFixChecks {
                    expected_head: expected_head.clone(),
                    step: active,
                    place,
                });
                effects.push(FlowEffect::CheckFixChecksPostConditions {
                    worktree: self.worktree,
                    previous_head: expected_head,
                });
            }
            _ => {}
        }
    }

    fn record_network_failure(&mut self, why: &str, now_secs: u64) -> Option<String> {
        assert!(
            self.phase_can_wait_for_network(),
            "only a network-retryable phase records a network wait"
        );
        assert!(
            is_network_failure(why),
            "only a passing network failure waits for the network"
        );
        let clamped_why = clamp_reason(why);
        match &mut self.network_wait {
            None => {
                let delay = network_wait_delay_secs(1).min(NETWORK_WAIT_MAX_SECS);
                let retry_at_secs = now_secs.saturating_add(delay);
                assert!(retry_at_secs >= now_secs);
                assert!(retry_at_secs - now_secs <= NETWORK_WAIT_MAX_SECS);
                self.network_wait = Some(NetworkWait {
                    started_at_secs: now_secs,
                    retry_at_secs,
                    attempts: 1,
                    why: clamped_why,
                });
                None
            }
            Some(wait) => {
                let elapsed = now_secs.saturating_sub(wait.started_at_secs);
                if elapsed >= NETWORK_WAIT_MAX_SECS || wait.attempts >= NETWORK_RETRY_ATTEMPTS_MAX {
                    let tried = format_wait_duration(elapsed);
                    let attempts = wait.attempts;
                    self.network_wait = None;
                    let detail = if elapsed > 0 {
                        format!("network unavailable after trying for {tried}: {why}")
                    } else {
                        format!("network unavailable after {attempts} attempts: {why}")
                    };
                    return Some(detail);
                }
                let next_attempts = wait.attempts + 1;
                let remaining = NETWORK_WAIT_MAX_SECS - elapsed;
                let delay = network_wait_delay_secs(next_attempts).min(remaining).max(1);
                let base = now_secs.max(wait.started_at_secs);
                let deadline = wait.started_at_secs.saturating_add(NETWORK_WAIT_MAX_SECS);
                let retry_at_secs = base.saturating_add(delay).min(deadline);
                assert!(next_attempts >= 1);
                assert!(next_attempts <= NETWORK_RETRY_ATTEMPTS_MAX);
                assert!(retry_at_secs >= wait.started_at_secs);
                assert!(retry_at_secs - wait.started_at_secs <= NETWORK_WAIT_MAX_SECS);
                wait.attempts = next_attempts;
                wait.retry_at_secs = retry_at_secs;
                wait.why = clamped_why;
                None
            }
        }
    }

    fn on_stage_post_conditions(
        &mut self,
        result: Result<StageGatePass, StageGateFailure>,
        now_secs: u64,
        effects: &mut Vec<FlowEffect>,
    ) {
        let FlowPhase::CheckingStage(step) = &self.phase else {
            return;
        };
        let step = step.clone();
        let (reason, detail) = match result {
            Ok(pass) => {
                self.network_wait = None;
                if let RunStageKind::Agent(AgentStage::Implement {
                    pr: PrOpening::Draft,
                    ..
                }) = &self.current_stage().kind
                {
                    self.opened_draft = match pass {
                        StageGatePass::DraftPullRequest(page) => Some(page),
                        StageGatePass::Clean => None,
                    };
                }
                if let RunStageKind::Review(ReviewStage::Audit(artifact)) =
                    &self.current_stage().kind
                {
                    let artifact = artifact.clone();
                    if let FlowContext::Review(review) = &mut self.context {
                        review.outcomes.set(&artifact, AuditOutcome::Produced);
                    }
                }
                self.enter_stage(self.stage_index + 1, effects);
                return;
            }
            Err(StageGateFailure::DirtyTree) => (
                PauseReason::DirtyTree,
                format!(
                    "{} left uncommitted changes in the worktree",
                    step.view_name
                ),
            ),
            Err(StageGateFailure::NoOpenPr) => {
                let detail = format!("{} ended without opening a pull request", step.view_name);
                if self.mode == FlowMode::Unattended
                    && let Some(continuing) = step.clone().into_continuing()
                {
                    if self.heals_once(Heal::NoPullRequest, &detail, effects) {
                        self.network_wait = None;
                        self.continue_stage(
                            continuing.session_id,
                            Heal::NoPullRequest.nudge(),
                            effects,
                        );
                        return;
                    }
                    let paused = PauseState::continuing(
                        PauseReason::NoPullRequest,
                        detail,
                        continuing,
                        PauseContinuation::Stage,
                    );
                    self.pause(paused, effects, true);
                    return;
                }
                (PauseReason::NoPullRequest, detail)
            }
            Err(StageGateFailure::Failed(why)) => {
                if self.phase_can_wait_for_network() && is_network_failure(&why) {
                    let Some(exhausted) = self.record_network_failure(&why, now_secs) else {
                        return;
                    };
                    (PauseReason::NetworkFailed, exhausted)
                } else {
                    (PauseReason::StepFailed, why)
                }
            }
        };
        let paused = step.paused_check_stage(reason, detail);
        self.pause(paused, effects, true);
    }

    fn wait_for_pr(
        &mut self,
        expected_head: GitOid,
        now_secs: u64,
        turn: WaitTurn,
        effects: &mut Vec<FlowEffect>,
    ) {
        self.network_wait = None;
        self.phase = FlowPhase::Landing(LandState::WaitingPr {
            expected_head,
            pushed_at_secs: now_secs,
            settle_skipped: false,
            unknown_streak: None,
            checked_remote_head: None,
            turn,
            readiness: LineReadiness::Solo,
        });
        effects.push(FlowEffect::PollPr {
            worktree: self.worktree,
        });
    }

    fn on_land_push_finished(
        &mut self,
        push: LandPush,
        result: Result<LandingCheckout, String>,
        now_secs: u64,
        effects: &mut Vec<FlowEffect>,
    ) {
        match result {
            Ok(checkout) => {
                let head = checkout.head.clone();
                self.local_checkout = Some(checkout);
                self.batch_pushed_head = None;
                let turn = match push {
                    LandPush::Standard(turn) => {
                        self.opened_draft = None;
                        turn.into_wait()
                    }
                    LandPush::Rebase { turn, .. } => WaitTurn::Held(turn),
                };
                self.wait_for_pr(head, now_secs, turn, effects);
            }
            Err(why) => {
                let (reason, detail) = if is_network_failure(&why) {
                    let Some(exhausted) = self.record_network_failure(&why, now_secs) else {
                        return;
                    };
                    (PauseReason::NetworkFailed, exhausted)
                } else {
                    (PauseReason::PushFailed, why)
                };
                let paused = match push {
                    LandPush::Standard(_) => PauseState::bare_restart(reason, detail),
                    LandPush::Rebase { expected_head, .. } => {
                        let resumes = StoppedResumes::PushRebase { expected_head };
                        PauseState::stopped(reason, detail, resumes)
                    }
                };
                self.pause(paused, effects, true);
            }
        }
    }

    fn on_remote_head_reconciled(
        &mut self,
        outcome: RemoteHeadOutcome,
        now_secs: u64,
        effects: &mut Vec<FlowEffect>,
    ) {
        let FlowPhase::Landing(LandState::ReconcilingRemoteHead {
            expected_head,
            observed_head,
            pushed_at_secs,
            settle_skipped,
            unknown_streak,
            base_name,
            turn,
        }) = &self.phase
        else {
            return;
        };
        let (
            expected_head,
            observed_head,
            pushed_at_secs,
            settle_skipped,
            unknown_streak,
            has_base_name,
            turn,
        ) = (
            expected_head.clone(),
            observed_head.clone(),
            *pushed_at_secs,
            *settle_skipped,
            *unknown_streak,
            base_name.is_some(),
            turn.clone(),
        );
        match outcome {
            RemoteHeadOutcome::MatchesLocal => {
                self.network_wait = None;
                let waited_secs = now_secs.saturating_sub(pushed_at_secs);
                if waited_secs >= PR_INDEX_SECS_MAX {
                    let detail = format!(
                        "GitHub still shows head {observed_head} after {waited_secs}s, not the local {expected_head}"
                    );
                    self.pause(
                        PauseState::bare_restart(PauseReason::PullRequestHeadMismatch, detail),
                        effects,
                        true,
                    );
                    return;
                }
                self.phase = FlowPhase::Landing(LandState::WaitingPr {
                    expected_head,
                    pushed_at_secs,
                    settle_skipped,
                    unknown_streak,
                    checked_remote_head: Some(observed_head),
                    turn: turn.into_wait(),
                    readiness: LineReadiness::Solo,
                });
            }
            RemoteHeadOutcome::Adopted { new_head } => {
                assert_ne!(
                    new_head, expected_head,
                    "adopting a remote head moves past the local head"
                );
                self.batch_pushed_head = None;
                self.merge_race_repolls = 0;
                if let Some(checkout) = &mut self.local_checkout {
                    checkout.head = new_head.clone();
                }
                self.wait_for_pr(new_head, now_secs, turn.into_wait(), effects);
            }
            RemoteHeadOutcome::Diverged { remote_head } => {
                assert_ne!(
                    remote_head, expected_head,
                    "a diverged remote head differs from the local head"
                );
                let detail = remote_head_differs(&remote_head, &expected_head);
                self.pause(
                    PauseState::bare_restart(PauseReason::PullRequestHeadMismatch, detail),
                    effects,
                    true,
                );
            }
            RemoteHeadOutcome::Failed(why) => {
                if has_base_name && is_network_failure(&why) {
                    let Some(exhausted) = self.record_network_failure(&why, now_secs) else {
                        return;
                    };
                    self.pause(
                        PauseState::bare_restart(PauseReason::NetworkFailed, exhausted),
                        effects,
                        true,
                    );
                    return;
                }
                let detail = format!(
                    "remote head {observed_head} differs from local head {expected_head}: {why}"
                );
                self.pause(
                    PauseState::bare_restart(PauseReason::PullRequestHeadMismatch, detail),
                    effects,
                    true,
                );
            }
        }
    }

    fn on_pr_missing(&mut self, effects: &mut Vec<FlowEffect>) {
        if !self.expects_pr_snapshots() {
            return;
        }
        let detail = "the branch has no pull request to land".to_owned();
        let paused = PauseState::bare_restart(PauseReason::NoPullRequest, detail);
        self.pause(paused, effects, true);
    }

    fn pause_land_wait(
        &mut self,
        reason: PauseReason,
        detail: String,
        effects: &mut Vec<FlowEffect>,
    ) {
        assert!(self.expects_pr_snapshots(), "only a PR wait times out");
        self.pause(PauseState::bare_restart(reason, detail), effects, true);
    }

    fn mark_unknown_streak(&mut self, streak: Option<UnknownStreak>) {
        let FlowPhase::Landing(LandState::WaitingPr { unknown_streak, .. }) = &mut self.phase
        else {
            unreachable!("only a PR wait hears whether GitHub knows the merge state");
        };
        *unknown_streak = streak;
    }

    fn on_watched_snapshot(&mut self, snapshot: &PrSnapshot, effects: &mut Vec<FlowEffect>) {
        let FlowPhase::Paused(paused) = &self.phase else {
            unreachable!("only a paused flow watches GitHub");
        };
        let ours = self.last_pr_url.as_ref().is_some_and(|pr| {
            pr.same_repository(&snapshot.url) && pr.number() == snapshot.url.number()
        });
        if !ours {
            return;
        }
        let Some(cleared) = paused.reason.cleared(snapshot) else {
            return;
        };
        effects.push(FlowEffect::Alert {
            worktree: self.worktree,
            title: "Flow resumed itself".to_owned(),
            detail: cleared.to_owned(),
            urgent: false,
            about: Alerted::Resumed,
        });
        self.enter_stage(self.stage_index, effects);
    }

    fn merged(
        &mut self,
        detail: String,
        submitted: Option<&SubmittedMerge>,
        effects: &mut Vec<FlowEffect>,
    ) {
        self.network_wait = None;
        self.merged_cleanup = self.local_checkout.take().map(|checkout| match submitted {
            Some(submitted) => MergedCleanup::Confirm {
                checkout,
                submitted: submitted.clone(),
            },
            None => MergedCleanup::Remove(checkout),
        });
        self.batch_pushed_head = None;
        self.harness_next = None;
        self.handoff = None;
        self.phase = FlowPhase::Done(FlowDone::Merged);
        effects.push(FlowEffect::Alert {
            worktree: self.worktree,
            title: "Pull request merged".to_owned(),
            detail,
            urgent: false,
            about: Alerted::Done(FlowDone::Merged),
        });
    }

    fn on_pr_ended_on_github(
        &mut self,
        snapshot: &PrSnapshot,
        effects: &mut Vec<FlowEffect>,
    ) -> bool {
        assert!(
            self.expects_pr_snapshots(),
            "only a flow awaiting its PR acts on a GitHub snapshot"
        );
        if !matches!(snapshot.state, PrState::Merged | PrState::Closed) {
            return false;
        }
        let known = self
            .phase
            .turn_ticket()
            .map(|turn| &turn.pr)
            .or(self.last_pr_url.as_ref());
        if known.is_some_and(|pr| {
            !pr.same_repository(&snapshot.url) || pr.number() != snapshot.url.number()
        }) {
            self.pause_land_wait(
                PauseReason::PullRequestHeadMismatch,
                "the worktree now names a different pull request".to_owned(),
                effects,
            );
            return true;
        }
        self.last_pr_url = Some(snapshot.url.clone());
        match snapshot.state {
            PrState::Merged => {
                self.local_checkout = self
                    .local_checkout
                    .take()
                    .filter(|tip| snapshot.matches_checkout(tip));
                self.merged(snapshot.url.url().to_owned(), None, effects);
                true
            }
            PrState::Closed => {
                self.pause_land_wait(
                    PauseReason::PullRequestClosed,
                    "the pull request was closed".to_owned(),
                    effects,
                );
                true
            }
            PrState::Open | PrState::Draft => false,
        }
    }

    fn start_fix_checks(
        &mut self,
        expected_head: GitOid,
        pr_url: PullPage,
        place: Option<TurnTicket>,
        effects: &mut Vec<FlowEffect>,
    ) {
        assert!(
            matches!(self.phase, FlowPhase::Landing(LandState::WaitingPr { .. })),
            "only a PR wait starts fixing failing checks"
        );
        if self.fix_checks_attempts >= self.policy.fix_checks_attempts_max {
            let detail = format!(
                "checks still fail after {} fix attempts",
                self.policy.fix_checks_attempts_max
            );
            self.pause_land_wait(PauseReason::FixChecksAttemptsExhausted, detail, effects);
            return;
        }
        self.fix_checks_attempts += 1;
        assert!(self.fix_checks_attempts <= self.policy.fix_checks_attempts_max);
        self.phase = FlowPhase::Landing(LandState::FetchingChecks {
            expected_head,
            place,
        });
        effects.push(FlowEffect::KeepChecks {
            worktree: self.worktree,
            pr_url,
        });
    }

    fn on_pr_snapshot(
        &mut self,
        snapshot: PrSnapshot,
        now_secs: u64,
        turn_access: TurnAccess,
        effects: &mut Vec<FlowEffect>,
    ) {
        if self.waits_on_github() {
            self.on_watched_snapshot(&snapshot, effects);
            return;
        }
        if !self.expects_pr_snapshots() {
            return;
        }
        if self.on_pr_ended_on_github(&snapshot, effects) {
            return;
        }
        if let FlowPhase::ConfirmingMerge {
            turn,
            expected_head,
        } = &self.phase
        {
            let (turn, expected_head) = (turn.clone(), expected_head.clone());
            let same_repository = turn.pr.same_repository(&snapshot.url);
            let same_number = turn.pr.number() == snapshot.url.number();
            if !same_repository
                || !same_number
                || self
                    .local_checkout
                    .as_ref()
                    .is_some_and(|checkout| !snapshot.matches_checkout(checkout))
            {
                self.local_checkout = None;
            }
            self.last_pr_url = Some(snapshot.url.clone());
            if same_repository && same_number {
                self.phase = FlowPhase::ConfirmingMerge {
                    turn: TurnTicket {
                        pr: snapshot.url,
                        since_secs: turn.since_secs,
                    },
                    expected_head,
                };
                return;
            }
            if same_repository {
                self.phase = FlowPhase::Landing(LandState::WaitingPr {
                    expected_head,
                    pushed_at_secs: now_secs,
                    settle_skipped: true,
                    unknown_streak: None,
                    checked_remote_head: None,
                    turn: WaitTurn::Held(TurnTicket {
                        pr: snapshot.url,
                        since_secs: turn.since_secs,
                    }),
                    readiness: LineReadiness::Solo,
                });
                return;
            }
            if turn_access == TurnAccess::Free {
                let ticket = TurnTicket {
                    pr: snapshot.url,
                    since_secs: now_secs,
                };
                if same_number {
                    self.phase = FlowPhase::ConfirmingMerge {
                        turn: ticket,
                        expected_head,
                    };
                } else {
                    self.phase = FlowPhase::Landing(LandState::WaitingPr {
                        expected_head,
                        pushed_at_secs: now_secs,
                        settle_skipped: true,
                        unknown_streak: None,
                        checked_remote_head: None,
                        turn: WaitTurn::Held(ticket),
                        readiness: LineReadiness::Solo,
                    });
                }
            } else {
                self.phase = FlowPhase::Landing(LandState::WaitingPr {
                    expected_head,
                    pushed_at_secs: now_secs,
                    settle_skipped: true,
                    unknown_streak: None,
                    checked_remote_head: None,
                    turn: WaitTurn::InLine(TurnTicket {
                        pr: snapshot.url,
                        since_secs: now_secs,
                    }),
                    readiness: LineReadiness::Solo,
                });
            }
            return;
        }
        if let FlowPhase::Landing(LandState::WaitingTurn { resumes, turn }) = &self.phase {
            let (resumes, turn) = (resumes.clone(), turn.clone());
            let since_secs = if turn.pr.same_repository(&snapshot.url) {
                turn.since_secs
            } else {
                now_secs
            };
            let ticket = TurnTicket {
                pr: snapshot.url.clone(),
                since_secs,
            };
            self.last_pr_url = Some(snapshot.url.clone());
            self.phase = FlowPhase::Landing(LandState::WaitingTurn {
                resumes: resumes.clone(),
                turn: ticket.clone(),
            });
            if turn_access == TurnAccess::Free {
                self.start_rebase_resume(resumes, ticket, effects);
            }
            return;
        }
        let FlowPhase::Landing(LandState::WaitingPr {
            expected_head,
            pushed_at_secs,
            settle_skipped,
            unknown_streak,
            checked_remote_head,
            turn,
            ..
        }) = &self.phase
        else {
            unreachable!(
                "expects_pr_snapshots is true only for ConfirmingMerge, WaitingTurn and WaitingPr"
            );
        };
        let (
            expected_head,
            pushed_at_secs,
            settle_skipped,
            unknown_streak_stored,
            checked_remote_head,
            turn,
        ) = (
            expected_head.clone(),
            *pushed_at_secs,
            *settle_skipped,
            *unknown_streak,
            checked_remote_head.clone(),
            turn.clone(),
        );
        let turn = match turn {
            WaitTurn::Placed(ticket) if ticket.pr.same_repository(&snapshot.url) => {
                WaitTurn::Placed(TurnTicket {
                    pr: snapshot.url.clone(),
                    since_secs: ticket.since_secs,
                })
            }
            WaitTurn::InLine(ticket) if ticket.pr.same_repository(&snapshot.url) => {
                WaitTurn::InLine(TurnTicket {
                    pr: snapshot.url.clone(),
                    since_secs: ticket.since_secs,
                })
            }
            WaitTurn::Held(ticket) if ticket.pr.same_repository(&snapshot.url) => {
                WaitTurn::Held(TurnTicket {
                    pr: snapshot.url.clone(),
                    since_secs: ticket.since_secs,
                })
            }
            WaitTurn::Unasked | WaitTurn::Placed(_) | WaitTurn::InLine(_) | WaitTurn::Held(_) => {
                WaitTurn::Unasked
            }
        };
        let waited_secs = now_secs.saturating_sub(pushed_at_secs);
        self.last_pr_url = Some(snapshot.url.clone());
        self.set_waiting_turn(turn.clone());
        let url = snapshot.url.url().to_owned();

        if snapshot.state == PrState::Draft || snapshot.merge_state == MergeStateStatus::Draft {
            self.pause_land_wait(
                PauseReason::PullRequestDraft,
                "the pull request is still a draft".to_owned(),
                effects,
            );
            return;
        }

        if snapshot.head_oid != expected_head {
            let push_turn = turn.into_push();
            if checked_remote_head.as_ref() == Some(&snapshot.head_oid) {
                self.set_waiting_turn(push_turn.into_wait());
                if waited_secs >= PR_INDEX_SECS_MAX {
                    let detail = format!(
                        "GitHub still shows head {} after {waited_secs}s, not the local {expected_head}",
                        snapshot.head_oid
                    );
                    self.pause_land_wait(PauseReason::PullRequestHeadMismatch, detail, effects);
                }
                return;
            }
            self.phase = FlowPhase::Landing(LandState::ReconcilingRemoteHead {
                expected_head: expected_head.clone(),
                observed_head: snapshot.head_oid,
                pushed_at_secs,
                settle_skipped,
                unknown_streak: unknown_streak_stored,
                base_name: Some(snapshot.base_name.clone()),
                turn: push_turn,
            });
            effects.push(FlowEffect::ReconcileRemoteHead {
                worktree: self.worktree,
                expected_head,
                base_name: snapshot.base_name,
            });
            return;
        }
        if let FlowPhase::Landing(LandState::WaitingPr {
            checked_remote_head,
            ..
        }) = &mut self.phase
        {
            *checked_remote_head = None;
        }

        if snapshot.mergeable == Mergeable::Unknown
            || snapshot.merge_state == MergeStateStatus::Unknown
        {
            let (streak, timed_out_secs) = UnknownStreak::heard(unknown_streak_stored, now_secs);
            self.mark_unknown_streak(Some(streak));
            if let Some(unknown_secs) = timed_out_secs {
                let detail = format!(
                    "GitHub has not said whether the pull request can merge for {unknown_secs}s"
                );
                self.pause_land_wait(PauseReason::PullRequestStateUnknown, detail, effects);
            }
            return;
        }
        self.mark_unknown_streak(None);

        let Some(checks) = snapshot.checks else {
            self.pause_land_wait(
                PauseReason::ChecksFetchFailed,
                "GitHub returned a check rollup that could not be read".to_owned(),
                effects,
            );
            return;
        };

        let stepped_turn = match turn {
            WaitTurn::InLine(ticket) => WaitTurn::Placed(ticket),
            other => other,
        };
        self.set_waiting_turn(stepped_turn.clone());
        let conflicting = snapshot.mergeable == Mergeable::Conflicting
            || snapshot.merge_state == MergeStateStatus::Dirty;
        let needs_rebase = conflicting || snapshot.merge_state == MergeStateStatus::Behind;
        let held_already = stepped_turn.holds();
        let may_take_turn = held_already || turn_access == TurnAccess::Free;
        let ticket_now = TurnTicket {
            pr: snapshot.url.clone(),
            since_secs: stepped_turn.since_secs().unwrap_or(now_secs),
        };
        let checks_empty = checks.pending == 0 && checks.failed == 0 && checks.passed == 0;
        let in_settle_window =
            !settle_skipped && checks_empty && waited_secs < self.policy.ci_settle_secs;
        let wait_pending =
            checks.pending > 0 && (self.policy.wait_for_all_checks || checks.failed == 0);

        if needs_rebase {
            if may_take_turn {
                if !held_already {
                    self.rebase_attempts = 0;
                }
                if self.rebase_attempts >= self.policy.rebase_attempts_max {
                    let detail = format!(
                        "the branch still needs a rebase after {} attempts",
                        self.policy.rebase_attempts_max
                    );
                    self.pause_land_wait(PauseReason::RebaseAttemptsExhausted, detail, effects);
                    return;
                }
                self.rebase_attempts += 1;
                assert!(self.rebase_attempts <= self.policy.rebase_attempts_max);
                self.phase = FlowPhase::Landing(LandState::Rebasing { turn: ticket_now });
                effects.push(FlowEffect::RunRebase {
                    worktree: self.worktree,
                });
                return;
            }
            if conflicting || in_settle_window || wait_pending {
                self.set_waiting_in_line(ticket_now, LineReadiness::Solo);
                return;
            }
            if checks.failed > 0 {
                self.start_fix_checks(expected_head, snapshot.url, Some(ticket_now), effects);
                return;
            }
            self.set_waiting_in_line(ticket_now, LineReadiness::Batchable);
            return;
        }

        if in_settle_window {
            return;
        }
        if wait_pending {
            if waited_secs >= CHECKS_WAIT_SECS_MAX {
                let detail = format!(
                    "{} checks are still pending after {waited_secs}s",
                    checks.pending
                );
                self.pause_land_wait(PauseReason::ChecksTimedOut, detail, effects);
            }
            return;
        }

        if checks.failed > 0 {
            let place = stepped_turn.ticket().cloned();
            self.start_fix_checks(expected_head, snapshot.url, place, effects);
            return;
        }

        assert_eq!(checks.pending, 0);
        assert_eq!(checks.failed, 0);
        match snapshot.merge_state {
            MergeStateStatus::Blocked(Blocker::ReviewRequired) => {
                let detail = "the pull request needs an approving review".to_owned();
                self.pause_land_wait(PauseReason::PullRequestBlocked, detail, effects);
            }
            MergeStateStatus::Blocked(Blocker::ChangesRequested) => {
                let detail = "a review requests changes on the pull request".to_owned();
                self.pause_land_wait(PauseReason::PullRequestBlocked, detail, effects);
            }
            MergeStateStatus::Blocked(Blocker::Unsaid) => {
                if waited_secs >= PR_INDEX_SECS_MAX {
                    let detail = format!(
                        "GitHub still blocks the merge after {waited_secs}s with no check \
                         pending or failed, so a required check may not have reported"
                    );
                    self.pause_land_wait(PauseReason::PullRequestBlocked, detail, effects);
                }
            }
            MergeStateStatus::Unstable => {
                let detail = "GitHub calls the merge unstable, though no check failed".to_owned();
                self.pause_land_wait(PauseReason::PullRequestUnstable, detail, effects);
            }
            MergeStateStatus::Clean | MergeStateStatus::HasHooks => {
                if may_take_turn {
                    self.local_checkout = self
                        .local_checkout
                        .take()
                        .filter(|tip| snapshot.matches_checkout(tip));
                    if !held_already {
                        self.rebase_attempts = 0;
                    }
                    if self.mode == FlowMode::Unattended {
                        self.confirm_merge(ticket_now, expected_head, effects);
                        return;
                    }
                    self.phase = FlowPhase::ConfirmingMerge {
                        turn: ticket_now,
                        expected_head,
                    };
                    effects.push(FlowEffect::Alert {
                        worktree: self.worktree,
                        title: "Flow ready to merge".to_owned(),
                        detail: clamp_reason(&format!(
                            "{url} is clean; advance the flow to merge it"
                        )),
                        urgent: false,
                        about: Alerted::Notice,
                    });
                } else {
                    self.set_waiting_in_line(ticket_now, LineReadiness::Batchable);
                }
            }
            MergeStateStatus::Draft
            | MergeStateStatus::Unknown
            | MergeStateStatus::Dirty
            | MergeStateStatus::Behind => {
                unreachable!("merge state already handled earlier in on_pr_snapshot");
            }
        }
    }

    fn on_rebase_finished(
        &mut self,
        outcome: RebaseOutcome,
        now_secs: u64,
        effects: &mut Vec<FlowEffect>,
    ) {
        let FlowPhase::Landing(LandState::Rebasing { turn }) = &self.phase else {
            return;
        };
        let turn = turn.clone();
        assert!(self.rebase_attempts >= 1);
        assert!(self.rebase_attempts <= self.policy.rebase_attempts_max);
        match outcome {
            RebaseOutcome::Already => {
                self.network_wait = None;
                self.phase = FlowPhase::Landing(LandState::Pushing {
                    turn: PushTurn::Held(turn),
                });
                effects.push(self.push_if_ahead());
            }
            RebaseOutcome::Clean { new_head } => self.push_rebase(new_head, turn, effects),
            RebaseOutcome::Stopped { onto, prompt } => {
                self.network_wait = None;
                let view_name = rebase_view_name(self.rebase_attempts);
                self.settle_harness_at_step();
                self.phase = FlowPhase::Landing(LandState::ResolvingRebase {
                    onto,
                    step: RunningStep::fresh(view_name.clone()),
                    turn,
                });
                effects.push(FlowEffect::OpenUnattendedHelper {
                    worktree: self.worktree,
                    view_name: view_name.as_str().to_owned(),
                    harness: self.harness,
                    prompt,
                    limits: self.policy.step_limits(),
                    resume_session: None,
                    replaces: None,
                });
            }
            RebaseOutcome::Diverged {
                local_head,
                remote_head,
            } => {
                assert_ne!(
                    remote_head, local_head,
                    "a diverged remote head differs from the local head"
                );
                if self.batch_pushed_head.as_ref() == Some(&remote_head) {
                    self.network_wait = None;
                    effects.push(FlowEffect::RunRebase {
                        worktree: self.worktree,
                    });
                    return;
                }
                let detail = remote_head_differs(&remote_head, &local_head);
                self.pause(
                    PauseState::bare_restart(PauseReason::PullRequestHeadMismatch, detail),
                    effects,
                    true,
                );
            }
            RebaseOutcome::Failed(why) => {
                if is_network_failure(&why) {
                    let Some(exhausted) = self.record_network_failure(&why, now_secs) else {
                        return;
                    };
                    let paused = PauseState::stopped(
                        PauseReason::NetworkFailed,
                        exhausted,
                        StoppedResumes::Rebase,
                    );
                    self.pause(paused, effects, true);
                    return;
                }
                let paused = PauseState::bare_restart(PauseReason::RebaseFailed, why);
                self.pause(paused, effects, true);
            }
        }
    }

    fn on_rebase_post_conditions(
        &mut self,
        result: Result<GitOid, String>,
        effects: &mut Vec<FlowEffect>,
    ) {
        let FlowPhase::Landing(LandState::CheckingRebase { onto, step, turn }) = &self.phase else {
            return;
        };
        let (onto, step, turn) = (onto.clone(), step.clone(), turn.clone());
        match result {
            Ok(new_head) => {
                self.daemon_restart_attempts = 0;
                self.agent_quota_attempts = 0;
                self.push_rebase(new_head, turn, effects);
            }
            Err(why) => {
                let paused =
                    step.paused_resolve_rebase(PauseReason::RebasePostConditionFailed, why, onto);
                self.pause(paused, effects, true);
            }
        }
    }

    fn push_rebase(&mut self, new_head: GitOid, turn: TurnTicket, effects: &mut Vec<FlowEffect>) {
        assert!(self.rebase_attempts >= 1, "a rebase push follows a rebase");
        self.network_wait = None;
        self.merge_race_repolls = 0;
        self.phase = FlowPhase::Landing(LandState::PushingRebase {
            expected_head: new_head.clone(),
            turn,
        });
        effects.push(FlowEffect::PushForceWithLease {
            worktree: self.worktree,
            expected_head: new_head,
        });
    }

    fn on_checks_fetched(
        &mut self,
        result: Result<FetchedChecks, String>,
        now_secs: u64,
        effects: &mut Vec<FlowEffect>,
    ) {
        let FlowPhase::Landing(LandState::FetchingChecks {
            expected_head,
            place,
        }) = &self.phase
        else {
            return;
        };
        assert!(self.fix_checks_attempts >= 1);
        assert!(self.fix_checks_attempts <= self.policy.fix_checks_attempts_max);
        let (expected_head, place) = (expected_head.clone(), place.clone());
        match result {
            Ok(FetchedChecks::NeverStarted { detail }) => {
                self.fix_checks_attempts -= 1;
                assert!(self.fix_checks_attempts < self.policy.fix_checks_attempts_max);
                let paused =
                    PauseState::bare_restart(PauseReason::ChecksNeverStarted, detail.into());
                self.pause(paused, effects, true);
            }
            Ok(FetchedChecks::Fixable { prompt }) => {
                self.network_wait = None;
                let view_name = fix_checks_view_name(self.fix_checks_attempts);
                self.settle_harness_at_step();
                self.phase = FlowPhase::Landing(LandState::FixingChecks {
                    expected_head,
                    step: RunningStep::fresh(view_name.clone()),
                    place,
                });
                effects.push(FlowEffect::OpenUnattendedHelper {
                    worktree: self.worktree,
                    view_name: view_name.as_str().to_owned(),
                    harness: self.harness,
                    prompt: prompt.into(),
                    limits: self.policy.step_limits(),
                    resume_session: None,
                    replaces: None,
                });
            }
            Err(why) => {
                let (reason, detail) = if self.last_pr_url.is_some() && is_network_failure(&why) {
                    let Some(exhausted) = self.record_network_failure(&why, now_secs) else {
                        return;
                    };
                    (PauseReason::NetworkFailed, exhausted)
                } else {
                    (PauseReason::ChecksFetchFailed, why)
                };
                let paused = PauseState::bare_restart(reason, detail);
                self.pause(paused, effects, true);
            }
        }
    }

    fn on_fix_checks_post_conditions(
        &mut self,
        result: Result<FixedChecks, FixChecksGateFailure>,
        now_secs: u64,
        effects: &mut Vec<FlowEffect>,
    ) {
        let FlowPhase::Landing(LandState::CheckingFixChecks {
            step,
            expected_head,
            place,
        }) = &self.phase
        else {
            return;
        };
        let (step, previous_head, place) = (step.clone(), expected_head.clone(), place.clone());
        let (reason, detail) = match result {
            Ok(fixed) => {
                self.network_wait = None;
                self.daemon_restart_attempts = 0;
                self.agent_quota_attempts = 0;
                if let FixedChecks::Committed { new_head } = fixed {
                    assert_ne!(new_head, previous_head, "a committed CI fix moved the head");
                }
                self.merge_race_repolls = 0;
                self.phase = FlowPhase::Landing(LandState::Pushing {
                    turn: PushTurn::from_place(place),
                });
                effects.push(self.push_if_ahead());
                return;
            }
            Err(FixChecksGateFailure::DirtyTree) => (
                PauseReason::DirtyTree,
                format!("{} left uncommitted changes", step.view_name),
            ),
            Err(FixChecksGateFailure::HeadUnchanged) => (
                PauseReason::ChecksUnchangedHead,
                format!("{} ended without a new commit", step.view_name),
            ),
            Err(FixChecksGateFailure::Failed(why)) => {
                if is_network_failure(&why) {
                    let Some(exhausted) = self.record_network_failure(&why, now_secs) else {
                        return;
                    };
                    (PauseReason::NetworkFailed, exhausted)
                } else {
                    (PauseReason::StepFailed, why)
                }
            }
        };
        let paused = step.paused_restart(reason, detail);
        self.pause(paused, effects, true);
    }

    fn on_merge_finished(
        &mut self,
        outcome: MergeOutcome,
        now_secs: u64,
        effects: &mut Vec<FlowEffect>,
    ) {
        let FlowPhase::Landing(LandState::Merging {
            expected_head,
            turn,
        }) = &self.phase
        else {
            return;
        };
        let (expected_head, turn) = (expected_head.clone(), turn.clone());
        match outcome {
            MergeOutcome::Merged => {
                self.daemon_restart_attempts = 0;
                self.agent_quota_attempts = 0;
                self.local_checkout = self
                    .local_checkout
                    .take()
                    .filter(|tip| tip.head == expected_head);
                let detail = turn.pr.url().to_owned();
                self.merged(
                    detail,
                    Some(&SubmittedMerge {
                        pr: turn.pr,
                        head: expected_head,
                    }),
                    effects,
                );
            }
            MergeOutcome::BaseUpdatedRace if self.merge_race_repolls < MERGE_RACE_REPOLL_MAX => {
                self.network_wait = None;
                self.merge_race_repolls += 1;
                assert!(self.merge_race_repolls <= MERGE_RACE_REPOLL_MAX);
                self.phase = FlowPhase::Landing(LandState::WaitingPr {
                    expected_head,
                    pushed_at_secs: now_secs,
                    settle_skipped: true,
                    unknown_streak: None,
                    checked_remote_head: None,
                    turn: WaitTurn::Held(turn),
                    readiness: LineReadiness::Solo,
                });
                effects.push(FlowEffect::PollPr {
                    worktree: self.worktree,
                });
            }
            MergeOutcome::BaseUpdatedRace => {
                let detail = "the base branch moved during each merge attempt".to_owned();
                let paused = PauseState::bare_restart(PauseReason::MergeFailed, detail);
                self.pause(paused, effects, true);
            }
            MergeOutcome::Failed(why) => {
                let (reason, detail) = if is_network_failure(&why) {
                    let Some(exhausted) = self.record_network_failure(&why, now_secs) else {
                        return;
                    };
                    (PauseReason::NetworkFailed, exhausted)
                } else {
                    (PauseReason::MergeFailed, why)
                };
                let paused = PauseState::bare_restart(reason, detail);
                self.pause(paused, effects, true);
            }
        }
    }

    fn on_control(
        &mut self,
        control: FlowControl,
        now_secs: u64,
        turn_access: TurnAccess,
        effects: &mut Vec<FlowEffect>,
    ) {
        assert!(
            self.available_controls().contains(&control),
            "only an available control reaches the flow"
        );
        match control {
            FlowControl::Abort => self.stop_running_step(effects),
            FlowControl::Pause => self.on_pause(effects),
            FlowControl::Advance | FlowControl::AutoRest | FlowControl::Resume => {
                if control == FlowControl::AutoRest {
                    self.mode = FlowMode::Unattended;
                }
                match self.phase.clone() {
                    FlowPhase::WaitingInteractive { view, session_id }
                        if control != FlowControl::Resume =>
                    {
                        self.check_interactive_stage(view, session_id, effects);
                    }
                    FlowPhase::ConfirmingMerge {
                        turn,
                        expected_head,
                    } => self.confirm_merge(turn, expected_head, effects),
                    FlowPhase::HeldLand { .. } if control == FlowControl::Advance => {
                        self.enter_stage(self.stage_index, effects);
                    }
                    FlowPhase::Paused(paused) if control != FlowControl::Advance => {
                        self.resumed = Some(Resumed {
                            reason: paused.reason,
                            detail: paused.detail().map(str::to_owned),
                            at_secs: now_secs,
                        });
                        self.resume_from_pause(paused, now_secs, turn_access, effects);
                    }
                    _ => unreachable!("{control:?} is offered only at a wait, a merge or a pause"),
                }
            }
            FlowControl::RetryStep => {
                if let Some(wait) = &mut self.network_wait {
                    let deadline = wait.started_at_secs.saturating_add(NETWORK_WAIT_MAX_SECS);
                    let retry_at = now_secs.clamp(wait.started_at_secs, deadline);
                    wait.retry_at_secs = retry_at;
                    let effect = self
                        .network_retry_effect(retry_at)
                        .expect("a network wait due now emits its retry effect");
                    effects.push(effect);
                    return;
                }
                self.daemon_restart_attempts = 0;
                self.agent_quota_attempts = 0;
                if self.landing() {
                    self.rebase_attempts = 0;
                    self.fix_checks_attempts = 0;
                }
                if let RunStageKind::Review(ReviewStage::Audit(artifact)) =
                    &self.current_stage().kind
                {
                    let artifact = artifact.clone();
                    if let FlowContext::Review(review) = &mut self.context {
                        review.outcomes.set(&artifact, AuditOutcome::Pending);
                    }
                }
                self.enter_stage(self.stage_index, effects);
            }
            FlowControl::SkipStep => {
                assert!(
                    self.current_stage().kind.can_skip(),
                    "only an agent or audit stage can be skipped"
                );
                if let RunStageKind::Review(ReviewStage::Audit(artifact)) =
                    &self.current_stage().kind
                {
                    let artifact = artifact.clone();
                    if let FlowContext::Review(review) = &mut self.context {
                        review.outcomes.set(&artifact, AuditOutcome::Skipped);
                        effects.push(FlowEffect::ClearReviewArtifact {
                            worktree: self.worktree,
                            review: review.context().clone(),
                            artifact,
                        });
                    }
                }
                self.enter_stage(self.stage_index + 1, effects);
            }
            FlowControl::TakeOver => self.on_take_over(effects),
            FlowControl::DismissNotice => match &mut self.phase {
                FlowPhase::Paused(paused) => paused.dismiss_notice(),
                FlowPhase::HeldLand {
                    notice_dismissed, ..
                } => {
                    assert!(
                        !*notice_dismissed,
                        "Dismiss notice is only offered while the notice is shown"
                    );
                    *notice_dismissed = true;
                }
                _ => unreachable!("Dismiss notice is only available while paused or held"),
            },
        }
    }

    fn check_interactive_stage(
        &mut self,
        view: ViewId,
        session_id: Option<SessionId>,
        effects: &mut Vec<FlowEffect>,
    ) {
        let step = ActiveStep {
            view: Some(view),
            view_name: self.current_stage().label.as_str().to_owned(),
            session_id,
        };
        self.check_stage(step, effects);
    }

    fn check_stage(&mut self, step: ActiveStep, effects: &mut Vec<FlowEffect>) {
        self.network_wait = None;
        let effect = match &self.current_stage().kind {
            RunStageKind::Review(stage) => {
                let FlowContext::Review(review) = &self.context else {
                    unreachable!("a review stage belongs to a review flow");
                };
                FlowEffect::CheckReviewStage {
                    worktree: self.worktree,
                    review: review.context().clone(),
                    stage: stage.clone(),
                }
            }
            RunStageKind::ReviewFix => {
                let FlowContext::ReviewFix(fix) = &self.context else {
                    unreachable!("a review fix stage belongs to a review fix flow");
                };
                FlowEffect::CheckReviewFix {
                    worktree: self.worktree,
                    fix: fix.clone(),
                }
            }
            RunStageKind::Agent(AgentStage::Implement { .. }) => {
                FlowEffect::CheckStagePostConditions {
                    worktree: self.worktree,
                    require_open_pr: true,
                }
            }
            RunStageKind::Agent(AgentStage::ReviewSkill { .. }) | RunStageKind::Land => {
                FlowEffect::CheckStagePostConditions {
                    worktree: self.worktree,
                    require_open_pr: false,
                }
            }
        };
        self.phase = FlowPhase::CheckingStage(step);
        effects.push(effect);
    }

    fn on_pause(&mut self, effects: &mut Vec<FlowEffect>) {
        let reason = PauseReason::UserPaused;
        let detail = format!("you paused it at {}", self.current_stage().label);
        let paused = match &self.phase {
            FlowPhase::OpeningInteractive { view_name } => {
                ActiveStep::fresh(view_name.as_str().to_owned()).paused_restart(reason, detail)
            }
            FlowPhase::RunningStage(step)
            | FlowPhase::Landing(LandState::FixingChecks { step, .. }) => step
                .clone()
                .paused_restart_discarding_report(reason, detail),
            FlowPhase::WaitingInteractive { view, session_id } => PauseState::stopped(
                reason,
                detail,
                StoppedResumes::WaitInteractive {
                    view: PausedViewId::FlowOwned(*view),
                    view_name: self.current_stage().label.as_str().to_owned(),
                    session_id: session_id.clone(),
                },
            ),
            FlowPhase::Landing(LandState::ResolvingRebase { onto, step, .. }) => step
                .clone()
                .paused_resolve_rebase_discarding_report(reason, detail, onto.clone()),
            FlowPhase::Landing(
                LandState::WaitingPr { .. }
                | LandState::WaitingPush { .. }
                | LandState::WaitingBatchPr { .. }
                | LandState::InBatch { .. },
            ) => PauseState::bare_restart(reason, detail),
            FlowPhase::Landing(LandState::WaitingTurn { resumes, .. }) => {
                resumes.clone().into_pause(reason, detail)
            }
            FlowPhase::CheckingStage(step) if self.network_wait.is_some() => {
                step.clone().paused_check_stage(reason, detail)
            }
            FlowPhase::Landing(LandState::PushingRebase { expected_head, .. })
                if self.network_wait.is_some() =>
            {
                PauseState::stopped(
                    reason,
                    detail,
                    StoppedResumes::PushRebase {
                        expected_head: expected_head.clone(),
                    },
                )
            }
            FlowPhase::Landing(LandState::Rebasing { .. }) if self.network_wait.is_some() => {
                PauseState::stopped(reason, detail, StoppedResumes::Rebase)
            }
            FlowPhase::Landing(LandState::CheckingFixChecks { step, .. })
                if self.network_wait.is_some() =>
            {
                step.clone().paused_restart(reason, detail)
            }
            FlowPhase::Landing(
                LandState::Pushing { .. }
                | LandState::ReconcilingRemoteHead { .. }
                | LandState::StackingBatch { .. }
                | LandState::FetchingChecks { .. }
                | LandState::Merging { .. }
                | LandState::MergingBatch {
                    riders: BatchMergeRiders::Intact(_),
                    ..
                },
            ) if self.network_wait.is_some() => PauseState::bare_restart(reason, detail),
            FlowPhase::Paused(paused) if paused.agent_quota_limit().is_some() => {
                self.agent_quota_attempts = 0;
                paused.clone().cancel_agent_quota_wait(detail)
            }
            _ => unreachable!("Pause is only available while a step runs or a PR is awaited"),
        };
        self.stop_running_step(effects);
        if matches!(
            self.phase,
            FlowPhase::Landing(LandState::FetchingChecks { .. })
        ) {
            assert!(
                self.fix_checks_attempts > 0,
                "a check fetch counted its attempt"
            );
            self.fix_checks_attempts -= 1;
        }
        self.network_wait = None;
        self.phase = FlowPhase::Paused(paused);
    }

    #[must_use]
    pub fn take_over_opens_agent_immediately(&self) -> bool {
        matches!(self.phase, FlowPhase::Paused(_)) && self.view_to_take_over().is_none()
    }

    fn on_take_over(&mut self, effects: &mut Vec<FlowEffect>) {
        let session_id = self.resume_session().cloned();
        let stage_label = self.current_stage().label.as_str().to_owned();
        let view_name = format!("{stage_label} (takeover)");
        let stopped_view = self.running_headless_view();
        let access = match self.context.kind() {
            FlowKind::Review | FlowKind::ReviewFollowUp => StepAccess::ReviewOnly,
            FlowKind::Ship | FlowKind::ReviewFix => StepAccess::Standard,
        };
        let opens = match &self.phase {
            FlowPhase::RunningStage(step) => {
                let (step, _reported) = step.clone().split();
                self.stop_running_step(effects);
                self.phase = FlowPhase::StoppingForTakeOver {
                    step,
                    target: TakeOverTarget::Stage,
                };
                TakeOverOpens::Agent {
                    view_name,
                    harness: self.harness,
                    session_id,
                    after_stopping: stopped_view,
                    access,
                }
            }
            FlowPhase::Landing(LandState::ResolvingRebase { onto, step, .. }) => {
                let onto = onto.clone();
                let (step, _reported) = step.clone().split();
                self.stop_running_step(effects);
                self.phase = FlowPhase::StoppingForTakeOver {
                    step,
                    target: TakeOverTarget::Rebase { onto },
                };
                TakeOverOpens::Agent {
                    view_name,
                    harness: self.harness,
                    session_id,
                    after_stopping: stopped_view,
                    access,
                }
            }
            FlowPhase::Landing(LandState::FixingChecks { step, .. }) => {
                let (step, _reported) = step.clone().split();
                self.stop_running_step(effects);
                self.phase = FlowPhase::StoppingForTakeOver {
                    step,
                    target: TakeOverTarget::FixChecks,
                };
                TakeOverOpens::Agent {
                    view_name,
                    harness: self.harness,
                    session_id,
                    after_stopping: stopped_view,
                    access,
                }
            }
            FlowPhase::Paused(_) => match self.view_to_take_over() {
                Some(view) => TakeOverOpens::PausedView(view),
                None => TakeOverOpens::Agent {
                    view_name,
                    harness: self.harness,
                    session_id,
                    after_stopping: None,
                    access,
                },
            },
            _ => unreachable!("Take over is only available while a step runs or at a pause"),
        };
        effects.push(FlowEffect::OpenTakeOver {
            worktree: self.worktree,
            opens,
        });
    }

    fn on_take_over_opened(&mut self, confirmed: TakeOverConfirmed) {
        let landing = self.landing();
        match &mut self.phase {
            FlowPhase::StoppingForTakeOver { step, target } => {
                assert_eq!(
                    confirmed,
                    TakeOverConfirmed::Agent,
                    "a running step takes over into an agent terminal"
                );
                let step = PausedStep::from_active(step.clone());
                let resumes = match target.clone() {
                    TakeOverTarget::Stage => StoppedResumes::CheckStage { step: Some(step) },
                    TakeOverTarget::Rebase { onto } => StoppedResumes::ResolveRebase { onto, step },
                    TakeOverTarget::FixChecks => StoppedResumes::Restart { step: Some(step) },
                };
                self.phase = FlowPhase::Paused(PauseState::took_over_from_running(resumes));
            }
            FlowPhase::Paused(paused) => {
                paused.on_take_over_opened(confirmed, landing);
            }
            _ => {}
        }
    }

    fn on_take_over_failed(&mut self, why: Option<&str>) {
        let stage_label = self.current_stage().label.as_str().to_owned();
        let FlowPhase::StoppingForTakeOver { step, target } = &self.phase else {
            return;
        };
        let (step, target) = (step.clone(), target.clone());
        let detail = match why {
            Some(why) => clamp_reason(&format!(
                "the takeover did not open at {stage_label}: {why}"
            )),
            None => format!("you paused it at {stage_label}"),
        };
        let paused = match target {
            TakeOverTarget::Stage | TakeOverTarget::FixChecks => {
                step.paused_restart(PauseReason::UserPaused, detail)
            }
            TakeOverTarget::Rebase { onto } => {
                step.paused_resolve_rebase(PauseReason::UserPaused, detail, onto)
            }
        };
        self.phase = FlowPhase::Paused(paused);
    }

    pub fn revert_dismiss_notice(&mut self) {
        self.assert_invariants();
        match &mut self.phase {
            FlowPhase::Paused(paused) => paused.revert_dismiss_notice(),
            FlowPhase::HeldLand {
                notice_dismissed, ..
            } => {
                assert!(*notice_dismissed, "only a dismissed notice can be reverted");
                *notice_dismissed = false;
            }
            _ => unreachable!("only a paused or held flow can revert a notice dismissal"),
        }
        self.assert_invariants();
    }

    fn start_rebase_resume(
        &mut self,
        resumes: RebaseResume,
        turn: TurnTicket,
        effects: &mut Vec<FlowEffect>,
    ) {
        self.network_wait = None;
        match resumes {
            RebaseResume::ResolveRebase { onto, step } => {
                assert!(
                    self.rebase_attempts >= 1,
                    "a rebase pause counted its attempt"
                );
                self.phase = FlowPhase::Landing(LandState::CheckingRebase {
                    onto: onto.clone(),
                    step,
                    turn,
                });
                effects.push(FlowEffect::CheckRebasePostConditions {
                    worktree: self.worktree,
                    onto,
                });
            }
            RebaseResume::ContinueRebase { onto, step, nudge } => {
                assert!(
                    self.rebase_attempts >= 1,
                    "a rebase pause counted its attempt"
                );
                let session_id = step.session_id;
                let view_label = FlowLabel::parse("step name", &step.view_name)
                    .expect("a continuing rebase step carries a validated label");
                self.phase = FlowPhase::Landing(LandState::ResolvingRebase {
                    onto,
                    step: RunningStep::resuming(view_label.clone(), session_id.clone()),
                    turn,
                });
                effects.push(FlowEffect::OpenUnattendedHelper {
                    worktree: self.worktree,
                    view_name: view_label.as_str().to_owned(),
                    harness: self.harness,
                    prompt: format!("{} {CONTINUE_REBASE_PROMPT}", nudge.lead()),
                    limits: self.policy.step_limits(),
                    resume_session: Some(session_id),
                    replaces: None,
                });
            }
            RebaseResume::Rebase => {
                assert!(
                    self.rebase_attempts >= 1,
                    "a rebase pause counted its attempt"
                );
                self.phase = FlowPhase::Landing(LandState::Rebasing { turn });
                effects.push(FlowEffect::RunRebase {
                    worktree: self.worktree,
                });
            }
            RebaseResume::PushRebase { expected_head } => {
                self.push_rebase(expected_head, turn, effects);
            }
        }
    }

    fn resume_rebase_with_turn(
        &mut self,
        resumes: RebaseResume,
        now_secs: u64,
        turn_access: TurnAccess,
        effects: &mut Vec<FlowEffect>,
    ) {
        let pr = self
            .last_pr_url
            .clone()
            .expect("a rebase pause knows its pull request");
        let turn = TurnTicket {
            pr,
            since_secs: now_secs,
        };
        if turn_access == TurnAccess::Free {
            self.start_rebase_resume(resumes, turn, effects);
        } else {
            self.phase = FlowPhase::Landing(LandState::WaitingTurn { resumes, turn });
        }
    }

    fn continue_stage(
        &mut self,
        session_id: SessionId,
        nudge: Nudge,
        effects: &mut Vec<FlowEffect>,
    ) {
        let stage = self.current_stage().clone();
        let unattended = match stage.kind {
            RunStageKind::Agent(agent) => UnattendedStage::Ship(agent),
            RunStageKind::Review(review_stage) => {
                let FlowContext::Review(review) = &self.context else {
                    unreachable!("a review stage belongs to a review flow");
                };
                UnattendedStage::Review {
                    review: review.context().clone(),
                    stage: review_stage,
                    audits: review.outcomes().ordered_for(&self.stages),
                }
            }
            RunStageKind::ReviewFix => {
                let FlowContext::ReviewFix(fix) = &self.context else {
                    unreachable!("a review fix stage belongs to a review fix flow");
                };
                UnattendedStage::ReviewFix(fix.clone())
            }
            RunStageKind::Land => {
                unreachable!("a stage continuation is on an agent stage");
            }
        };
        let view_label = stage.label.clone();
        self.phase = FlowPhase::RunningStage(RunningStep::resuming(
            view_label.clone(),
            session_id.clone(),
        ));
        effects.push(FlowEffect::OpenUnattendedStage {
            worktree: self.worktree,
            view_name: view_label.as_str().to_owned(),
            harness: self.harness,
            stage: unattended,
            limits: self.policy.step_limits(),
            resume: Some(StageResume {
                session: session_id,
                nudge,
            }),
            handoff: None,
            replaces: None,
        });
    }

    fn continue_fix_checks(
        &mut self,
        expected_head: GitOid,
        step: ContinuingStep,
        nudge: &Nudge,
        effects: &mut Vec<FlowEffect>,
    ) {
        let session_id = step.session_id;
        let view_label = FlowLabel::parse("step name", &step.view_name)
            .expect("a continuing CI fix step carries a validated label");
        self.phase = FlowPhase::Landing(LandState::FixingChecks {
            expected_head,
            step: RunningStep::resuming(view_label.clone(), session_id.clone()),
            place: None,
        });
        effects.push(FlowEffect::OpenUnattendedHelper {
            worktree: self.worktree,
            view_name: view_label.as_str().to_owned(),
            harness: self.harness,
            prompt: format!("{} {CONTINUE_FIX_CHECKS_PROMPT}", nudge.lead()),
            limits: self.policy.step_limits(),
            resume_session: Some(session_id),
            replaces: None,
        });
    }

    fn heals_once(&mut self, heal: Heal, detail: &str, effects: &mut Vec<FlowEffect>) -> bool {
        if !self.heals.take(heal) {
            return false;
        }
        effects.push(FlowEffect::Alert {
            worktree: self.worktree,
            title: "Flow resumed itself".to_owned(),
            detail: format!("{detail}; it nudged the same session once"),
            urgent: false,
            about: Alerted::Resumed,
        });
        true
    }

    fn resume_from_pause(
        &mut self,
        paused: PauseState,
        now_secs: u64,
        turn_access: TurnAccess,
        effects: &mut Vec<FlowEffect>,
    ) {
        let reason = paused.reason;
        if reason != PauseReason::DaemonRestarted {
            self.daemon_restart_attempts = 0;
        }
        if !matches!(
            reason,
            PauseReason::AgentQuotaLimited | PauseReason::DaemonRestarted
        ) {
            self.agent_quota_attempts = 0;
        }
        match paused.body {
            PauseBody::Continuing {
                detail,
                step,
                target,
            } => {
                let nudge = match reason {
                    PauseReason::NoPullRequest => Nudge::NoPullRequest,
                    _ => Nudge::Stopped(detail),
                };
                match target {
                    PauseContinuation::Stage => {
                        self.continue_stage(step.session_id, nudge, effects);
                    }
                    PauseContinuation::Rebase { onto } => {
                        self.resume_rebase_with_turn(
                            RebaseResume::ContinueRebase { onto, step, nudge },
                            now_secs,
                            turn_access,
                            effects,
                        );
                    }
                    PauseContinuation::FixChecks { expected_head } => {
                        self.continue_fix_checks(expected_head, step, &nudge, effects);
                    }
                }
            }
            PauseBody::Stopped { resumes, .. } => match resumes {
                StoppedResumes::WaitInteractive {
                    view, session_id, ..
                } => {
                    let view = view.id();
                    if self.mode == FlowMode::Interactive {
                        self.phase = FlowPhase::WaitingInteractive { view, session_id };
                    } else {
                        self.check_interactive_stage(view, session_id, effects);
                    }
                }
                StoppedResumes::CheckStage { step } => {
                    let active = match step {
                        Some(step) => step.into_active(),
                        None => ActiveStep::fresh(self.current_stage().label.as_str().to_owned()),
                    };
                    self.check_stage(active, effects);
                }
                StoppedResumes::ResolveRebase { onto, step } => {
                    self.resume_rebase_with_turn(
                        RebaseResume::ResolveRebase {
                            onto,
                            step: step.into_active(),
                        },
                        now_secs,
                        turn_access,
                        effects,
                    );
                }
                StoppedResumes::Rebase => {
                    self.resume_rebase_with_turn(
                        RebaseResume::Rebase,
                        now_secs,
                        turn_access,
                        effects,
                    );
                }
                StoppedResumes::PushRebase { expected_head } => {
                    self.resume_rebase_with_turn(
                        RebaseResume::PushRebase { expected_head },
                        now_secs,
                        turn_access,
                        effects,
                    );
                }
                StoppedResumes::Restart { .. } => {
                    if reason == PauseReason::RebaseAttemptsExhausted {
                        self.rebase_attempts = 0;
                    }
                    if reason == PauseReason::FixChecksAttemptsExhausted {
                        self.fix_checks_attempts = 0;
                    }
                    self.enter_stage(self.stage_index, effects);
                }
            },
        }
    }

    #[must_use]
    pub const fn daemon_restart_attempts(&self) -> u32 {
        self.daemon_restart_attempts
    }

    #[must_use]
    pub fn paused_for_daemon_restart(&self) -> bool {
        matches!(
            &self.phase,
            FlowPhase::Paused(paused) if paused.reason() == PauseReason::DaemonRestarted
        )
    }

    #[must_use]
    pub fn paused_for_daemon_restart_limit(&self) -> bool {
        matches!(
            &self.phase,
            FlowPhase::Paused(paused)
                if paused.reason() == PauseReason::DaemonRestartAttemptsExhausted
        )
    }

    #[must_use]
    fn running_unattended_view(&self) -> Option<ViewId> {
        match &self.phase {
            FlowPhase::RunningStage(step)
            | FlowPhase::Landing(
                LandState::ResolvingRebase { step, .. } | LandState::FixingChecks { step, .. },
            ) => step.view,
            _ => None,
        }
    }

    fn pause_for_auto_resume(&mut self, paused: PauseState) {
        assert_eq!(paused.reason, PauseReason::DaemonRestarted);
        self.network_wait = None;
        self.phase = FlowPhase::Paused(paused.clamp_detail());
    }

    fn on_daemon_restarted(&mut self, effects: &mut Vec<FlowEffect>) {
        if self.network_wait.is_some() {
            return;
        }
        if let FlowPhase::StoppingForTakeOver { step, target } = &self.phase {
            let detail = format!(
                "luned restarted while stopping {} for take-over",
                step.view_name
            );
            let paused = match target {
                TakeOverTarget::Stage | TakeOverTarget::FixChecks => {
                    step.clone().paused_restart(PauseReason::UserPaused, detail)
                }
                TakeOverTarget::Rebase { onto } => step.clone().paused_resolve_rebase(
                    PauseReason::UserPaused,
                    detail,
                    onto.clone(),
                ),
            };
            self.pause(paused, effects, true);
            return;
        }
        let step_reported = match &self.phase {
            FlowPhase::Queued { .. }
            | FlowPhase::WaitingInteractive { .. }
            | FlowPhase::HeldLand { .. }
            | FlowPhase::ConfirmingMerge { .. }
            | FlowPhase::Paused(_)
            | FlowPhase::Done(_) => {
                return;
            }
            FlowPhase::StoppingForTakeOver { .. } => {
                unreachable!("StoppingForTakeOver returned above")
            }
            FlowPhase::RunningStage(step)
            | FlowPhase::Landing(
                LandState::ResolvingRebase { step, .. } | LandState::FixingChecks { step, .. },
            ) => step.reported().is_some(),
            _ => false,
        };
        let (reason, exhausted) = if step_reported {
            (PauseReason::DaemonRestarted, false)
        } else if self.daemon_restart_attempts < DAEMON_RESTART_RESUMES_MAX {
            self.daemon_restart_attempts += 1;
            assert!(self.daemon_restart_attempts <= DAEMON_RESTART_RESUMES_MAX);
            (PauseReason::DaemonRestarted, false)
        } else {
            (PauseReason::DaemonRestartAttemptsExhausted, true)
        };
        let suffix = if exhausted {
            format!(", {DAEMON_RESTART_RESUMES_MAX} times in a row")
        } else {
            String::new()
        };
        let land_detail = format!("luned restarted while the flow was landing{suffix}");
        let paused = match &self.phase {
            FlowPhase::Queued { .. }
            | FlowPhase::WaitingInteractive { .. }
            | FlowPhase::HeldLand { .. }
            | FlowPhase::ConfirmingMerge { .. }
            | FlowPhase::Paused(_)
            | FlowPhase::Done(_) => {
                unreachable!("inactive phases returned above")
            }
            FlowPhase::OpeningInteractive { view_name } => {
                let detail = format!("luned restarted while {view_name} ran{suffix}");
                ActiveStep::fresh(view_name.as_str().to_owned()).paused_restart(reason, detail)
            }
            FlowPhase::RunningStage(step) => {
                let detail = format!("luned restarted while {} ran{suffix}", step.view_name);
                if step.reported().is_some() {
                    step.clone().paused_restart_or_reported(reason, detail)
                } else if let Some(continuing) = step.clone().into_continuing_unreported() {
                    PauseState::continuing(reason, detail, continuing, PauseContinuation::Stage)
                } else {
                    step.clone().paused_restart_or_reported(reason, detail)
                }
            }
            FlowPhase::CheckingStage(step) => {
                let detail = format!("luned restarted while checking {}{suffix}", step.view_name);
                step.clone().paused_check_stage(reason, detail)
            }
            FlowPhase::StoppingForTakeOver { .. } => {
                unreachable!("StoppingForTakeOver returned above")
            }
            FlowPhase::Landing(land) => match land {
                LandState::WaitingTurn { resumes, .. } => {
                    resumes.clone().into_pause(reason, land_detail)
                }
                LandState::ResolvingRebase { onto, step, .. } => {
                    if step.reported().is_some() {
                        step.clone().paused_resolve_rebase_or_reported(
                            reason,
                            land_detail,
                            onto.clone(),
                        )
                    } else if let Some(continuing) = step.clone().into_continuing_unreported() {
                        PauseState::continuing(
                            reason,
                            land_detail,
                            continuing,
                            PauseContinuation::Rebase { onto: onto.clone() },
                        )
                    } else {
                        step.clone().paused_resolve_rebase_or_reported(
                            reason,
                            land_detail,
                            onto.clone(),
                        )
                    }
                }
                LandState::CheckingRebase { onto, step, .. } => {
                    step.clone()
                        .paused_resolve_rebase(reason, land_detail, onto.clone())
                }
                LandState::Rebasing { .. } => {
                    PauseState::stopped(reason, land_detail, StoppedResumes::Rebase)
                }
                LandState::PushingRebase { expected_head, .. } => PauseState::stopped(
                    reason,
                    land_detail,
                    StoppedResumes::PushRebase {
                        expected_head: expected_head.clone(),
                    },
                ),
                LandState::FixingChecks {
                    expected_head,
                    step,
                    ..
                } => {
                    if step.reported().is_some() {
                        step.clone().paused_restart_or_reported(reason, land_detail)
                    } else if let Some(continuing) = step.clone().into_continuing_unreported() {
                        PauseState::continuing(
                            reason,
                            land_detail,
                            continuing,
                            PauseContinuation::FixChecks {
                                expected_head: expected_head.clone(),
                            },
                        )
                    } else {
                        step.clone().paused_restart_or_reported(reason, land_detail)
                    }
                }
                LandState::CheckingFixChecks { step, .. } => {
                    step.clone().paused_restart(reason, land_detail)
                }
                LandState::Pushing { .. }
                | LandState::WaitingPush { .. }
                | LandState::WaitingPr { .. }
                | LandState::ReconcilingRemoteHead { .. }
                | LandState::StackingBatch { .. }
                | LandState::WaitingBatchPr { .. }
                | LandState::MergingBatch { .. }
                | LandState::InBatch { .. }
                | LandState::FetchingChecks { .. }
                | LandState::Merging { .. } => PauseState::bare_restart(reason, land_detail),
            },
        };
        if paused.reason == PauseReason::DaemonRestarted {
            self.pause_for_auto_resume(paused);
        } else {
            self.pause(paused, effects, true);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FlowSlots {
    machine: usize,
    project: usize,
}

impl Default for FlowSlots {
    fn default() -> FlowSlots {
        FlowSlots::UNLIMITED
    }
}

impl FlowSlots {
    pub const UNLIMITED: FlowSlots = FlowSlots {
        machine: FLOWS_MAX,
        project: FLOWS_MAX,
    };

    pub fn of(machine: usize, project: usize) -> Result<FlowSlots, String> {
        for (name, max) in [("machine_max", machine), ("project_max", project)] {
            if max == 0 || max > FLOWS_MAX {
                return Err(format!("{name} {max} must be in 1..={FLOWS_MAX}"));
            }
        }
        Ok(FlowSlots { machine, project })
    }

    #[must_use]
    pub const fn machine(self) -> usize {
        self.machine
    }

    #[must_use]
    pub const fn project(self) -> usize {
        self.project
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Full {
    Machine { running: usize, max: usize },
    Project { running: usize, max: usize },
    Unplaced,
}

impl fmt::Display for Full {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (place, running, max) = match *self {
            Full::Machine { running, max } => ("this machine", running, max),
            Full::Project { running, max } => ("this project", running, max),
            Full::Unplaced => {
                return f.write_str("luned has not yet learned which project each worktree is in");
            }
        };
        let flows = if running == 1 { "flow" } else { "flows" };
        write!(f, "{place} runs {running} {flows}, at its limit of {max}")
    }
}

#[derive(Debug, Default)]
struct Running {
    machine: usize,
    projects: BTreeMap<ProjectId, usize>,
}

impl Running {
    fn take(&mut self, project: Option<ProjectId>) {
        self.machine += 1;
        if let Some(project) = project {
            *self.projects.entry(project).or_default() += 1;
        }
        assert!(self.machine <= FLOWS_MAX);
    }

    fn full_for(&self, slots: FlowSlots, project: Option<ProjectId>) -> Option<Full> {
        if self.machine >= slots.machine {
            return Some(Full::Machine {
                running: self.machine,
                max: slots.machine,
            });
        }
        let running = project.map_or(0, |project| {
            self.projects.get(&project).copied().unwrap_or_default()
        });
        (running >= slots.project).then_some(Full::Project {
            running,
            max: slots.project,
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DaemonRestartOutcome {
    pub effects: Vec<FlowEffect>,
    pub to_resume: Vec<WorktreeId>,
    pub limit_reached: Vec<WorktreeId>,
    pub interrupted: Vec<WorktreeId>,
    pub changed: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "FlowRegistryOnDisk")]
pub struct FlowRegistry {
    #[serde(serialize_with = "flow_map_serde::serialize")]
    flows: BTreeMap<WorktreeId, FlowRun>,
    #[serde(skip)]
    slots: FlowSlots,
    #[serde(skip)]
    projects: Option<BTreeMap<WorktreeId, ProjectId>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FlowRegistryOnDisk {
    flows: Vec<FlowRunOnDisk>,
}

impl TryFrom<FlowRegistryOnDisk> for FlowRegistry {
    type Error = String;

    fn try_from(said: FlowRegistryOnDisk) -> Result<FlowRegistry, String> {
        if said.flows.len() > FLOWS_MAX {
            return Err(format!(
                "flow count {} exceeds {FLOWS_MAX}",
                said.flows.len()
            ));
        }
        let mut flows = BTreeMap::new();
        for entry in said.flows {
            let run = FlowRun::try_from(entry)?;
            if flows.insert(run.worktree, run).is_some() {
                return Err("duplicate flow for the same worktree".to_owned());
            }
        }
        assert!(flows.len() <= FLOWS_MAX);
        let registry = FlowRegistry {
            flows,
            slots: FlowSlots::UNLIMITED,
            projects: None,
        };
        registry.validate()?;
        Ok(registry)
    }
}

impl FlowRegistry {
    pub fn validate(&self) -> Result<(), String> {
        if self.flows.len() > FLOWS_MAX {
            return Err(format!(
                "flow count {} exceeds {FLOWS_MAX}",
                self.flows.len()
            ));
        }
        let mut overnight = BTreeSet::new();
        for (&worktree, run) in &self.flows {
            if run.is_active()
                && let Some(issue) = run.overnight_issue()
                && !overnight.insert(issue.to_ascii_lowercase())
            {
                return Err(format!("duplicate overnight flow for {issue}"));
            }
            if run.worktree != worktree {
                return Err(format!(
                    "flow map key {worktree} disagrees with run worktree {}",
                    run.worktree
                ));
            }
            run.validate()?;
        }
        self.validate_turns()?;
        self.validate_land_after()?;
        self.validate_active_reviews()
    }

    fn validate_land_after(&self) -> Result<(), String> {
        for &start in self.flows.keys() {
            let mut cursor = self
                .flows
                .get(&start)
                .and_then(FlowRun::land_after_worktree);
            for _ in 0..=FLOWS_MAX {
                let Some(next) = cursor else {
                    break;
                };
                if next == start {
                    return Err(format!("flow {start} has a cyclic --land-after dependency"));
                }
                cursor = self.flows.get(&next).and_then(FlowRun::land_after_worktree);
            }
            if cursor.is_some() {
                return Err(format!("flow {start} has a cyclic --land-after dependency"));
            }
        }
        Ok(())
    }

    fn validate_active_reviews(&self) -> Result<(), String> {
        let mut active: BTreeMap<(String, u32, String), WorktreeId> = BTreeMap::new();
        for (&worktree, run) in &self.flows {
            if !run.is_active() {
                continue;
            }
            let Some((key, pr, head_sha)) = run.context.review_dir_dedup_key() else {
                continue;
            };
            if let Some(other) = active.insert(key, worktree) {
                return Err(format!(
                    "flows {other} and {worktree} both target review {} at {head_sha}",
                    pr.url()
                ));
            }
        }
        Ok(())
    }

    fn validate_turns(&self) -> Result<(), String> {
        assert!(self.flows.len() <= FLOWS_MAX);
        let mut holders: BTreeMap<String, WorktreeId> = BTreeMap::new();
        let mut expected_riders: BTreeMap<WorktreeId, WorktreeId> = BTreeMap::new();
        for (&worktree, run) in &self.flows {
            if let Some(ticket) = run.phase.held_turn() {
                let repository = ticket.pr.repository_key();
                if let Some(other) = holders.insert(repository.clone(), worktree) {
                    return Err(format!(
                        "flows {other} and {worktree} both hold the turn to land in {repository}"
                    ));
                }
            }
            match &run.phase {
                FlowPhase::Landing(LandState::StackingBatch { turn, riders }) => {
                    let mut seen_worktrees = BTreeSet::new();
                    let mut seen_prs = BTreeSet::new();
                    seen_prs.insert(turn.pr.number());
                    for member in riders {
                        if !seen_worktrees.insert(member.worktree) {
                            return Err(format!(
                                "batch leader {worktree} lists rider {} more than once",
                                member.worktree
                            ));
                        }
                        if let Some(ticket) = &member.turn
                            && !seen_prs.insert(ticket.pr.number())
                        {
                            return Err(format!(
                                "batch leader {worktree} lists duplicate pull request {}",
                                ticket.pr.number()
                            ));
                        }
                        let Some(rider) = self.flows.get(&member.worktree) else {
                            return Err(format!(
                                "batch leader {worktree} references missing rider {}",
                                member.worktree
                            ));
                        };
                        if rider.phase.batch_leader() != Some(worktree) {
                            return Err(format!(
                                "batch rider {} does not point to leader {worktree}",
                                member.worktree
                            ));
                        }
                        if expected_riders.insert(member.worktree, worktree).is_some() {
                            return Err(format!(
                                "batch rider {} belongs to multiple batches",
                                member.worktree
                            ));
                        }
                    }
                }
                FlowPhase::Landing(LandState::WaitingBatchPr { turn, riders, .. }) => {
                    self.validate_stacked_turn_riders(
                        worktree,
                        turn,
                        riders.as_slice(),
                        &mut expected_riders,
                    )?;
                }
                FlowPhase::Landing(LandState::MergingBatch { turn, riders, .. }) => {
                    self.validate_stacked_turn_riders(
                        worktree,
                        turn,
                        riders.as_slice(),
                        &mut expected_riders,
                    )?;
                }
                _ => {}
            }
        }
        for (&worktree, run) in &self.flows {
            if let Some(leader) = run.phase.batch_leader()
                && expected_riders.get(&worktree) != Some(&leader)
            {
                return Err(format!(
                    "batch rider {worktree} references leader {leader} that does not include it"
                ));
            }
        }
        Ok(())
    }

    fn validate_stacked_turn_riders(
        &self,
        worktree: WorktreeId,
        turn: &TurnTicket,
        riders: &[StackedMember],
        expected_riders: &mut BTreeMap<WorktreeId, WorktreeId>,
    ) -> Result<(), String> {
        let mut seen_worktrees = BTreeSet::new();
        let mut seen_prs = BTreeSet::new();
        seen_prs.insert(turn.pr.number());
        for member in riders {
            if !seen_worktrees.insert(member.worktree) {
                return Err(format!(
                    "batch leader {worktree} lists rider {} more than once",
                    member.worktree
                ));
            }
            if !seen_prs.insert(member.pr.number()) {
                return Err(format!(
                    "batch leader {worktree} lists duplicate pull request {}",
                    member.pr.number()
                ));
            }
            let Some(rider) = self.flows.get(&member.worktree) else {
                return Err(format!(
                    "batch leader {worktree} references missing rider {}",
                    member.worktree
                ));
            };
            if rider.phase.batch_leader() != Some(worktree) {
                return Err(format!(
                    "batch rider {} does not point to leader {worktree}",
                    member.worktree
                ));
            }
            if expected_riders.insert(member.worktree, worktree).is_some() {
                return Err(format!(
                    "batch rider {} belongs to multiple batches",
                    member.worktree
                ));
            }
        }
        Ok(())
    }

    fn assert_turns(&self) {
        let turns = self.validate_turns();
        assert!(turns.is_ok(), "landing turn invariant broken: {turns:?}");
    }

    fn same_line_scope(
        &self,
        a: WorktreeId,
        a_pr: Option<&PullPage>,
        b: WorktreeId,
        b_pr: Option<&PullPage>,
    ) -> bool {
        match (a_pr, b_pr) {
            (Some(pa), Some(pb)) => pa.same_repository(pb),
            _ => self.project_of(a).is_some() && self.project_of(a) == self.project_of(b),
        }
    }

    fn is_front_runner(phase: &FlowPhase) -> bool {
        matches!(
            phase,
            FlowPhase::Landing(
                LandState::Pushing {
                    turn: PushTurn::Unasked,
                } | LandState::WaitingPr {
                    turn: WaitTurn::Unasked,
                    ..
                }
            )
        )
    }

    fn line_key(worktree: WorktreeId, run: &FlowRun) -> Option<(bool, u64, WorktreeId)> {
        match &run.phase {
            FlowPhase::Landing(
                LandState::WaitingPr {
                    turn: WaitTurn::InLine(ticket),
                    ..
                }
                | LandState::WaitingTurn { turn: ticket, .. },
            ) => Some((false, ticket.since_secs, worktree)),
            FlowPhase::Landing(LandState::WaitingPush { order, place }) => {
                Some(place.line_key(*order, worktree))
            }
            _ => None,
        }
    }

    fn known_pr(run: &FlowRun) -> Option<&PullPage> {
        run.phase
            .turn_ticket()
            .map(|ticket| &ticket.pr)
            .or(run.last_pr_url.as_ref())
    }

    fn next_land_order(&self) -> u64 {
        let max_order = self
            .flows
            .values()
            .filter_map(|run| match &run.phase {
                FlowPhase::Landing(
                    LandState::WaitingPush { order, .. }
                    | LandState::InBatch {
                        place: BatchPlace::WaitingPush { order, .. },
                        ..
                    },
                ) => Some(*order),
                _ => None,
            })
            .max()
            .unwrap_or(0);
        max_order
            .checked_add(1)
            .expect("a u64 of land queue orders is never used up")
    }

    fn push_turn_taken_for(&self, worktree: WorktreeId) -> bool {
        assert!(self.flows.len() <= FLOWS_MAX);
        let Some(run) = self.flows.get(&worktree) else {
            return false;
        };
        let own_pr = Self::known_pr(run);
        for (&id, other) in &self.flows {
            if id == worktree {
                continue;
            }
            let other_pr = Self::known_pr(other);
            if !self.same_line_scope(worktree, own_pr, id, other_pr) {
                continue;
            }
            if other.phase.held_turn().is_some()
                || Self::is_front_runner(&other.phase)
                || other.phase.in_line_turn().is_some()
                || other.phase.awaits_push()
                || other.phase.is_in_batch()
            {
                return true;
            }
        }
        false
    }

    fn defer_push_if_turn_taken(
        &mut self,
        worktree: WorktreeId,
        now_secs: Option<u64>,
        effects: &mut Vec<FlowEffect>,
    ) {
        let can_defer = matches!(
            self.flows.get(&worktree),
            Some(run)
                if !run.is_waiting_for_network()
                    && matches!(
                        run.phase,
                        FlowPhase::Landing(LandState::Pushing {
                            turn: PushTurn::Unasked | PushTurn::Placed(_),
                        })
                    )
        );
        if !can_defer || !self.push_turn_taken_for(worktree) {
            return;
        }
        let order = self.next_land_order();
        let run = self
            .flows
            .get_mut(&worktree)
            .expect("a flow deferring its push exists");
        let FlowPhase::Landing(LandState::Pushing { turn }) = &run.phase else {
            unreachable!("checked above");
        };
        let place = match turn.clone() {
            PushTurn::Placed(ticket) => PushPlace::Placed(ticket),
            PushTurn::Unasked => PushPlace::Unplaced {
                since_secs: now_secs,
            },
            PushTurn::Held(_) => unreachable!("a held push never defers"),
        };
        run.phase = FlowPhase::Landing(LandState::WaitingPush { order, place });
        run.assert_invariants();
        effects.retain(|effect| {
            !matches!(effect, FlowEffect::PushIfAhead { worktree: target, .. } if *target == worktree)
        });
    }

    fn turn_free_for(&self, worktree: WorktreeId, page: &PullPage, now_secs: u64) -> TurnAccess {
        assert!(self.flows.len() <= FLOWS_MAX);
        let own_run = self.flows.get(&worktree);
        let own_is_waiting_push = own_run.is_some_and(|run| run.phase.awaits_push());
        let own_is_front_runner = own_run.is_some_and(|run| Self::is_front_runner(&run.phase));
        let own_key = match own_run {
            Some(run) => match run.phase.turn_ticket() {
                Some(ticket) if ticket.pr.same_repository(page) => {
                    (false, ticket.since_secs, worktree)
                }
                _ => match &run.phase {
                    FlowPhase::Landing(LandState::WaitingPush { order, place }) => {
                        place.line_key(*order, worktree)
                    }
                    _ => (false, now_secs, worktree),
                },
            },
            None => (false, now_secs, worktree),
        };
        for (&id, other) in &self.flows {
            if id == worktree {
                continue;
            }
            let other_pr = Self::known_pr(other);
            if !self.same_line_scope(worktree, Some(page), id, other_pr) {
                continue;
            }
            if other.phase.held_turn().is_some() {
                return TurnAccess::Taken;
            }
            if own_is_waiting_push && Self::is_front_runner(&other.phase) {
                return TurnAccess::Taken;
            }
            if let Some(other_key) = Self::line_key(id, other) {
                if own_is_front_runner
                    && other.phase.awaits_push()
                    && other.phase.in_line_turn().is_none()
                {
                    continue;
                }
                if other_key < own_key {
                    return TurnAccess::Taken;
                }
            }
        }
        TurnAccess::Free
    }

    fn waiting_push_behind_another(&self, worktree: WorktreeId) -> bool {
        let Some(run) = self.flows.get(&worktree) else {
            return false;
        };
        let Some(own_key) = Self::line_key(worktree, run) else {
            return false;
        };
        let own_pr = Self::known_pr(run);
        for (&id, other) in &self.flows {
            if id == worktree {
                continue;
            }
            let other_pr = Self::known_pr(other);
            if !self.same_line_scope(worktree, own_pr, id, other_pr) {
                continue;
            }
            if other.phase.held_turn().is_some() || Self::is_front_runner(&other.phase) {
                return true;
            }
            if let Some(other_key) = Self::line_key(id, other)
                && other_key < own_key
            {
                return true;
            }
        }
        false
    }

    #[must_use]
    pub fn awaits_turn_behind_another(&self, worktree: WorktreeId, now_secs: u64) -> bool {
        let Some(run) = self.flows.get(&worktree) else {
            return false;
        };
        if let Some(ticket) = run.phase.in_line_turn() {
            return self.turn_free_for(worktree, &ticket.pr, now_secs) == TurnAccess::Taken;
        }
        if run.phase.awaits_push() {
            return self.waiting_push_behind_another(worktree);
        }
        false
    }

    #[must_use]
    pub fn next_in_line_due(&self, now_secs: u64) -> Vec<WorktreeId> {
        let mut ready = Vec::new();
        for (&worktree, run) in &self.flows {
            if !run.awaits_turn() {
                continue;
            }
            if !self.awaits_turn_behind_another(worktree, now_secs) {
                ready.push(worktree);
            }
        }
        ready
    }

    #[must_use]
    pub fn watched_land_after_pr(&self, worktree: WorktreeId) -> Option<PullPage> {
        let run = self.flows.get(&worktree)?;
        let FlowPhase::HeldLand {
            hold: HeldLand::After(target),
            ..
        } = &run.phase
        else {
            return None;
        };
        match target {
            LandAfter::PullRequest { pr } => Some(pr.clone()),
            LandAfter::Worktree { worktree: dep, .. } => {
                self.flows.get(dep).and_then(FlowRun::last_pr_url).cloned()
            }
        }
    }

    #[must_use]
    pub fn watched_pulls(&self) -> Vec<(PullPage, bool)> {
        let mut watched = Vec::new();
        for (&worktree, run) in &self.flows {
            if let Some(entry) = run.watched_pull_page() {
                watched.push(entry);
            }
            if let Some(pr) = self.watched_land_after_pr(worktree) {
                watched.push((pr, false));
            }
        }
        watched
    }

    fn turn_queue_state(
        &self,
        worktree: WorktreeId,
        page: Option<&PullPage>,
        ticket: (bool, u64, WorktreeId),
    ) -> (Option<(lune_protocol::github::PullNumber, bool)>, usize) {
        assert!(self.flows.len() <= FLOWS_MAX);
        let mut holder = None;
        let mut ahead_count = 0_usize;
        for (&id, other) in &self.flows {
            if id == worktree {
                continue;
            }
            let other_pr = Self::known_pr(other);
            if !self.same_line_scope(worktree, page, id, other_pr) {
                continue;
            }
            if let Some(held) = other.phase.held_turn() {
                if page.is_some() {
                    assert!(
                        holder.is_none(),
                        "at most one flow holds a repository's turn"
                    );
                }
                let asks = matches!(other.phase, FlowPhase::ConfirmingMerge { .. });
                if holder.is_none() {
                    holder = Some((held.pr.number(), asks));
                } else {
                    ahead_count += 1;
                }
            } else if self.place_ahead(worktree, id, ticket).is_some() {
                ahead_count += 1;
            }
        }
        assert!(ahead_count < FLOWS_MAX);
        (holder, ahead_count)
    }

    fn place_ahead(
        &self,
        worktree: WorktreeId,
        id: WorktreeId,
        ticket: (bool, u64, WorktreeId),
    ) -> Option<(bool, u64, WorktreeId)> {
        let other = self.flows.get(&id)?;
        let pushes = self.flows.get(&worktree).is_some_and(|run| {
            matches!(run.phase, FlowPhase::Landing(LandState::WaitingPush { .. }))
        });
        match Self::line_key(id, other) {
            Some(key) if key < ticket => Some(key),
            _ if pushes && Self::is_front_runner(&other.phase) => Some((false, 0, id)),
            _ => None,
        }
    }

    fn first_ahead(
        &self,
        worktree: WorktreeId,
        page: Option<&PullPage>,
        ticket: (bool, u64, WorktreeId),
    ) -> Option<lune_protocol::github::PullNumber> {
        let ahead = self.flows.iter().filter(|&(&id, other)| {
            id != worktree && self.same_line_scope(worktree, page, id, Self::known_pr(other))
        });
        let first = ahead
            .filter_map(|(&id, other)| {
                self.place_ahead(worktree, id, ticket)
                    .map(|place| (place, other))
            })
            .min_by_key(|(place, _)| *place);
        first.and_then(|(_, other)| Some(Self::known_pr(other)?.number()))
    }

    fn describe_ahead(
        holder: Option<(lune_protocol::github::PullNumber, bool)>,
        ahead_count: usize,
    ) -> String {
        let first = |pull: lune_protocol::github::PullNumber, asks| {
            if asks {
                format!("{pull} lands first, once you merge it")
            } else {
                format!("{pull} lands first")
            }
        };
        match (holder, ahead_count) {
            (Some((number, asks)), 0) => first(number, asks),
            (Some((number, asks)), _) => {
                format!("{}, then {ahead_count} more", first(number, asks))
            }
            (None, 0) => "next in line".to_owned(),
            (None, 1) => "1 flow is ahead".to_owned(),
            (None, _) => format!("{ahead_count} flows are ahead"),
        }
    }

    fn line_detail(&self, worktree: WorktreeId, run: &FlowRun) -> Option<String> {
        if let FlowPhase::Landing(LandState::InBatch { leader, .. }) = &run.phase {
            let leader_run = self.flows.get(leader)?;
            let leader_pr = leader_run.phase.held_turn()?;
            return Some(clamp_reason(&format!(
                "landing in batch with {}",
                leader_pr.pr.number()
            )));
        }
        let key = Self::line_key(worktree, run)?;
        let (holder, ahead_count) = self.turn_queue_state(worktree, Self::known_pr(run), key);
        let ahead = Self::describe_ahead(holder, ahead_count);
        Some(clamp_reason(&format!("waiting its turn to land: {ahead}")))
    }

    fn ahead_said(&self, worktree: WorktreeId, run: &FlowRun) -> Option<String> {
        let key = Self::line_key(worktree, run)?;
        let page = Self::known_pr(run);
        let (holder, ahead_count) = self.turn_queue_state(worktree, page, key);
        if holder.is_none()
            && let Some(first) = self.first_ahead(worktree, page, key)
        {
            assert!(ahead_count > 0, "a flow that lands first is ahead");
            return Some(Self::describe_ahead(Some((first, false)), ahead_count - 1));
        }
        Some(Self::describe_ahead(holder, ahead_count))
    }

    fn summary_for(&self, worktree: WorktreeId, run: &FlowRun) -> FlowSummary {
        assert_eq!(run.worktree, worktree);
        let mut summary = run.summary();
        if let Some(detail) = self.line_detail(worktree, run) {
            summary.detail = Some(detail);
        }
        if let Some(detail) = self.queue_said(worktree) {
            summary.detail = Some(detail);
        }
        summary
    }

    fn project_of(&self, worktree: WorktreeId) -> Option<ProjectId> {
        self.projects.as_ref()?.get(&worktree).copied()
    }

    fn running(&self) -> Running {
        let mut running = Running::default();
        for (&worktree, run) in &self.flows {
            if run.holds_slot() {
                running.take(self.project_of(worktree));
            }
        }
        running
    }

    fn full_for(&self, running: &Running, worktree: WorktreeId) -> Option<Full> {
        let projects_capped = self.slots.project() < FLOWS_MAX;
        if projects_capped && self.projects.is_none() {
            return Some(Full::Unplaced);
        }
        running.full_for(self.slots, self.project_of(worktree))
    }

    #[must_use]
    pub fn queued(&self) -> Vec<WorktreeId> {
        let mut queued: Vec<(u64, WorktreeId)> = self
            .flows
            .iter()
            .filter_map(|(&worktree, run)| Some((run.queue_order()?, worktree)))
            .collect();
        queued.sort_unstable();
        assert!(queued.len() <= FLOWS_MAX);
        queued.into_iter().map(|(_, worktree)| worktree).collect()
    }

    fn next_queue_order(&self) -> u64 {
        self.flows
            .values()
            .filter_map(FlowRun::queue_order)
            .max()
            .map_or(1, |last| {
                last.checked_add(1)
                    .expect("a u64 of queue places is never used up")
            })
    }

    fn queue_said(&self, worktree: WorktreeId) -> Option<String> {
        if !self.flows.get(&worktree)?.is_queued() {
            return None;
        }
        let place = 1 + self
            .queued()
            .iter()
            .position(|&queued| queued == worktree)
            .expect("a queued flow is in the queue");
        let waits = match self.full_for(&self.running(), worktree) {
            Some(full) => format!("{full}"),
            None => "it starts next".to_owned(),
        };
        Some(clamp_reason(&format!("#{place} in the queue: {waits}")))
    }

    #[must_use]
    pub const fn slots(&self) -> FlowSlots {
        self.slots
    }

    pub fn set_slots(&mut self, slots: FlowSlots) {
        self.slots = slots;
    }

    pub fn place(&mut self, projects: BTreeMap<WorktreeId, ProjectId>) {
        self.projects = Some(projects);
    }

    pub fn admit(&mut self) -> Vec<FlowEffect> {
        self.admit_impl(None)
    }

    pub fn admit_at(&mut self, now_secs: u64) -> Vec<FlowEffect> {
        self.admit_impl(Some(now_secs))
    }

    #[must_use]
    pub fn waiting_for_slot(&self) -> Vec<WorktreeId> {
        let waiting: Vec<WorktreeId> = self
            .flows
            .iter()
            .filter_map(|(&worktree, run)| run.is_waiting_slot_after_hold().then_some(worktree))
            .collect();
        assert!(waiting.len() <= FLOWS_MAX);
        waiting
    }

    fn admit_impl(&mut self, now_secs: Option<u64>) -> Vec<FlowEffect> {
        let mut running = self.running();
        let mut effects = Vec::new();
        for worktree in self.waiting_for_slot() {
            match self.full_for(&running, worktree) {
                Some(Full::Machine { .. } | Full::Unplaced) => break,
                Some(Full::Project { .. }) => continue,
                None => {}
            }
            let project = self.project_of(worktree);
            let mut released = Vec::new();
            {
                let run = self
                    .flows
                    .get_mut(&worktree)
                    .expect("a slot-waiting held flow is in the registry");
                let detail = run
                    .held_land()
                    .and_then(HeldLand::waiting_slot)
                    .expect("a slot-waiting held flow carries its completed dependency")
                    .released_detail();
                run.release_held_land(&detail, &mut released);
                run.assert_invariants();
            }
            self.defer_push_if_turn_taken(worktree, now_secs, &mut released);
            effects.extend(released);
            if self.flows.get(&worktree).is_some_and(FlowRun::holds_slot) {
                running.take(project);
            }
        }
        for worktree in self.queued() {
            match self.full_for(&running, worktree) {
                Some(Full::Machine { .. } | Full::Unplaced) => break,
                Some(Full::Project { .. }) => continue,
                None => {}
            }
            let project = self.project_of(worktree);
            let mut admitted = {
                let run = self
                    .flows
                    .get_mut(&worktree)
                    .expect("a queued flow is in the registry");
                run.leave_queue()
            };
            self.emit_worktree_land_after_check(worktree, &mut admitted);
            self.defer_push_if_turn_taken(worktree, now_secs, &mut admitted);
            effects.extend(admitted);
            if self.flows.get(&worktree).is_some_and(FlowRun::holds_slot) {
                running.take(project);
            }
        }
        assert!(self.flows.len() <= FLOWS_MAX);
        self.assert_turns();
        effects
    }

    fn room_for(&self, worktree: WorktreeId) -> Result<(), String> {
        match self.full_for(&self.running(), worktree) {
            Some(Full::Unplaced) => Err(format!("{}; try again in a moment", Full::Unplaced)),
            Some(full) => Err(format!(
                "{full}, so this flow runs no step until one ends or the limit rises"
            )),
            None => Ok(()),
        }
    }

    fn resume_waits_for_room(&self, worktree: WorktreeId, snapshot: &PrSnapshot) -> bool {
        let Some(run) = self.flows.get(&worktree) else {
            return false;
        };
        if !run.waits_on_github() || run.holds_slot() {
            return false;
        }
        if snapshot.state == PrState::Merged {
            return false;
        }
        self.room_for(worktree).is_err()
    }

    #[must_use]
    pub fn summary(&self, worktree: WorktreeId) -> Option<FlowSummary> {
        let run = self.flows.get(&worktree)?;
        Some(self.summary_for(worktree, run))
    }

    pub fn start(
        &mut self,
        worktree: WorktreeId,
        spec: FlowSpec,
        mode: FlowMode,
        harness: FlowHarness,
        entry: FlowEntry,
    ) -> Result<Vec<FlowEffect>, String> {
        self.start_impl(worktree, spec, mode, harness, entry, None, None)
    }

    pub fn start_at(
        &mut self,
        worktree: WorktreeId,
        spec: FlowSpec,
        mode: FlowMode,
        harness: FlowHarness,
        entry: FlowEntry,
        now_secs: u64,
    ) -> Result<Vec<FlowEffect>, String> {
        self.start_impl(worktree, spec, mode, harness, entry, Some(now_secs), None)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "adds optional land hold alongside existing start_at arguments"
    )]
    pub fn start_at_with_hold(
        &mut self,
        worktree: WorktreeId,
        spec: FlowSpec,
        mode: FlowMode,
        harness: FlowHarness,
        entry: FlowEntry,
        now_secs: u64,
        land_hold: Option<LandHold>,
    ) -> Result<Vec<FlowEffect>, String> {
        self.start_impl(
            worktree,
            spec,
            mode,
            harness,
            entry,
            Some(now_secs),
            land_hold,
        )
    }

    pub fn check_overnight_capacity(&self, project: Option<ProjectId>) -> Result<(), String> {
        if let Some(full) = self.running().full_for(self.slots, project) {
            return Err(full.to_string());
        }
        Ok(())
    }

    pub fn overnight_load(&self) -> impl Iterator<Item = FlowHarness> + '_ {
        self.flows
            .values()
            .filter(|run| {
                run.overnight.is_some()
                    && run.is_active()
                    && (!matches!(run.phase, FlowPhase::Paused(_))
                        || run.github_limit().is_some()
                        || run.agent_quota_limit().is_some()
                        || run.waits_on_github()
                        || run.paused_for_daemon_restart()
                        || run.overnight_retry().is_some())
            })
            .map(FlowRun::harness)
    }

    pub fn start_overnight(
        &mut self,
        worktree: WorktreeId,
        spec: FlowSpec,
        harness: FlowHarness,
        issue: &GitHubIssuePage,
        now_secs: u64,
    ) -> Result<Option<Vec<FlowEffect>>, String> {
        if !issue.is_on_github() {
            return Err("overnight orders require a github.com issue".to_owned());
        }
        if !harness.allowed_for_overnight() {
            return Err("overnight shipping requires a metered harness".to_owned());
        }
        if self.flows.values().any(|run| {
            run.is_active()
                && run
                    .overnight
                    .as_ref()
                    .is_some_and(|order| order.issue == *issue)
        }) {
            return Err(format!("Talk already started {}", issue.url()));
        }
        let running = self.running();
        if self.full_for(&running, worktree).is_some()
            || self.overnight_load().any(|busy| busy == harness)
            || self
                .queued()
                .iter()
                .any(|&id| self.full_for(&running, id).is_none())
        {
            return Ok(None);
        }
        let issue = GitHubIssuePage::on_github(issue.repository().clone(), issue.number());
        let entry = FlowEntry::Implement {
            prompt: format!("{TACKLE} {}", issue.url()),
            pr: PrOpening::Draft,
        };
        let effects = self.start_at(
            worktree,
            spec,
            FlowMode::Unattended,
            harness,
            entry,
            now_secs,
        )?;
        let run = self
            .flows
            .get_mut(&worktree)
            .expect("a started flow is registered");
        assert!(!run.is_queued());
        run.overnight = Some(Overnight {
            issue,
            retried: false,
        });
        assert_eq!(run.validate(), Ok(()));
        Ok(Some(effects))
    }

    pub fn retry_overnight_read(
        &mut self,
        worktree: WorktreeId,
        now_secs: u64,
    ) -> Option<Vec<FlowEffect>> {
        let run = self.flows.get_mut(&worktree)?;
        let reason = run.overnight_retry()?;
        let head = run.local_checkout.as_ref()?.head.clone();
        let FlowPhase::Paused(pause) = &run.phase else {
            return None;
        };
        run.resumed = Some(Resumed {
            reason,
            detail: pause.detail().map(str::to_owned),
            at_secs: now_secs,
        });
        run.overnight.as_mut()?.retried = true;
        let mut effects = Vec::new();
        run.wait_for_pr(head, now_secs, WaitTurn::Unasked, &mut effects);
        assert!(run.expects_pr_snapshots());
        assert!(run.overnight_retry().is_none());
        Some(effects)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "internal start helper passing optional timestamp and land hold"
    )]
    fn start_impl(
        &mut self,
        worktree: WorktreeId,
        spec: FlowSpec,
        mode: FlowMode,
        harness: FlowHarness,
        entry: FlowEntry,
        now_secs: Option<u64>,
        land_hold: Option<LandHold>,
    ) -> Result<Vec<FlowEffect>, String> {
        if self.flows.get(&worktree).is_some_and(FlowRun::is_active) {
            return Err("worktree already has an active flow".to_owned());
        }
        if !self.flows.contains_key(&worktree) && self.flows.len() >= FLOWS_MAX {
            return Err(format!("active flow limit of {FLOWS_MAX} reached"));
        }
        let land_hold = self.resolve_land_hold(worktree, land_hold)?;
        let order = self.next_queue_order();
        let run = FlowRun::queued(worktree, spec, mode, harness, entry, order, land_hold)?;
        self.flows.insert(worktree, run);
        assert!(self.flows.len() <= FLOWS_MAX);
        Ok(self.admit_impl(now_secs))
    }

    fn resolve_land_hold(
        &self,
        worktree: WorktreeId,
        land_hold: Option<LandHold>,
    ) -> Result<Option<LandHold>, String> {
        match land_hold {
            Some(LandHold::After(LandAfter::Worktree {
                worktree: dep,
                label,
            })) => {
                if dep == worktree {
                    return Err("a flow cannot land after itself".to_owned());
                }
                let mut cursor = Some(dep);
                for _ in 0..=FLOWS_MAX {
                    let Some(next) = cursor else {
                        break;
                    };
                    if next == worktree {
                        return Err("--land-after would form a cycle".to_owned());
                    }
                    cursor = self.flows.get(&next).and_then(FlowRun::land_after_worktree);
                }
                if cursor.is_some() {
                    return Err("--land-after would form a cycle".to_owned());
                }
                match self.flows.get(&dep) {
                    Some(other) if matches!(other.phase, FlowPhase::Done(FlowDone::Merged)) => {
                        Ok(None)
                    }
                    Some(other) if !other.is_active() => {
                        Err(format!("worktree {label} has no active flow to land after"))
                    }
                    Some(other) if !other.can_land() => {
                        Err(format!("worktree {label} runs a flow that does not land"))
                    }
                    None => Err(format!("worktree {label} has no active flow to land after")),
                    Some(_) => Ok(Some(LandHold::After(LandAfter::Worktree {
                        worktree: dep,
                        label,
                    }))),
                }
            }
            Some(LandHold::After(LandAfter::PullRequest { pr })) => {
                let already_merged = self.flows.values().any(|other| {
                    matches!(other.phase, FlowPhase::Done(FlowDone::Merged))
                        && other
                            .last_pr_url()
                            .is_some_and(|other_pr| same_pull(other_pr, &pr))
                });
                if already_merged {
                    Ok(None)
                } else {
                    Ok(Some(LandHold::After(LandAfter::PullRequest { pr })))
                }
            }
            other => Ok(other),
        }
    }

    fn emit_worktree_land_after_check(&self, worktree: WorktreeId, effects: &mut Vec<FlowEffect>) {
        let Some(pr) = self.watched_land_after_pr(worktree) else {
            return;
        };
        let already = effects.iter().any(|effect| {
            matches!(
                effect,
                FlowEffect::CheckLandAfter {
                    worktree: target,
                    ..
                } if *target == worktree
            )
        });
        if !already {
            effects.push(FlowEffect::CheckLandAfter { worktree, pr });
        }
    }

    fn merged_worktrees(&self) -> BTreeSet<WorktreeId> {
        self.flows
            .iter()
            .filter_map(|(&id, run)| {
                matches!(run.phase, FlowPhase::Done(FlowDone::Merged)).then_some(id)
            })
            .collect()
    }

    fn notify_newly_merged(
        &mut self,
        merged_before: &BTreeSet<WorktreeId>,
        now_secs: u64,
        effects: &mut Vec<FlowEffect>,
    ) {
        let newly_merged: Vec<(WorktreeId, Option<PullPage>)> = self
            .flows
            .iter()
            .filter(|&(&id, run)| {
                !merged_before.contains(&id)
                    && matches!(run.phase, FlowPhase::Done(FlowDone::Merged))
            })
            .map(|(&id, run)| (id, run.last_pr_url().cloned()))
            .collect();
        for (merged_wt, merged_pr) in newly_merged {
            let waiting_ids: Vec<WorktreeId> = self.flows.keys().copied().collect();
            for id in waiting_ids {
                if id == merged_wt {
                    continue;
                }
                let matches_after = |after: &LandAfter| {
                    after.worktree() == Some(merged_wt)
                        || merged_pr.as_ref().is_some_and(|pr| after.matches_pr(pr))
                };
                let held_matches = self.flows.get(&id).is_some_and(|other| {
                    matches!(
                        &other.phase,
                        FlowPhase::HeldLand {
                            hold: HeldLand::After(after),
                            ..
                        } if matches_after(after)
                    )
                });
                if held_matches {
                    let has_room = self.room_for(id).is_ok();
                    if let Some(other) = self.flows.get_mut(&id) {
                        if has_room {
                            let detail = other
                                .held_land()
                                .and_then(HeldLand::after)
                                .expect("matched held flow carries LandAfter")
                                .released_detail();
                            other.release_held_land(&detail, effects);
                            other.assert_invariants();
                        } else {
                            other.wait_for_slot_after_merge();
                        }
                    }
                    if has_room {
                        self.defer_push_if_turn_taken(id, Some(now_secs), effects);
                    }
                } else if let Some(other) = self.flows.get_mut(&id)
                    && let Some(PendingLandHold::After(after)) = &other.land_hold
                    && matches_after(after)
                {
                    other.land_hold = None;
                    other.assert_invariants();
                }
            }
        }
    }

    fn notify_aborted_dependency(
        &mut self,
        gone_wt: WorktreeId,
        verb: &str,
        effects: &mut Vec<FlowEffect>,
    ) {
        let waiting_ids: Vec<WorktreeId> = self.flows.keys().copied().collect();
        for id in waiting_ids {
            if id == gone_wt {
                continue;
            }
            let Some(other) = self.flows.get_mut(&id) else {
                continue;
            };
            if let FlowPhase::HeldLand {
                hold: HeldLand::After(LandAfter::Worktree { worktree, label }),
                ..
            } = &other.phase
                && *worktree == gone_wt
            {
                let detail = format!("{label} {verb}");
                let paused = PauseState::bare_restart(PauseReason::LandAfterFailed, detail);
                other.pause(paused, effects, true);
                other.assert_invariants();
            } else if let Some(PendingLandHold::After(LandAfter::Worktree { worktree, label })) =
                &other.land_hold
                && *worktree == gone_wt
            {
                let why = HoldReason::parse(&format!("{label} {verb}"))
                    .expect("label and abort verb always form a valid hold reason");
                other.land_hold = Some(PendingLandHold::AfterFailed { why });
                other.assert_invariants();
            }
        }
    }

    fn start_review_impl<T>(
        &mut self,
        worktree: WorktreeId,
        context: T,
        dedup_key: impl FnOnce(&T) -> ((String, u32, String), &GitHubPullPage, &GitOid),
        build: impl FnOnce(T, u64) -> Result<FlowRun, String>,
    ) -> Result<Vec<FlowEffect>, String> {
        if self.flows.get(&worktree).is_some_and(FlowRun::is_active) {
            return Err("worktree already has an active flow".to_owned());
        }
        if !self.flows.contains_key(&worktree) && self.flows.len() >= FLOWS_MAX {
            return Err(format!("active flow limit of {FLOWS_MAX} reached"));
        }
        let (dedup, pr, head_sha) = dedup_key(&context);
        if let Some((&other, _)) = self.flows.iter().find(|&(&id, existing)| {
            id != worktree
                && existing.is_active()
                && existing
                    .context
                    .review_dir_dedup_key()
                    .is_some_and(|(key, _, _)| key == dedup)
        }) {
            return Err(format!(
                "worktree {other} already has an active review or fix flow for {} at {head_sha}",
                pr.url()
            ));
        }
        let order = self.next_queue_order();
        let run = build(context, order)?;
        self.flows.insert(worktree, run);
        assert!(self.flows.len() <= FLOWS_MAX);
        assert_eq!(self.validate_active_reviews(), Ok(()));
        Ok(self.admit())
    }

    pub fn start_review(
        &mut self,
        worktree: WorktreeId,
        policy: FlowPolicy,
        harness: FlowHarness,
        review: ReviewContext,
        skills: &ReviewSkills,
    ) -> Result<Vec<FlowEffect>, String> {
        self.start_review_impl(
            worktree,
            review,
            |review| (review.dedup_key(), review.pr(), review.head_sha()),
            |review, order| {
                FlowRun::queued_review(worktree, policy, harness, review, skills, order)
            },
        )
    }

    pub fn start_review_fix(
        &mut self,
        worktree: WorktreeId,
        policy: FlowPolicy,
        harness: FlowHarness,
        fix: ReviewFixContext,
    ) -> Result<Vec<FlowEffect>, String> {
        self.start_review_impl(
            worktree,
            fix,
            |fix| (fix.dedup_key(), fix.pr(), fix.reviewed_head_sha()),
            |fix, order| FlowRun::queued_review_fix(worktree, policy, harness, fix, order),
        )
    }

    pub fn name_issue(
        &mut self,
        worktree: WorktreeId,
        issue: &IssuePage,
        title: FlowTitle,
    ) -> bool {
        self.flows
            .get_mut(&worktree)
            .is_some_and(|run| run.name_issue(issue, title))
    }

    pub fn name_pull(&mut self, worktree: WorktreeId, named: &PullNamed) -> bool {
        self.flows
            .get_mut(&worktree)
            .is_some_and(|run| run.name_pull(named))
    }

    #[must_use]
    pub fn get(&self, worktree: WorktreeId) -> Option<&FlowRun> {
        self.flows.get(&worktree)
    }

    pub fn merge_confirmed(&mut self, worktree: WorktreeId) -> bool {
        let Some(run) = self.flows.get_mut(&worktree) else {
            return false;
        };
        let Some(MergedCleanup::Confirm { checkout, .. }) = &run.merged_cleanup else {
            return false;
        };
        run.merged_cleanup = Some(MergedCleanup::Remove(checkout.clone()));
        true
    }

    pub fn worktree_removed(&mut self, worktree: WorktreeId) -> bool {
        let Some(run) = self.flows.get_mut(&worktree) else {
            return false;
        };
        let Some(MergedCleanup::Remove(checkout)) = &run.merged_cleanup else {
            return false;
        };
        run.merged_cleanup = Some(MergedCleanup::DeleteBranch(checkout.clone()));
        true
    }

    pub fn branch_settled(&mut self, worktree: WorktreeId) -> bool {
        let Some(run) = self.flows.get_mut(&worktree) else {
            return false;
        };
        let Some(MergedCleanup::DeleteBranch(checkout)) = &run.merged_cleanup else {
            return false;
        };
        run.merged_cleanup = Some(MergedCleanup::CloseRow(checkout.location.folder.clone()));
        true
    }

    pub fn settle_merged_checkout(&mut self, worktree: WorktreeId) -> bool {
        self.flows
            .get_mut(&worktree)
            .is_some_and(|run| run.merged_cleanup.take().is_some())
    }

    #[must_use]
    pub fn remove(&mut self, worktree: WorktreeId) -> (Option<FlowRun>, Vec<FlowEffect>) {
        let removed = self.flows.remove(&worktree);
        let mut effects = Vec::new();
        if let Some(ref run) = removed {
            self.cleanup_removed_from_batch(worktree, &run.phase, &mut effects);
            if !matches!(run.phase, FlowPhase::Done(FlowDone::Merged)) {
                self.notify_aborted_dependency(worktree, "was removed", &mut effects);
            }
        }
        self.assert_turns();
        (removed, effects)
    }

    pub fn record_abandoned_batch_push(
        &mut self,
        worktree: WorktreeId,
        stack_head: GitOid,
    ) -> bool {
        let Some(run) = self.flows.get_mut(&worktree) else {
            return false;
        };
        if !run.is_active()
            || matches!(
                run.phase,
                FlowPhase::Queued { .. }
                    | FlowPhase::Landing(
                        LandState::WaitingBatchPr { .. } | LandState::MergingBatch { .. }
                    )
            )
        {
            return false;
        }
        run.batch_pushed_head = Some(stack_head);
        run.assert_invariants();
        true
    }

    fn batch_riders_of_phase(phase: &FlowPhase) -> Vec<WorktreeId> {
        match phase {
            FlowPhase::Landing(LandState::StackingBatch { riders, .. }) => {
                riders.iter().map(|member| member.worktree).collect()
            }
            FlowPhase::Landing(LandState::WaitingBatchPr { riders, .. }) => {
                riders.iter().map(|member| member.worktree).collect()
            }
            FlowPhase::Landing(LandState::MergingBatch { riders, .. }) => riders
                .as_slice()
                .iter()
                .map(|member| member.worktree)
                .collect(),
            _ => Vec::new(),
        }
    }

    fn release_rider(&mut self, rider_wt: WorktreeId, expected_leader: WorktreeId) {
        let Some(rider) = self.flows.get_mut(&rider_wt) else {
            return;
        };
        let FlowPhase::Landing(LandState::InBatch { leader, place }) = &rider.phase else {
            return;
        };
        if *leader != expected_leader {
            return;
        }
        let place = place.clone();
        rider.phase = FlowPhase::Landing(place.into_land_state());
        rider.assert_invariants();
    }

    fn release_batch_riders(&mut self, leader_wt: WorktreeId, rider_ids: &[WorktreeId]) {
        for &rider_wt in rider_ids {
            self.release_rider(rider_wt, leader_wt);
        }
    }

    fn cleanup_removed_from_batch(
        &mut self,
        worktree: WorktreeId,
        removed_phase: &FlowPhase,
        effects: &mut Vec<FlowEffect>,
    ) {
        let riders = Self::batch_riders_of_phase(removed_phase);
        if !riders.is_empty() {
            self.release_batch_riders(worktree, &riders);
        }
        if let Some(leader_wt) = removed_phase.batch_leader() {
            self.detach_rider_from_leader(worktree, leader_wt, effects);
        }
    }

    fn detach_rider_from_leader(
        &mut self,
        rider_wt: WorktreeId,
        leader_wt: WorktreeId,
        effects: &mut Vec<FlowEffect>,
    ) {
        let Some(leader) = self.flows.get_mut(&leader_wt) else {
            return;
        };
        match &mut leader.phase {
            FlowPhase::Landing(LandState::StackingBatch { turn, riders }) => {
                let before = riders.len();
                riders.retain(|member| member.worktree != rider_wt);
                if riders.len() == before {
                    return;
                }
                leader.network_wait = None;
                effects.retain(|effect| effect.worktree() != leader_wt);
                let turn = turn.clone();
                if riders.is_empty() {
                    Self::fallback_leader_to_solo(leader, turn, effects);
                } else {
                    let riders_clone = riders.clone();
                    let pr_url = turn.pr;
                    let replacing_head = leader.batch_pushed_head.clone();
                    effects.push(FlowEffect::StackBatch {
                        worktree: leader_wt,
                        pr_url,
                        riders: riders_clone,
                        replacing_head,
                    });
                }
                leader.assert_invariants();
            }
            FlowPhase::Landing(LandState::WaitingBatchPr { turn, riders, .. }) => {
                let before = riders.len();
                riders.retain(|member| member.worktree != rider_wt);
                if riders.len() == before {
                    return;
                }
                effects.retain(|effect| effect.worktree() != leader_wt);
                let turn = turn.clone();
                let remaining: Vec<WorktreeId> = riders.iter().map(|m| m.worktree).collect();
                self.restack_batch_riders(leader_wt, turn, &remaining, effects);
            }
            FlowPhase::Landing(LandState::MergingBatch { turn, riders, .. }) => {
                if riders.detach(rider_wt) {
                    if leader.network_wait.is_some() {
                        leader.network_wait = None;
                        let turn = turn.clone();
                        let remaining: Vec<WorktreeId> =
                            riders.as_slice().iter().map(|m| m.worktree).collect();
                        effects.retain(|effect| effect.worktree() != leader_wt);
                        self.restack_batch_riders(leader_wt, turn, &remaining, effects);
                    } else {
                        leader.assert_invariants();
                    }
                }
            }
            _ => {}
        }
    }

    fn restack_batch_riders(
        &mut self,
        leader_wt: WorktreeId,
        turn: TurnTicket,
        rider_ids: &[WorktreeId],
        effects: &mut Vec<FlowEffect>,
    ) {
        assert!(rider_ids.len() < LAND_BATCH_MAX);
        let remaining_members: Vec<BatchMember> = rider_ids
            .iter()
            .filter_map(|&id| {
                let run = self.flows.get(&id)?;
                if run.phase.batch_leader() != Some(leader_wt) {
                    return None;
                }
                Some(BatchMember {
                    worktree: id,
                    turn: run.phase.turn_ticket().cloned(),
                })
            })
            .collect();
        let leader = self
            .flows
            .get_mut(&leader_wt)
            .expect("batch leader exists when restacking");
        if remaining_members.is_empty() {
            Self::fallback_leader_to_solo(leader, turn, effects);
            leader.assert_invariants();
            return;
        }
        let pr_url = turn.pr.clone();
        let replacing_head = leader.batch_pushed_head.clone();
        leader.network_wait = None;
        leader.phase = FlowPhase::Landing(LandState::StackingBatch {
            turn,
            riders: remaining_members.clone(),
        });
        leader.assert_invariants();
        effects.push(FlowEffect::StackBatch {
            worktree: leader_wt,
            pr_url,
            riders: remaining_members,
            replacing_head,
        });
    }

    fn fallback_leader_to_solo(
        leader: &mut FlowRun,
        turn: TurnTicket,
        effects: &mut Vec<FlowEffect>,
    ) {
        leader.network_wait = None;
        let worktree = leader.worktree;
        if leader.policy.rebase_attempts_max == 0 {
            leader.phase = FlowPhase::Landing(LandState::Pushing {
                turn: PushTurn::Held(turn),
            });
            effects.push(leader.push_if_ahead());
            return;
        }
        if leader.rebase_attempts == 0 {
            leader.rebase_attempts = 1;
        }
        leader.phase = FlowPhase::Landing(LandState::Rebasing { turn });
        effects.push(FlowEffect::RunRebase { worktree });
    }

    fn collect_batch_riders(
        &self,
        leader_wt: WorktreeId,
        leader_pr: &PullPage,
    ) -> Vec<BatchMember> {
        let Some(leader) = self.flows.get(&leader_wt) else {
            return Vec::new();
        };
        if leader.mode != FlowMode::Unattended {
            return Vec::new();
        }
        let merge_method = leader.policy.merge_method;
        let mut candidates: Vec<((bool, u64, WorktreeId), BatchMember)> = Vec::new();
        for (&id, other) in &self.flows {
            if id == leader_wt
                || other.mode != FlowMode::Unattended
                || other.policy.merge_method != merge_method
            {
                continue;
            }
            match &other.phase {
                FlowPhase::Landing(LandState::WaitingPr {
                    turn: WaitTurn::InLine(ticket),
                    readiness: LineReadiness::Batchable,
                    ..
                }) => {
                    if !ticket.pr.same_repository(leader_pr)
                        || ticket.pr.number() == leader_pr.number()
                    {
                        continue;
                    }
                    candidates.push((
                        (false, ticket.since_secs, id),
                        BatchMember {
                            worktree: id,
                            turn: Some(ticket.clone()),
                        },
                    ));
                }
                FlowPhase::Landing(LandState::WaitingPush { order, place }) => {
                    if let Some(ticket) = place.ticket() {
                        if !ticket.pr.same_repository(leader_pr)
                            || ticket.pr.number() == leader_pr.number()
                        {
                            continue;
                        }
                    } else if !self.same_line_scope(leader_wt, Some(leader_pr), id, None) {
                        continue;
                    }
                    candidates.push((
                        place.line_key(*order, id),
                        BatchMember {
                            worktree: id,
                            turn: place.ticket().cloned(),
                        },
                    ));
                }
                _ => {}
            }
        }
        candidates.sort_by_key(|(key, _)| *key);
        let mut seen_prs = BTreeSet::new();
        seen_prs.insert(leader_pr.number());
        let mut riders = Vec::new();
        for (_, member) in candidates {
            if let Some(ticket) = &member.turn
                && !seen_prs.insert(ticket.pr.number())
            {
                continue;
            }
            riders.push(member);
            if riders.len() >= LAND_BATCH_MAX - 1 {
                break;
            }
        }
        assert!(riders.len() < LAND_BATCH_MAX);
        riders
    }

    fn start_batch(
        &mut self,
        leader_wt: WorktreeId,
        turn: TurnTicket,
        riders: Vec<BatchMember>,
        effects: &mut Vec<FlowEffect>,
    ) {
        assert!(!riders.is_empty(), "a batch has at least one rider");
        assert!(riders.len() < LAND_BATCH_MAX);
        for member in &riders {
            let rider = self
                .flows
                .get_mut(&member.worktree)
                .expect("every selected batch rider exists");
            let place = match &rider.phase {
                FlowPhase::Landing(LandState::WaitingPr {
                    expected_head,
                    pushed_at_secs,
                    settle_skipped,
                    turn: WaitTurn::InLine(ticket),
                    ..
                }) => BatchPlace::InLine {
                    expected_head: expected_head.clone(),
                    pushed_at_secs: *pushed_at_secs,
                    settle_skipped: *settle_skipped,
                    turn: ticket.clone(),
                },
                FlowPhase::Landing(LandState::WaitingPush { order, place }) => {
                    BatchPlace::WaitingPush {
                        order: *order,
                        place: place.clone(),
                    }
                }
                other => unreachable!("only InLine or WaitingPush joins a batch: {other:?}"),
            };
            rider.phase = FlowPhase::Landing(LandState::InBatch {
                leader: leader_wt,
                place,
            });
            rider.assert_invariants();
        }
        let leader = self.flows.get_mut(&leader_wt).expect("batch leader exists");
        leader.merge_race_repolls = 0;
        let pr_url = turn.pr.clone();
        let replacing_head = leader.batch_pushed_head.clone();
        leader.network_wait = None;
        leader.phase = FlowPhase::Landing(LandState::StackingBatch {
            turn,
            riders: riders.clone(),
        });
        leader.assert_invariants();
        effects.push(FlowEffect::StackBatch {
            worktree: leader_wt,
            pr_url,
            riders,
            replacing_head,
        });
    }

    fn try_batch_from_waiting_pr(
        &mut self,
        worktree: WorktreeId,
        snapshot: &PrSnapshot,
        now_secs: u64,
        turn_access: TurnAccess,
    ) -> Option<Vec<FlowEffect>> {
        let (held_already, ticket_since, can_attempt) = {
            let run = self.flows.get(&worktree)?;
            let FlowPhase::Landing(LandState::WaitingPr {
                expected_head,
                turn,
                ..
            }) = &run.phase
            else {
                return None;
            };
            if run.mode != FlowMode::Unattended
                || snapshot.state != PrState::Open
                || snapshot.head_oid != *expected_head
                || snapshot.mergeable != Mergeable::Mergeable
                || snapshot.merge_state != MergeStateStatus::Behind
            {
                return None;
            }
            let checks = snapshot.checks?;
            if checks.pending != 0 || checks.failed != 0 {
                return None;
            }
            let held_already = matches!(
                turn,
                WaitTurn::Held(ticket) if ticket.pr.same_repository(&snapshot.url)
            );
            if !(held_already || turn_access == TurnAccess::Free) {
                return None;
            }
            let since = turn
                .ticket()
                .filter(|ticket| ticket.pr.same_repository(&snapshot.url))
                .map_or(now_secs, |ticket| ticket.since_secs);
            let next_attempts = if held_already { run.rebase_attempts } else { 0 };
            let can_attempt = next_attempts < run.policy.rebase_attempts_max;
            (held_already, since, can_attempt)
        };
        if !can_attempt {
            return None;
        }
        let riders = self.collect_batch_riders(worktree, &snapshot.url);
        if riders.is_empty() {
            return None;
        }
        let ticket = TurnTicket {
            pr: snapshot.url.clone(),
            since_secs: ticket_since,
        };
        {
            let leader = self
                .flows
                .get_mut(&worktree)
                .expect("waiting PR leader exists");
            leader.last_pr_url = Some(snapshot.url.clone());
            if !held_already {
                leader.rebase_attempts = 0;
            }
            leader.rebase_attempts += 1;
            assert!(leader.rebase_attempts <= leader.policy.rebase_attempts_max);
        }
        let mut effects = Vec::new();
        self.start_batch(worktree, ticket, riders, &mut effects);
        Some(effects)
    }

    fn handle_waiting_push_snapshot(
        &mut self,
        worktree: WorktreeId,
        snapshot: &PrSnapshot,
        now_secs: u64,
        turn_access: TurnAccess,
    ) -> Vec<FlowEffect> {
        let mut effects = Vec::new();
        let (ticket, mode, conflicting, blocked_on_review, can_rebase) = {
            let run = self
                .flows
                .get_mut(&worktree)
                .expect("waiting push flow exists");
            if run.on_pr_ended_on_github(snapshot, &mut effects) {
                run.assert_invariants();
                return effects;
            }
            if run.local_checkout.is_none() && Self::known_pr(run).is_none() {
                run.local_checkout = Some(LandingCheckout {
                    location: snapshot.location.clone(),
                    head: snapshot.head_oid.clone(),
                });
            }
            let FlowPhase::Landing(LandState::WaitingPush { order, place }) = &run.phase else {
                unreachable!("handle_waiting_push_snapshot called only for WaitingPush");
            };
            let ticket_since = place
                .ticket()
                .filter(|ticket| ticket.pr.same_repository(&snapshot.url))
                .map(|ticket| ticket.since_secs)
                .or_else(|| place.since_secs())
                .unwrap_or(now_secs);
            let order = *order;
            let ticket = TurnTicket {
                pr: snapshot.url.clone(),
                since_secs: ticket_since,
            };
            run.last_pr_url = Some(snapshot.url.clone());
            run.phase = FlowPhase::Landing(LandState::WaitingPush {
                order,
                place: PushPlace::Placed(ticket.clone()),
            });
            if snapshot.state == PrState::Draft || snapshot.merge_state == MergeStateStatus::Draft {
                if run.opened_draft.as_ref() != Some(&snapshot.url) {
                    run.pause_land_wait(
                        PauseReason::PullRequestDraft,
                        "the pull request is still a draft".to_owned(),
                        &mut effects,
                    );
                    run.assert_invariants();
                    return effects;
                }
                if turn_access == TurnAccess::Free {
                    run.phase = FlowPhase::Landing(LandState::Pushing {
                        turn: PushTurn::Held(ticket),
                    });
                    effects.push(run.push_if_ahead());
                }
                run.assert_invariants();
                return effects;
            }
            if turn_access == TurnAccess::Taken {
                run.assert_invariants();
                return effects;
            }
            let conflicting = snapshot.mergeable == Mergeable::Conflicting
                || snapshot.merge_state == MergeStateStatus::Dirty;
            let blocked_on_review = matches!(
                snapshot.merge_state,
                MergeStateStatus::Blocked(Blocker::ReviewRequired | Blocker::ChangesRequested)
            );
            let can_rebase = run.policy.rebase_attempts_max > 0;
            (ticket, run.mode, conflicting, blocked_on_review, can_rebase)
        };
        if blocked_on_review {
            let run = self
                .flows
                .get_mut(&worktree)
                .expect("waiting push flow exists");
            run.phase = FlowPhase::Landing(LandState::Pushing {
                turn: PushTurn::Held(ticket),
            });
            effects.push(run.push_if_ahead());
            run.assert_invariants();
            return effects;
        }
        if mode == FlowMode::Unattended && !conflicting && can_rebase {
            let riders = self.collect_batch_riders(worktree, &ticket.pr);
            if !riders.is_empty() {
                let leader = self
                    .flows
                    .get_mut(&worktree)
                    .expect("waiting push leader exists");
                leader.rebase_attempts = 1;
                assert!(leader.rebase_attempts <= leader.policy.rebase_attempts_max);
                self.start_batch(worktree, ticket, riders, &mut effects);
                return effects;
            }
        }
        let run = self
            .flows
            .get_mut(&worktree)
            .expect("waiting push flow exists");
        if run.policy.rebase_attempts_max == 0 {
            run.phase = FlowPhase::Landing(LandState::Pushing {
                turn: PushTurn::Held(ticket),
            });
            effects.push(run.push_if_ahead());
        } else {
            run.rebase_attempts = 1;
            run.phase = FlowPhase::Landing(LandState::Rebasing { turn: ticket });
            effects.push(FlowEffect::RunRebase { worktree });
        }
        run.assert_invariants();
        effects
    }

    fn handle_batch_stacked(
        &mut self,
        worktree: WorktreeId,
        outcome: BatchStackOutcome,
        now_secs: u64,
    ) -> Vec<FlowEffect> {
        let mut effects = Vec::new();
        let (turn, expected_riders) = {
            let Some(run) = self.flows.get(&worktree) else {
                return effects;
            };
            let FlowPhase::Landing(LandState::StackingBatch { turn, riders }) = &run.phase else {
                return effects;
            };
            (turn.clone(), riders.clone())
        };
        let expected_ids: Vec<WorktreeId> = expected_riders.iter().map(|m| m.worktree).collect();
        match outcome {
            BatchStackOutcome::Stacked {
                stack_head,
                leader_checkout,
                included,
                excluded,
            } => {
                for rider_wt in excluded {
                    self.release_rider(rider_wt, worktree);
                }
                let mut valid_included = Vec::new();
                let mut seen_worktrees = BTreeSet::new();
                let mut seen_prs = BTreeSet::new();
                let mut contaminated = false;
                seen_prs.insert(turn.pr.number());
                for (member, checkout) in included {
                    let is_expected = expected_ids.contains(&member.worktree);
                    let in_batch = self
                        .flows
                        .get(&member.worktree)
                        .is_some_and(|run| run.phase.batch_leader() == Some(worktree));
                    if is_expected
                        && in_batch
                        && member.pr.same_repository(&turn.pr)
                        && seen_worktrees.insert(member.worktree)
                        && seen_prs.insert(member.pr.number())
                        && valid_included.len() < LAND_BATCH_MAX - 1
                    {
                        valid_included.push((member, checkout));
                    } else {
                        contaminated = true;
                    }
                }
                if contaminated {
                    let leader = self
                        .flows
                        .get_mut(&worktree)
                        .expect("batch leader exists after stacking");
                    leader.batch_pushed_head = Some(stack_head);
                    self.restack_batch_riders(worktree, turn, &expected_ids, &mut effects);
                    return effects;
                }
                let mut riders = Vec::with_capacity(valid_included.len());
                for (member, checkout) in valid_included {
                    if let Some(rider) = self.flows.get_mut(&member.worktree) {
                        rider.local_checkout = Some(checkout);
                        rider.last_pr_url = Some(member.pr.clone());
                        match &mut rider.phase {
                            FlowPhase::Landing(LandState::InBatch {
                                place: BatchPlace::InLine { turn, .. },
                                ..
                            }) => {
                                turn.pr = member.pr.clone();
                            }
                            FlowPhase::Landing(LandState::InBatch {
                                place: BatchPlace::WaitingPush { place, .. },
                                ..
                            }) => {
                                let since_secs = place.since_secs().unwrap_or(now_secs);
                                *place = PushPlace::Placed(TurnTicket {
                                    pr: member.pr.clone(),
                                    since_secs,
                                });
                            }
                            _ => {}
                        }
                        rider.assert_invariants();
                    }
                    riders.push(member);
                }
                for rider_wt in expected_ids {
                    if !seen_worktrees.contains(&rider_wt) {
                        self.release_rider(rider_wt, worktree);
                    }
                }
                assert!(riders.len() < LAND_BATCH_MAX);
                let leader = self
                    .flows
                    .get_mut(&worktree)
                    .expect("batch leader exists after stacking");
                leader.batch_pushed_head = Some(stack_head.clone());
                leader.local_checkout = Some(leader_checkout);
                if riders.is_empty() {
                    Self::fallback_leader_to_solo(leader, turn, &mut effects);
                    leader.assert_invariants();
                    return effects;
                }
                leader.network_wait = None;
                leader.merge_race_repolls = 0;
                leader.phase = FlowPhase::Landing(LandState::WaitingBatchPr {
                    expected_head: stack_head,
                    pushed_at_secs: now_secs,
                    settle_skipped: false,
                    unknown_streak: None,
                    turn,
                    riders,
                });
                leader.assert_invariants();
                effects.push(FlowEffect::PollPr { worktree });
            }
            BatchStackOutcome::LeaderConflict | BatchStackOutcome::SoloFallback => {
                self.release_batch_riders(worktree, &expected_ids);
                let leader = self
                    .flows
                    .get_mut(&worktree)
                    .expect("batch leader exists on solo fallback");
                Self::fallback_leader_to_solo(leader, turn, &mut effects);
                leader.assert_invariants();
            }
            BatchStackOutcome::Failed(why) => {
                if is_network_failure(&why) {
                    let leader = self
                        .flows
                        .get_mut(&worktree)
                        .expect("batch leader exists on stack failure");
                    let Some(exhausted) = leader.record_network_failure(&why, now_secs) else {
                        leader.assert_invariants();
                        return effects;
                    };
                    self.release_batch_riders(worktree, &expected_ids);
                    let leader = self
                        .flows
                        .get_mut(&worktree)
                        .expect("batch leader exists on stack failure");
                    let paused = PauseState::bare_restart(PauseReason::NetworkFailed, exhausted);
                    leader.pause(paused, &mut effects, true);
                    leader.assert_invariants();
                    return effects;
                }
                self.release_batch_riders(worktree, &expected_ids);
                let leader = self
                    .flows
                    .get_mut(&worktree)
                    .expect("batch leader exists on stack failure");
                let paused = PauseState::bare_restart(PauseReason::RebaseFailed, why);
                leader.pause(paused, &mut effects, true);
                leader.assert_invariants();
            }
        }
        effects
    }

    fn complete_batch_merged(
        &mut self,
        leader_wt: WorktreeId,
        leader_pr: &PullPage,
        riders: &[StackedMember],
        submitted_head: Option<GitOid>,
        effects: &mut Vec<FlowEffect>,
    ) {
        let submitted = submitted_head.map(|head| SubmittedMerge {
            pr: leader_pr.clone(),
            head,
        });
        let leader = self
            .flows
            .get_mut(&leader_wt)
            .expect("batch leader exists on merge");
        leader.last_pr_url = Some(leader_pr.clone());
        leader.merged(leader_pr.url().to_owned(), submitted.as_ref(), effects);
        leader.assert_invariants();
        for member in riders {
            if let Some(rider) = self.flows.get_mut(&member.worktree) {
                let detail = clamp_reason(&format!(
                    "{} (landed in batch via {})",
                    member.pr.url(),
                    leader_pr.number()
                ));
                rider.merged(detail, submitted.as_ref(), effects);
                rider.assert_invariants();
            }
        }
    }

    fn handle_batch_pr_snapshot(
        &mut self,
        worktree: WorktreeId,
        snapshot: PrSnapshot,
        now_secs: u64,
    ) -> Vec<FlowEffect> {
        let mut effects = Vec::new();
        let (expected_head, pushed_at_secs, settle_skipped, unknown_streak_stored, turn, riders) = {
            let run = self
                .flows
                .get(&worktree)
                .expect("batch PR wait leader exists");
            let FlowPhase::Landing(LandState::WaitingBatchPr {
                expected_head,
                pushed_at_secs,
                settle_skipped,
                unknown_streak,
                turn,
                riders,
            }) = &run.phase
            else {
                unreachable!("handle_batch_pr_snapshot called only for WaitingBatchPr");
            };
            (
                expected_head.clone(),
                *pushed_at_secs,
                *settle_skipped,
                *unknown_streak,
                turn.clone(),
                riders.clone(),
            )
        };
        let rider_ids: Vec<WorktreeId> = riders.iter().map(|m| m.worktree).collect();
        let waited_secs = now_secs.saturating_sub(pushed_at_secs);

        if !turn.pr.same_repository(&snapshot.url) || turn.pr.number() != snapshot.url.number() {
            self.release_batch_riders(worktree, &rider_ids);
            let leader = self.flows.get_mut(&worktree).expect("batch leader exists");
            leader.last_pr_url = Some(snapshot.url);
            leader.pause_land_wait(
                PauseReason::PullRequestHeadMismatch,
                "the batch leader's pull request changed while waiting on CI".to_owned(),
                &mut effects,
            );
            leader.assert_invariants();
            return effects;
        }
        if snapshot.state == PrState::Merged {
            if snapshot.head_oid == expected_head {
                self.complete_batch_merged(worktree, &snapshot.url, &riders, None, &mut effects);
            } else {
                self.release_batch_riders(worktree, &rider_ids);
                let leader = self.flows.get_mut(&worktree).expect("batch leader exists");
                leader.last_pr_url = Some(snapshot.url.clone());
                leader.batch_pushed_head = None;
                let ended = leader.on_pr_ended_on_github(&snapshot, &mut effects);
                assert!(ended, "a merged PR snapshot always ends the wait");
                leader.assert_invariants();
            }
            return effects;
        }
        if snapshot.state == PrState::Closed {
            self.release_batch_riders(worktree, &rider_ids);
            let leader = self.flows.get_mut(&worktree).expect("batch leader exists");
            leader.last_pr_url = Some(snapshot.url.clone());
            let ended = leader.on_pr_ended_on_github(&snapshot, &mut effects);
            assert!(ended, "a closed PR snapshot always ends the wait");
            leader.assert_invariants();
            return effects;
        }
        if snapshot.state == PrState::Draft || snapshot.merge_state == MergeStateStatus::Draft {
            self.release_batch_riders(worktree, &rider_ids);
            let leader = self.flows.get_mut(&worktree).expect("batch leader exists");
            leader.last_pr_url = Some(snapshot.url);
            leader.pause_land_wait(
                PauseReason::PullRequestDraft,
                "the pull request is still a draft".to_owned(),
                &mut effects,
            );
            leader.assert_invariants();
            return effects;
        }
        if snapshot.head_oid != expected_head {
            if waited_secs >= PR_INDEX_SECS_MAX {
                self.release_batch_riders(worktree, &rider_ids);
                let leader = self.flows.get_mut(&worktree).expect("batch leader exists");
                let detail = format!(
                    "GitHub still shows head {} after {waited_secs}s, not the batch {expected_head}",
                    snapshot.head_oid
                );
                leader.pause_land_wait(PauseReason::PullRequestHeadMismatch, detail, &mut effects);
                leader.assert_invariants();
            }
            return effects;
        }
        if snapshot.mergeable == Mergeable::Unknown
            || snapshot.merge_state == MergeStateStatus::Unknown
        {
            let (streak, timed_out_secs) = UnknownStreak::heard(unknown_streak_stored, now_secs);
            if let Some(unknown_secs) = timed_out_secs {
                self.release_batch_riders(worktree, &rider_ids);
                let leader = self.flows.get_mut(&worktree).expect("batch leader exists");
                let detail = format!(
                    "GitHub has not said whether the pull request can merge for {unknown_secs}s"
                );
                leader.pause_land_wait(PauseReason::PullRequestStateUnknown, detail, &mut effects);
                leader.assert_invariants();
            } else {
                let leader = self.flows.get_mut(&worktree).expect("batch leader exists");
                if let FlowPhase::Landing(LandState::WaitingBatchPr { unknown_streak, .. }) =
                    &mut leader.phase
                {
                    *unknown_streak = Some(streak);
                }
                leader.assert_invariants();
            }
            return effects;
        }
        {
            let leader = self.flows.get_mut(&worktree).expect("batch leader exists");
            if let FlowPhase::Landing(LandState::WaitingBatchPr { unknown_streak, .. }) =
                &mut leader.phase
            {
                *unknown_streak = None;
            }
        }
        let Some(checks) = snapshot.checks else {
            self.release_batch_riders(worktree, &rider_ids);
            let leader = self.flows.get_mut(&worktree).expect("batch leader exists");
            leader.pause_land_wait(
                PauseReason::ChecksFetchFailed,
                "GitHub returned a check rollup that could not be read".to_owned(),
                &mut effects,
            );
            leader.assert_invariants();
            return effects;
        };

        let conflicting = snapshot.mergeable == Mergeable::Conflicting
            || snapshot.merge_state == MergeStateStatus::Dirty;
        let needs_rebase = conflicting || snapshot.merge_state == MergeStateStatus::Behind;
        let checks_empty = checks.pending == 0 && checks.failed == 0 && checks.passed == 0;
        let policy = self
            .flows
            .get(&worktree)
            .expect("batch leader exists")
            .policy
            .clone();
        let in_settle_window =
            !settle_skipped && checks_empty && waited_secs < policy.ci_settle_secs;
        let wait_pending = checks.pending > 0 && (policy.wait_for_all_checks || checks.failed == 0);

        if needs_rebase {
            let exhausted = {
                let leader = self.flows.get(&worktree).expect("batch leader exists");
                leader.rebase_attempts >= leader.policy.rebase_attempts_max
            };
            if exhausted {
                self.release_batch_riders(worktree, &rider_ids);
                let leader = self.flows.get_mut(&worktree).expect("batch leader exists");
                let detail = format!(
                    "the batch still needs a rebase after {} attempts",
                    leader.policy.rebase_attempts_max
                );
                leader.pause_land_wait(PauseReason::RebaseAttemptsExhausted, detail, &mut effects);
                leader.assert_invariants();
                return effects;
            }
            let leader = self.flows.get_mut(&worktree).expect("batch leader exists");
            leader.rebase_attempts += 1;
            assert!(leader.rebase_attempts <= leader.policy.rebase_attempts_max);
            self.restack_batch_riders(worktree, turn, &rider_ids, &mut effects);
            return effects;
        }

        if in_settle_window {
            return effects;
        }
        if wait_pending {
            if waited_secs >= CHECKS_WAIT_SECS_MAX {
                self.release_batch_riders(worktree, &rider_ids);
                let leader = self.flows.get_mut(&worktree).expect("batch leader exists");
                let detail = format!(
                    "{} checks are still pending after {waited_secs}s",
                    checks.pending
                );
                leader.pause_land_wait(PauseReason::ChecksTimedOut, detail, &mut effects);
                leader.assert_invariants();
            }
            return effects;
        }

        if checks.failed > 0 {
            let total = 1 + riders.len();
            assert!(total >= 2, "a batch always carries at least two flows");
            let left_count = total / 2;
            assert!(left_count >= 1);
            assert!(left_count < total);
            let left_rider_count = left_count - 1;
            let (left_riders, right_riders) = riders.split_at(left_rider_count);
            let right_ids: Vec<WorktreeId> = right_riders.iter().map(|m| m.worktree).collect();
            self.release_batch_riders(worktree, &right_ids);
            let left_ids: Vec<WorktreeId> = left_riders.iter().map(|m| m.worktree).collect();
            self.restack_batch_riders(worktree, turn, &left_ids, &mut effects);
            return effects;
        }

        assert_eq!(checks.pending, 0);
        assert_eq!(checks.failed, 0);
        match snapshot.merge_state {
            MergeStateStatus::Blocked(Blocker::ReviewRequired) => {
                self.release_batch_riders(worktree, &rider_ids);
                let leader = self.flows.get_mut(&worktree).expect("batch leader exists");
                leader.pause_land_wait(
                    PauseReason::PullRequestBlocked,
                    "the pull request needs an approving review".to_owned(),
                    &mut effects,
                );
                leader.assert_invariants();
            }
            MergeStateStatus::Blocked(Blocker::ChangesRequested) => {
                self.release_batch_riders(worktree, &rider_ids);
                let leader = self.flows.get_mut(&worktree).expect("batch leader exists");
                leader.pause_land_wait(
                    PauseReason::PullRequestBlocked,
                    "a review requests changes on the pull request".to_owned(),
                    &mut effects,
                );
                leader.assert_invariants();
            }
            MergeStateStatus::Blocked(Blocker::Unsaid) => {
                if waited_secs >= PR_INDEX_SECS_MAX {
                    self.release_batch_riders(worktree, &rider_ids);
                    let leader = self.flows.get_mut(&worktree).expect("batch leader exists");
                    let detail = format!(
                        "GitHub still blocks the merge after {waited_secs}s with no check \
                         pending or failed, so a required check may not have reported"
                    );
                    leader.pause_land_wait(PauseReason::PullRequestBlocked, detail, &mut effects);
                    leader.assert_invariants();
                }
            }
            MergeStateStatus::Unstable => {
                self.release_batch_riders(worktree, &rider_ids);
                let leader = self.flows.get_mut(&worktree).expect("batch leader exists");
                leader.pause_land_wait(
                    PauseReason::PullRequestUnstable,
                    "GitHub calls the merge unstable, though no check failed".to_owned(),
                    &mut effects,
                );
                leader.assert_invariants();
            }
            MergeStateStatus::Clean | MergeStateStatus::HasHooks => {
                let leader = self.flows.get_mut(&worktree).expect("batch leader exists");
                let pr_url = turn.pr.clone();
                let merge_method = leader.policy.merge_method;
                leader.phase = FlowPhase::Landing(LandState::MergingBatch {
                    expected_head: expected_head.clone(),
                    turn,
                    riders: BatchMergeRiders::Intact(riders.clone()),
                });
                leader.assert_invariants();
                effects.push(FlowEffect::MergeBatch {
                    worktree,
                    pr_url,
                    merge_method,
                    expected_head,
                    riders,
                });
            }
            MergeStateStatus::Draft
            | MergeStateStatus::Unknown
            | MergeStateStatus::Dirty
            | MergeStateStatus::Behind => {
                unreachable!("merge state already handled earlier in handle_batch_pr_snapshot");
            }
        }
        effects
    }

    fn handle_batch_merge_finished(
        &mut self,
        worktree: WorktreeId,
        outcome: MergeOutcome,
        now_secs: u64,
    ) -> Vec<FlowEffect> {
        let mut effects = Vec::new();
        let (expected_head, turn, riders) = {
            let run = self
                .flows
                .get(&worktree)
                .expect("merging batch leader exists");
            let FlowPhase::Landing(LandState::MergingBatch {
                expected_head,
                turn,
                riders,
            }) = &run.phase
            else {
                unreachable!("handle_batch_merge_finished called only for MergingBatch");
            };
            (expected_head.clone(), turn.clone(), riders.clone())
        };
        let rider_ids: Vec<WorktreeId> = riders.as_slice().iter().map(|m| m.worktree).collect();
        match outcome {
            MergeOutcome::Merged => {
                self.complete_batch_merged(
                    worktree,
                    &turn.pr,
                    riders.as_slice(),
                    Some(expected_head),
                    &mut effects,
                );
            }
            MergeOutcome::BaseUpdatedRace => match riders {
                BatchMergeRiders::Intact(riders) => {
                    let can_repoll = {
                        let leader = self.flows.get(&worktree).expect("batch leader exists");
                        leader.merge_race_repolls < MERGE_RACE_REPOLL_MAX
                    };
                    if can_repoll {
                        let leader = self.flows.get_mut(&worktree).expect("batch leader exists");
                        leader.network_wait = None;
                        leader.merge_race_repolls += 1;
                        assert!(leader.merge_race_repolls <= MERGE_RACE_REPOLL_MAX);
                        leader.phase = FlowPhase::Landing(LandState::WaitingBatchPr {
                            expected_head,
                            pushed_at_secs: now_secs,
                            settle_skipped: true,
                            unknown_streak: None,
                            turn,
                            riders,
                        });
                        leader.assert_invariants();
                        effects.push(FlowEffect::PollPr { worktree });
                    } else {
                        self.release_batch_riders(worktree, &rider_ids);
                        let leader = self.flows.get_mut(&worktree).expect("batch leader exists");
                        let detail = "the base branch moved during each merge attempt".to_owned();
                        let paused = PauseState::bare_restart(PauseReason::MergeFailed, detail);
                        leader.pause(paused, &mut effects, true);
                        leader.assert_invariants();
                    }
                }
                BatchMergeRiders::Detached { remaining } => {
                    let remaining_ids: Vec<WorktreeId> =
                        remaining.iter().map(|member| member.worktree).collect();
                    self.restack_batch_riders(worktree, turn, &remaining_ids, &mut effects);
                }
            },
            MergeOutcome::Failed(why) => {
                if is_network_failure(&why) {
                    let can_wait = matches!(riders, BatchMergeRiders::Intact(_));
                    if can_wait {
                        let leader = self.flows.get_mut(&worktree).expect("batch leader exists");
                        let Some(exhausted) = leader.record_network_failure(&why, now_secs) else {
                            leader.assert_invariants();
                            return effects;
                        };
                        self.release_batch_riders(worktree, &rider_ids);
                        let leader = self.flows.get_mut(&worktree).expect("batch leader exists");
                        let paused =
                            PauseState::bare_restart(PauseReason::NetworkFailed, exhausted);
                        leader.pause(paused, &mut effects, true);
                        leader.assert_invariants();
                        return effects;
                    }
                    let remaining_ids: Vec<WorktreeId> = riders
                        .as_slice()
                        .iter()
                        .map(|member| member.worktree)
                        .collect();
                    self.restack_batch_riders(worktree, turn, &remaining_ids, &mut effects);
                    return effects;
                }
                self.release_batch_riders(worktree, &rider_ids);
                let leader = self.flows.get_mut(&worktree).expect("batch leader exists");
                let paused = PauseState::bare_restart(PauseReason::MergeFailed, why);
                leader.pause(paused, &mut effects, true);
                leader.assert_invariants();
            }
        }
        effects
    }

    pub fn late_view_opened(
        &mut self,
        worktree: WorktreeId,
        view: ViewId,
        view_name: &str,
    ) -> LateView {
        let Some(run) = self.flows.get_mut(&worktree) else {
            return LateView::Unheld;
        };
        run.late_view_opened(view, view_name)
    }

    pub fn revert_dismiss_notice(&mut self, worktree: WorktreeId) {
        if let Some(run) = self.flows.get_mut(&worktree) {
            run.revert_dismiss_notice();
        }
    }

    pub fn handle(
        &mut self,
        worktree: WorktreeId,
        event: FlowEvent,
        now_secs: u64,
    ) -> Vec<FlowEffect> {
        let Some(phase_before) = self.flows.get(&worktree).map(|run| run.phase.clone()) else {
            return Vec::new();
        };
        let merged_before = self.merged_worktrees();
        if let FlowEvent::BatchStacked {
            outcome,
            now_secs: stacked_at,
        } = event
        {
            let mut effects = self.handle_batch_stacked(worktree, outcome, stacked_at);
            if let Some(run) = self.flows.get_mut(&worktree) {
                run.mark_repeated(now_secs, &mut effects);
            }
            self.notify_newly_merged(&merged_before, now_secs, &mut effects);
            assert!(self.flows.len() <= FLOWS_MAX);
            self.assert_turns();
            return effects;
        }
        if matches!(
            phase_before,
            FlowPhase::Landing(LandState::WaitingBatchPr { .. })
        ) && let FlowEvent::PrSnapshot {
            snapshot,
            now_secs: snap_at,
        } = event
        {
            let mut effects = self.handle_batch_pr_snapshot(worktree, snapshot, snap_at);
            if let Some(run) = self.flows.get_mut(&worktree) {
                run.mark_repeated(now_secs, &mut effects);
            }
            self.notify_newly_merged(&merged_before, now_secs, &mut effects);
            assert!(self.flows.len() <= FLOWS_MAX);
            self.assert_turns();
            return effects;
        }
        if matches!(
            phase_before,
            FlowPhase::Landing(LandState::MergingBatch { .. })
        ) && let FlowEvent::MergeFinished {
            outcome,
            now_secs: merged_at,
        } = event
        {
            let mut effects = self.handle_batch_merge_finished(worktree, outcome, merged_at);
            if let Some(run) = self.flows.get_mut(&worktree) {
                run.mark_repeated(now_secs, &mut effects);
            }
            self.notify_newly_merged(&merged_before, now_secs, &mut effects);
            assert!(self.flows.len() <= FLOWS_MAX);
            self.assert_turns();
            return effects;
        }
        if matches!(
            phase_before,
            FlowPhase::Landing(LandState::WaitingPush { .. })
        ) && let FlowEvent::PrSnapshot {
            snapshot,
            now_secs: snap_at,
        } = event
        {
            let turn_access = self.turn_free_for(worktree, &snapshot.url, snap_at);
            let mut effects =
                self.handle_waiting_push_snapshot(worktree, &snapshot, snap_at, turn_access);
            if let Some(run) = self.flows.get_mut(&worktree) {
                run.mark_repeated(now_secs, &mut effects);
            }
            self.notify_newly_merged(&merged_before, now_secs, &mut effects);
            assert!(self.flows.len() <= FLOWS_MAX);
            self.assert_turns();
            return effects;
        }

        if let FlowEvent::LandAfterChecked { pr, state } = &event {
            if !self
                .watched_land_after_pr(worktree)
                .is_some_and(|watched| same_pull(&watched, pr))
            {
                return Vec::new();
            }
            if *state == PrState::Merged && self.room_for(worktree).is_err() {
                if let Some(run) = self.flows.get_mut(&worktree) {
                    run.wait_for_slot_after_merge();
                }
                assert!(self.flows.len() <= FLOWS_MAX);
                self.assert_turns();
                return Vec::new();
            }
        }
        if let FlowEvent::LandAfterMissing { pr } = &event
            && !self
                .watched_land_after_pr(worktree)
                .is_some_and(|watched| same_pull(&watched, pr))
        {
            return Vec::new();
        }

        let turn_access = match &event {
            FlowEvent::PrSnapshot { snapshot, now_secs } => {
                if self.resume_waits_for_room(worktree, snapshot) {
                    return Vec::new();
                }
                self.turn_free_for(worktree, &snapshot.url, *now_secs)
            }
            _ => TurnAccess::Free,
        };
        if let FlowEvent::PrSnapshot {
            snapshot,
            now_secs: snap_at,
        } = &event
            && let Some(mut effects) =
                self.try_batch_from_waiting_pr(worktree, snapshot, *snap_at, turn_access)
        {
            if let Some(run) = self.flows.get_mut(&worktree) {
                run.mark_repeated(now_secs, &mut effects);
            }
            self.notify_newly_merged(&merged_before, now_secs, &mut effects);
            assert!(self.flows.len() <= FLOWS_MAX);
            self.assert_turns();
            return effects;
        }

        let prior_riders = Self::batch_riders_of_phase(&phase_before);
        let prior_leader = phase_before.batch_leader();
        let mut effects = {
            let Some(run) = self.flows.get_mut(&worktree) else {
                return Vec::new();
            };
            let mut effects = run.handle_in_line(event, now_secs, turn_access);
            run.mark_repeated(now_secs, &mut effects);
            effects
        };
        if !matches!(phase_before, FlowPhase::HeldLand { .. })
            && self.flows.get(&worktree).is_some_and(FlowRun::is_held)
        {
            self.emit_worktree_land_after_check(worktree, &mut effects);
        }
        if !prior_riders.is_empty()
            && self
                .flows
                .get(&worktree)
                .is_none_or(|run| Self::batch_riders_of_phase(&run.phase).is_empty())
        {
            self.release_batch_riders(worktree, &prior_riders);
        }
        if let Some(leader_wt) = prior_leader
            && self
                .flows
                .get(&worktree)
                .is_none_or(|run| run.phase.batch_leader() != Some(leader_wt))
        {
            self.detach_rider_from_leader(worktree, leader_wt, &mut effects);
        }
        self.defer_push_if_turn_taken(worktree, Some(now_secs), &mut effects);
        self.notify_newly_merged(&merged_before, now_secs, &mut effects);
        assert!(self.flows.len() <= FLOWS_MAX);
        self.assert_turns();
        effects
    }

    pub fn set_step_limits(
        &mut self,
        worktree: WorktreeId,
        update: StepLimitsUpdate,
    ) -> Result<StepLimits, String> {
        let Some(run) = self.flows.get_mut(&worktree) else {
            return Err("worktree has no active flow".to_owned());
        };
        run.set_step_limits(update)
    }

    pub fn set_land_hold(
        &mut self,
        worktree: WorktreeId,
        hold: Option<LandHold>,
    ) -> Result<LandHoldChange, String> {
        if !self.flows.contains_key(&worktree) {
            return Err("worktree has no active flow".to_owned());
        }
        let hold = self.resolve_land_hold(worktree, hold)?;
        let run = self
            .flows
            .get_mut(&worktree)
            .expect("checked flow exists above");
        let mut change = run.set_land_hold(hold)?;
        if let LandHoldChange::Kept(effects) = &mut change {
            self.emit_worktree_land_after_check(worktree, effects);
        }
        self.assert_turns();
        Ok(change)
    }

    pub fn report_step(
        &mut self,
        worktree: WorktreeId,
        why: StepSaid,
    ) -> Result<ReportedStep, String> {
        let Some(run) = self.flows.get_mut(&worktree) else {
            return Err("worktree has no active flow".to_owned());
        };
        run.report_step(why)
    }

    pub fn revert_report_step(&mut self, worktree: WorktreeId) {
        let run = self
            .flows
            .get_mut(&worktree)
            .expect("a flow whose step report is being reverted is active");
        run.revert_report_step();
    }

    pub fn switch_harness(
        &mut self,
        worktree: WorktreeId,
        to: FlowHarness,
        then: FlowControl,
        now_secs: u64,
    ) -> Result<SwitchedHarness, String> {
        assert!(
            matches!(then, FlowControl::Resume | FlowControl::RetryStep),
            "a harness switch goes with a resume or a retry"
        );
        let Some(run) = self.flows.get_mut(&worktree) else {
            return Err("worktree has no active flow".to_owned());
        };
        let before = run.clone();
        let switch = run.switch_harness(to)?;
        if !matches!(run.phase, FlowPhase::Paused(_)) {
            return Ok(SwitchedHarness {
                switch,
                controlled: false,
                effects: Vec::new(),
            });
        }
        match self.control(worktree, then, now_secs) {
            Ok(effects) => Ok(SwitchedHarness {
                switch,
                controlled: true,
                effects,
            }),
            Err(why) => {
                self.flows.insert(worktree, before);
                Err(why)
            }
        }
    }

    pub fn control(
        &mut self,
        worktree: WorktreeId,
        control: FlowControl,
        now_secs: u64,
    ) -> Result<Vec<FlowEffect>, String> {
        let (was_held, rebase_pr, prior_riders, prior_leader) = {
            let Some(run) = self.flows.get(&worktree) else {
                return Err("worktree has no active flow".to_owned());
            };
            run.available(control)?;
            if !matches!(
                control,
                FlowControl::Abort | FlowControl::Pause | FlowControl::DismissNotice
            ) && matches!(run.phase, FlowPhase::Paused(_) | FlowPhase::HeldLand { .. })
                && !run.holds_slot()
            {
                self.room_for(worktree)?;
            }
            let rebase_pr = match &run.phase {
                FlowPhase::Paused(paused)
                    if matches!(control, FlowControl::Resume | FlowControl::AutoRest)
                        && paused.is_rebase_resume() =>
                {
                    Some(
                        run.last_pr_url
                            .clone()
                            .expect("a rebase pause knows its pull request"),
                    )
                }
                _ => None,
            };
            (
                run.is_held(),
                rebase_pr,
                Self::batch_riders_of_phase(&run.phase),
                run.phase.batch_leader(),
            )
        };
        let turn_access = match rebase_pr {
            Some(pr) => self.turn_free_for(worktree, &pr, now_secs),
            None => TurnAccess::Free,
        };
        let mut effects = {
            let Some(run) = self.flows.get_mut(&worktree) else {
                return Err("worktree has no active flow".to_owned());
            };
            run.control_at(control, now_secs, turn_access)?
        };
        if control == FlowControl::Abort {
            let removed = self.flows.remove(&worktree);
            if removed
                .as_ref()
                .is_some_and(|run| !matches!(run.phase, FlowPhase::Done(FlowDone::Merged)))
            {
                self.notify_aborted_dependency(worktree, "was aborted", &mut effects);
            }
        }
        if !prior_riders.is_empty()
            && self
                .flows
                .get(&worktree)
                .is_none_or(|run| Self::batch_riders_of_phase(&run.phase).is_empty())
        {
            self.release_batch_riders(worktree, &prior_riders);
        }
        if let Some(leader_wt) = prior_leader
            && self
                .flows
                .get(&worktree)
                .is_none_or(|run| run.phase.batch_leader() != Some(leader_wt))
        {
            self.detach_rider_from_leader(worktree, leader_wt, &mut effects);
        }
        if control != FlowControl::Abort {
            if !was_held && self.flows.get(&worktree).is_some_and(FlowRun::is_held) {
                self.emit_worktree_land_after_check(worktree, &mut effects);
            }
            self.defer_push_if_turn_taken(worktree, Some(now_secs), &mut effects);
        }
        if control == FlowControl::DismissNotice {
            assert!(
                effects.is_empty(),
                "DismissNotice emits no effects on paused or held flows"
            );
        }
        assert!(self.flows.len() <= FLOWS_MAX);
        self.assert_turns();
        Ok(effects)
    }

    #[must_use]
    pub fn network_retry_effect(&self, worktree: WorktreeId, now_secs: u64) -> Option<FlowEffect> {
        self.flows.get(&worktree)?.network_retry_effect(now_secs)
    }

    pub fn on_daemon_restarted(&mut self) -> Vec<FlowEffect> {
        self.on_daemon_restarted_detailed().effects
    }

    pub fn on_daemon_restarted_detailed(&mut self) -> DaemonRestartOutcome {
        assert!(self.flows.len() <= FLOWS_MAX);
        let waiting_batch_leaders: BTreeSet<WorktreeId> = self
            .flows
            .iter()
            .filter_map(|(&id, run)| {
                (run.is_waiting_for_network()
                    && !Self::batch_riders_of_phase(&run.phase).is_empty())
                .then_some(id)
            })
            .collect();
        let mut effects = Vec::new();
        let mut to_resume = Vec::new();
        let mut limit_reached = Vec::new();
        let mut interrupted = Vec::new();
        let mut changed = false;
        for (&id, run) in &mut self.flows {
            if let Some(leader) = run.phase.batch_leader()
                && waiting_batch_leaders.contains(&leader)
            {
                continue;
            }
            let was_paused_for_restart = run.paused_for_daemon_restart();
            let was_limit_reached = run.paused_for_daemon_restart_limit();
            let before = run.phase.clone();
            effects.extend(run.handle(FlowEvent::DaemonRestarted));
            if run.phase != before {
                changed = true;
                interrupted.push(id);
            }
            if run.paused_for_daemon_restart() {
                to_resume.push(id);
            } else if !was_limit_reached && run.paused_for_daemon_restart_limit() {
                limit_reached.push(id);
            } else if was_paused_for_restart {
                unreachable!("a flow already paused for daemon restart stays paused for it");
            }
        }
        self.assert_turns();
        assert!(to_resume.len() <= FLOWS_MAX);
        assert!(limit_reached.len() <= FLOWS_MAX);
        assert!(interrupted.len() <= FLOWS_MAX);
        DaemonRestartOutcome {
            effects,
            to_resume,
            limit_reached,
            interrupted,
            changed,
        }
    }

    pub fn on_mux_replaced(&mut self, lost_views: &BTreeSet<ViewId>) -> DaemonRestartOutcome {
        assert!(self.flows.len() <= FLOWS_MAX);
        if lost_views.is_empty() {
            return DaemonRestartOutcome::default();
        }
        let mut effects = Vec::new();
        let mut to_resume = Vec::new();
        let mut limit_reached = Vec::new();
        let mut interrupted = Vec::new();
        let mut changed = false;
        for (&id, run) in &mut self.flows {
            let Some(view) = run.running_unattended_view() else {
                continue;
            };
            if !lost_views.contains(&view) {
                continue;
            }
            let was_limit_reached = run.paused_for_daemon_restart_limit();
            let before = run.phase.clone();
            effects.extend(run.handle(FlowEvent::DaemonRestarted));
            if run.phase != before {
                changed = true;
                interrupted.push(id);
            }
            if run.paused_for_daemon_restart() {
                to_resume.push(id);
            } else if !was_limit_reached && run.paused_for_daemon_restart_limit() {
                limit_reached.push(id);
            }
        }
        self.assert_turns();
        assert!(to_resume.len() <= FLOWS_MAX);
        assert!(limit_reached.len() <= FLOWS_MAX);
        assert!(interrupted.len() <= FLOWS_MAX);
        DaemonRestartOutcome {
            effects,
            to_resume,
            limit_reached,
            interrupted,
            changed,
        }
    }

    pub fn retain_worktrees(&mut self, keep: impl Fn(WorktreeId) -> bool) -> Vec<FlowEffect> {
        let removed: Vec<(WorktreeId, FlowPhase)> = self
            .flows
            .iter()
            .filter(|&(&id, run)| !keep(id) && !run.recovers_missing_worktree())
            .map(|(&id, run)| (id, run.phase.clone()))
            .collect();
        self.flows
            .retain(|&id, run| keep(id) || run.recovers_missing_worktree());
        let mut effects = Vec::new();
        for (id, phase) in removed {
            self.cleanup_removed_from_batch(id, &phase, &mut effects);
            if !matches!(phase, FlowPhase::Done(FlowDone::Merged)) {
                self.notify_aborted_dependency(id, "was removed", &mut effects);
            }
        }
        assert!(self.flows.len() <= FLOWS_MAX);
        self.assert_turns();
        effects
    }

    pub fn iter(&self) -> impl Iterator<Item = (WorktreeId, &FlowRun)> {
        self.flows.iter().map(|(&id, run)| (id, run))
    }

    #[must_use]
    pub fn summaries(&self) -> BTreeMap<WorktreeId, FlowSummary> {
        assert!(self.flows.len() <= FLOWS_MAX);
        self.flows
            .iter()
            .map(|(&id, run)| (id, self.summary_for(id, run)))
            .collect()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.flows.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.flows.is_empty()
    }
}

fn validate_onto(onto: &str) -> Result<(), String> {
    if onto.trim().is_empty() {
        return Err("a rebase names an empty onto ref".to_owned());
    }
    Ok(())
}

fn rebase_view_name(attempt: u32) -> FlowLabel {
    assert!(attempt >= 1, "a rebase view counts from its first attempt");
    FlowLabel::parse("step name", &format!("rebase {attempt}"))
        .expect("rebase view name is a valid label")
}

fn fix_checks_view_name(attempt: u32) -> FlowLabel {
    assert!(attempt >= 1, "a CI fix view counts from its first attempt");
    FlowLabel::parse("step name", &format!("fix-checks {attempt}"))
        .expect("fix-checks view name is a valid label")
}

fn names_an_agent_quota(detail: &str) -> bool {
    let lowered = detail.to_ascii_lowercase().replace(DISK_QUOTA_SAID, "");
    AGENT_QUOTA_SAID.iter().any(|said| lowered.contains(said))
}

fn lacks_workflow_scope(detail: &str) -> bool {
    detail.contains("without `workflow` scope") || detail.contains("without workflow scope")
}

fn clamp_reason(detail: &str) -> String {
    clamp_bytes(detail, REASON_BYTES_MAX)
}

fn clamp_bytes(detail: &str, max: usize) -> String {
    assert!(
        max > ELLIPSIS.len(),
        "a clamp leaves room past its ellipsis"
    );
    let trimmed = detail.trim();
    if trimmed.len() <= max {
        return trimmed.to_owned();
    }
    let end = trimmed.floor_char_boundary(max - ELLIPSIS.len());
    assert!(trimmed.is_char_boundary(end));
    let clamped = format!("{}{ELLIPSIS}", &trimmed[..end]);
    assert!(clamped.len() <= max);
    clamped
}

pub mod overnight_issue {
    use lune_protocol::github::GitHubIssuePage;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(issue: &GitHubIssuePage, s: S) -> Result<S::Ok, S::Error> {
        assert!(issue.is_on_github());
        s.serialize_str(issue.url())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<GitHubIssuePage, D::Error> {
        let url = String::deserialize(d)?;
        let issue = GitHubIssuePage::parse(&url).map_err(serde::de::Error::custom)?;
        if !issue.is_on_github() {
            return Err(serde::de::Error::custom(
                "overnight orders require a github.com issue",
            ));
        }
        Ok(GitHubIssuePage::on_github(
            issue.repository().clone(),
            issue.number(),
        ))
    }
}

pub mod checkout_folder {
    use serde::{Deserialize, Deserializer, Serializer};

    use crate::projects::Dir;

    pub fn serialize<S: Serializer>(folder: &Dir, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(folder.as_str())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Dir, D::Error> {
        Dir::parse(&String::deserialize(d)?).map_err(serde::de::Error::custom)
    }
}

mod pull_page {
    use lune_protocol::github::PullPage;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(page: &PullPage, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(page.url())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<PullPage, D::Error> {
        let raw = String::deserialize(d)?;
        PullPage::parse(&raw).map_err(serde::de::Error::custom)
    }
}

mod opt_pull_page {
    use lune_protocol::github::PullPage;
    use serde::{Deserialize, Deserializer, Serializer};

    #[expect(
        clippy::ref_option,
        reason = "serde with requires passing the field by reference"
    )]
    pub fn serialize<S: Serializer>(page: &Option<PullPage>, s: S) -> Result<S::Ok, S::Error> {
        match page {
            Some(page) => s.serialize_some(page.url()),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<PullPage>, D::Error> {
        let raw = Option::<String>::deserialize(d)?;
        raw.map(|raw| PullPage::parse(&raw).map_err(serde::de::Error::custom))
            .transpose()
    }
}

pub mod worktree_id {
    use serde::{Deserialize, Deserializer, Serializer};

    use crate::projects::WorktreeId;

    pub fn serialize<S: Serializer>(id: &WorktreeId, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_u64(id.get())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<WorktreeId, D::Error> {
        let raw = u64::deserialize(d)?;
        WorktreeId::of(raw).ok_or_else(|| serde::de::Error::custom("worktree id must be non-zero"))
    }
}

mod view_id {
    use serde::{Deserialize, Deserializer, Serializer};

    use crate::projects::ViewId;

    #[expect(
        clippy::trivially_copy_pass_by_ref,
        reason = "serde with requires passing the field by reference"
    )]
    pub fn serialize<S: Serializer>(id: &ViewId, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_u64(id.get())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<ViewId, D::Error> {
        let raw = u64::deserialize(d)?;
        ViewId::of(raw).ok_or_else(|| serde::de::Error::custom("view id must be non-zero"))
    }
}

mod opt_view_id {
    use serde::{Deserialize, Deserializer, Serializer};

    use crate::projects::ViewId;

    #[expect(
        clippy::ref_option,
        clippy::trivially_copy_pass_by_ref,
        reason = "serde with requires passing the field by reference"
    )]
    pub fn serialize<S: Serializer>(id: &Option<ViewId>, s: S) -> Result<S::Ok, S::Error> {
        match id {
            Some(id) => s.serialize_some(&id.get()),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<ViewId>, D::Error> {
        let raw = Option::<u64>::deserialize(d)?;
        match raw {
            Some(v) => ViewId::of(v)
                .map(Some)
                .ok_or_else(|| serde::de::Error::custom("view id must be non-zero")),
            None => Ok(None),
        }
    }
}

mod harness_serde {
    use serde::{Deserialize, Deserializer, Serializer};

    use crate::agent::{FlowHarness, Harness};

    #[expect(
        clippy::trivially_copy_pass_by_ref,
        reason = "serde with requires passing the field by reference"
    )]
    pub fn serialize<S: Serializer>(harness: &FlowHarness, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(harness.program())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<FlowHarness, D::Error> {
        let raw = String::deserialize(d)?;
        let harness = Harness::from_program(&raw)
            .ok_or_else(|| serde::de::Error::custom(format!("unknown harness {raw:?}")))?;
        FlowHarness::of(harness).map_err(serde::de::Error::custom)
    }
}

mod opt_harness_serde {
    use serde::{Deserialize, Deserializer, Serializer};

    use crate::agent::{FlowHarness, Harness};

    #[expect(
        clippy::ref_option,
        clippy::trivially_copy_pass_by_ref,
        reason = "serde with requires passing the field by reference"
    )]
    pub fn serialize<S: Serializer>(
        harness: &Option<FlowHarness>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        match harness {
            Some(harness) => s.serialize_some(harness.program()),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<FlowHarness>, D::Error> {
        let Some(raw) = Option::<String>::deserialize(d)? else {
            return Ok(None);
        };
        let harness = Harness::from_program(&raw)
            .ok_or_else(|| serde::de::Error::custom(format!("unknown harness {raw:?}")))?;
        FlowHarness::of(harness)
            .map(Some)
            .map_err(serde::de::Error::custom)
    }
}

mod flow_map_serde {
    use std::collections::BTreeMap;

    use serde::{Serialize as _, Serializer};

    use super::FlowRun;
    use crate::projects::WorktreeId;

    pub fn serialize<S: Serializer>(
        flows: &BTreeMap<WorktreeId, FlowRun>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        let list: Vec<&FlowRun> = flows.values().collect();
        list.serialize(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wt(id: u64) -> WorktreeId {
        WorktreeId::of(id).unwrap()
    }

    fn view(id: u64) -> ViewId {
        ViewId::of(id).unwrap()
    }

    fn stacked(id: u64, pr: PullPage) -> (StackedMember, LandingCheckout) {
        (
            StackedMember {
                worktree: wt(id),
                pr,
            },
            checkout(id),
        )
    }

    fn checkout(id: u64) -> LandingCheckout {
        LandingCheckout {
            location: location(&format!("feature-{id}")),
            head: oid(char::from(b'a' + (id % 6) as u8)),
        }
    }

    fn location(branch: &str) -> CheckoutLocation {
        CheckoutLocation {
            folder: Dir::parse(&format!("/repo/{branch}")).unwrap(),
            common_dir: OsDir::parse("/repo/.git").unwrap(),
            branch: ShortBranch::parse(branch).unwrap(),
        }
    }

    fn pushed(head: GitOid) -> LandingCheckout {
        LandingCheckout {
            location: location("feature"),
            head,
        }
    }

    fn oid(digit: char) -> GitOid {
        GitOid::parse(&digit.to_string().repeat(40)).unwrap()
    }

    fn page() -> PullPage {
        PullPage::parse("https://github.com/owner/repo/pull/42").unwrap()
    }

    fn session(id: &str) -> SessionId {
        SessionId::parse(id).unwrap()
    }

    fn pr(
        head: char,
        state: PrState,
        mergeable: Mergeable,
        merge_state: MergeStateStatus,
        pending: u32,
        failed: u32,
        passed: u32,
    ) -> PrSnapshot {
        PrSnapshot {
            location: location("feature"),
            url: page(),
            state,
            head_oid: oid(head),
            base_name: "main".to_owned(),
            mergeable,
            merge_state,
            checks: Some(Checks {
                pending,
                failed,
                passed,
            }),
        }
    }

    fn single_review_skill(name: &str) -> ReviewSkills {
        ReviewSkills::single(SkillName::parse(name).unwrap())
    }

    fn three_review_spec() -> FlowSpec {
        FlowSpec {
            effort_override: None,
            name: "three-review".to_owned(),
            stages: vec![
                StageSpec {
                    effort: None,
                    label: "implement".to_owned(),
                    kind: StageKind::Implement,
                },
                StageSpec {
                    effort: None,
                    label: "tigerstyle".to_owned(),
                    kind: StageKind::ReviewSkill(single_review_skill("tigerstyle")),
                },
                StageSpec {
                    effort: None,
                    label: "illegal-states".to_owned(),
                    kind: StageKind::ReviewSkill(single_review_skill(
                        "make-illegal-states-unrepresentable",
                    )),
                },
                StageSpec {
                    effort: None,
                    label: "thermo-nuclear".to_owned(),
                    kind: StageKind::ReviewSkill(single_review_skill("thermo-nuclear-review")),
                },
                StageSpec {
                    effort: None,
                    label: "land".to_owned(),
                    kind: StageKind::Land,
                },
            ],
            policy: FlowPolicy::default_policy(),
        }
    }

    #[test]
    fn default_flow_from_pr_runs_review_and_merges_unattended() {
        let (mut run, effects) = FlowRun::start(
            wt(1),
            FlowSpec::default_spec(),
            FlowMode::Unattended,
            FlowHarness::ClaudeCode,
            FlowEntry::PullRequest,
        )
        .unwrap();
        assert_eq!(run.stages.len(), 2);
        assert_eq!(run.summary().badge, "1/2 review");
        assert_eq!(
            run.summary()
                .stage_skills
                .as_ref()
                .map(ReviewSkills::comma_separated)
                .as_deref(),
            Some("correctness-review, state-invariants-review")
        );
        assert!(matches!(
            effects.as_slice(),
            [FlowEffect::OpenUnattendedStage { view_name, .. }] if view_name == "review"
        ));

        assert_eq!(
            run.handle(FlowEvent::ViewOpened { view: view(10) }),
            Vec::new()
        );
        assert_eq!(
            run.handle(FlowEvent::SessionCaptured {
                view: view(10),
                session_id: "s-10".to_owned(),
            }),
            Vec::new()
        );
        let effects = run.handle(FlowEvent::TerminalExited {
            view: view(10),
            exit: TerminalExit::Code(0),
            failure: None,
        });
        assert_eq!(
            effects,
            vec![FlowEffect::CheckStagePostConditions {
                worktree: wt(1),
                require_open_pr: false,
            }]
        );
        let effects = run.handle(FlowEvent::StagePostConditionsChecked(Ok(
            StageGatePass::Clean,
        )));
        assert_eq!(
            effects,
            vec![
                FlowEffect::PushIfAhead {
                    worktree: wt(1),
                    mark_ready: None,
                },
                FlowEffect::CloseStepView {
                    worktree: wt(1),
                    view: view(10),
                },
            ]
        );
        assert_eq!(run.summary().badge, "2/2 CI");

        let effects = run.handle(FlowEvent::PushFinished {
            result: Ok(pushed(oid('a'))),
            now_secs: 100,
        });
        assert_eq!(effects, vec![FlowEffect::PollPr { worktree: wt(1) }]);

        let effects = run.handle(FlowEvent::PrSnapshot {
            snapshot: pr(
                'a',
                PrState::Open,
                Mergeable::Mergeable,
                MergeStateStatus::Clean,
                0,
                0,
                3,
            ),
            now_secs: 105,
        });
        assert_eq!(
            effects,
            vec![FlowEffect::MergePr {
                worktree: wt(1),
                pr_url: page(),
                merge_method: MergeMethod::Squash,
                expected_head: oid('a'),
            }]
        );
        assert_eq!(run.summary().badge, "2/2 merging");

        let effects = run.handle(FlowEvent::MergeFinished {
            outcome: MergeOutcome::Merged,
            now_secs: 106,
        });
        assert!(matches!(
            effects.as_slice(),
            [FlowEffect::Alert { urgent: false, .. }]
        ));
        assert_eq!(run.phase, FlowPhase::Done(FlowDone::Merged));
        assert_eq!(run.summary().badge, "merged");
        assert!(!run.is_active());
        let past: Vec<(&str, &str)> = run
            .past_steps
            .iter()
            .map(|step| (step.name.as_str(), step.session_id.as_str()))
            .collect();
        assert_eq!(
            past,
            [("review", "s-10")],
            "each passed step keeps its session to resume"
        );
    }

    #[test]
    fn a_failed_step_pauses_with_the_reason_it_gave_and_its_exit_only_without_one() {
        let paused_by = |failure: Option<StepFailure>| {
            let (mut run, _) = FlowRun::start(
                wt(1),
                FlowSpec::default_spec(),
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::PullRequest,
            )
            .unwrap();
            run.handle(FlowEvent::ViewOpened { view: view(10) });
            let effects = run.handle(FlowEvent::TerminalExited {
                view: view(10),
                exit: TerminalExit::Code(1),
                failure,
            });
            let [FlowEffect::Alert { title, detail, .. }] = effects.as_slice() else {
                panic!("a failed step alerts once: {effects:?}");
            };
            let summary = run.summary();
            assert_eq!(summary.detail.as_deref(), Some(detail.as_str()));
            assert_eq!(summary.status.pause_reason(), Some(PauseReason::StepFailed));
            assert_eq!(
                summary.controls,
                [
                    FlowControl::RetryStep,
                    FlowControl::Resume,
                    FlowControl::SkipStep,
                    FlowControl::TakeOver,
                    FlowControl::DismissNotice,
                    FlowControl::Abort,
                ]
            );
            (title.clone(), detail.clone())
        };
        let advice = "; retry the step, or take over to see what went wrong";

        let rejected = StepFailure::said("error: unknown option '--bogus'\n  try --help");
        let (title, detail) = paused_by(Some(rejected));
        assert_eq!(title, "Flow paused: step failed");
        assert_eq!(
            detail,
            format!("review failed: error: unknown option '--bogus' try --help{advice}")
        );

        let (_, detail) = paused_by(None);
        assert_eq!(detail, format!("review ended with exit code 1{advice}"));
    }

    #[test]
    fn auth_failure_before_open_or_on_exit_pauses_with_auth_remedy() {
        let auth_advice = "; sign in to the agent or check its API key, then retry";

        let (mut before_open, _) = FlowRun::start(
            wt(1),
            FlowSpec::default_spec(),
            FlowMode::Unattended,
            FlowHarness::Antigravity,
            FlowEntry::PullRequest,
        )
        .unwrap();
        let effects = before_open.handle(FlowEvent::StepAuthFailed {
            why: StepSaid::folded(
                "agy has modelProvider set to \"gemini\" in settings.json, but GEMINI_API_KEY is not set",
            ),
        });
        let [FlowEffect::Alert { title, detail, .. }] = effects.as_slice() else {
            panic!("pre-open auth failure alerts once: {effects:?}");
        };
        assert_eq!(title, "Flow paused: auth failed");
        assert_eq!(
            detail,
            &format!(
                "agy has modelProvider set to \"gemini\" in settings.json, but GEMINI_API_KEY is \
                 not set{auth_advice}"
            )
        );
        let summary = before_open.summary();
        assert_eq!(summary.status.pause_reason(), Some(PauseReason::AuthFailed));
        assert_eq!(summary.active_view, None);
        assert_eq!(summary.controls[0], FlowControl::RetryStep);
        let retry_effects = before_open.control(FlowControl::RetryStep).unwrap();
        assert!(
            matches!(
                retry_effects.as_slice(),
                [FlowEffect::OpenUnattendedStage {
                    harness: FlowHarness::Antigravity,
                    ..
                }]
            ),
            "{retry_effects:?}"
        );

        let (mut on_exit, _) = FlowRun::start(
            wt(2),
            FlowSpec::default_spec(),
            FlowMode::Unattended,
            FlowHarness::Antigravity,
            FlowEntry::PullRequest,
        )
        .unwrap();
        on_exit.handle(FlowEvent::ViewOpened { view: view(12) });
        let auth_failure = StepFailure::auth("authentication failed or timed out");
        assert_eq!(
            StepFailure::decode(&auth_failure.encoded()),
            Ok(auth_failure.clone())
        );
        let effects = on_exit.handle(FlowEvent::TerminalExited {
            view: view(12),
            exit: TerminalExit::Code(1),
            failure: Some(auth_failure),
        });
        let [FlowEffect::Alert { title, detail, .. }] = effects.as_slice() else {
            panic!("runtime auth failure alerts once: {effects:?}");
        };
        assert_eq!(title, "Flow paused: auth failed");
        assert_eq!(
            detail,
            &format!(
                "review failed to authenticate: authentication failed or timed out{auth_advice}"
            )
        );
        assert_eq!(
            on_exit.summary().status.pause_reason(),
            Some(PauseReason::AuthFailed)
        );

        let (mut already_open, _) = FlowRun::start(
            wt(3),
            FlowSpec::default_spec(),
            FlowMode::Unattended,
            FlowHarness::Antigravity,
            FlowEntry::PullRequest,
        )
        .unwrap();
        already_open.handle(FlowEvent::ViewOpened { view: view(13) });
        let stray = already_open.handle(FlowEvent::StepAuthFailed {
            why: StepSaid::folded("stray pre-open auth failure"),
        });
        assert!(stray.is_empty(), "{stray:?}");
        assert_eq!(already_open.summary().status.pause_reason(), None);
    }

    #[test]
    fn a_step_failure_survives_its_file_and_speaks_its_limit() {
        let limit = |secs| NonZeroU64::new(secs).expect("a limit spans some time");
        for secs in [1, 90, 1800, 5400, 4 * 3600] {
            let failure = StepFailure::TimedOut {
                limit_secs: limit(secs),
            };
            assert_eq!(StepFailure::decode(&failure.encoded()), Ok(failure));
        }
        let spoken = |secs| {
            StepFailure::TimedOut {
                limit_secs: limit(secs),
            }
            .of_step("land")
        };
        assert_eq!(spoken(1), "land ran past its 1s limit");
        assert_eq!(spoken(90), "land ran past its 1m30s limit");
        assert_eq!(spoken(5400), "land ran past its 1h30m limit");
        assert_eq!(spoken(4 * 3600), "land ran past its 4h limit");

        let long = StepFailure::said(format!("\u{1b}[31m{}", "é".repeat(STEP_SAID_BYTES_MAX)));
        let StepFailure::Said(said) = &long else {
            panic!("words stay words");
        };
        let said = said.as_str();
        assert!(said.len() <= STEP_SAID_BYTES_MAX);
        assert!(said.starts_with("\u{FFFD}[31m"), "{said}");
        assert!(said.ends_with(ELLIPSIS), "{said}");
        assert_eq!(StepFailure::decode(&long.encoded()), Ok(long));

        let blank = StepFailure::said(" \n\t ");
        assert_eq!(
            blank.of_step("land"),
            format!("land failed: {STEP_SAID_NOTHING}")
        );
        assert_eq!(StepFailure::decode(&blank.encoded()), Ok(blank));
        assert_eq!(
            StepFailure::decode(r#"{"said":"error:\n  unknown"}"#),
            Ok(StepFailure::said("error: unknown"))
        );

        assert!(StepFailure::decode(r#"{"timed_out":{"limit_secs":0}}"#).is_err());
        assert!(StepFailure::decode(r#"{"said":"  "}"#).is_err());
        assert!(StepFailure::decode("ran past").is_err());
        assert!(StepFailure::decode(&"x".repeat(STEP_FAILURE_BYTES_MAX + 1)).is_err());
    }

    #[test]
    fn a_step_that_pauses_keeps_its_view_until_the_flow_moves_past_it() {
        let (mut run, _) = FlowRun::start(
            wt(1),
            FlowSpec::default_spec(),
            FlowMode::Unattended,
            FlowHarness::ClaudeCode,
            FlowEntry::PullRequest,
        )
        .unwrap();
        let fail = |run: &mut FlowRun, vid: u64| {
            run.handle(FlowEvent::ViewOpened { view: view(vid) });
            run.handle(FlowEvent::SessionCaptured {
                view: view(vid),
                session_id: format!("s-{vid}"),
            });
            let effects = run.handle(FlowEvent::TerminalExited {
                view: view(vid),
                exit: TerminalExit::Code(1),
                failure: None,
            });
            assert!(
                matches!(effects.as_slice(), [FlowEffect::Alert { .. }]),
                "a step that pauses the flow keeps its view: {effects:?}"
            );
            assert_eq!(run.active_view(), Some(view(vid)));
        };
        let mut vid = 10;
        fail(&mut run, vid);
        for _ in 0..=PAST_STEPS_MAX {
            let effects = run.control(FlowControl::RetryStep).unwrap();
            assert!(
                matches!(
                    effects.as_slice(),
                    [FlowEffect::OpenUnattendedStage { replaces, .. }] if *replaces == Some(view(vid))
                ),
                "a retry's view takes the paused one's place: {effects:?}"
            );
            vid += 1;
            fail(&mut run, vid);
        }
        assert_eq!(run.past_steps.len(), PAST_STEPS_MAX);
        assert_eq!(
            run.past_steps[0].session_id.as_str(),
            "s-11",
            "the oldest goes first"
        );
        assert_eq!(
            run.past_steps.last().map(|step| step.session_id.as_str()),
            Some(format!("s-{}", vid - 1).as_str())
        );
        assert!(
            run.past_steps
                .iter()
                .all(|step| step.name.as_str() == "review")
        );
        assert_eq!(run.summary().past_steps, run.past_steps);

        let mut registry = FlowRegistry::default();
        registry.flows.insert(wt(1), run);
        assert_eq!(
            registry.control(wt(1), FlowControl::Abort, 0).unwrap(),
            vec![FlowEffect::CloseStepView {
                worktree: wt(1),
                view: view(vid),
            }],
            "aborting closes what the flow left open"
        );
    }

    #[test]
    fn an_interactive_stage_s_view_closes_once_it_passes() {
        let (mut run, _) = FlowRun::start(
            wt(1),
            three_review_spec(),
            FlowMode::Interactive,
            FlowHarness::ClaudeCode,
            FlowEntry::PullRequest,
        )
        .unwrap();
        run.handle(FlowEvent::ViewOpened { view: view(20) });
        run.handle(FlowEvent::SessionCaptured {
            view: view(20),
            session_id: "typed".to_owned(),
        });
        let effects = run.control(FlowControl::Advance).unwrap();
        assert_eq!(
            effects,
            vec![FlowEffect::CheckStagePostConditions {
                worktree: wt(1),
                require_open_pr: false,
            }],
            "the view stays while its stage is checked"
        );
        let effects = run.handle(FlowEvent::StagePostConditionsChecked(Ok(
            StageGatePass::Clean,
        )));
        assert!(
            matches!(
                effects.as_slice(),
                [FlowEffect::OpenInteractiveStage { view_name, replaces, .. }]
                    if view_name == "illegal-states" && *replaces == Some(view(20))
            ),
            "{effects:?}"
        );
        assert_eq!(
            run.past_steps,
            vec![PastStep {
                name: FlowLabel::parse("past step name", "tigerstyle").unwrap(),
                session_id: session("typed"),
                harness: Some(FlowHarness::ClaudeCode),
            }]
        );
    }

    #[test]
    fn a_take_over_in_the_paused_step_s_own_view_leaves_that_view_to_the_user() {
        let (mut run, _) = FlowRun::start(
            wt(1),
            FlowSpec::default_spec(),
            FlowMode::Interactive,
            FlowHarness::Antigravity,
            FlowEntry::PullRequest,
        )
        .unwrap();
        run.handle(FlowEvent::ViewOpened { view: view(20) });
        assert_eq!(run.control(FlowControl::Pause).unwrap(), vec![]);
        let effects = run.control(FlowControl::TakeOver).unwrap();
        assert_eq!(
            effects,
            vec![FlowEffect::OpenTakeOver {
                worktree: wt(1),
                opens: TakeOverOpens::PausedView(view(20)),
            }],
            "with no session to resume, the take-over is the step's own view"
        );
        run.handle(FlowEvent::TakeOverOpened(TakeOverConfirmed::PausedView(
            view(20),
        )));
        assert!(matches!(
            &run.phase,
            FlowPhase::Paused(paused) if paused.holds_paused_view()
        ));

        let saved = serde_json::to_value(&run).unwrap();
        let loaded: FlowRun = serde_json::from_value(saved).unwrap();
        assert_eq!(loaded, run, "a taken-over pause saves and loads whole");

        let mut registry = FlowRegistry::default();
        registry.flows.insert(wt(1), run.clone());
        assert_eq!(
            registry.control(wt(1), FlowControl::Abort, 0).unwrap(),
            vec![],
            "aborting leaves the user's view open"
        );

        let mut retried = run.clone();
        let effects = retried.control(FlowControl::RetryStep).unwrap();
        assert!(
            matches!(
                effects.as_slice(),
                [FlowEffect::OpenInteractiveStage { replaces: None, .. }]
            ),
            "a retry opens beside the user's view, not in its place: {effects:?}"
        );

        let effects = run.control(FlowControl::Resume).unwrap();
        assert_eq!(effects, vec![]);
        assert_eq!(
            run.phase,
            FlowPhase::WaitingInteractive {
                view: view(20),
                session_id: None,
            },
            "resuming hands the view back to the flow"
        );
    }

    #[test]
    fn a_flow_saved_before_past_steps_were_kept_still_loads() {
        let (run, _) = FlowRun::start(
            wt(1),
            FlowSpec::default_spec(),
            FlowMode::Unattended,
            FlowHarness::ClaudeCode,
            FlowEntry::PullRequest,
        )
        .unwrap();
        let mut saved = serde_json::to_value(&run).unwrap();
        saved.as_object_mut().unwrap().remove("past_steps");
        let loaded: FlowRun = serde_json::from_value(saved).unwrap();
        assert_eq!(loaded, run);
    }

    #[test]
    fn a_flow_saved_waiting_on_its_pull_request_before_unknown_was_timed_still_loads() {
        let mut run = land_only(FlowMode::Unattended);
        run.handle(FlowEvent::PushFinished {
            result: Ok(pushed(oid('c'))),
            now_secs: 1000,
        });
        let mut saved = serde_json::to_value(&run).unwrap();
        let waiting = &mut saved["phase"]["Landing"]["WaitingPr"];
        assert_eq!(waiting["unknown_streak"], serde_json::Value::Null);
        waiting.as_object_mut().unwrap().remove("unknown_streak");
        let loaded: FlowRun = serde_json::from_value(saved).unwrap();
        assert_eq!(loaded, run);
    }

    #[test]
    fn step_zero_implement_requires_open_pr_and_pauses_when_missing() {
        let (mut run, effects) = FlowRun::start(
            wt(2),
            FlowSpec::default_spec(),
            FlowMode::Unattended,
            FlowHarness::Antigravity,
            FlowEntry::Implement {
                prompt: "Tackle #872".to_owned(),
                pr: PrOpening::Draft,
            },
        )
        .unwrap();
        assert_eq!(run.stages.len(), 3);
        assert_eq!(run.summary().badge, "1/3 implement");
        assert!(matches!(
            effects.as_slice(),
            [FlowEffect::OpenUnattendedStage {
                stage: UnattendedStage::Ship(AgentStage::Implement { .. }),
                ..
            }]
        ));

        run.handle(FlowEvent::ViewOpened { view: view(20) });
        run.handle(FlowEvent::SessionCaptured {
            view: view(20),
            session_id: "agy-conv-1".to_owned(),
        });
        let effects = run.handle(FlowEvent::TerminalExited {
            view: view(20),
            exit: TerminalExit::Code(0),
            failure: None,
        });
        assert_eq!(
            effects,
            vec![FlowEffect::CheckStagePostConditions {
                worktree: wt(2),
                require_open_pr: true,
            }]
        );
        let effects = run.handle(FlowEvent::StagePostConditionsChecked(Err(
            StageGateFailure::NoOpenPr,
        )));
        let [
            FlowEffect::Alert {
                title,
                urgent: false,
                ..
            },
            FlowEffect::OpenUnattendedStage {
                view_name,
                resume: Some(resume),
                replaces: Some(replaced),
                ..
            },
        ] = effects.as_slice()
        else {
            panic!("a missing PR resumes the same session once: {effects:?}");
        };
        assert_eq!(title, "Flow resumed itself");
        assert_eq!(view_name, "implement");
        assert_eq!(resume.session, session("agy-conv-1"));
        assert_eq!(resume.nudge, Nudge::NoPullRequest);
        assert_eq!(*replaced, view(20));
        assert_eq!(run.summary().badge, "1/3 implement");

        run.handle(FlowEvent::ViewOpened { view: view(21) });
        run.handle(FlowEvent::SessionCaptured {
            view: view(21),
            session_id: "agy-conv-1".to_owned(),
        });
        run.handle(FlowEvent::TerminalExited {
            view: view(21),
            exit: TerminalExit::Code(0),
            failure: None,
        });
        let effects = run.handle(FlowEvent::StagePostConditionsChecked(Err(
            StageGateFailure::NoOpenPr,
        )));
        assert!(matches!(
            effects.as_slice(),
            [FlowEffect::Alert { urgent: true, .. }]
        ));
        let summary = run.summary();
        assert_eq!(summary.badge, "no pull request");
        assert_eq!(
            summary.status.pause_reason(),
            Some(PauseReason::NoPullRequest)
        );
        assert_eq!(
            summary.detail.as_deref(),
            Some(&*format!(
                "implement ended without opening a pull request; {CONTINUE_ADVICE}"
            ))
        );
        assert_eq!(summary.controls.first(), Some(&FlowControl::Resume));

        let mut resumed = run.clone();
        let effects = resumed.control(FlowControl::Resume).unwrap();
        assert!(
            matches!(
                effects.as_slice(),
                [FlowEffect::OpenUnattendedStage {
                    resume: Some(StageResume {
                        nudge: Nudge::NoPullRequest,
                        ..
                    }),
                    replaces: Some(replaced),
                    ..
                }] if *replaced == view(21)
            ),
            "resuming a missing PR runs the agent again: {effects:?}"
        );

        let effects = run.control(FlowControl::TakeOver).unwrap();
        assert_eq!(
            effects,
            vec![FlowEffect::OpenTakeOver {
                worktree: wt(2),
                opens: TakeOverOpens::Agent {
                    view_name: "implement (takeover)".to_owned(),
                    harness: FlowHarness::Antigravity,
                    session_id: Some(session("agy-conv-1")),
                    after_stopping: None,
                    access: StepAccess::Standard,
                },
            }]
        );
        run.handle(FlowEvent::TakeOverOpened(TakeOverConfirmed::Agent));

        let effects = run.control(FlowControl::Resume).unwrap();
        assert_eq!(
            effects,
            vec![FlowEffect::CheckStagePostConditions {
                worktree: wt(2),
                require_open_pr: true,
            }]
        );
        let effects = run.handle(FlowEvent::StagePostConditionsChecked(Ok(
            StageGatePass::Clean,
        )));
        assert!(matches!(
            effects.as_slice(),
            [FlowEffect::OpenUnattendedStage { view_name, .. }] if view_name == "review"
        ));
    }

    fn finish_step(run: &mut FlowRun, id: u64) -> Vec<FlowEffect> {
        run.handle(FlowEvent::ViewOpened { view: view(id) });
        run.handle(FlowEvent::SessionCaptured {
            view: view(id),
            session_id: format!("s-{id}"),
        });
        run.handle(FlowEvent::TerminalExited {
            view: view(id),
            exit: TerminalExit::Code(0),
            failure: None,
        })
    }

    fn implemented_as_draft() -> FlowRun {
        let (mut run, _) = FlowRun::start(
            wt(2),
            FlowSpec::default_spec(),
            FlowMode::Unattended,
            FlowHarness::ClaudeCode,
            FlowEntry::Implement {
                prompt: "Tackle #1346".to_owned(),
                pr: PrOpening::Draft,
            },
        )
        .unwrap();
        finish_step(&mut run, 20);
        let effects = run.handle(FlowEvent::StagePostConditionsChecked(Ok(
            StageGatePass::DraftPullRequest(page()),
        )));
        assert!(matches!(
            effects.as_slice(),
            [FlowEffect::OpenUnattendedStage { view_name, .. }, ..] if view_name == "review"
        ));
        assert_eq!(run.opened_draft(), Some(&page()));
        run
    }

    #[test]
    fn a_draft_the_flow_opened_is_marked_ready_once_review_finishes() {
        let mut run = implemented_as_draft();
        let saved = serde_json::to_value(&run).unwrap();
        assert_eq!(saved["opened_draft"], page().url());
        let loaded: FlowRun = serde_json::from_value(saved).unwrap();
        assert_eq!(
            loaded, run,
            "a restarted daemon still knows it opened the draft"
        );

        assert_eq!(
            finish_step(&mut run, 21),
            vec![FlowEffect::CheckStagePostConditions {
                worktree: wt(2),
                require_open_pr: false,
            }]
        );
        let effects = run.handle(FlowEvent::StagePostConditionsChecked(Ok(
            StageGatePass::Clean,
        )));
        assert!(
            effects.contains(&FlowEffect::PushIfAhead {
                worktree: wt(2),
                mark_ready: Some(page()),
            }),
            "landing marks the draft ready before it waits on CI: {effects:?}"
        );

        run.handle(FlowEvent::PushFinished {
            result: Err("could not mark the pull request ready for review: HTTP 403".to_owned()),
            now_secs: 100,
        });
        assert_eq!(
            run.summary().status.pause_reason(),
            Some(PauseReason::PushFailed)
        );
        assert_eq!(run.opened_draft(), Some(&page()));
        let effects = run.control(FlowControl::Resume).unwrap();
        assert!(
            effects.contains(&FlowEffect::PushIfAhead {
                worktree: wt(2),
                mark_ready: Some(page()),
            }),
            "a retried land marks the draft ready again: {effects:?}"
        );

        let effects = run.handle(FlowEvent::PushFinished {
            result: Ok(pushed(oid('a'))),
            now_secs: 110,
        });
        assert_eq!(effects, vec![FlowEffect::PollPr { worktree: wt(2) }]);
        assert_eq!(
            run.opened_draft(),
            None,
            "the flow marks its draft ready once"
        );

        run.handle(FlowEvent::PrSnapshot {
            snapshot: pr(
                'a',
                PrState::Draft,
                Mergeable::Mergeable,
                MergeStateStatus::Draft,
                0,
                0,
                3,
            ),
            now_secs: 120,
        });
        assert_eq!(
            run.summary().status.pause_reason(),
            Some(PauseReason::PullRequestDraft),
            "a draft the user made again still holds the land"
        );
    }

    #[test]
    fn an_implement_gate_that_finds_a_ready_pull_request_leaves_nothing_to_mark() {
        let (mut run, _) = FlowRun::start(
            wt(2),
            FlowSpec::default_spec(),
            FlowMode::Unattended,
            FlowHarness::ClaudeCode,
            FlowEntry::Implement {
                prompt: "Tackle #1346".to_owned(),
                pr: PrOpening::Draft,
            },
        )
        .unwrap();
        finish_step(&mut run, 20);
        run.handle(FlowEvent::StagePostConditionsChecked(Ok(
            StageGatePass::Clean,
        )));
        assert_eq!(run.opened_draft(), None);
        finish_step(&mut run, 21);
        let effects = run.handle(FlowEvent::StagePostConditionsChecked(Ok(
            StageGatePass::Clean,
        )));
        assert!(
            effects.contains(&FlowEffect::PushIfAhead {
                worktree: wt(2),
                mark_ready: None,
            }),
            "{effects:?}"
        );
    }

    #[test]
    fn a_draft_the_flow_did_not_ask_for_is_never_marked_ready() {
        let (mut run, _) = FlowRun::start(
            wt(2),
            FlowSpec::default_spec(),
            FlowMode::Interactive,
            FlowHarness::ClaudeCode,
            FlowEntry::Implement {
                prompt: "Tackle #1346".to_owned(),
                pr: PrOpening::Draft,
            },
        )
        .unwrap();
        run.handle(FlowEvent::ViewOpened { view: view(20) });
        run.control(FlowControl::Advance).unwrap();
        run.handle(FlowEvent::StagePostConditionsChecked(Ok(
            StageGatePass::DraftPullRequest(page()),
        )));
        assert_eq!(run.opened_draft(), None);

        let mut saved = serde_json::to_value(implemented_as_draft()).unwrap();
        saved["stages"][0]["kind"]["Agent"]["Implement"]
            .as_object_mut()
            .unwrap()
            .remove("pr");
        let refused = serde_json::from_value::<FlowRun>(saved).unwrap_err();
        assert!(
            refused.to_string().contains("draft pull request"),
            "a flow that never asked for a draft cannot claim it opened one: {refused}"
        );
    }

    #[test]
    fn interactive_mode_advances_and_flips_to_unattended_with_auto_rest() {
        let (mut run, effects) = FlowRun::start(
            wt(3),
            three_review_spec(),
            FlowMode::Interactive,
            FlowHarness::Pi,
            FlowEntry::PullRequest,
        )
        .unwrap();
        assert!(matches!(
            effects.as_slice(),
            [FlowEffect::OpenInteractiveStage { view_name, .. }] if view_name == "tigerstyle"
        ));
        run.handle(FlowEvent::ViewOpened { view: view(30) });
        assert!(matches!(
            run.phase,
            FlowPhase::WaitingInteractive { view: v, .. } if v == view(30)
        ));

        let effects = run.control(FlowControl::Advance).unwrap();
        assert_eq!(
            effects,
            vec![FlowEffect::CheckStagePostConditions {
                worktree: wt(3),
                require_open_pr: false,
            }]
        );
        let effects = run.handle(FlowEvent::StagePostConditionsChecked(Ok(
            StageGatePass::Clean,
        )));
        assert!(matches!(
            effects.as_slice(),
            [FlowEffect::OpenInteractiveStage { view_name, .. }] if view_name == "illegal-states"
        ));
        run.handle(FlowEvent::ViewOpened { view: view(31) });

        let effects = run.control(FlowControl::AutoRest).unwrap();
        assert_eq!(run.mode, FlowMode::Unattended);
        assert_eq!(
            effects,
            vec![FlowEffect::CheckStagePostConditions {
                worktree: wt(3),
                require_open_pr: false,
            }]
        );
        let effects = run.handle(FlowEvent::StagePostConditionsChecked(Ok(
            StageGatePass::Clean,
        )));
        assert!(matches!(
            effects.as_slice(),
            [FlowEffect::OpenUnattendedStage { view_name, .. }] if view_name == "thermo-nuclear"
        ));
    }

    #[test]
    fn interactive_land_supports_both_stop_with_pr_open_and_confirm_merge() {
        let mut stop_spec = FlowSpec::default_spec();
        stop_spec.stages = vec![StageSpec {
            effort: None,
            label: "land".to_owned(),
            kind: StageKind::Land,
        }];
        stop_spec.policy.interactive_land = InteractiveLandPolicy::StopWithPrOpen;
        let (run, effects) = FlowRun::start(
            wt(4),
            stop_spec,
            FlowMode::Interactive,
            FlowHarness::ClaudeCode,
            FlowEntry::PullRequest,
        )
        .unwrap();
        assert_eq!(run.phase, FlowPhase::Done(FlowDone::PrOpen));
        assert_eq!(run.summary().badge, "pr open");
        assert_eq!(run.summary().status, FlowStatus::PrOpen);
        assert_eq!(run.summary().status.kind(), FlowBadgeKind::PrOpen);
        let mut registry = FlowRegistry::default();
        registry.flows.insert(wt(4), run.clone());
        assert_eq!(
            logged(&registry, 4),
            (LogTone::Done, "Done, pull request left open".to_owned())
        );
        assert_eq!(
            effects,
            vec![FlowEffect::Alert {
                worktree: wt(4),
                title: "Flow left its pull request open".to_owned(),
                detail: "Review stages finished; interactive_land = stop leaves the merge to you"
                    .to_owned(),
                urgent: false,
                about: Alerted::Done(FlowDone::PrOpen),
            }]
        );
        let saved = serde_json::to_string(&run).unwrap();
        assert!(saved.contains("\"ReadyToMerge\""));
        assert!(saved.contains("\"StopReadyToMerge\""));
        let loaded: FlowRun = serde_json::from_str(&saved).unwrap();
        assert_eq!(loaded, run);

        let mut no_land_spec = FlowSpec::default_spec();
        no_land_spec
            .stages
            .retain(|stage| stage.kind != StageKind::Land);
        let (mut unlanded, _) = FlowRun::start(
            wt(5),
            no_land_spec,
            FlowMode::Interactive,
            FlowHarness::ClaudeCode,
            FlowEntry::PullRequest,
        )
        .unwrap();
        unlanded.handle(FlowEvent::ViewOpened { view: view(5) });
        let _ = unlanded.control(FlowControl::Advance).unwrap();
        let finished = unlanded.handle(FlowEvent::StagePostConditionsChecked(Ok(
            StageGatePass::Clean,
        )));
        assert_eq!(unlanded.phase, FlowPhase::Done(FlowDone::PrOpen));
        assert_eq!(unlanded.summary().badge, "pr open");
        assert_eq!(unlanded.summary().status, FlowStatus::PrOpen);
        assert_eq!(
            finished,
            vec![
                FlowEffect::Alert {
                    worktree: wt(5),
                    title: "Flow complete".to_owned(),
                    detail: "All stages finished; with no land stage, the pull request stays open"
                        .to_owned(),
                    urgent: false,
                    about: Alerted::Done(FlowDone::PrOpen),
                },
                FlowEffect::CloseStepView {
                    worktree: wt(5),
                    view: view(5),
                },
            ]
        );

        let mut confirm_spec = FlowSpec::default_spec();
        confirm_spec.stages = vec![StageSpec {
            effort: None,
            label: "land".to_owned(),
            kind: StageKind::Land,
        }];
        confirm_spec.policy.interactive_land = InteractiveLandPolicy::CheckThenConfirmMerge;
        let (mut run, _) = FlowRun::start(
            wt(4),
            confirm_spec,
            FlowMode::Interactive,
            FlowHarness::ClaudeCode,
            FlowEntry::PullRequest,
        )
        .unwrap();
        run.handle(FlowEvent::PushFinished {
            result: Ok(pushed(oid('1'))),
            now_secs: 10,
        });
        let effects = run.handle(FlowEvent::PrSnapshot {
            snapshot: pr(
                '1',
                PrState::Open,
                Mergeable::Mergeable,
                MergeStateStatus::Clean,
                0,
                0,
                2,
            ),
            now_secs: 50,
        });
        assert!(matches!(
            effects.as_slice(),
            [FlowEffect::Alert { urgent: false, .. }]
        ));
        let summary = run.summary();
        assert_eq!(summary.status.kind(), FlowBadgeKind::ConfirmMerge);
        assert_eq!(summary.status.pause_reason(), None);
        assert_eq!(summary.badge, "1/1 merge?");
        assert!(!summary.controls.contains(&FlowControl::TakeOver));

        let effects = run.control(FlowControl::Advance).unwrap();
        assert_eq!(
            effects,
            vec![FlowEffect::MergePr {
                worktree: wt(4),
                pr_url: page(),
                merge_method: MergeMethod::Squash,
                expected_head: oid('1'),
            }]
        );
    }

    #[test]
    fn land_evaluates_all_nine_priority_rules_in_strict_order() {
        let mut spec = FlowSpec::default_spec();
        spec.stages = vec![StageSpec {
            effort: None,
            label: "land".to_owned(),
            kind: StageKind::Land,
        }];
        spec.policy.ci_settle_secs = 20;
        let (mut run, _) = FlowRun::start(
            wt(5),
            spec,
            FlowMode::Unattended,
            FlowHarness::ClaudeCode,
            FlowEntry::PullRequest,
        )
        .unwrap();
        run.handle(FlowEvent::PushFinished {
            result: Ok(pushed(oid('1'))),
            now_secs: 100,
        });

        assert_eq!(
            run.handle(FlowEvent::PrSnapshot {
                snapshot: pr(
                    '0',
                    PrState::Open,
                    Mergeable::Conflicting,
                    MergeStateStatus::Dirty,
                    0,
                    2,
                    0,
                ),
                now_secs: 105,
            }),
            vec![FlowEffect::ReconcileRemoteHead {
                worktree: wt(5),
                expected_head: oid('1'),
                base_name: "main".to_owned(),
            }]
        );
        assert_eq!(
            run.handle(FlowEvent::RemoteHeadReconciled {
                outcome: RemoteHeadOutcome::MatchesLocal,
                now_secs: 105,
            }),
            Vec::new()
        );

        assert_eq!(
            run.handle(FlowEvent::PrSnapshot {
                snapshot: pr(
                    '1',
                    PrState::Open,
                    Mergeable::Unknown,
                    MergeStateStatus::Clean,
                    0,
                    0,
                    2,
                ),
                now_secs: 105,
            }),
            Vec::new()
        );

        assert_eq!(
            run.handle(FlowEvent::PrSnapshot {
                snapshot: pr(
                    '1',
                    PrState::Open,
                    Mergeable::Mergeable,
                    MergeStateStatus::Clean,
                    0,
                    0,
                    0,
                ),
                now_secs: 110,
            }),
            Vec::new()
        );

        assert_eq!(
            run.handle(FlowEvent::PrSnapshot {
                snapshot: pr(
                    '1',
                    PrState::Open,
                    Mergeable::Mergeable,
                    MergeStateStatus::Unstable,
                    1,
                    1,
                    0,
                ),
                now_secs: 125,
            }),
            Vec::new()
        );

        let effects = run.handle(FlowEvent::PrSnapshot {
            snapshot: pr(
                '1',
                PrState::Open,
                Mergeable::Mergeable,
                MergeStateStatus::Behind,
                0,
                2,
                0,
            ),
            now_secs: 125,
        });
        assert_eq!(effects, vec![FlowEffect::RunRebase { worktree: wt(5) }]);
        assert_eq!(run.summary().badge, "1/1 rebase");

        let effects = run.handle(FlowEvent::RebaseFinished(RebaseOutcome::Stopped {
            onto: "refs/remotes/origin/main".to_owned(),
            prompt: "Resolve conflicts".to_owned(),
        }));
        assert!(matches!(
            effects.as_slice(),
            [FlowEffect::OpenUnattendedHelper { view_name, .. }] if view_name == "rebase 1"
        ));
        run.handle(FlowEvent::ViewOpened { view: view(51) });
        let effects = run.handle(FlowEvent::TerminalExited {
            view: view(51),
            exit: TerminalExit::Code(0),
            failure: None,
        });
        assert_eq!(
            effects,
            vec![FlowEffect::CheckRebasePostConditions {
                worktree: wt(5),
                onto: "refs/remotes/origin/main".to_owned(),
            }]
        );
        let effects = run.handle(FlowEvent::RebasePostConditionsChecked(Ok(oid('2'))));
        assert_eq!(
            effects,
            vec![
                FlowEffect::PushForceWithLease {
                    worktree: wt(5),
                    expected_head: oid('2'),
                },
                FlowEffect::CloseStepView {
                    worktree: wt(5),
                    view: view(51),
                },
            ]
        );
        run.handle(FlowEvent::LeasePushFinished {
            result: Ok(pushed(oid('2'))),
            now_secs: 200,
        });

        let effects = run.handle(FlowEvent::PrSnapshot {
            snapshot: pr(
                '2',
                PrState::Open,
                Mergeable::Mergeable,
                MergeStateStatus::Unstable,
                0,
                2,
                3,
            ),
            now_secs: 230,
        });
        assert_eq!(
            effects,
            vec![FlowEffect::KeepChecks {
                worktree: wt(5),
                pr_url: page(),
            }]
        );
        let effects = run.handle(FlowEvent::ChecksFetched(Ok(FetchedChecks::Fixable {
            prompt: said("Fix test_foo"),
        })));
        assert!(matches!(
            effects.as_slice(),
            [FlowEffect::OpenUnattendedHelper { view_name, .. }] if view_name == "fix-checks 1"
        ));
        run.handle(FlowEvent::ViewOpened { view: view(52) });
        let effects = run.handle(FlowEvent::TerminalExited {
            view: view(52),
            exit: TerminalExit::Code(0),
            failure: None,
        });
        assert_eq!(
            effects,
            vec![FlowEffect::CheckFixChecksPostConditions {
                worktree: wt(5),
                previous_head: oid('2'),
            }]
        );
        let effects = run.handle(FlowEvent::FixChecksPostConditionsChecked(Ok(
            FixedChecks::Committed { new_head: oid('3') },
        )));
        assert_eq!(
            effects,
            vec![
                FlowEffect::PushIfAhead {
                    worktree: wt(5),
                    mark_ready: None,
                },
                FlowEffect::CloseStepView {
                    worktree: wt(5),
                    view: view(52),
                },
            ]
        );
        run.handle(FlowEvent::PushFinished {
            result: Ok(pushed(oid('3'))),
            now_secs: 300,
        });

        let effects = run.handle(FlowEvent::PrSnapshot {
            snapshot: pr(
                '3',
                PrState::Open,
                Mergeable::Mergeable,
                MergeStateStatus::Blocked(Blocker::ReviewRequired),
                0,
                0,
                5,
            ),
            now_secs: 330,
        });
        let said = "the pull request needs an approving review; resume once it can merge; it \
                    resumes itself then · \
                    https://github.com/owner/repo/pull/42";
        assert!(matches!(
            effects.as_slice(),
            [FlowEffect::Alert { urgent: true, detail, .. }] if detail == said
        ));
        let summary = run.summary();
        assert_eq!(
            summary.status.pause_reason(),
            Some(PauseReason::PullRequestBlocked)
        );
        assert_eq!(summary.badge, "pull request blocked");
        assert_eq!(summary.detail.as_deref(), Some(said));
        assert_eq!(summary.controls.first(), Some(&FlowControl::Resume));
    }

    #[test]
    fn every_pause_reason_advises_the_control_offered_first() {
        for reason in PauseReason::ALL {
            let (remedy, advice) = reason.remedy();
            let verb = match remedy {
                Remedy::Resume => "resume",
                Remedy::RetryStep => "retry",
                Remedy::TakeOver => "take over",
            };
            assert!(
                advice.starts_with(verb) || advice.contains(&format!(", then {verb}")),
                "{reason:?} advises {advice:?} but offers {verb} first"
            );
            let mut run = FlowRun {
                phase: FlowPhase::Paused(PauseState::bare_restart(reason, "it stopped".to_owned())),
                ..FlowRun::start(
                    wt(1),
                    FlowSpec::default_spec(),
                    FlowMode::Interactive,
                    FlowHarness::ClaudeCode,
                    FlowEntry::PullRequest,
                )
                .unwrap()
                .0
            };
            let summary = run.summary();
            assert_eq!(summary.badge, reason.label());
            assert_eq!(summary.controls.first(), Some(&remedy.control()));
            let mut offered = summary.controls.clone();
            offered.sort_by_key(|control| control.to_api() as i32);
            offered.dedup();
            assert_eq!(offered.len(), summary.controls.len(), "no control twice");
            let stopped = match reason {
                PauseReason::GitHubRateLimited => "waiting for GitHub's rate limit: it stopped",
                PauseReason::AgentQuotaLimited => "waiting for agent quota: it stopped",
                _ => "it stopped",
            };
            assert_eq!(
                summary.detail.as_deref(),
                Some(format!("{stopped}; {advice}").as_str())
            );
            run.control(remedy.control()).unwrap();
        }
    }

    #[test]
    fn merge_race_repolls_once_and_rebases_within_budget() {
        let mut spec = FlowSpec::default_spec();
        spec.stages = vec![StageSpec {
            effort: None,
            label: "land".to_owned(),
            kind: StageKind::Land,
        }];
        let (mut run, _) = FlowRun::start(
            wt(6),
            spec,
            FlowMode::Unattended,
            FlowHarness::ClaudeCode,
            FlowEntry::PullRequest,
        )
        .unwrap();
        run.handle(FlowEvent::PushFinished {
            result: Ok(pushed(oid('1'))),
            now_secs: 10,
        });
        run.handle(FlowEvent::PrSnapshot {
            snapshot: pr(
                '1',
                PrState::Open,
                Mergeable::Mergeable,
                MergeStateStatus::HasHooks,
                0,
                0,
                1,
            ),
            now_secs: 40,
        });
        let effects = run.handle(FlowEvent::MergeFinished {
            outcome: MergeOutcome::BaseUpdatedRace,
            now_secs: 45,
        });
        assert_eq!(effects, vec![FlowEffect::PollPr { worktree: wt(6) }]);

        let effects = run.handle(FlowEvent::PrSnapshot {
            snapshot: pr(
                '1',
                PrState::Open,
                Mergeable::Mergeable,
                MergeStateStatus::Behind,
                0,
                0,
                1,
            ),
            now_secs: 46,
        });
        assert_eq!(effects, vec![FlowEffect::RunRebase { worktree: wt(6) }]);
    }

    #[test]
    fn retry_caps_pause_safely_and_daemon_restart_pauses_in_flight() {
        let mut spec = FlowSpec::default_spec();
        spec.stages = vec![StageSpec {
            effort: None,
            label: "land".to_owned(),
            kind: StageKind::Land,
        }];
        spec.policy.rebase_attempts_max = 1;
        let (mut run, _) = FlowRun::start(
            wt(7),
            spec,
            FlowMode::Unattended,
            FlowHarness::ClaudeCode,
            FlowEntry::PullRequest,
        )
        .unwrap();
        run.handle(FlowEvent::PushFinished {
            result: Ok(pushed(oid('1'))),
            now_secs: 10,
        });
        run.handle(FlowEvent::PrSnapshot {
            snapshot: pr(
                '1',
                PrState::Open,
                Mergeable::Conflicting,
                MergeStateStatus::Dirty,
                0,
                0,
                0,
            ),
            now_secs: 40,
        });
        run.handle(FlowEvent::RebaseFinished(RebaseOutcome::Clean {
            new_head: oid('2'),
        }));
        run.handle(FlowEvent::LeasePushFinished {
            result: Ok(pushed(oid('2'))),
            now_secs: 50,
        });
        let effects = run.handle(FlowEvent::PrSnapshot {
            snapshot: pr(
                '2',
                PrState::Open,
                Mergeable::Conflicting,
                MergeStateStatus::Dirty,
                0,
                0,
                0,
            ),
            now_secs: 80,
        });
        assert!(matches!(
            effects.as_slice(),
            [FlowEffect::Alert { urgent: true, .. }]
        ));
        assert_eq!(
            run.summary().status.pause_reason(),
            Some(PauseReason::RebaseAttemptsExhausted)
        );

        let mut registry = FlowRegistry::default();
        registry
            .start(
                wt(8),
                FlowSpec::default_spec(),
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::PullRequest,
            )
            .unwrap();
        assert!(
            registry
                .start(
                    wt(8),
                    FlowSpec::default_spec(),
                    FlowMode::Unattended,
                    FlowHarness::ClaudeCode,
                    FlowEntry::PullRequest,
                )
                .is_err()
        );
        registry.handle(wt(8), FlowEvent::ViewOpened { view: view(80) }, 0);
        registry.handle(
            wt(8),
            FlowEvent::SessionCaptured {
                view: view(80),
                session_id: "sess-80".to_owned(),
            },
            0,
        );
        let serialized = serde_json::to_string(&registry).unwrap();
        let mut restored: FlowRegistry = serde_json::from_str(&serialized).unwrap();
        let restart = restored.on_daemon_restarted_detailed();
        assert_eq!(restart.effects, Vec::new());
        assert_eq!(restart.to_resume, vec![wt(8)]);
        assert_eq!(restart.limit_reached, Vec::new());
        let summary = restored.get(wt(8)).unwrap().summary();
        assert_eq!(
            summary.status.pause_reason(),
            Some(PauseReason::DaemonRestarted)
        );
        assert_eq!(summary.resume_session, Some(session("sess-80")));
        let resumed_effects = restored.control(wt(8), FlowControl::Resume, 10).unwrap();
        assert!(resumed_effects.iter().any(|effect| matches!(
            effect,
            FlowEffect::OpenUnattendedStage {
                resume: Some(StageResume { session: id, .. }),
                ..
            } if id.as_str() == "sess-80"
        )));
    }

    #[test]
    fn daemon_restart_caps_repeated_restarts_keeps_session_and_respects_user_pause() {
        let mut registry = FlowRegistry::default();
        registry
            .start(
                wt(1),
                FlowSpec::default_spec(),
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::Implement {
                    prompt: "build it".to_owned(),
                    pr: PrOpening::Ready,
                },
            )
            .unwrap();
        registry.handle(wt(1), FlowEvent::ViewOpened { view: view(10) }, 0);
        registry.handle(
            wt(1),
            FlowEvent::SessionCaptured {
                view: view(10),
                session_id: "sess-10".to_owned(),
            },
            0,
        );
        registry
            .start(
                wt(2),
                FlowSpec::default_spec(),
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::Implement {
                    prompt: "build it".to_owned(),
                    pr: PrOpening::Ready,
                },
            )
            .unwrap();
        registry.handle(wt(2), FlowEvent::ViewOpened { view: view(20) }, 0);
        registry.control(wt(2), FlowControl::Pause, 1).unwrap();
        assert_eq!(
            registry.get(wt(2)).unwrap().summary().status.pause_reason(),
            Some(PauseReason::UserPaused)
        );

        for attempt in 1..=DAEMON_RESTART_RESUMES_MAX {
            let restart = registry.on_daemon_restarted_detailed();
            assert_eq!(restart.effects, Vec::new());
            assert_eq!(restart.to_resume, vec![wt(1)]);
            assert_eq!(restart.limit_reached, Vec::new());
            assert_eq!(
                registry.get(wt(1)).unwrap().daemon_restart_attempts(),
                attempt
            );
            assert_eq!(
                registry.get(wt(2)).unwrap().summary().status.pause_reason(),
                Some(PauseReason::UserPaused)
            );
            let effects = registry
                .control(wt(1), FlowControl::Resume, 10 + u64::from(attempt))
                .unwrap();
            assert!(effects.iter().any(|effect| matches!(
                effect,
                FlowEffect::OpenUnattendedStage {
                    resume: Some(StageResume { session: id, .. }),
                    ..
                } if id.as_str() == "sess-10"
            )));
            registry.handle(
                wt(1),
                FlowEvent::ViewOpened {
                    view: view(10 + u64::from(attempt)),
                },
                10 + u64::from(attempt),
            );
        }

        let capped = registry.on_daemon_restarted_detailed();
        assert_eq!(capped.to_resume, Vec::new());
        assert_eq!(capped.limit_reached, vec![wt(1)]);
        assert!(matches!(
            capped.effects.as_slice(),
            [FlowEffect::Alert {
                urgent: true,
                about: Alerted::Paused(PauseReason::DaemonRestartAttemptsExhausted),
                ..
            }]
        ));
        let summary = registry.get(wt(1)).unwrap().summary();
        assert_eq!(
            summary.status.pause_reason(),
            Some(PauseReason::DaemonRestartAttemptsExhausted)
        );
        assert_eq!(summary.resume_session, Some(session("sess-10")));

        let manual = registry.control(wt(1), FlowControl::Resume, 100).unwrap();
        assert!(manual.iter().any(|effect| matches!(
            effect,
            FlowEffect::OpenUnattendedStage {
                resume: Some(StageResume { session: id, .. }),
                ..
            } if id.as_str() == "sess-10"
        )));
        assert_eq!(registry.get(wt(1)).unwrap().daemon_restart_attempts(), 0);

        registry.handle(wt(1), FlowEvent::ViewOpened { view: view(99) }, 101);
        let mux = registry.on_mux_replaced(&BTreeSet::from([view(99)]));
        assert_eq!(mux.to_resume, vec![wt(1)]);
        assert_eq!(mux.limit_reached, Vec::new());
        assert_eq!(mux.interrupted, vec![wt(1)]);
        assert_eq!(registry.get(wt(1)).unwrap().daemon_restart_attempts(), 1);
    }

    #[test]
    fn daemon_restart_keeps_stopping_takeover_paused_and_reports_already_reported_mux_interrupt() {
        let mut registry = FlowRegistry::default();
        registry
            .start(
                wt(1),
                FlowSpec::default_spec(),
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::Implement {
                    prompt: "build it".to_owned(),
                    pr: PrOpening::Ready,
                },
            )
            .unwrap();
        registry.handle(wt(1), FlowEvent::ViewOpened { view: view(10) }, 0);
        registry.control(wt(1), FlowControl::TakeOver, 1).unwrap();
        let restart = registry.on_daemon_restarted_detailed();
        assert_eq!(restart.to_resume, Vec::new());
        assert_eq!(restart.limit_reached, Vec::new());
        assert_eq!(restart.interrupted, vec![wt(1)]);
        assert_eq!(
            registry.get(wt(1)).unwrap().summary().status.pause_reason(),
            Some(PauseReason::UserPaused)
        );
        assert_eq!(registry.get(wt(1)).unwrap().daemon_restart_attempts(), 0);

        registry
            .start(
                wt(2),
                FlowSpec::default_spec(),
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::Implement {
                    prompt: "build it".to_owned(),
                    pr: PrOpening::Ready,
                },
            )
            .unwrap();
        registry.handle(wt(2), FlowEvent::ViewOpened { view: view(20) }, 2);
        registry
            .report_step(wt(2), StepSaid::parse("blocked on creds").unwrap())
            .unwrap();
        let mux = registry.on_mux_replaced(&BTreeSet::from([view(20)]));
        assert!(mux.changed);
        assert_eq!(mux.to_resume, Vec::new());
        assert_eq!(mux.limit_reached, Vec::new());
        assert_eq!(mux.interrupted, vec![wt(2)]);
        assert_eq!(
            registry.get(wt(2)).unwrap().summary().status.pause_reason(),
            Some(PauseReason::StepFailed)
        );

        let queued = FlowRun::queued(
            wt(4),
            FlowSpec::default_spec(),
            FlowMode::Unattended,
            FlowHarness::ClaudeCode,
            FlowEntry::Implement {
                prompt: "queued".to_owned(),
                pr: PrOpening::Ready,
            },
            0,
            None,
        )
        .unwrap();
        let mut on_disk: serde_json::Value = serde_json::to_value(&queued).unwrap();
        on_disk["daemon_restart_attempts"] = serde_json::json!(1);
        assert!(serde_json::from_value::<FlowRun>(on_disk).is_err());
    }

    #[test]
    fn repeated_merge_race_pauses_after_merge_race_repoll_max() {
        let mut spec = FlowSpec::default_spec();
        spec.stages = vec![StageSpec {
            effort: None,
            label: "land".to_owned(),
            kind: StageKind::Land,
        }];
        let (mut run, _) = FlowRun::start(
            wt(9),
            spec,
            FlowMode::Unattended,
            FlowHarness::ClaudeCode,
            FlowEntry::PullRequest,
        )
        .unwrap();
        run.handle(FlowEvent::PushFinished {
            result: Ok(pushed(oid('1'))),
            now_secs: 10,
        });
        let clean = pr(
            '1',
            PrState::Open,
            Mergeable::Mergeable,
            MergeStateStatus::Clean,
            0,
            0,
            2,
        );
        let effects = run.handle(FlowEvent::PrSnapshot {
            snapshot: clean.clone(),
            now_secs: 40,
        });
        assert!(matches!(effects.as_slice(), [FlowEffect::MergePr { .. }]));

        let effects = run.handle(FlowEvent::MergeFinished {
            outcome: MergeOutcome::BaseUpdatedRace,
            now_secs: 41,
        });
        assert_eq!(effects, vec![FlowEffect::PollPr { worktree: wt(9) }]);
        assert_eq!(run.merge_race_repolls, 1);

        let effects = run.handle(FlowEvent::PrSnapshot {
            snapshot: clean,
            now_secs: 42,
        });
        assert!(matches!(effects.as_slice(), [FlowEffect::MergePr { .. }]));

        let effects = run.handle(FlowEvent::MergeFinished {
            outcome: MergeOutcome::BaseUpdatedRace,
            now_secs: 43,
        });
        assert!(matches!(
            effects.as_slice(),
            [FlowEffect::Alert { urgent: true, .. }]
        ));
        assert_eq!(
            run.summary().status.pause_reason(),
            Some(PauseReason::MergeFailed)
        );
    }

    #[test]
    fn worker_failed_pauses_every_in_flight_phase() {
        let mut spec = FlowSpec::default_spec();
        spec.stages = vec![
            StageSpec {
                effort: None,
                label: "tigerstyle".to_owned(),
                kind: StageKind::ReviewSkill(single_review_skill("tigerstyle")),
            },
            StageSpec {
                effort: None,
                label: "land".to_owned(),
                kind: StageKind::Land,
            },
        ];
        let (mut checking, _) = FlowRun::start(
            wt(10),
            spec.clone(),
            FlowMode::Unattended,
            FlowHarness::ClaudeCode,
            FlowEntry::PullRequest,
        )
        .unwrap();
        checking.handle(FlowEvent::ViewOpened { view: view(100) });
        checking.handle(FlowEvent::TerminalExited {
            view: view(100),
            exit: TerminalExit::Code(0),
            failure: None,
        });
        assert!(matches!(checking.phase, FlowPhase::CheckingStage(_)));
        checking.handle(FlowEvent::WorkerFailed {
            why: "worker panicked".to_owned(),
        });
        assert_eq!(
            checking.summary().status.pause_reason(),
            Some(PauseReason::StepFailed)
        );

        spec.stages = vec![StageSpec {
            effort: None,
            label: "land".to_owned(),
            kind: StageKind::Land,
        }];
        let (mut pushing, _) = FlowRun::start(
            wt(11),
            spec.clone(),
            FlowMode::Unattended,
            FlowHarness::ClaudeCode,
            FlowEntry::PullRequest,
        )
        .unwrap();
        pushing.handle(FlowEvent::WorkerFailed {
            why: "push worker panicked".to_owned(),
        });
        assert_eq!(
            pushing.summary().status.pause_reason(),
            Some(PauseReason::PushFailed)
        );

        let (mut merging, _) = FlowRun::start(
            wt(12),
            spec,
            FlowMode::Unattended,
            FlowHarness::ClaudeCode,
            FlowEntry::PullRequest,
        )
        .unwrap();
        merging.handle(FlowEvent::PushFinished {
            result: Ok(pushed(oid('1'))),
            now_secs: 10,
        });
        merging.handle(FlowEvent::PrSnapshot {
            snapshot: pr(
                '1',
                PrState::Open,
                Mergeable::Mergeable,
                MergeStateStatus::Clean,
                0,
                0,
                1,
            ),
            now_secs: 40,
        });
        assert!(matches!(
            merging.phase,
            FlowPhase::Landing(LandState::Merging { .. })
        ));
        merging.handle(FlowEvent::WorkerFailed {
            why: "merge worker panicked".to_owned(),
        });
        assert_eq!(
            merging.summary().status.pause_reason(),
            Some(PauseReason::MergeFailed)
        );
    }

    #[test]
    fn unstable_merge_state_without_failing_checks_pauses() {
        let mut spec = FlowSpec::default_spec();
        spec.stages = vec![StageSpec {
            effort: None,
            label: "land".to_owned(),
            kind: StageKind::Land,
        }];
        let (mut run, _) = FlowRun::start(
            wt(13),
            spec,
            FlowMode::Unattended,
            FlowHarness::ClaudeCode,
            FlowEntry::PullRequest,
        )
        .unwrap();
        run.handle(FlowEvent::PushFinished {
            result: Ok(pushed(oid('1'))),
            now_secs: 10,
        });
        let effects = run.handle(FlowEvent::PrSnapshot {
            snapshot: pr(
                '1',
                PrState::Open,
                Mergeable::Mergeable,
                MergeStateStatus::Unstable,
                0,
                0,
                2,
            ),
            now_secs: 50,
        });
        assert!(matches!(
            effects.as_slice(),
            [FlowEffect::Alert { urgent: true, .. }]
        ));
        assert_eq!(
            run.summary().status.pause_reason(),
            Some(PauseReason::PullRequestUnstable)
        );
    }

    #[test]
    fn loading_refuses_a_corrupt_flow() {
        let mut registry = FlowRegistry::default();
        registry
            .start(
                wt(14),
                FlowSpec::default_spec(),
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::PullRequest,
            )
            .unwrap();
        let saved: serde_json::Value = serde_json::to_value(&registry).unwrap();
        let rejects = |change: &dyn Fn(&mut serde_json::Value)| {
            let mut raw = saved.clone();
            change(&mut raw["flows"][0]);
            assert!(
                serde_json::from_value::<FlowRegistry>(raw).is_err(),
                "a corrupt flow is refused"
            );
        };
        rejects(&|run| run["policy"]["step_timeout_secs"] = serde_json::json!(0));
        rejects(&|run| run["policy"]["step_idle_secs"] = serde_json::json!(0));
        let mut before_idle_limit = saved.clone();
        let policy = before_idle_limit["flows"][0]["policy"]
            .as_object_mut()
            .unwrap();
        policy.remove("step_idle_secs").unwrap();
        policy.insert("step_timeout_secs".to_owned(), serde_json::json!(600));
        let loaded = serde_json::from_value::<FlowRegistry>(before_idle_limit).unwrap();
        let policy = &loaded.get(wt(14)).unwrap().policy;
        assert_eq!(policy.step_idle, StepIdle::DEFAULT);
        assert_eq!(policy.step_timeout.secs(), 600);
        assert!(policy.step_idle.secs() > policy.step_timeout.secs());
        rejects(&|run| run["harness"] = serde_json::json!("opencode"));
        for harness in Harness::ALL {
            let mut raw = saved.clone();
            raw["flows"][0]["harness"] = serde_json::json!(harness.program());
            let loaded = serde_json::from_value::<FlowRegistry>(raw).map_err(|why| why.to_string());
            let kept = loaded.map(|kept| kept.get(wt(14)).map(|run| run.harness));
            assert_eq!(
                kept,
                FlowHarness::of(harness).map(Some),
                "a kept flow runs on a harness that starts one, or is no flow"
            );
        }
        rejects(&|run| run["phase"] = serde_json::json!({ "Done": "Aborted" }));
        rejects(&|run| {
            run["phase"] = serde_json::json!({
                "Paused": {
                    "reason": "UserPaused",
                    "detail": "paused",
                    "resume_session": "-x",
                    "view": null,
                    "resumes": "Restart"
                }
            });
        });
        rejects(&|run| {
            run["phase"] = serde_json::json!({
                "Paused": {
                    "reason": "UserPaused",
                    "detail": "paused",
                    "resume_session": null,
                    "view": null
                }
            });
        });
        rejects(&|run| {
            run["stages"] = serde_json::json!([{ "label": "land", "kind": "Land" }]);
            run["phase"] = serde_json::json!({
                "ConfirmingMerge": {
                    "pr_url": "https://github.com/owner/repo/pull/42",
                    "expected_head": "1".repeat(40)
                }
            });
        });
        rejects(&|run| {
            run["stages"] = serde_json::json!([{ "label": "land", "kind": "Land" }]);
            run["phase"] = serde_json::json!({
                "Landing": { "WaitingPr": {
                    "expected_head": "not an oid",
                    "pushed_at_secs": 1,
                    "settle_skipped": false,
                    "turn": "Unasked"
                } }
            });
        });
        let streak_of = |since_secs: u64, heard_secs: u64, snapshots: u32| {
            move |run: &mut serde_json::Value| {
                run["stages"] = serde_json::json!([{ "label": "land", "kind": "Land" }]);
                run["phase"] = serde_json::json!({
                    "Landing": { "WaitingPr": {
                        "expected_head": "1".repeat(40),
                        "pushed_at_secs": 1,
                        "settle_skipped": false,
                        "unknown_streak": {
                            "since_secs": since_secs,
                            "heard_secs": heard_secs,
                            "snapshots": snapshots
                        },
                        "turn": "Unasked"
                    } }
                });
            }
        };
        for (since_secs, heard_secs, snapshots) in [(1, 1, 1), (1, 500, PR_UNKNOWN_SNAPSHOTS_MIN)] {
            let mut raw = saved.clone();
            streak_of(since_secs, heard_secs, snapshots)(&mut raw["flows"][0]);
            let loaded = serde_json::from_value::<FlowRegistry>(raw).map_err(|why| why.to_string());
            assert!(loaded.is_ok(), "a streak of {snapshots} loads: {loaded:?}");
        }
        for snapshots in [0, PR_UNKNOWN_SNAPSHOTS_MIN + 1] {
            rejects(&streak_of(1, 500, snapshots));
        }
        rejects(&streak_of(500, 1, PR_UNKNOWN_SNAPSHOTS_MIN));
        rejects(&streak_of(1, 2, 1));
        rejects(&|run| {
            run["stages"][0] = serde_json::json!({
                "label": "implement",
                "kind": { "Agent": { "Implement": { "prompt": " " } } }
            });
        });
    }

    #[test]
    fn every_pause_reason_and_status_crosses_the_wire_and_back() {
        for reason in PauseReason::ALL {
            let raw = i32::from(reason.to_api());
            assert_eq!(PauseReason::of_api(raw), Ok(reason));
        }
        assert!(PauseReason::of_api(api::FlowPauseReason::Unspecified.into()).is_err());
        assert!(PauseReason::of_api(999).is_err());
        for status in [
            FlowStatus::Queued,
            FlowStatus::Running,
            FlowStatus::StoppingForTakeOver,
            FlowStatus::WaitingInteractive,
            FlowStatus::ConfirmMerge,
            FlowStatus::Paused {
                reason: PauseReason::DirtyTree,
                taken_over: false,
                notice_dismissed: false,
            },
            FlowStatus::Paused {
                reason: PauseReason::StepFailed,
                taken_over: true,
                notice_dismissed: true,
            },
            FlowStatus::Merged,
            FlowStatus::PrOpen,
            FlowStatus::Reviewed,
        ] {
            let wire = api::FlowSummary {
                status: Some(status.to_api_status()),
                ..api::FlowSummary::default()
            };
            assert_eq!(FlowStatus::of_api_summary(&wire), Ok(status));
        }
        assert!(FlowStatus::of_api_summary(&api::FlowSummary::default()).is_err());
        assert_eq!(FlowStatus::PrOpen.kind(), FlowBadgeKind::PrOpen);
        assert_eq!(FlowStatus::Reviewed.kind(), FlowBadgeKind::Reviewed);
    }

    #[test]
    fn git_oids_and_session_ids_parse_only_their_own_shape() {
        assert!(GitOid::parse(&"a".repeat(40)).is_ok());
        assert!(GitOid::parse(&"0".repeat(64)).is_ok());
        for bad in ["", "h1", &"A".repeat(40), &"a".repeat(39), &"g".repeat(40)] {
            assert!(GitOid::parse(bad).is_err(), "{bad:?} is no oid");
        }
        assert!(SessionId::parse("2f6c-41aa").is_ok());
        assert!(SessionId::parse("/tmp/pi-1.jsonl").is_ok());
        for bad in ["", " s", "s\n", "--resume", "-x"] {
            assert!(SessionId::parse(bad).is_err(), "{bad:?} is no session id");
        }
    }

    #[test]
    fn the_implement_prompt_rides_on_the_first_stage_and_only_there() {
        let entry = FlowEntry::Implement {
            prompt: "Tackle #872".to_owned(),
            pr: PrOpening::Draft,
        };
        let stages = FlowSpec::default_spec().effective_stages(entry).unwrap();
        assert_eq!(
            stages[0].kind,
            RunStageKind::Agent(AgentStage::Implement {
                prompt: ImplementPrompt::parse("Tackle #872".to_owned()).unwrap(),
                pr: PrOpening::Ready,
            })
        );
        let from_pr = FlowSpec::default_spec()
            .effective_stages(FlowEntry::PullRequest)
            .unwrap();
        assert!(from_pr.iter().all(|stage| !matches!(
            stage.kind,
            RunStageKind::Agent(AgentStage::Implement { .. })
        )));
        let mut late = from_pr;
        late.insert(
            1,
            RunStage {
                effort: None,
                label: FlowLabel::parse("stage label", "implement").unwrap(),
                kind: RunStageKind::Agent(AgentStage::Implement {
                    prompt: ImplementPrompt::parse("late".to_owned()).unwrap(),
                    pr: PrOpening::Ready,
                }),
            },
        );
        assert!(validate_run_stages("default", &late, FlowKind::Ship).is_err());
    }

    #[test]
    fn only_an_unattended_flow_that_lands_opens_its_pull_request_as_a_draft() {
        let opening = |spec: FlowSpec, mode: FlowMode, asked: PrOpening| {
            let (run, effects) = FlowRun::start(
                wt(2),
                spec,
                mode,
                FlowHarness::ClaudeCode,
                FlowEntry::Implement {
                    prompt: "Tackle #1346".to_owned(),
                    pr: asked,
                },
            )
            .unwrap();
            let RunStageKind::Agent(AgentStage::Implement { pr, .. }) = &run.stages[0].kind else {
                panic!("an implement flow starts with implement: {:?}", run.stages);
            };
            let opened = match effects.as_slice() {
                [
                    FlowEffect::OpenUnattendedStage {
                        stage: UnattendedStage::Ship(AgentStage::Implement { pr, .. }),
                        ..
                    }
                    | FlowEffect::OpenInteractiveStage {
                        stage: AgentStage::Implement { pr, .. },
                        ..
                    },
                ] => *pr,
                other => panic!("implement opens first: {other:?}"),
            };
            assert_eq!(opened, *pr, "the step runs as the stage says");
            opened
        };
        assert_eq!(
            opening(
                FlowSpec::default_spec(),
                FlowMode::Unattended,
                PrOpening::Draft
            ),
            PrOpening::Draft
        );
        assert_eq!(
            opening(
                FlowSpec::default_spec(),
                FlowMode::Unattended,
                PrOpening::Ready
            ),
            PrOpening::Ready,
            "a branch that already has a pull request keeps it as it is"
        );
        assert_eq!(
            opening(
                FlowSpec::default_spec(),
                FlowMode::Interactive,
                PrOpening::Draft
            ),
            PrOpening::Ready
        );
        let mut unlanded = FlowSpec::default_spec();
        unlanded
            .stages
            .retain(|stage| stage.kind != StageKind::Land);
        assert_eq!(
            opening(unlanded.clone(), FlowMode::Unattended, PrOpening::Draft),
            PrOpening::Ready
        );

        let mut drafted = unlanded
            .effective_stages(FlowEntry::Implement {
                prompt: "Tackle #1346".to_owned(),
                pr: PrOpening::Draft,
            })
            .unwrap();
        let RunStageKind::Agent(AgentStage::Implement { pr, .. }) = &mut drafted[0].kind else {
            panic!("an implement flow starts with implement");
        };
        *pr = PrOpening::Draft;
        assert!(
            validate_run_stages("default", &drafted, FlowKind::Ship).is_err(),
            "no land stage would mark the draft ready"
        );
    }

    fn land_only(mode: FlowMode) -> FlowRun {
        let mut spec = FlowSpec::default_spec();
        spec.stages = vec![StageSpec {
            effort: None,
            label: "land".to_owned(),
            kind: StageKind::Land,
        }];
        let (run, effects) = FlowRun::start(
            wt(9),
            spec,
            mode,
            FlowHarness::ClaudeCode,
            FlowEntry::PullRequest,
        )
        .unwrap();
        assert_eq!(
            effects,
            vec![FlowEffect::PushIfAhead {
                worktree: wt(9),
                mark_ready: None,
            }]
        );
        run
    }

    fn landing_in(registry: &mut FlowRegistry, worktree: u64, mode: FlowMode, head: char) {
        let mut spec = FlowSpec::default_spec();
        spec.stages = vec![StageSpec {
            effort: None,
            label: "land".to_owned(),
            kind: StageKind::Land,
        }];
        let effects = registry
            .start(
                wt(worktree),
                spec,
                mode,
                FlowHarness::ClaudeCode,
                FlowEntry::PullRequest,
            )
            .unwrap();
        assert_eq!(
            effects,
            vec![FlowEffect::PushIfAhead {
                worktree: wt(worktree),
                mark_ready: None,
            }]
        );
        registry.handle(
            wt(worktree),
            FlowEvent::PushFinished {
                result: Ok(pushed(oid(head))),
                now_secs: 1000,
            },
            0,
        );
    }

    fn green(head: char, merge_state: MergeStateStatus) -> PrSnapshot {
        pr(
            head,
            PrState::Open,
            Mergeable::Mergeable,
            merge_state,
            0,
            0,
            3,
        )
    }

    fn polled(
        registry: &mut FlowRegistry,
        worktree: u64,
        snapshot: PrSnapshot,
        now_secs: u64,
    ) -> Vec<FlowEffect> {
        registry.handle(
            wt(worktree),
            FlowEvent::PrSnapshot { snapshot, now_secs },
            now_secs,
        )
    }

    fn merged_after_its_rebase(registry: &mut FlowRegistry, worktree: u64, new_head: char) {
        let new_head_oid = oid(new_head);
        registry.handle(
            wt(worktree),
            FlowEvent::RebaseFinished(RebaseOutcome::Clean {
                new_head: new_head_oid.clone(),
            }),
            0,
        );
        registry.handle(
            wt(worktree),
            FlowEvent::LeasePushFinished {
                result: Ok(pushed(new_head_oid.clone())),
                now_secs: 2000,
            },
            0,
        );
        let effects = polled(
            registry,
            worktree,
            green(new_head, MergeStateStatus::Clean),
            2100,
        );
        assert!(
            matches!(effects.as_slice(), [FlowEffect::MergePr { expected_head, .. }] if *expected_head == new_head_oid),
            "{effects:?}"
        );
        registry.handle(
            wt(worktree),
            FlowEvent::MergeFinished {
                outcome: MergeOutcome::Merged,
                now_secs: 2110,
            },
            0,
        );
        assert!(!registry.get(wt(worktree)).unwrap().is_active());
    }

    fn rebases(worktree: u64) -> Vec<FlowEffect> {
        vec![FlowEffect::RunRebase {
            worktree: wt(worktree),
        }]
    }

    const WORKFLOW_SCOPE_REFUSAL: &str = "gh pr merge: GraphQL: refusing to allow an OAuth App \
        to create or update workflow `.github/workflows/ci.yaml` without `workflow` scope";

    fn merge_attempted(registry: &mut FlowRegistry, worktree: u64, at_secs: u64) {
        let effects = polled(
            registry,
            worktree,
            green('a', MergeStateStatus::Clean),
            at_secs,
        );
        assert!(
            matches!(effects.as_slice(), [FlowEffect::MergePr { .. }]),
            "{effects:?}"
        );
        let paused = registry.handle(
            wt(worktree),
            FlowEvent::MergeFinished {
                outcome: MergeOutcome::Failed(WORKFLOW_SCOPE_REFUSAL.to_owned()),
                now_secs: at_secs + 1,
            },
            at_secs + 1,
        );
        assert!(
            matches!(paused.as_slice(), [FlowEffect::Alert { urgent: true, .. }]),
            "{paused:?}"
        );
    }

    fn resumed_to_merge(registry: &mut FlowRegistry, worktree: u64, at_secs: u64) {
        assert_eq!(
            registry
                .control(wt(worktree), FlowControl::Resume, at_secs)
                .unwrap(),
            vec![FlowEffect::PushIfAhead {
                worktree: wt(worktree),
                mark_ready: None,
            }]
        );
        registry.handle(
            wt(worktree),
            FlowEvent::PushFinished {
                result: Ok(pushed(oid('a'))),
                now_secs: at_secs + 1,
            },
            at_secs + 1,
        );
    }

    fn queue_spec(land_only: bool) -> FlowSpec {
        let mut spec = FlowSpec::default_spec();
        if land_only {
            spec.stages = vec![StageSpec {
                effort: None,
                label: "land".to_owned(),
                kind: StageKind::Land,
            }];
        }
        spec
    }

    fn started(registry: &mut FlowRegistry, worktree: u64, land_only: bool) -> Vec<FlowEffect> {
        registry
            .start(
                wt(worktree),
                queue_spec(land_only),
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::PullRequest,
            )
            .unwrap()
    }

    fn opens_its_step(effects: &[FlowEffect], worktree: u64) -> bool {
        matches!(
            effects,
            [FlowEffect::OpenUnattendedStage { worktree: opened, .. }] if *opened == wt(worktree)
        )
    }

    fn queued_as(registry: &FlowRegistry, worktree: u64) -> String {
        let summary = registry.summary(wt(worktree)).unwrap();
        assert_eq!(summary.status, FlowStatus::Queued);
        assert_eq!(summary.badge, "queued");
        assert_eq!(summary.controls, [FlowControl::Abort]);
        summary.detail.unwrap()
    }

    #[test]
    fn overnight_admission_obeys_slots_and_never_defers_to_the_unmetered_queue() {
        let mut registry = FlowRegistry::default();
        registry.place(BTreeMap::new());
        registry.set_slots(FlowSlots::of(1, 1).unwrap());
        let ship = |registry: &mut FlowRegistry, id| {
            let issue =
                GitHubIssuePage::parse(&format!("https://github.com/owner/repo/issues/{id}"))
                    .unwrap();
            registry.start_overnight(
                wt(id),
                queue_spec(false),
                FlowHarness::ClaudeCode,
                &issue,
                100,
            )
        };
        started(&mut registry, 1, false);
        assert!(!registry.summary(wt(1)).unwrap().overnight);
        assert!(registry.check_overnight_capacity(None).is_err());
        let project = ProjectId::of(1).unwrap();
        registry.place(BTreeMap::from([(wt(1), project), (wt(2), project)]));
        registry.set_slots(FlowSlots::of(2, 1).unwrap());
        assert!(registry.check_overnight_capacity(None).is_ok());
        assert!(registry.check_overnight_capacity(Some(project)).is_err());
        assert_eq!(ship(&mut registry, 2), Ok(None));
        assert_eq!(registry.queued(), [] as [WorktreeId; 0]);
        registry.control(wt(1), FlowControl::Abort, 101).unwrap();
        assert!(opens_its_step(&ship(&mut registry, 2).unwrap().unwrap(), 2));
        assert!(registry.summary(wt(2)).unwrap().overnight);
        assert!(ship(&mut registry, 2).is_err());
        registry.set_slots(FlowSlots::UNLIMITED);
        assert_eq!(ship(&mut registry, 3), Ok(None));
        assert!(registry.get(wt(3)).is_none());
        assert_eq!(registry.retry_overnight_read(wt(2), 101), None);
    }

    #[test]
    fn overnight_only_retries_a_safe_pause_once_even_across_restart() {
        let mut registry = FlowRegistry::default();
        let issue = GitHubIssuePage::parse("https://github.com/owner/repo/issues/42").unwrap();
        registry
            .start_overnight(
                wt(1),
                queue_spec(false),
                FlowHarness::Antigravity,
                &issue,
                100,
            )
            .unwrap()
            .unwrap();
        let run = registry.flows.get_mut(&wt(1)).unwrap();
        run.stage_index = (run.stages.len() - 1) as u32;
        let pause =
            |reason| FlowPhase::Paused(PauseState::bare_restart(reason, "unreadable".to_owned()));
        run.phase = pause(PauseReason::ChecksFetchFailed);
        assert_eq!(run.overnight_retry(), None);
        run.local_checkout = Some(pushed(oid('a')));
        run.wait_for_pr(oid('a'), 100, WaitTurn::Unasked, &mut Vec::new());
        run.start_fix_checks(oid('a'), page(), None, &mut Vec::new());
        assert_eq!(run.fix_checks_attempts, 1);
        run.handle(FlowEvent::ChecksFetched(Err("unreadable".to_owned())));
        assert_eq!(run.fix_checks_attempts, 0);
        assert_eq!(run.overnight_retry(), Some(PauseReason::ChecksFetchFailed));
        for reason in PauseReason::ALL {
            let mut copy = registry.clone();
            copy.flows.get_mut(&wt(1)).unwrap().phase = pause(reason);
            let safe = matches!(
                reason,
                PauseReason::ChecksFetchFailed | PauseReason::PullRequestStateUnknown
            );
            assert_eq!(
                copy.get(wt(1)).unwrap().overnight_retry(),
                safe.then_some(reason),
                "{reason:?}"
            );
        }
        let reason = PauseReason::ChecksFetchFailed;
        registry.flows.get_mut(&wt(1)).unwrap().phase = pause(reason);
        let mut manual = registry.clone();
        manual.flows.get_mut(&wt(1)).unwrap().overnight = None;
        assert_eq!(manual.retry_overnight_read(wt(1), 101), None);
        assert_eq!(
            registry.retry_overnight_read(wt(1), 101),
            Some(vec![FlowEffect::PollPr { worktree: wt(1) }])
        );
        assert!(matches!(registry.get(wt(1)).unwrap().phase(),
            FlowPhase::Landing(LandState::WaitingPr { expected_head, .. }) if *expected_head == oid('a')
        ));
        let mut restored: FlowRegistry =
            serde_json::from_slice(&serde_json::to_vec(&registry).unwrap()).unwrap();
        assert_eq!(
            restored.get(wt(1)).unwrap().overnight_issue(),
            Some(issue.url())
        );
        restored.flows.get_mut(&wt(1)).unwrap().phase = pause(reason);
        assert_eq!(restored.retry_overnight_read(wt(1), 102), None);
    }

    #[test]
    fn flows_past_the_machine_limit_queue_and_start_oldest_first_as_slots_free() {
        let mut registry = FlowRegistry::default();
        registry.set_slots(FlowSlots::of(2, 2).unwrap());
        registry.place(BTreeMap::new());

        assert_eq!(
            started(&mut registry, 1, true),
            [FlowEffect::PushIfAhead {
                worktree: wt(1),
                mark_ready: None,
            }]
        );
        assert!(opens_its_step(&started(&mut registry, 2, false), 2));
        assert_eq!(started(&mut registry, 3, false), []);
        assert_eq!(started(&mut registry, 4, false), []);
        assert_eq!(registry.queued(), [wt(3), wt(4)]);
        assert_eq!(
            queued_as(&registry, 3),
            "#1 in the queue: this machine runs 2 flows, at its limit of 2"
        );
        assert!(queued_as(&registry, 4).starts_with("#2 in the queue: "));
        assert!(
            registry.control(wt(3), FlowControl::Resume, 0).is_err(),
            "a queued flow offers only Abort"
        );

        let mut registry: FlowRegistry =
            serde_json::from_value(serde_json::to_value(&registry).unwrap()).unwrap();
        registry.set_slots(FlowSlots::of(2, 2).unwrap());
        registry.place(BTreeMap::new());
        assert_eq!(registry.admit(), [], "the queue outlives luned");
        assert_eq!(registry.queued(), [wt(3), wt(4)]);

        registry.handle(
            wt(1),
            FlowEvent::PushFinished {
                result: Ok(pushed(oid('a'))),
                now_secs: 1000,
            },
            1000,
        );
        let merging = polled(&mut registry, 1, green('a', MergeStateStatus::Clean), 1010);
        assert!(matches!(merging.as_slice(), [FlowEffect::MergePr { .. }]));
        registry.handle(
            wt(1),
            FlowEvent::MergeFinished {
                outcome: MergeOutcome::Merged,
                now_secs: 1020,
            },
            1020,
        );
        assert!(!registry.get(wt(1)).unwrap().is_active());
        assert!(
            opens_its_step(&registry.admit(), 3),
            "a landed flow frees its slot"
        );
        assert_eq!(registry.queued(), [wt(4)]);
        assert!(queued_as(&registry, 4).starts_with("#1 in the queue: "));

        registry.handle(wt(2), FlowEvent::ViewOpened { view: view(20) }, 1030);
        let failed = registry.handle(
            wt(2),
            FlowEvent::TerminalExited {
                view: view(20),
                exit: TerminalExit::Code(1),
                failure: None,
            },
            1040,
        );
        assert!(matches!(failed.as_slice(), [FlowEffect::Alert { .. }]));
        assert_eq!(registry.admit(), [], "a paused flow keeps its slot");

        registry
            .control(wt(2), FlowControl::DismissNotice, 1050)
            .unwrap();
        assert!(
            opens_its_step(&registry.admit(), 4),
            "a dismissed pause lets its slot go"
        );
        assert_eq!(registry.queued(), []);
        assert_eq!(
            registry.control(wt(2), FlowControl::Resume, 1060),
            Err(
                "this machine runs 2 flows, at its limit of 2, so this flow runs no step until \
                 one ends or the limit rises"
                    .to_owned()
            )
        );
        assert!(
            registry
                .summary(wt(2))
                .unwrap()
                .status
                .is_notice_dismissed()
        );

        registry.control(wt(3), FlowControl::Abort, 1070).unwrap();
        assert_eq!(registry.admit(), []);
        assert!(registry.control(wt(2), FlowControl::Resume, 1080).is_ok());
    }

    #[test]
    fn a_full_project_queues_its_own_flows_and_lets_other_projects_by() {
        let project = |id| ProjectId::of(id).unwrap();
        let mut registry = FlowRegistry::default();
        registry.set_slots(FlowSlots::of(3, 1).unwrap());
        registry.place(BTreeMap::from([
            (wt(1), project(1)),
            (wt(2), project(1)),
            (wt(3), project(2)),
        ]));

        assert!(opens_its_step(&started(&mut registry, 1, false), 1));
        assert_eq!(started(&mut registry, 2, false), []);
        assert_eq!(
            queued_as(&registry, 2),
            "#1 in the queue: this project runs 1 flow, at its limit of 1"
        );
        assert!(
            opens_its_step(&started(&mut registry, 3, false), 3),
            "a flow of another project starts past one queued ahead of it"
        );
        assert_eq!(registry.queued(), [wt(2)]);

        registry.control(wt(1), FlowControl::Abort, 10).unwrap();
        assert!(opens_its_step(&registry.admit(), 2));
        assert_eq!(registry.queued(), []);
    }

    #[test]
    fn a_project_limit_waits_until_luned_knows_each_worktree_s_project() {
        let mut registry = FlowRegistry::default();
        registry.set_slots(FlowSlots::of(FLOWS_MAX, 1).unwrap());

        assert_eq!(started(&mut registry, 1, false), []);
        assert_eq!(
            queued_as(&registry, 1),
            "#1 in the queue: luned has not yet learned which project each worktree is in"
        );

        registry.place(BTreeMap::from([(wt(1), ProjectId::of(1).unwrap())]));
        assert!(opens_its_step(&registry.admit(), 1));
    }

    #[test]
    fn a_dismissed_github_wait_resumes_itself_only_once_a_slot_is_free() {
        let mut registry = FlowRegistry::default();
        registry.set_slots(FlowSlots::of(1, FLOWS_MAX).unwrap());
        landing_in(&mut registry, 1, FlowMode::Unattended, 'a');
        let review = MergeStateStatus::Blocked(Blocker::ReviewRequired);
        polled(&mut registry, 1, green('a', review), 1100);
        assert!(registry.get(wt(1)).unwrap().waits_on_github());
        registry
            .control(wt(1), FlowControl::DismissNotice, 1110)
            .unwrap();
        assert!(opens_its_step(&started(&mut registry, 2, false), 2));

        assert_eq!(
            polled(&mut registry, 1, green('a', MergeStateStatus::Clean), 1160),
            [],
            "a cleared wait does not run past the limit"
        );
        assert!(registry.get(wt(1)).unwrap().waits_on_github());

        registry.control(wt(2), FlowControl::Abort, 1170).unwrap();
        let resumed = polled(&mut registry, 1, green('a', MergeStateStatus::Clean), 1220);
        assert!(
            matches!(
                resumed.as_slice(),
                [FlowEffect::Alert { .. }, FlowEffect::PushIfAhead { .. }]
            ),
            "{resumed:?}"
        );
        assert!(registry.get(wt(1)).unwrap().holds_slot());
    }

    #[test]
    fn running_flow_limits_stay_within_the_flows_a_machine_holds() {
        assert_eq!(
            FlowSlots::of(1, 1).map(|slots| (slots.machine(), slots.project())),
            Ok((1, 1))
        );
        assert!(FlowSlots::of(0, 1).is_err());
        assert!(FlowSlots::of(1, 0).is_err());
        assert!(FlowSlots::of(FLOWS_MAX + 1, 1).is_err());
        assert_eq!(FlowSlots::default(), FlowSlots::UNLIMITED);
    }

    #[test]
    fn a_pull_request_waiting_on_a_review_resumes_itself_once_github_lets_it_merge() {
        let mut registry = FlowRegistry::default();
        landing_in(&mut registry, 1, FlowMode::Unattended, 'a');
        let review = MergeStateStatus::Blocked(Blocker::ReviewRequired);
        let paused = polled(&mut registry, 1, green('a', review), 1100);
        assert!(
            matches!(paused.as_slice(), [FlowEffect::Alert { urgent: true, .. }]),
            "{paused:?}"
        );
        let run = registry.get(wt(1)).unwrap();
        assert_eq!(
            run.summary().status.pause_reason(),
            Some(PauseReason::PullRequestBlocked)
        );
        assert!(run.waits_on_github());
        assert!(!run.expects_pr_snapshots());

        assert_eq!(polled(&mut registry, 1, green('a', review), 1160), vec![]);
        assert!(registry.get(wt(1)).unwrap().waits_on_github());

        let resumed = polled(&mut registry, 1, green('a', MergeStateStatus::Clean), 1220);
        let [
            FlowEffect::Alert {
                title,
                detail,
                urgent: false,
                ..
            },
            FlowEffect::PushIfAhead {
                worktree,
                mark_ready: None,
            },
        ] = resumed.as_slice()
        else {
            panic!("the cleared wait lands again: {resumed:?}");
        };
        assert_eq!(title, "Flow resumed itself");
        assert_eq!(detail, "GitHub no longer blocks the merge");
        assert_eq!(*worktree, wt(1));
        assert!(!registry.get(wt(1)).unwrap().waits_on_github());
    }

    #[test]
    fn only_a_github_wait_the_flow_did_not_hand_over_watches_github() {
        let mut registry = FlowRegistry::default();
        landing_in(&mut registry, 1, FlowMode::Unattended, 'a');
        let draft = pr(
            'a',
            PrState::Draft,
            Mergeable::Mergeable,
            MergeStateStatus::Draft,
            0,
            0,
            3,
        );
        polled(&mut registry, 1, draft.clone(), 1100);
        assert_eq!(
            registry.summary(wt(1)).unwrap().status.pause_reason(),
            Some(PauseReason::PullRequestDraft)
        );
        assert_eq!(polled(&mut registry, 1, draft, 1160), vec![]);
        registry
            .control(wt(1), FlowControl::TakeOver, 1170)
            .unwrap();
        registry.handle(
            wt(1),
            FlowEvent::TakeOverOpened(TakeOverConfirmed::Agent),
            1171,
        );
        assert!(!registry.get(wt(1)).unwrap().waits_on_github());
        assert_eq!(
            polled(&mut registry, 1, green('a', MergeStateStatus::Clean), 1220),
            vec![]
        );

        for reason in PauseReason::ALL {
            let mut run = land_only(FlowMode::Unattended);
            run.last_pr_url = Some(page());
            run.phase =
                FlowPhase::Paused(PauseState::bare_restart(reason, "it stopped".to_owned()));
            assert_eq!(run.waits_on_github(), reason.watches_github(), "{reason:?}");
        }
    }

    #[test]
    fn a_merge_refused_for_a_missing_workflow_scope_says_how_to_grant_it() {
        let mut registry = FlowRegistry::default();
        landing_in(&mut registry, 1, FlowMode::Unattended, 'a');
        merge_attempted(&mut registry, 1, 1100);
        let summary = registry.summary(wt(1)).unwrap();
        assert_eq!(
            summary.status.pause_reason(),
            Some(PauseReason::MergeFailed)
        );
        let detail = summary.detail.unwrap();
        assert!(
            detail.contains("; run `gh auth refresh -s workflow`, then resume"),
            "{detail}"
        );
        assert_eq!(summary.controls.first(), Some(&FlowControl::Resume));
    }

    #[test]
    fn a_resume_that_ends_in_the_same_pause_within_a_minute_is_not_offered_again() {
        let mut registry = FlowRegistry::default();
        landing_in(&mut registry, 1, FlowMode::Unattended, 'a');
        merge_attempted(&mut registry, 1, 1100);
        resumed_to_merge(&mut registry, 1, 1110);
        let repeated = polled(&mut registry, 1, green('a', MergeStateStatus::Clean), 1140);
        assert!(
            matches!(repeated.as_slice(), [FlowEffect::MergePr { .. }]),
            "{repeated:?}"
        );
        let alerts = registry.handle(
            wt(1),
            FlowEvent::MergeFinished {
                outcome: MergeOutcome::Failed(WORKFLOW_SCOPE_REFUSAL.to_owned()),
                now_secs: 1141,
            },
            1141,
        );
        let [FlowEffect::Alert { detail: said, .. }] = alerts.as_slice() else {
            panic!("the repeated pause alerts once: {alerts:?}");
        };
        let summary = registry.summary(wt(1)).unwrap();
        assert_eq!(summary.detail.as_deref(), Some(said.as_str()));
        assert!(
            said.contains("; run `gh auth refresh -s workflow`, then retry the step"),
            "{said}"
        );
        assert_eq!(summary.controls.first(), Some(&FlowControl::RetryStep));
        assert!(!summary.controls.contains(&FlowControl::Resume));
        assert!(!summary.controls.contains(&FlowControl::AutoRest));
        assert!(
            registry
                .control(wt(1), FlowControl::Resume, 1150)
                .unwrap_err()
                .contains("is not available")
        );

        let saved = serde_json::to_value(&registry).unwrap();
        let reloaded: FlowRegistry = serde_json::from_value(saved).unwrap();
        assert_eq!(reloaded, registry);
        assert!(
            !reloaded
                .summary(wt(1))
                .unwrap()
                .controls
                .contains(&FlowControl::Resume)
        );

        assert_eq!(
            registry
                .control(wt(1), FlowControl::RetryStep, 1160)
                .unwrap(),
            vec![FlowEffect::PushIfAhead {
                worktree: wt(1),
                mark_ready: None,
            }]
        );
    }

    #[test]
    fn a_resume_that_ends_in_another_pause_or_after_a_minute_is_offered_again() {
        let mut later = FlowRegistry::default();
        landing_in(&mut later, 1, FlowMode::Unattended, 'a');
        merge_attempted(&mut later, 1, 1100);
        resumed_to_merge(&mut later, 1, 1110);
        merge_attempted(&mut later, 1, 1200);
        let summary = later.summary(wt(1)).unwrap();
        assert_eq!(summary.controls.first(), Some(&FlowControl::Resume));

        let mut other = FlowRegistry::default();
        landing_in(&mut other, 1, FlowMode::Unattended, 'a');
        merge_attempted(&mut other, 1, 1100);
        resumed_to_merge(&mut other, 1, 1110);
        polled(&mut other, 1, green('a', MergeStateStatus::Clean), 1140);
        other.handle(
            wt(1),
            FlowEvent::MergeFinished {
                outcome: MergeOutcome::Failed("Pull request is not mergeable".to_owned()),
                now_secs: 1141,
            },
            1141,
        );
        let summary = other.summary(wt(1)).unwrap();
        assert_eq!(
            summary.status.pause_reason(),
            Some(PauseReason::MergeFailed)
        );
        assert_eq!(summary.controls.first(), Some(&FlowControl::Resume));
    }

    #[test]
    fn a_step_that_goes_quiet_resumes_its_session_once_with_a_nudge_then_pauses() {
        let (mut run, _) = FlowRun::start(
            wt(1),
            FlowSpec::default_spec(),
            FlowMode::Unattended,
            FlowHarness::ClaudeCode,
            FlowEntry::PullRequest,
        )
        .unwrap();
        let idle = StepFailure::Idle {
            limit_secs: NonZeroU64::new(60).unwrap(),
        };
        run.handle(FlowEvent::ViewOpened { view: view(10) });
        run.handle(FlowEvent::SessionCaptured {
            view: view(10),
            session_id: "sess-1".to_owned(),
        });
        let healed = run.handle(FlowEvent::TerminalExited {
            view: view(10),
            exit: TerminalExit::Code(1),
            failure: Some(idle.clone()),
        });
        let [
            FlowEffect::Alert {
                title,
                detail,
                urgent: false,
                ..
            },
            FlowEffect::OpenUnattendedStage {
                resume: Some(resume),
                replaces: Some(replaced),
                ..
            },
        ] = healed.as_slice()
        else {
            panic!("the first idle-out resumes the session: {healed:?}");
        };
        assert_eq!(title, "Flow resumed itself");
        assert_eq!(
            detail,
            "review was idle past its 1m limit; it nudged the same session once"
        );
        assert_eq!(resume.session, session("sess-1"));
        assert_eq!(resume.nudge, Nudge::WentQuiet);
        assert_eq!(*replaced, view(10));
        assert!(run.is_active());

        let saved = serde_json::to_value(&run).unwrap();
        let loaded: FlowRun = serde_json::from_value(saved).unwrap();
        assert_eq!(loaded, run);

        run.handle(FlowEvent::ViewOpened { view: view(11) });
        let paused = run.handle(FlowEvent::TerminalExited {
            view: view(11),
            exit: TerminalExit::Code(1),
            failure: Some(idle),
        });
        assert!(
            matches!(paused.as_slice(), [FlowEffect::Alert { urgent: true, .. }]),
            "the second idle-out pauses: {paused:?}"
        );
        let summary = run.summary();
        assert_eq!(summary.status.pause_reason(), Some(PauseReason::StepFailed));
        assert_eq!(summary.controls.first(), Some(&FlowControl::Resume));

        let resumed = run.control(FlowControl::Resume).unwrap();
        let [
            FlowEffect::OpenUnattendedStage {
                resume: Some(resume),
                ..
            },
        ] = resumed.as_slice()
        else {
            panic!("resume continues the session: {resumed:?}");
        };
        assert_eq!(
            resume.nudge,
            Nudge::Stopped("review was idle past its 1m limit".to_owned())
        );

        run.handle(FlowEvent::ViewOpened { view: view(12) });
        run.handle(FlowEvent::TerminalExited {
            view: view(12),
            exit: TerminalExit::Code(1),
            failure: Some(StepFailure::Idle {
                limit_secs: NonZeroU64::new(60).unwrap(),
            }),
        });
        assert_eq!(
            run.summary().status.pause_reason(),
            Some(PauseReason::StepFailed),
            "a resumed step has spent its one nudge"
        );
    }

    #[test]
    fn a_rebase_step_that_goes_quiet_is_nudged_and_a_resumed_one_hears_why_it_stopped() {
        let mut run = resolving_rebase();
        run.handle(FlowEvent::SessionCaptured {
            view: view(90),
            session_id: "sess-rebase".to_owned(),
        });
        let healed = run.handle(FlowEvent::TerminalExited {
            view: view(90),
            exit: TerminalExit::Code(1),
            failure: Some(StepFailure::Idle {
                limit_secs: NonZeroU64::new(60).unwrap(),
            }),
        });
        let [
            FlowEffect::Alert { urgent: false, .. },
            FlowEffect::OpenUnattendedHelper {
                prompt,
                resume_session: Some(resumed),
                ..
            },
        ] = healed.as_slice()
        else {
            panic!("the first idle-out resumes the rebase session: {healed:?}");
        };
        assert_eq!(resumed.as_str(), "sess-rebase");
        assert_eq!(
            *prompt,
            format!("{} {CONTINUE_REBASE_PROMPT}", Nudge::WentQuiet.lead())
        );

        run.handle(FlowEvent::ViewOpened { view: view(91) });
        run.handle(FlowEvent::TerminalExited {
            view: view(91),
            exit: TerminalExit::Code(1),
            failure: Some(StepFailure::Said(StepSaid::folded("claude exited"))),
        });
        assert_eq!(
            run.summary().status.pause_reason(),
            Some(PauseReason::StepFailed)
        );
        let resumed = run.control(FlowControl::Resume).unwrap();
        let [FlowEffect::OpenUnattendedHelper { prompt, .. }] = resumed.as_slice() else {
            panic!("resume continues the rebase session: {resumed:?}");
        };
        assert!(
            prompt.starts_with("Your previous run stopped: rebase 1 failed: claude exited."),
            "{prompt}"
        );
    }

    #[test]
    fn a_queued_rebase_continuation_saved_without_a_nudge_loads_and_a_long_one_does_not() {
        let step = ContinuingStep {
            view: None,
            view_name: "rebase 1".to_owned(),
            session_id: session("sess-rebase"),
        };
        let mut saved = serde_json::to_value(RebaseResume::ContinueRebase {
            onto: "refs/remotes/origin/main".to_owned(),
            step,
            nudge: Nudge::WentQuiet,
        })
        .unwrap();
        saved["ContinueRebase"]
            .as_object_mut()
            .unwrap()
            .remove("nudge");
        let RebaseResume::ContinueRebase { nudge, .. } =
            serde_json::from_value::<RebaseResume>(saved).unwrap()
        else {
            panic!("a continuation loads as a continuation");
        };
        assert_eq!(nudge, Nudge::rebase_stopped_unsaid());
        assert_eq!(nudge.validate(), Ok(()));
        assert!(
            Nudge::Stopped("x".repeat(REASON_BYTES_MAX + 1))
                .validate()
                .is_err()
        );
    }

    #[test]
    fn a_resumed_github_wait_that_pauses_again_still_offers_resume_and_watches() {
        let mut registry = FlowRegistry::default();
        landing_in(&mut registry, 1, FlowMode::Unattended, 'a');
        let review = MergeStateStatus::Blocked(Blocker::ReviewRequired);
        polled(&mut registry, 1, green('a', review), 1100);
        resumed_to_merge(&mut registry, 1, 1110);
        polled(&mut registry, 1, green('a', review), 1140);
        let run = registry.get(wt(1)).unwrap();
        let FlowPhase::Paused(paused) = &run.phase else {
            panic!("the PR is still blocked: {:?}", run.phase);
        };
        assert_eq!(paused.reason(), PauseReason::PullRequestBlocked);
        assert!(!paused.is_repeated(), "a GitHub wait heals itself");
        assert!(run.waits_on_github());
        assert_eq!(
            registry.summary(wt(1)).unwrap().controls.first(),
            Some(&FlowControl::Resume)
        );
    }

    const GRAPHQL_LIMIT: &str =
        "gh pr merge: GraphQL: API rate limit already exceeded for user ID 1.";

    fn merge_limited(registry: &mut FlowRegistry, worktree: u64, at_secs: u64) -> Vec<FlowEffect> {
        let effects = polled(
            registry,
            worktree,
            green('a', MergeStateStatus::Clean),
            at_secs,
        );
        assert!(
            matches!(effects.as_slice(), [FlowEffect::MergePr { .. }]),
            "{effects:?}"
        );
        registry.handle(
            wt(worktree),
            FlowEvent::MergeFinished {
                outcome: MergeOutcome::Failed(GRAPHQL_LIMIT.to_owned()),
                now_secs: at_secs + 1,
            },
            at_secs + 1,
        )
    }

    #[test]
    fn github_s_rate_limit_messages_are_told_from_other_failures() {
        for said in [
            GRAPHQL_LIMIT,
            "gh api: API rate limit exceeded for user ID 1. (HTTP 403)",
            "You have exceeded a secondary rate limit. Please wait a few minutes.",
            "You have triggered an abuse detection mechanism.",
        ] {
            assert!(is_github_rate_limit(said), "{said}");
        }
        for said in [
            "gh pr merge: Pull request is not mergeable",
            "API Error: 429 {\"type\":\"rate_limit_error\"}",
            "Claude usage limit reached",
        ] {
            assert!(!is_github_rate_limit(said), "{said}");
        }
    }

    #[test]
    fn a_utc_clock_reads_hours_and_minutes_of_the_day() {
        assert_eq!(utc_clock(0), "00:00");
        assert_eq!(utc_clock(86_399), "23:59");
        assert_eq!(utc_clock(1_797_184_013), "17:46");
    }

    #[test]
    fn a_merge_refused_for_github_s_rate_limit_waits_for_the_reset_then_lands_again() {
        let mut registry = FlowRegistry::default();
        landing_in(&mut registry, 1, FlowMode::Unattended, 'a');
        let waits = merge_limited(&mut registry, 1, 1100);
        let [
            FlowEffect::Alert {
                title,
                urgent: false,
                about: Alerted::Paused(PauseReason::GitHubRateLimited),
                ..
            },
        ] = waits.as_slice()
        else {
            panic!("a rate limit is a wait, not an urgent pause: {waits:?}");
        };
        assert_eq!(title, "Flow waits for GitHub's rate limit");
        let run = registry.get(wt(1)).unwrap();
        assert_eq!(run.github_limit(), Some(GitHubLimit::Unread));
        let summary = registry.summary(wt(1)).unwrap();
        assert_eq!(summary.badge, "GitHub rate limit");
        assert!(!summary.status.needs_you());
        assert!(summary.status.waits_for_github_limit());
        let detail = summary.detail.unwrap();
        assert!(
            detail.starts_with(&format!("waiting for GitHub's rate limit: {GRAPHQL_LIMIT}")),
            "{detail}"
        );

        let resets_at_secs = 18 * 3600 + 20 * 60;
        let read = registry.handle(wt(1), FlowEvent::GitHubLimitRead { resets_at_secs }, 1102);
        assert_eq!(read, []);
        let run = registry.get(wt(1)).unwrap();
        assert_eq!(
            run.github_limit(),
            Some(GitHubLimit::Resets {
                at_secs: resets_at_secs
            })
        );
        let detail = registry.summary(wt(1)).unwrap().detail.unwrap();
        assert!(
            detail.starts_with("waiting for GitHub's rate limit until 18:20 UTC: gh pr merge"),
            "{detail}"
        );
        assert!(
            detail.contains("it resumes itself once the limit resets"),
            "{detail}"
        );
        registry.handle(
            wt(1),
            FlowEvent::GitHubLimitRead {
                resets_at_secs: resets_at_secs + 60,
            },
            1103,
        );
        assert_eq!(
            registry.get(wt(1)).unwrap().github_limit(),
            Some(GitHubLimit::Resets {
                at_secs: resets_at_secs
            }),
            "a read reset holds for the wait it was read for"
        );

        resumed_to_merge(&mut registry, 1, resets_at_secs);
        let again = merge_limited(&mut registry, 1, resets_at_secs + 10);
        assert!(
            matches!(again.as_slice(), [FlowEffect::Alert { urgent: false, .. }]),
            "{again:?}"
        );
        let run = registry.get(wt(1)).unwrap();
        let FlowPhase::Paused(paused) = &run.phase else {
            panic!("the limit holds again: {:?}", run.phase);
        };
        assert!(!paused.is_repeated(), "a rate limit wait heals itself");
        assert_eq!(run.github_limit(), Some(GitHubLimit::Unread));
    }

    #[test]
    fn a_taken_over_rate_limit_wait_is_the_user_s_and_waits_for_no_reset() {
        let mut registry = FlowRegistry::default();
        landing_in(&mut registry, 1, FlowMode::Unattended, 'a');
        merge_limited(&mut registry, 1, 1100);
        registry.handle(
            wt(1),
            FlowEvent::GitHubLimitRead {
                resets_at_secs: 1200,
            },
            1102,
        );
        registry
            .control(wt(1), FlowControl::TakeOver, 1150)
            .unwrap();
        registry.handle(
            wt(1),
            FlowEvent::TakeOverOpened(TakeOverConfirmed::Agent),
            1151,
        );
        let run = registry.get(wt(1)).unwrap();
        assert_eq!(run.github_limit(), None);
        let summary = registry.summary(wt(1)).unwrap();
        assert!(summary.status.needs_you());
        let detail = summary.detail.unwrap();
        assert!(
            detail.contains(&format!("{ADVICE_LEAD}{TAKEN_OVER_LIMIT_ADVICE}")),
            "a taken-over wait no longer says it resumes itself: {detail}"
        );
    }

    #[test]
    fn a_rate_limit_wait_keeps_its_reset_on_disk_and_no_other_pause_carries_one() {
        let mut registry = FlowRegistry::default();
        landing_in(&mut registry, 1, FlowMode::Unattended, 'a');
        merge_limited(&mut registry, 1, 1100);
        registry.handle(
            wt(1),
            FlowEvent::GitHubLimitRead {
                resets_at_secs: 1200,
            },
            1102,
        );
        let FlowPhase::Paused(paused) = &registry.get(wt(1)).unwrap().phase else {
            panic!("the flow waits");
        };
        assert_eq!(
            registry.summary(wt(1)).unwrap().limit_resets_at_secs,
            Some(1200)
        );
        let mut kept = serde_json::to_value(paused).unwrap();
        assert_eq!(kept["limit_resets_at_secs"], 1200);
        let read: PauseState = serde_json::from_value(kept.clone()).unwrap();
        assert_eq!(&read, paused);

        kept["reason"] = serde_json::json!("AgentQuotaLimited");
        let quota_read: PauseState = serde_json::from_value(kept.clone()).unwrap();
        assert_eq!(quota_read.reason(), PauseReason::AgentQuotaLimited);
        assert_eq!(
            quota_read.agent_quota_limit(),
            Some(AgentQuotaLimit::Resets { at_secs: 1200 })
        );

        kept["reason"] = serde_json::json!("MergeFailed");
        let refused = serde_json::from_value::<PauseState>(kept).unwrap_err();
        assert!(
            refused
                .to_string()
                .contains("cannot wait for a limit reset"),
            "{refused}"
        );

        registry
            .control(wt(1), FlowControl::TakeOver, 1104)
            .unwrap();
        registry.handle(
            wt(1),
            FlowEvent::TakeOverOpened(TakeOverConfirmed::Agent),
            1105,
        );
        let taken_summary = registry.summary(wt(1)).unwrap();
        assert!(taken_summary.status.is_taken_over());
        assert_eq!(taken_summary.limit_resets_at_secs, None);
    }

    #[test]
    fn a_rate_limit_said_by_a_paused_user_or_an_auth_failure_stays_that_pause() {
        let mut registry = FlowRegistry::default();
        landing_in(&mut registry, 1, FlowMode::Unattended, 'a');
        merge_attempted(&mut registry, 1, 1100);
        let run = registry.get(wt(1)).unwrap();
        assert_eq!(run.github_limit(), None, "a scope refusal is no rate limit");
        for reason in [
            PauseReason::UserPaused,
            PauseReason::DaemonRestarted,
            PauseReason::AuthFailed,
        ] {
            let paused = PauseState::bare_restart(reason, GRAPHQL_LIMIT.to_owned());
            assert!(!paused.hits_github_limit(), "{reason:?}");
        }
        let paused = PauseState::bare_restart(PauseReason::RebaseFailed, GRAPHQL_LIMIT.to_owned());
        assert!(paused.hits_github_limit());
    }

    #[test]
    fn taking_over_a_repeated_pause_offers_resume_once_the_user_finishes() {
        let mut registry = FlowRegistry::default();
        landing_in(&mut registry, 1, FlowMode::Unattended, 'a');
        merge_attempted(&mut registry, 1, 1100);
        resumed_to_merge(&mut registry, 1, 1110);
        merge_attempted(&mut registry, 1, 1140);
        assert!(
            !registry
                .summary(wt(1))
                .unwrap()
                .controls
                .contains(&FlowControl::Resume)
        );

        registry
            .control(wt(1), FlowControl::TakeOver, 1150)
            .unwrap();
        registry.handle(
            wt(1),
            FlowEvent::TakeOverOpened(TakeOverConfirmed::Agent),
            1151,
        );
        let summary = registry.summary(wt(1)).unwrap();
        assert_eq!(summary.controls.first(), Some(&FlowControl::Resume));
        assert!(
            summary
                .detail
                .unwrap()
                .contains("run `gh auth refresh -s workflow`, then resume")
        );
    }

    #[test]
    fn flows_of_one_repository_rebase_and_merge_one_at_a_time_first_come_first_served() {
        let mut registry = FlowRegistry::default();
        for (worktree, head) in [(1, 'a'), (2, 'b'), (3, 'c')] {
            landing_in(&mut registry, worktree, FlowMode::Unattended, head);
        }
        let behind = MergeStateStatus::Behind;
        assert_eq!(
            polled(&mut registry, 2, green('b', behind), 1100),
            rebases(2)
        );
        assert_eq!(polled(&mut registry, 1, green('a', behind), 1110), vec![]);
        assert_eq!(polled(&mut registry, 3, green('c', behind), 1120), vec![]);
        assert_eq!(polled(&mut registry, 1, green('a', behind), 1130), vec![]);

        let first = registry.summary(wt(1)).unwrap();
        assert_eq!(first.badge, "1/1 in line");
        assert_eq!(first.status.kind(), FlowBadgeKind::Running);
        assert_eq!(first.status.pause_reason(), None);
        assert_eq!(
            first.detail.as_deref(),
            Some("waiting its turn to land: !42 lands first")
        );
        let last = registry.summary(wt(3)).unwrap();
        assert_eq!(
            last.detail.as_deref(),
            Some("waiting its turn to land: !42 lands first, then 1 more")
        );
        assert_eq!(registry.summaries()[&wt(3)], last);

        merged_after_its_rebase(&mut registry, 2, 'd');
        assert_eq!(polled(&mut registry, 3, green('c', behind), 2200), vec![]);
        assert_eq!(
            registry.summary(wt(3)).unwrap().detail.as_deref(),
            Some("waiting its turn to land: 1 flow is ahead")
        );
        assert_eq!(
            polled(&mut registry, 1, green('a', behind), 2210),
            rebases(1)
        );
        assert_eq!(polled(&mut registry, 3, green('c', behind), 2220), vec![]);
    }

    fn logged(registry: &FlowRegistry, id: u64) -> (LogTone, String) {
        let line = registry.log_line(wt(id)).expect("the ship says something");
        (line.tone(), line.said().to_owned())
    }

    #[test]
    fn a_ship_s_log_says_what_lands_before_it_and_changes_as_ships_ahead_land() {
        let mut registry = FlowRegistry::default();
        for (worktree, head) in [(1, 'a'), (2, 'b'), (3, 'c')] {
            landing_in(&mut registry, worktree, FlowMode::Unattended, head);
        }
        let behind = MergeStateStatus::Behind;
        polled(&mut registry, 2, green('b', behind), 1100);
        assert_eq!(
            logged(&registry, 2),
            (LogTone::Working, "Rebasing".to_owned())
        );
        polled(&mut registry, 1, green('a', behind), 1110);
        polled(&mut registry, 3, green('c', behind), 1120);
        polled(&mut registry, 1, green('a', behind), 1130);
        let waits = |ahead: &str| (LogTone::Waiting, format!("In line to land · {ahead}"));
        assert_eq!(logged(&registry, 1), waits("!42 lands first"));
        assert_eq!(logged(&registry, 3), waits("!42 lands first, then 1 more"));

        merged_after_its_rebase(&mut registry, 2, 'd');
        let (tone, said) = logged(&registry, 2);
        assert_eq!(tone, LogTone::Done);
        assert!(
            said.starts_with("Landed · https://") && said.ends_with("/42"),
            "{said}"
        );
        polled(&mut registry, 3, green('c', behind), 2200);
        assert_eq!(logged(&registry, 3), waits("!42 lands first"));
    }

    #[test]
    fn a_ship_in_line_to_push_with_a_known_pull_request_says_which_one_lands_first() {
        let mut registry = FlowRegistry::default();
        for (worktree, head, number) in [(1, 'a', 7), (2, 'b', 8)] {
            landing_in(&mut registry, worktree, FlowMode::Unattended, head);
            let url = format!("https://github.com/acme/widget/pull/{number}");
            let run = registry.flows.get_mut(&wt(worktree)).unwrap();
            run.last_pr_url = Some(PullPage::parse(&url).unwrap());
        }
        let order = registry.next_land_order();
        let place = PushPlace::Unplaced {
            since_secs: Some(1000),
        };
        registry.flows.get_mut(&wt(2)).unwrap().phase =
            FlowPhase::Landing(LandState::WaitingPush { order, place });
        assert!(registry.push_turn_taken_for(wt(2)));
        assert_eq!(
            logged(&registry, 2),
            (
                LogTone::Waiting,
                "In line to push · !7 lands first".to_owned()
            )
        );
        let row = registry.summary_for(wt(2), &registry.flows[&wt(2)]);
        let waits = "waiting its turn to land: 1 flow is ahead";
        assert_eq!(row.detail.as_deref(), Some(waits));
    }

    #[test]
    fn a_paused_ship_s_log_says_why_and_what_to_do_next() {
        let mut registry = FlowRegistry::default();
        landing_in(&mut registry, 1, FlowMode::Unattended, 'a');
        merge_attempted(&mut registry, 1, 1100);
        let (tone, said) = logged(&registry, 1);
        assert_eq!(tone, LogTone::NeedsYou);
        assert!(said.starts_with("Paused, "), "{said}");
        assert!(
            said.contains("run `gh auth refresh -s workflow`, then resume"),
            "{said}"
        );

        let (review, _) = FlowRun::start_review(
            wt(2),
            FlowPolicy::default_policy(),
            FlowHarness::ClaudeCode,
            ReviewContext::new(
                GitHubPullPage::parse("https://github.com/acme/widget/pull/7").unwrap(),
                GitOid::parse(&"1".repeat(40)).unwrap(),
            ),
            &ReviewSkills::single(SkillName::parse("tigerstyle").unwrap()),
        )
        .unwrap();
        registry.flows.insert(wt(2), review);
        assert_eq!(registry.log_line(wt(2)), None, "a review is no ship");
    }

    #[test]
    fn only_an_unattended_ship_s_step_is_in_its_log_and_taking_it_over_opens_an_agent() {
        let running = |mode| {
            let (mut run, _) = FlowRun::start(
                wt(1),
                FlowSpec::default_spec(),
                mode,
                FlowHarness::ClaudeCode,
                FlowEntry::PullRequest,
            )
            .unwrap();
            run.handle(FlowEvent::ViewOpened { view: view(20) });
            run
        };
        for mode in [FlowMode::Unattended, FlowMode::Interactive] {
            let logs = mode == FlowMode::Unattended;
            let mut run = running(mode);
            assert_eq!(run.log_view(), logs.then(|| view(20)));
            run.control(FlowControl::Pause).unwrap();
            assert_eq!(run.log_view(), logs.then(|| view(20)));
            assert_eq!(run.take_over_opens_agent_immediately(), logs);
            let effects = run.control(FlowControl::TakeOver).unwrap();
            let agent = matches!(
                effects.as_slice(),
                [FlowEffect::OpenTakeOver {
                    opens: TakeOverOpens::Agent { .. },
                    ..
                }]
            );
            assert_eq!(agent, logs, "{effects:?}");
        }
    }

    #[test]
    fn a_flow_up_to_date_out_of_turn_waits_to_merge_and_other_repositories_go_on() {
        let mut registry = FlowRegistry::default();
        for (worktree, head) in [(1, 'a'), (2, 'b'), (3, 'c')] {
            landing_in(&mut registry, worktree, FlowMode::Unattended, head);
        }
        let behind = MergeStateStatus::Behind;
        assert_eq!(
            polled(&mut registry, 1, green('a', behind), 1100),
            rebases(1)
        );
        assert_eq!(
            polled(&mut registry, 2, green('b', MergeStateStatus::Clean), 1110),
            vec![]
        );
        assert!(registry.get(wt(2)).unwrap().awaits_turn());

        let mut elsewhere = green('c', MergeStateStatus::Clean);
        elsewhere.url = PullPage::parse("https://github.com/owner/other/pull/7").unwrap();
        let effects = polled(&mut registry, 3, elsewhere, 1120);
        assert!(
            matches!(effects.as_slice(), [FlowEffect::MergePr { .. }]),
            "{effects:?}"
        );
    }

    #[test]
    fn a_flow_out_of_turn_fixes_its_checks_without_holding_up_the_line_and_keeps_its_place() {
        let mut registry = FlowRegistry::default();
        for (worktree, head) in [(1, 'a'), (2, 'b'), (3, 'c')] {
            landing_in(&mut registry, worktree, FlowMode::Unattended, head);
        }
        let behind = MergeStateStatus::Behind;
        assert_eq!(
            polled(&mut registry, 1, green('a', behind), 1100),
            rebases(1)
        );
        let failing = pr('b', PrState::Open, Mergeable::Mergeable, behind, 0, 1, 2);
        assert_eq!(
            polled(&mut registry, 2, failing, 1110),
            vec![FlowEffect::KeepChecks {
                worktree: wt(2),
                pr_url: page(),
            }]
        );
        assert_eq!(
            registry.get(wt(2)).unwrap().phase.turn_ticket(),
            Some(&TurnTicket {
                pr: page(),
                since_secs: 1110,
            })
        );
        assert!(!registry.get(wt(2)).unwrap().holds_turn());
        assert!(!registry.get(wt(2)).unwrap().awaits_turn());
        let conflicted = pr(
            'c',
            PrState::Open,
            Mergeable::Conflicting,
            MergeStateStatus::Dirty,
            0,
            1,
            2,
        );
        assert_eq!(
            polled(&mut registry, 3, conflicted, 1120),
            vec![],
            "no fix runs on a branch that conflicts with its base"
        );
        assert!(registry.get(wt(3)).unwrap().awaits_turn());

        merged_after_its_rebase(&mut registry, 1, 'd');
        let effects = polled(&mut registry, 3, conflicting('c'), 2200);
        assert_eq!(effects, rebases(3), "a flow fixing CI holds no one up");
        merged_after_its_rebase(&mut registry, 3, 'e');
        assert_eq!(
            registry.get(wt(2)).unwrap().phase.turn_ticket(),
            Some(&TurnTicket {
                pr: page(),
                since_secs: 1110,
            })
        );
    }

    #[test]
    fn the_turn_passes_on_when_its_holder_pauses_and_a_resumed_flow_goes_to_the_back() {
        let mut registry = FlowRegistry::default();
        for (worktree, head) in [(1, 'a'), (2, 'b'), (3, 'c')] {
            landing_in(&mut registry, worktree, FlowMode::Unattended, head);
        }
        let behind = MergeStateStatus::Behind;
        assert_eq!(
            polled(&mut registry, 1, green('a', behind), 1100),
            rebases(1)
        );
        assert_eq!(polled(&mut registry, 2, green('b', behind), 1110), vec![]);
        assert_eq!(polled(&mut registry, 3, green('c', behind), 1120), vec![]);
        registry.handle(
            wt(1),
            FlowEvent::RebaseFinished(RebaseOutcome::Failed("git fetch: no".to_owned())),
            0,
        );
        assert_eq!(
            registry.summary(wt(1)).unwrap().status.pause_reason(),
            Some(PauseReason::RebaseFailed)
        );
        assert_eq!(registry.get(wt(1)).unwrap().phase.turn_ticket(), None);

        registry.control(wt(1), FlowControl::Resume, 1190).unwrap();
        registry.handle(
            wt(1),
            FlowEvent::PushFinished {
                result: Ok(pushed(oid('a'))),
                now_secs: 1200,
            },
            0,
        );
        assert_eq!(polled(&mut registry, 1, green('a', behind), 1210), vec![]);
        assert_eq!(
            polled(&mut registry, 2, green('b', behind), 1220),
            rebases(2)
        );
        merged_after_its_rebase(&mut registry, 2, 'd');
        assert_eq!(polled(&mut registry, 1, green('a', behind), 2200), vec![]);
        assert_eq!(
            polled(&mut registry, 3, green('c', behind), 2210),
            rebases(3)
        );
    }

    #[test]
    fn a_flow_counts_its_rebases_afresh_each_time_it_takes_the_turn() {
        let mut registry = FlowRegistry::default();
        landing_in(&mut registry, 1, FlowMode::Unattended, 'a');
        let behind = MergeStateStatus::Behind;
        assert_eq!(
            polled(&mut registry, 1, green('a', behind), 1100),
            rebases(1)
        );
        registry.handle(wt(1), FlowEvent::RebaseFinished(RebaseOutcome::Already), 0);
        registry.handle(
            wt(1),
            FlowEvent::PushFinished {
                result: Ok(pushed(oid('a'))),
                now_secs: 1200,
            },
            0,
        );
        let failing = pr(
            'a',
            PrState::Open,
            Mergeable::Mergeable,
            MergeStateStatus::Unstable,
            0,
            1,
            2,
        );
        polled(&mut registry, 1, failing, 1300);
        assert_eq!(registry.get(wt(1)).unwrap().rebase_attempts, 1);
        assert_eq!(
            registry.get(wt(1)).unwrap().phase.turn_ticket(),
            Some(&TurnTicket {
                pr: page(),
                since_secs: 1100,
            }),
            "a holder that fixes its CI keeps its place at the front"
        );
        assert!(!registry.get(wt(1)).unwrap().holds_turn());
        registry.handle(
            wt(1),
            FlowEvent::ChecksFetched(Ok(FetchedChecks::Fixable {
                prompt: said("fix it"),
            })),
            0,
        );
        registry.handle(wt(1), FlowEvent::ViewOpened { view: view(10) }, 0);
        registry.handle(
            wt(1),
            FlowEvent::TerminalExited {
                view: view(10),
                exit: TerminalExit::Code(0),
                failure: None,
            },
            0,
        );
        registry.handle(
            wt(1),
            FlowEvent::FixChecksPostConditionsChecked(Ok(FixedChecks::Committed {
                new_head: oid('b'),
            })),
            0,
        );
        registry.handle(
            wt(1),
            FlowEvent::PushFinished {
                result: Ok(pushed(oid('b'))),
                now_secs: 1400,
            },
            0,
        );
        assert_eq!(
            polled(&mut registry, 1, green('b', behind), 1500),
            rebases(1)
        );
        assert_eq!(registry.get(wt(1)).unwrap().rebase_attempts, 1);
    }

    #[test]
    fn an_interactive_flow_keeps_the_turn_while_it_asks_to_merge() {
        let mut registry = FlowRegistry::default();
        landing_in(&mut registry, 1, FlowMode::Interactive, 'a');
        landing_in(&mut registry, 2, FlowMode::Unattended, 'b');
        let effects = polled(&mut registry, 1, green('a', MergeStateStatus::Clean), 1100);
        assert!(
            matches!(
                effects.as_slice(),
                [FlowEffect::Alert { urgent: false, .. }]
            ),
            "{effects:?}"
        );
        assert!(registry.get(wt(1)).unwrap().holds_turn());
        assert_eq!(
            polled(&mut registry, 2, green('b', MergeStateStatus::Behind), 1110),
            vec![]
        );
        registry.control(wt(1), FlowControl::Abort, 1115).unwrap();
        assert_eq!(
            polled(&mut registry, 2, green('b', MergeStateStatus::Behind), 1120),
            rebases(2)
        );
    }

    #[test]
    fn a_flow_whose_own_ci_runs_holds_up_no_one_and_keeps_its_place() {
        let mut registry = FlowRegistry::default();
        for (worktree, head) in [(1, 'a'), (2, 'b'), (3, 'c')] {
            landing_in(&mut registry, worktree, FlowMode::Unattended, head);
        }
        let behind = MergeStateStatus::Behind;
        let failing = pr('c', PrState::Open, Mergeable::Mergeable, behind, 0, 1, 2);
        assert_eq!(
            polled(&mut registry, 1, green('a', behind), 1100),
            rebases(1)
        );
        assert_eq!(polled(&mut registry, 2, green('b', behind), 1110), vec![]);
        polled(&mut registry, 3, failing, 1105);
        registry.handle(
            wt(3),
            FlowEvent::ChecksFetched(Ok(FetchedChecks::Fixable {
                prompt: said("fix it"),
            })),
            0,
        );
        registry.handle(wt(3), FlowEvent::ViewOpened { view: view(30) }, 0);
        registry.handle(
            wt(3),
            FlowEvent::TerminalExited {
                view: view(30),
                exit: TerminalExit::Code(0),
                failure: None,
            },
            0,
        );
        let deferred = registry.handle(
            wt(3),
            FlowEvent::FixChecksPostConditionsChecked(Ok(FixedChecks::Committed {
                new_head: oid('e'),
            })),
            1150,
        );
        assert_eq!(
            deferred,
            vec![FlowEffect::CloseStepView {
                worktree: wt(3),
                view: view(30),
            }],
            "waiting flow must close its step view without pushing behind holder"
        );
        assert!(matches!(
            registry.get(wt(3)).unwrap().phase,
            FlowPhase::Landing(LandState::WaitingPush {
                place: PushPlace::Placed(TurnTicket {
                    since_secs: 1105,
                    ..
                }),
                ..
            })
        ));

        let mut running_ci = FlowRegistry::default();
        for (worktree, head) in [(1, 'a'), (2, 'b'), (3, 'c')] {
            landing_in(&mut running_ci, worktree, FlowMode::Unattended, head);
        }
        assert_eq!(
            polled(&mut running_ci, 1, green('a', behind), 1100),
            rebases(1)
        );
        assert_eq!(polled(&mut running_ci, 3, green('c', behind), 1105), vec![]);
        assert_eq!(polled(&mut running_ci, 2, green('b', behind), 1110), vec![]);
        let pending = pr(
            'c',
            PrState::Open,
            Mergeable::Mergeable,
            MergeStateStatus::Clean,
            1,
            0,
            2,
        );
        assert_eq!(polled(&mut running_ci, 3, pending, 1200), vec![]);
        let fixing = running_ci.summary(wt(3)).unwrap();
        assert_eq!(
            fixing.badge, "1/1 CI",
            "its own CI runs, so it is not in line"
        );
        assert!(matches!(
            running_ci.get(wt(3)).unwrap().phase,
            FlowPhase::Landing(LandState::WaitingPr {
                turn: WaitTurn::Placed(TurnTicket {
                    since_secs: 1105,
                    ..
                }),
                ..
            })
        ));

        merged_after_its_rebase(&mut running_ci, 1, 'd');
        assert_eq!(
            polled(&mut running_ci, 2, green('b', behind), 2200),
            rebases(2),
            "a flow whose CI runs is not ahead in line"
        );
    }

    #[test]
    fn a_deferred_push_keeps_a_checkout_first_seen_after_its_pr_merged() {
        let mut registry = FlowRegistry::default();
        let project = ProjectId::of(1).unwrap();
        registry.set_slots(FlowSlots::of(2, 2).unwrap());
        registry.place(BTreeMap::from([(wt(1), project), (wt(2), project)]));
        assert_eq!(
            started(&mut registry, 1, true),
            [FlowEffect::PushIfAhead {
                worktree: wt(1),
                mark_ready: None,
            }]
        );
        assert_eq!(started(&mut registry, 2, true), []);
        assert!(registry.get(wt(2)).unwrap().phase.awaits_push());
        let mut snapshot = green('b', MergeStateStatus::Clean);
        snapshot.state = PrState::Merged;
        polled(&mut registry, 2, snapshot, 1200);
        let run = registry.get(wt(2)).unwrap();
        assert_eq!(run.phase, FlowPhase::Done(FlowDone::Merged));
        assert!(run.merged_cleanup().is_none());
    }

    #[test]
    fn a_draft_the_flow_opened_is_marked_ready_when_its_push_waits_in_line() {
        let mut registry = FlowRegistry::default();
        let project = ProjectId::of(1).unwrap();
        registry.set_slots(FlowSlots::of(2, 2).unwrap());
        registry.place(BTreeMap::from([(wt(1), project), (wt(2), project)]));
        started(&mut registry, 1, true);
        let mut spec = FlowSpec::default_spec();
        spec.stages
            .retain(|stage| matches!(stage.kind, StageKind::Implement | StageKind::Land));
        registry
            .start(
                wt(2),
                spec,
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::Implement {
                    prompt: "Tackle #1346".to_owned(),
                    pr: PrOpening::Draft,
                },
            )
            .unwrap();
        registry.handle(wt(2), FlowEvent::ViewOpened { view: view(20) }, 1000);
        registry.handle(
            wt(2),
            FlowEvent::SessionCaptured {
                view: view(20),
                session_id: "s-20".to_owned(),
            },
            1000,
        );
        registry.handle(
            wt(2),
            FlowEvent::TerminalExited {
                view: view(20),
                exit: TerminalExit::Code(0),
                failure: None,
            },
            1000,
        );
        let draft = PullPage::parse("https://github.com/owner/repo/pull/43").unwrap();
        let effects = registry.handle(
            wt(2),
            FlowEvent::StagePostConditionsChecked(Ok(StageGatePass::DraftPullRequest(
                draft.clone(),
            ))),
            1000,
        );
        assert!(
            registry.get(wt(2)).unwrap().phase.awaits_push(),
            "{effects:?}"
        );
        let mut snapshot = green('b', MergeStateStatus::Draft);
        snapshot.state = PrState::Draft;
        snapshot.url = draft.clone();
        assert_eq!(polled(&mut registry, 2, snapshot.clone(), 1100), []);
        assert!(
            registry.get(wt(2)).unwrap().phase.awaits_push(),
            "the draft the flow opened waits in line instead of pausing land"
        );

        registry.control(wt(1), FlowControl::Abort, 1150).unwrap();
        assert_eq!(
            polled(&mut registry, 2, snapshot, 1200),
            [FlowEffect::PushIfAhead {
                worktree: wt(2),
                mark_ready: Some(draft.clone()),
            }],
            "its turn pushes and marks the draft ready"
        );
        let effects = registry.handle(
            wt(2),
            FlowEvent::PushFinished {
                result: Ok(pushed(oid('b'))),
                now_secs: 1210,
            },
            1210,
        );
        assert_eq!(effects, [FlowEffect::PollPr { worktree: wt(2) }]);
        assert_eq!(registry.get(wt(2)).unwrap().opened_draft(), None);

        let mut drafted_again = green('b', MergeStateStatus::Draft);
        drafted_again.state = PrState::Draft;
        drafted_again.url = draft;
        polled(&mut registry, 2, drafted_again, 1300);
        assert_eq!(
            registry.summary(wt(2)).unwrap().status.pause_reason(),
            Some(PauseReason::PullRequestDraft),
            "a draft made again after land began still pauses land"
        );
    }

    #[test]
    fn an_external_merge_can_only_clean_the_checkout_that_contributed() {
        let mut waiting = FlowRegistry::default();
        landing_in(&mut waiting, 1, FlowMode::Interactive, 'a');
        let snapshot = green('a', MergeStateStatus::Clean);
        polled(&mut waiting, 1, snapshot.clone(), 1100);
        let mut merged = snapshot;
        merged.state = PrState::Merged;
        let mut other_branch = merged.clone();
        other_branch.location.branch = ShortBranch::parse("other").unwrap();
        let mut other_pr = merged.clone();
        other_pr.url = PullPage::parse("https://github.com/owner/other/pull/42").unwrap();
        let mut other_head = merged.clone();
        other_head.head_oid = oid('b');
        let mut other_folder = merged.clone();
        other_folder.location.folder = Dir::parse("/repo/other-folder").unwrap();
        for changed in [other_branch, other_pr, other_head, other_folder] {
            let mut run = waiting.clone();
            polled(&mut run, 1, changed, 1200);
            assert!(run.get(wt(1)).unwrap().merged_cleanup().is_none());
        }
        polled(&mut waiting, 1, merged, 1200);
        assert_eq!(
            waiting.get(wt(1)).unwrap().merged_cleanup(),
            Some(&MergedCleanup::Remove(pushed(oid('a'))))
        );
        assert_eq!(waiting.retain_worktrees(|_| false), []);
        assert!(waiting.worktree_removed(wt(1)));
        let encoded = serde_json::to_string(&waiting).unwrap();
        let mut waiting: FlowRegistry = serde_json::from_str(&encoded).unwrap();
        assert_eq!(waiting.retain_worktrees(|_| false), []);
        assert_eq!(
            waiting.get(wt(1)).unwrap().merged_cleanup(),
            Some(&MergedCleanup::DeleteBranch(pushed(oid('a'))))
        );
        assert!(waiting.branch_settled(wt(1)));
        let saved = serde_json::to_string(&waiting).unwrap();
        let mut restored: FlowRegistry = serde_json::from_str(&saved).unwrap();
        let mut without_pull = restored.clone();
        without_pull.flows.get_mut(&wt(1)).unwrap().last_pr_url = None;
        let invalid = serde_json::to_string(&without_pull).unwrap();
        assert!(serde_json::from_str::<FlowRegistry>(&invalid).is_err());
        assert_eq!(
            restored.get(wt(1)).unwrap().merged_cleanup(),
            Some(&MergedCleanup::CloseRow(location("feature").folder))
        );
        assert!(!restored.merge_confirmed(wt(1)));
        assert!(!restored.worktree_removed(wt(1)));
        assert!(restored.settle_merged_checkout(wt(1)));
        assert!(!restored.settle_merged_checkout(wt(1)));
    }

    #[test]
    fn an_asking_holder_whose_pull_request_is_merged_on_github_lets_the_turn_go() {
        let mut registry = FlowRegistry::default();
        landing_in(&mut registry, 1, FlowMode::Interactive, 'a');
        landing_in(&mut registry, 2, FlowMode::Unattended, 'b');
        polled(&mut registry, 1, green('a', MergeStateStatus::Clean), 1100);
        assert_eq!(
            polled(&mut registry, 2, green('b', MergeStateStatus::Behind), 1110),
            vec![]
        );
        assert_eq!(
            registry.summary(wt(2)).unwrap().detail.as_deref(),
            Some("waiting its turn to land: !42 lands first, once you merge it")
        );
        assert!(registry.get(wt(1)).unwrap().expects_pr_snapshots());
        let merged = pr(
            'a',
            PrState::Merged,
            Mergeable::Unknown,
            MergeStateStatus::Unknown,
            0,
            0,
            0,
        );
        let effects = polled(&mut registry, 1, merged, 1200);
        assert!(
            matches!(effects.as_slice(), [FlowEffect::Alert { .. }]),
            "{effects:?}"
        );
        assert!(!registry.get(wt(1)).unwrap().is_active());
        assert_eq!(
            polled(&mut registry, 2, green('b', MergeStateStatus::Behind), 1210),
            rebases(2)
        );
    }

    #[test]
    fn a_holder_whose_repository_was_renamed_lets_its_old_turn_go() {
        let mut registry = FlowRegistry::default();
        landing_in(&mut registry, 1, FlowMode::Unattended, 'a');
        landing_in(&mut registry, 2, FlowMode::Unattended, 'b');
        let behind = MergeStateStatus::Behind;
        assert_eq!(
            polled(&mut registry, 1, green('a', behind), 1100),
            rebases(1)
        );
        registry.handle(wt(1), FlowEvent::RebaseFinished(RebaseOutcome::Already), 0);
        registry.handle(
            wt(1),
            FlowEvent::PushFinished {
                result: Ok(pushed(oid('a'))),
                now_secs: 1200,
            },
            0,
        );
        let renamed = |head: char| {
            let mut snapshot = green(head, behind);
            snapshot.url = PullPage::parse("https://github.com/owner/renamed/pull/42").unwrap();
            snapshot
        };
        assert_eq!(polled(&mut registry, 2, renamed('b'), 1300), rebases(2));
        assert_eq!(polled(&mut registry, 1, renamed('a'), 1310), vec![]);
        assert!(registry.get(wt(1)).unwrap().awaits_turn());
        assert!(registry.validate().is_ok());
    }

    #[test]
    fn a_stale_snapshot_from_another_repository_does_not_drop_a_rebasing_holders_turn() {
        let mut registry = FlowRegistry::default();
        landing_in(&mut registry, 1, FlowMode::Unattended, 'a');
        assert_eq!(
            polled(&mut registry, 1, green('a', MergeStateStatus::Behind), 1100),
            rebases(1)
        );
        assert!(registry.get(wt(1)).unwrap().holds_turn());
        let mut stale = green('a', MergeStateStatus::Behind);
        stale.url = PullPage::parse("https://github.com/owner/renamed/pull/42").unwrap();
        assert_eq!(polled(&mut registry, 1, stale, 1110), vec![]);
        assert_eq!(
            registry.get(wt(1)).unwrap().phase.held_turn(),
            Some(&TurnTicket {
                pr: page(),
                since_secs: 1100,
            })
        );
    }

    #[test]
    fn an_asking_holder_updates_its_pr_on_rename_or_joins_the_line_when_taken() {
        let renamed = |head: char, number: u32| {
            let mut snapshot = green(head, MergeStateStatus::Clean);
            snapshot.url =
                PullPage::parse(&format!("https://github.com/owner/renamed/pull/{number}"))
                    .unwrap();
            snapshot
        };

        let mut free_case = FlowRegistry::default();
        landing_in(&mut free_case, 1, FlowMode::Interactive, 'a');
        polled(&mut free_case, 1, green('a', MergeStateStatus::Clean), 1100);
        assert_eq!(polled(&mut free_case, 1, renamed('a', 42), 1200), vec![]);
        let run = free_case.get(wt(1)).unwrap();
        assert_eq!(
            run.phase,
            FlowPhase::ConfirmingMerge {
                turn: TurnTicket {
                    pr: renamed('a', 42).url,
                    since_secs: 1200,
                },
                expected_head: oid('a'),
            }
        );

        let mut taken_case = FlowRegistry::default();
        landing_in(&mut taken_case, 1, FlowMode::Interactive, 'a');
        landing_in(&mut taken_case, 2, FlowMode::Unattended, 'b');
        polled(
            &mut taken_case,
            1,
            green('a', MergeStateStatus::Clean),
            1100,
        );
        let mut behind_renamed = renamed('b', 43);
        behind_renamed.merge_state = MergeStateStatus::Behind;
        assert_eq!(polled(&mut taken_case, 2, behind_renamed, 1150), rebases(2));
        assert_eq!(polled(&mut taken_case, 1, renamed('a', 42), 1200), vec![]);
        let run = taken_case.get(wt(1)).unwrap();
        assert!(matches!(
            run.phase,
            FlowPhase::Landing(LandState::WaitingPr {
                turn: WaitTurn::InLine(TurnTicket {
                    since_secs: 1200,
                    ..
                }),
                ..
            })
        ));
        assert!(taken_case.validate().is_ok());
    }

    #[test]
    fn a_different_pull_request_in_the_same_or_another_repo_steps_confirming_merge_back_to_waiting()
    {
        let mut registry = FlowRegistry::default();
        landing_in(&mut registry, 1, FlowMode::Interactive, 'a');
        polled(&mut registry, 1, green('a', MergeStateStatus::Clean), 1100);
        let mut replaced = green('a', MergeStateStatus::Clean);
        replaced.url = PullPage::parse("https://github.com/owner/repo/pull/99").unwrap();
        assert_eq!(polled(&mut registry, 1, replaced.clone(), 1200), vec![]);
        let run = registry.get(wt(1)).unwrap();
        assert_eq!(run.last_pr_url(), Some(&replaced.url));
        assert!(matches!(
            &run.phase,
            FlowPhase::Landing(LandState::WaitingPr {
                turn: WaitTurn::Held(TurnTicket { pr, since_secs: 1100 }),
                ..
            }) if *pr == replaced.url
        ));

        let mut other_repo = FlowRegistry::default();
        landing_in(&mut other_repo, 1, FlowMode::Interactive, 'a');
        polled(
            &mut other_repo,
            1,
            green('a', MergeStateStatus::Clean),
            1100,
        );
        let mut moved = green('a', MergeStateStatus::Clean);
        moved.url = PullPage::parse("https://github.com/owner/other/pull/99").unwrap();
        assert_eq!(polled(&mut other_repo, 1, moved.clone(), 1200), vec![]);
        let run = other_repo.get(wt(1)).unwrap();
        assert_eq!(run.last_pr_url(), Some(&moved.url));
        assert!(matches!(
            &run.phase,
            FlowPhase::Landing(LandState::WaitingPr {
                turn: WaitTurn::Held(TurnTicket { pr, since_secs: 1200 }),
                ..
            }) if *pr == moved.url
        ));
    }

    #[test]
    fn a_flow_from_a_renamed_repository_does_not_jump_ahead_of_flows_already_in_line() {
        let mut registry = FlowRegistry::default();
        for (worktree, head) in [(1, 'a'), (2, 'b'), (3, 'c')] {
            landing_in(&mut registry, worktree, FlowMode::Unattended, head);
        }
        let behind = MergeStateStatus::Behind;
        assert_eq!(
            polled(&mut registry, 1, green('a', behind), 1100),
            rebases(1)
        );
        registry.handle(wt(1), FlowEvent::RebaseFinished(RebaseOutcome::Already), 0);
        registry.handle(
            wt(1),
            FlowEvent::PushFinished {
                result: Ok(pushed(oid('a'))),
                now_secs: 1150,
            },
            0,
        );
        let renamed = |head: char| {
            let mut snapshot = green(head, behind);
            snapshot.url = PullPage::parse("https://github.com/owner/renamed/pull/42").unwrap();
            snapshot
        };
        assert_eq!(polled(&mut registry, 3, renamed('c'), 1200), rebases(3));
        assert_eq!(polled(&mut registry, 2, renamed('b'), 1250), vec![]);
        assert_eq!(
            registry.get(wt(2)).unwrap().phase.in_line_turn(),
            Some(&TurnTicket {
                pr: renamed('b').url,
                since_secs: 1250,
            })
        );
        registry.control(wt(3), FlowControl::Abort, 1260).unwrap();

        assert_eq!(polled(&mut registry, 1, renamed('a'), 1300), vec![]);
        assert_eq!(
            registry.get(wt(1)).unwrap().phase.in_line_turn(),
            Some(&TurnTicket {
                pr: renamed('a').url,
                since_secs: 1300,
            })
        );
        assert_eq!(polled(&mut registry, 2, renamed('b'), 1310), rebases(2));
    }

    #[test]
    fn an_in_line_flow_whose_head_drifts_steps_out_of_line_so_others_are_not_blocked() {
        let mut registry = FlowRegistry::default();
        for (worktree, head) in [(1, 'a'), (2, 'b'), (3, 'c')] {
            landing_in(&mut registry, worktree, FlowMode::Unattended, head);
        }
        let behind = MergeStateStatus::Behind;
        assert_eq!(
            polled(&mut registry, 1, green('a', behind), 1100),
            rebases(1)
        );
        assert_eq!(polled(&mut registry, 2, green('b', behind), 1110), vec![]);
        assert_eq!(polled(&mut registry, 3, green('c', behind), 1120), vec![]);
        registry.control(wt(1), FlowControl::Abort, 1150).unwrap();

        assert_eq!(
            polled(&mut registry, 2, green('f', behind), 1200),
            vec![FlowEffect::ReconcileRemoteHead {
                worktree: wt(2),
                expected_head: oid('b'),
                base_name: "main".to_owned(),
            }]
        );
        assert!(matches!(
            registry.get(wt(2)).unwrap().phase,
            FlowPhase::Landing(LandState::ReconcilingRemoteHead {
                turn: PushTurn::Placed(TurnTicket {
                    since_secs: 1110,
                    ..
                }),
                ..
            })
        ));
        assert_eq!(
            polled(&mut registry, 3, green('c', behind), 1210),
            rebases(3)
        );
        assert_eq!(
            registry.handle(
                wt(2),
                FlowEvent::RemoteHeadReconciled {
                    outcome: RemoteHeadOutcome::MatchesLocal,
                    now_secs: 1210,
                },
                1210,
            ),
            vec![]
        );
        assert!(matches!(
            registry.get(wt(2)).unwrap().phase,
            FlowPhase::Landing(LandState::WaitingPr {
                turn: WaitTurn::Placed(TurnTicket {
                    since_secs: 1110,
                    ..
                }),
                ..
            })
        ));
    }

    #[test]
    fn resuming_a_paused_rebase_waits_in_line_when_taken_and_resumes_when_free() {
        let mut registry = FlowRegistry::default();
        landing_in(&mut registry, 1, FlowMode::Unattended, 'a');
        let behind = MergeStateStatus::Behind;
        assert_eq!(
            polled(&mut registry, 1, green('a', behind), 1100),
            rebases(1)
        );
        registry.on_daemon_restarted();
        assert!(!registry.get(wt(1)).unwrap().holds_turn());

        landing_in(&mut registry, 2, FlowMode::Unattended, 'b');
        assert_eq!(
            polled(&mut registry, 2, green('b', behind), 1200),
            rebases(2)
        );

        let unavailable = registry
            .control(wt(1), FlowControl::AutoRest, 1205)
            .unwrap_err();
        assert!(
            unavailable.contains("is not available"),
            "unavailable controls fail before turn checks: {unavailable}"
        );

        assert_eq!(
            registry.control(wt(1), FlowControl::Resume, 1210).unwrap(),
            vec![]
        );
        let queued = registry.summary(wt(1)).unwrap();
        assert_eq!(queued.badge, "1/1 in line");
        assert_eq!(
            queued.detail.as_deref(),
            Some("waiting its turn to land: !42 lands first")
        );
        assert_eq!(
            registry.get(wt(1)).unwrap().phase.in_line_turn(),
            Some(&TurnTicket {
                pr: page(),
                since_secs: 1210,
            })
        );
        let saved = serde_json::to_value(&registry).unwrap();
        let reloaded: FlowRegistry = serde_json::from_value(saved).unwrap();
        assert_eq!(reloaded, registry);

        assert_eq!(polled(&mut registry, 1, green('a', behind), 1215), vec![]);

        registry.control(wt(2), FlowControl::Abort, 1220).unwrap();
        assert_eq!(
            polled(&mut registry, 1, green('a', behind), 1230),
            rebases(1)
        );
        assert_eq!(
            registry.get(wt(1)).unwrap().phase.held_turn(),
            Some(&TurnTicket {
                pr: page(),
                since_secs: 1210,
            })
        );

        registry.on_daemon_restarted();
        assert_eq!(
            registry.control(wt(1), FlowControl::Resume, 1240).unwrap(),
            rebases(1)
        );
        assert_eq!(
            registry.get(wt(1)).unwrap().phase.held_turn(),
            Some(&TurnTicket {
                pr: page(),
                since_secs: 1240,
            })
        );
    }

    #[test]
    fn a_queued_resolve_rebase_keeps_its_step_view_across_wait_and_pause() {
        let mut registry = FlowRegistry::default();
        landing_in(&mut registry, 1, FlowMode::Unattended, 'a');
        let behind = MergeStateStatus::Behind;
        assert_eq!(
            polled(&mut registry, 1, green('a', behind), 1100),
            rebases(1)
        );
        registry.handle(
            wt(1),
            FlowEvent::RebaseFinished(RebaseOutcome::Stopped {
                onto: "origin/main".to_owned(),
                prompt: "resolve it".to_owned(),
            }),
            0,
        );
        registry.handle(wt(1), FlowEvent::ViewOpened { view: view(10) }, 0);
        registry.control(wt(1), FlowControl::Pause, 1110).unwrap();

        landing_in(&mut registry, 2, FlowMode::Unattended, 'b');
        assert_eq!(
            polled(&mut registry, 2, green('b', behind), 1120),
            rebases(2)
        );

        assert_eq!(
            registry.control(wt(1), FlowControl::Resume, 1130).unwrap(),
            vec![]
        );
        assert_eq!(registry.get(wt(1)).unwrap().active_view(), Some(view(10)));

        assert_eq!(
            registry.control(wt(1), FlowControl::Pause, 1140).unwrap(),
            vec![]
        );
        assert!(matches!(
            registry.get(wt(1)).unwrap().phase,
            FlowPhase::Paused(PauseState {
                body: PauseBody::Stopped {
                    resumes: StoppedResumes::ResolveRebase {
                        step: PausedStep {
                            view: PausedView::FlowOwned(v),
                            ..
                        },
                        ..
                    },
                    ..
                },
                ..
            }) if v == view(10)
        ));

        assert_eq!(
            registry.control(wt(1), FlowControl::Resume, 1150).unwrap(),
            vec![]
        );
        registry.control(wt(2), FlowControl::Abort, 1160).unwrap();
        assert_eq!(
            polled(&mut registry, 1, green('a', behind), 1170),
            vec![FlowEffect::CheckRebasePostConditions {
                worktree: wt(1),
                onto: "origin/main".to_owned(),
            }]
        );
        assert_eq!(registry.get(wt(1)).unwrap().active_view(), Some(view(10)));
    }

    #[test]
    fn a_registry_with_two_holders_in_one_repository_does_not_load() {
        let mut registry = FlowRegistry::default();
        landing_in(&mut registry, 1, FlowMode::Unattended, 'a');
        landing_in(&mut registry, 2, FlowMode::Unattended, 'b');
        polled(&mut registry, 1, green('a', MergeStateStatus::Behind), 1100);
        polled(&mut registry, 2, green('b', MergeStateStatus::Behind), 1110);
        let mut saved = serde_json::to_value(&registry).unwrap();
        let text = saved.to_string();
        assert!(text.contains("\"InLine\":"), "{text}");
        let fixed = text
            .replace("\"InLine\":", "\"Held\":")
            .replace("\"Batchable\"", "\"Solo\"");
        saved = serde_json::from_str(&fixed).unwrap();
        let loaded = serde_json::from_value::<FlowRegistry>(saved);
        assert!(
            matches!(&loaded, Err(why) if why.to_string().contains("both hold the turn")),
            "{loaded:?}"
        );
    }

    #[test]
    fn a_landing_saved_without_its_turn_does_not_load() {
        let mut registry = FlowRegistry::default();
        landing_in(&mut registry, 1, FlowMode::Unattended, 'a');
        let run = registry.get(wt(1)).unwrap().clone();
        let saved = serde_json::to_value(&run).unwrap();
        let loaded: FlowRun = serde_json::from_value(saved.clone()).unwrap();
        assert_eq!(loaded, run);

        let mut unturned = saved.clone();
        unturned["phase"]["Landing"]["WaitingPr"]
            .as_object_mut()
            .unwrap()
            .remove("turn")
            .unwrap();
        assert!(serde_json::from_value::<FlowRun>(unturned).is_err());

        let mut unit = saved;
        unit["phase"] = serde_json::json!({ "Landing": "Pushing" });
        assert!(serde_json::from_value::<FlowRun>(unit).is_err());
    }

    fn said(text: &str) -> Said {
        Said::new(text.to_owned()).unwrap()
    }

    fn fixing_failed_checks() -> FlowRun {
        let mut run = land_only(FlowMode::Unattended);
        run.handle(FlowEvent::PushFinished {
            result: Ok(pushed(oid('c'))),
            now_secs: 1000,
        });
        let failed = pr(
            'c',
            PrState::Open,
            Mergeable::Mergeable,
            MergeStateStatus::Unstable,
            0,
            1,
            2,
        );
        let effects = run.handle(FlowEvent::PrSnapshot {
            snapshot: failed,
            now_secs: 1100,
        });
        assert_eq!(
            effects,
            vec![FlowEffect::KeepChecks {
                worktree: wt(9),
                pr_url: page(),
            }]
        );
        assert_eq!(run.fix_checks_attempts, 1);
        run
    }

    #[test]
    fn a_check_that_never_started_pauses_with_no_fix_attempt_spent() {
        let mut run = fixing_failed_checks();
        let detail = "clippy never started: recent account payments have failed";
        let effects = run.handle(FlowEvent::ChecksFetched(Ok(FetchedChecks::NeverStarted {
            detail: said(detail),
        })));
        assert!(
            matches!(effects.as_slice(), [FlowEffect::Alert { urgent: true, .. }]),
            "no CI fix opens for a check no commit can start: {effects:?}"
        );
        let summary = run.summary();
        assert_eq!(
            summary.status.pause_reason(),
            Some(PauseReason::ChecksNeverStarted)
        );
        assert_eq!(run.fix_checks_attempts, 0);
        assert!(summary.detail.unwrap().starts_with(detail));

        let effects = run.control(FlowControl::Resume).unwrap();
        assert_eq!(
            effects,
            vec![FlowEffect::PushIfAhead {
                worktree: wt(9),
                mark_ready: None,
            }]
        );
    }

    #[test]
    fn a_ci_fix_made_on_github_with_no_commit_waits_for_the_checks_again() {
        let mut run = fixing_failed_checks();
        let effects = run.handle(FlowEvent::ChecksFetched(Ok(FetchedChecks::Fixable {
            prompt: said("Fix the pr-title check"),
        })));
        assert!(matches!(
            effects.as_slice(),
            [FlowEffect::OpenUnattendedHelper { .. }]
        ));
        run.handle(FlowEvent::ViewOpened { view: view(90) });
        run.handle(FlowEvent::TerminalExited {
            view: view(90),
            exit: TerminalExit::Code(0),
            failure: None,
        });
        let effects = run.handle(FlowEvent::FixChecksPostConditionsChecked(Ok(
            FixedChecks::OnGitHub,
        )));
        assert_eq!(
            effects,
            vec![
                FlowEffect::PushIfAhead {
                    worktree: wt(9),
                    mark_ready: None,
                },
                FlowEffect::CloseStepView {
                    worktree: wt(9),
                    view: view(90),
                },
            ]
        );
        run.handle(FlowEvent::PushFinished {
            result: Ok(pushed(oid('c'))),
            now_secs: 1300,
        });
        assert!(run.expects_pr_snapshots());
        assert_eq!(run.summary().status.pause_reason(), None);
    }

    fn conflicting(head: char) -> PrSnapshot {
        pr(
            head,
            PrState::Open,
            Mergeable::Conflicting,
            MergeStateStatus::Dirty,
            0,
            0,
            0,
        )
    }

    fn resolving_rebase() -> FlowRun {
        let mut run = land_only(FlowMode::Unattended);
        run.handle(FlowEvent::PushFinished {
            result: Ok(pushed(oid('1'))),
            now_secs: 100,
        });
        let effects = run.handle(FlowEvent::PrSnapshot {
            snapshot: conflicting('1'),
            now_secs: 101,
        });
        assert_eq!(effects, vec![FlowEffect::RunRebase { worktree: wt(9) }]);
        run.handle(FlowEvent::RebaseFinished(RebaseOutcome::Stopped {
            onto: "refs/remotes/origin/main".to_owned(),
            prompt: "resolve".to_owned(),
        }));
        run.handle(FlowEvent::ViewOpened { view: view(90) });
        run
    }

    #[test]
    fn a_control_the_phase_does_not_offer_is_refused_and_moves_nothing() {
        let mut run = land_only(FlowMode::Unattended);
        let before = run.clone();
        for control in [
            FlowControl::Advance,
            FlowControl::Pause,
            FlowControl::Resume,
            FlowControl::RetryStep,
            FlowControl::SkipStep,
            FlowControl::TakeOver,
        ] {
            let refused = run.control(control);
            assert!(refused.is_err(), "{control:?} is refused while pushing");
            assert_eq!(run, before);
        }
        assert_eq!(run.available_controls(), vec![FlowControl::Abort]);
        let mut registry = FlowRegistry::default();
        registry
            .start(
                wt(9),
                FlowSpec::default_spec(),
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::PullRequest,
            )
            .unwrap();
        assert!(registry.control(wt(9), FlowControl::Resume, 0).is_err());
        assert!(registry.control(wt(8), FlowControl::Abort, 0).is_err());
        assert!(registry.get(wt(9)).is_some_and(FlowRun::is_active));
    }

    #[test]
    fn pause_abort_and_take_over_stop_a_running_headless_step() {
        let mut run = resolving_rebase();
        let stop = FlowEffect::StopStep {
            worktree: wt(9),
            view: view(90),
        };
        let mut paused = run.clone();
        assert_eq!(
            paused.control(FlowControl::Pause).unwrap(),
            vec![stop.clone()]
        );
        let mut registry = FlowRegistry::default();
        registry.flows.insert(wt(9), run.clone());
        assert_eq!(
            registry.control(wt(9), FlowControl::Abort, 0).unwrap(),
            vec![
                stop.clone(),
                FlowEffect::CloseStepView {
                    worktree: wt(9),
                    view: view(90),
                },
            ]
        );
        assert!(registry.get(wt(9)).is_none(), "an aborted flow is gone");
        let effects = run.control(FlowControl::TakeOver).unwrap();
        assert_eq!(
            effects,
            vec![
                stop,
                FlowEffect::OpenTakeOver {
                    worktree: wt(9),
                    opens: TakeOverOpens::Agent {
                        view_name: "land (takeover)".to_owned(),
                        harness: FlowHarness::ClaudeCode,
                        session_id: None,
                        after_stopping: Some(view(90)),
                        access: StepAccess::Standard,
                    },
                },
            ]
        );
    }

    #[test]
    fn resuming_a_taken_over_rebase_checks_it_and_force_pushes_the_checked_head() {
        let mut run = resolving_rebase();
        run.control(FlowControl::TakeOver).unwrap();
        run.handle(FlowEvent::TakeOverOpened(TakeOverConfirmed::Agent));
        let effects = run.control(FlowControl::Resume).unwrap();
        assert_eq!(
            effects,
            vec![FlowEffect::CheckRebasePostConditions {
                worktree: wt(9),
                onto: "refs/remotes/origin/main".to_owned(),
            }]
        );
        let effects = run.handle(FlowEvent::RebasePostConditionsChecked(Ok(oid('2'))));
        assert_eq!(
            effects,
            vec![
                FlowEffect::PushForceWithLease {
                    worktree: wt(9),
                    expected_head: oid('2'),
                },
                FlowEffect::CloseStepView {
                    worktree: wt(9),
                    view: view(90),
                },
            ]
        );
        let effects = run.handle(FlowEvent::LeasePushFinished {
            result: Err("the lease no longer matches the remote".to_owned()),
            now_secs: 200,
        });
        assert!(matches!(effects.as_slice(), [FlowEffect::Alert { .. }]));
        assert_eq!(
            run.summary().status.pause_reason(),
            Some(PauseReason::PushFailed)
        );
        let effects = run.control(FlowControl::Resume).unwrap();
        assert_eq!(
            effects,
            vec![FlowEffect::PushForceWithLease {
                worktree: wt(9),
                expected_head: oid('2'),
            }]
        );
    }

    #[test]
    fn a_restart_mid_rebase_resumes_the_rebase_and_not_a_plain_push() {
        let mut rebasing = land_only(FlowMode::Unattended);
        rebasing.handle(FlowEvent::PushFinished {
            result: Ok(pushed(oid('1'))),
            now_secs: 100,
        });
        rebasing.handle(FlowEvent::PrSnapshot {
            snapshot: conflicting('1'),
            now_secs: 101,
        });
        let mut pushing = rebasing.clone();
        pushing.handle(FlowEvent::RebaseFinished(RebaseOutcome::Clean {
            new_head: oid('2'),
        }));

        rebasing.handle(FlowEvent::DaemonRestarted);
        assert_eq!(
            rebasing.control(FlowControl::Resume).unwrap(),
            vec![FlowEffect::RunRebase { worktree: wt(9) }]
        );
        assert_eq!(rebasing.rebase_attempts, 1);

        pushing.handle(FlowEvent::DaemonRestarted);
        assert_eq!(
            pushing.control(FlowControl::Resume).unwrap(),
            vec![FlowEffect::PushForceWithLease {
                worktree: wt(9),
                expected_head: oid('2'),
            }]
        );
    }

    #[test]
    fn a_block_waits_for_a_required_check_to_report_unless_a_review_is_due() {
        let mut run = land_only(FlowMode::Unattended);
        run.handle(FlowEvent::PushFinished {
            result: Ok(pushed(oid('c'))),
            now_secs: 1000,
        });
        let open = |merge_state, pending, passed| {
            pr(
                'c',
                PrState::Open,
                Mergeable::Mergeable,
                merge_state,
                pending,
                0,
                passed,
            )
        };
        let after_settle = 1000 + CI_SETTLE_SECS_DEFAULT + 6;

        let mut reviewed = run.clone();
        reviewed.handle(FlowEvent::PrSnapshot {
            snapshot: open(MergeStateStatus::Blocked(Blocker::ChangesRequested), 0, 1),
            now_secs: after_settle,
        });
        assert_eq!(
            reviewed.summary().status.pause_reason(),
            Some(PauseReason::PullRequestBlocked)
        );

        let effects = run.handle(FlowEvent::PrSnapshot {
            snapshot: open(MergeStateStatus::Blocked(Blocker::Unsaid), 0, 1),
            now_secs: after_settle,
        });
        assert_eq!(effects, Vec::new());
        assert_eq!(run.summary().status.pause_reason(), None);
        let effects = run.handle(FlowEvent::PrSnapshot {
            snapshot: open(MergeStateStatus::Blocked(Blocker::Unsaid), 1, 1),
            now_secs: after_settle + 20,
        });
        assert_eq!(effects, Vec::new());
        let effects = run.handle(FlowEvent::PrSnapshot {
            snapshot: open(MergeStateStatus::Clean, 0, 2),
            now_secs: after_settle + 200,
        });
        assert!(matches!(effects.as_slice(), [FlowEffect::MergePr { .. }]));
    }

    fn waiting_on_unknown_merge_state() -> (FlowRun, PrSnapshot) {
        let mut run = land_only(FlowMode::Unattended);
        run.handle(FlowEvent::PushFinished {
            result: Ok(pushed(oid('c'))),
            now_secs: 1000,
        });
        let unknown = pr(
            'c',
            PrState::Open,
            Mergeable::Unknown,
            MergeStateStatus::Unknown,
            0,
            0,
            0,
        );
        (run, unknown)
    }

    fn hear_unknown(run: &mut FlowRun, unknown: &PrSnapshot, now_secs: u64) -> Option<PauseReason> {
        run.handle(FlowEvent::PrSnapshot {
            snapshot: unknown.clone(),
            now_secs,
        });
        run.summary().status.pause_reason()
    }

    const POLL_SECS: u64 = 10;

    fn hear_unknown_steadily(
        run: &mut FlowRun,
        unknown: &PrSnapshot,
        from_secs: u64,
        until_secs: u64,
    ) {
        assert!(from_secs < until_secs);
        let mut now_secs = from_secs;
        while now_secs < until_secs {
            assert_eq!(
                hear_unknown(run, unknown, now_secs),
                None,
                "unknown for under the limit at {now_secs}"
            );
            now_secs += POLL_SECS;
        }
    }

    #[test]
    fn unknown_merge_state_starts_over_after_a_gap_nobody_watched() {
        let (mut run, unknown) = waiting_on_unknown_merge_state();
        let before_gap = 2000;
        let full_streak_secs = u64::from(PR_UNKNOWN_SNAPSHOTS_MIN) * POLL_SECS;
        hear_unknown_steadily(
            &mut run,
            &unknown,
            before_gap,
            before_gap + full_streak_secs,
        );
        let after_gap = before_gap + 3600;
        hear_unknown_steadily(&mut run, &unknown, after_gap, after_gap + PR_INDEX_SECS_MAX);
        assert_eq!(
            hear_unknown(&mut run, &unknown, after_gap + PR_INDEX_SECS_MAX - 1),
            None
        );
        assert_eq!(
            hear_unknown(&mut run, &unknown, after_gap + PR_INDEX_SECS_MAX),
            Some(PauseReason::PullRequestStateUnknown)
        );
    }

    #[test]
    fn unknown_merge_state_keeps_its_streak_across_the_longest_gap_it_allows() {
        let (waiting, unknown) = waiting_on_unknown_merge_state();
        let since = 2000;
        let gaps = PR_INDEX_SECS_MAX / PR_UNKNOWN_GAP_SECS_MAX;
        assert!(gaps >= u64::from(PR_UNKNOWN_SNAPSHOTS_MIN));

        let mut kept = waiting.clone();
        for gap in 0..gaps {
            let now_secs = since + gap * PR_UNKNOWN_GAP_SECS_MAX;
            assert_eq!(hear_unknown(&mut kept, &unknown, now_secs), None);
        }
        assert_eq!(
            hear_unknown(&mut kept, &unknown, since + gaps * PR_UNKNOWN_GAP_SECS_MAX),
            Some(PauseReason::PullRequestStateUnknown)
        );

        let mut restarted = waiting;
        for gap in 0..=gaps {
            let now_secs = since + gap * (PR_UNKNOWN_GAP_SECS_MAX + 1);
            assert_eq!(hear_unknown(&mut restarted, &unknown, now_secs), None);
        }
    }

    #[test]
    fn unknown_merge_state_restarts_its_streak_when_the_clock_goes_back() {
        let (mut run, unknown) = waiting_on_unknown_merge_state();
        let ahead = 5000;
        let behind = 2000;
        assert_eq!(hear_unknown(&mut run, &unknown, ahead), None);
        hear_unknown_steadily(&mut run, &unknown, behind, behind + PR_INDEX_SECS_MAX);
        assert_eq!(
            hear_unknown(&mut run, &unknown, behind + PR_INDEX_SECS_MAX - 1),
            None
        );
        assert_eq!(
            hear_unknown(&mut run, &unknown, behind + PR_INDEX_SECS_MAX),
            Some(PauseReason::PullRequestStateUnknown)
        );
    }

    #[test]
    fn reconciling_remote_head_adopts_new_head_or_pauses_with_both_heads_on_divergence() {
        let mut run = land_only(FlowMode::Unattended);
        run.handle(FlowEvent::PushFinished {
            result: Ok(pushed(oid('a'))),
            now_secs: 1000,
        });

        let mut adopting = run.clone();
        let effects = adopting.handle(FlowEvent::PrSnapshot {
            snapshot: pr(
                'b',
                PrState::Open,
                Mergeable::Mergeable,
                MergeStateStatus::Clean,
                1,
                0,
                0,
            ),
            now_secs: 1010,
        });
        assert_eq!(
            effects,
            vec![FlowEffect::ReconcileRemoteHead {
                worktree: wt(9),
                expected_head: oid('a'),
                base_name: "main".to_owned(),
            }]
        );
        let effects = adopting.handle(FlowEvent::RemoteHeadReconciled {
            outcome: RemoteHeadOutcome::Adopted { new_head: oid('b') },
            now_secs: 1015,
        });
        assert_eq!(effects, vec![FlowEffect::PollPr { worktree: wt(9) }]);
        assert!(matches!(
            adopting.phase,
            FlowPhase::Landing(LandState::WaitingPr {
                ref expected_head,
                pushed_at_secs: 1015,
                settle_skipped: false,
                checked_remote_head: None,
                ..
            }) if *expected_head == oid('b')
        ));

        let mut diverged = run.clone();
        diverged.handle(FlowEvent::PrSnapshot {
            snapshot: pr(
                'd',
                PrState::Open,
                Mergeable::Mergeable,
                MergeStateStatus::Clean,
                0,
                0,
                1,
            ),
            now_secs: 1010,
        });
        diverged.handle(FlowEvent::RemoteHeadReconciled {
            outcome: RemoteHeadOutcome::Diverged {
                remote_head: oid('d'),
            },
            now_secs: 1015,
        });
        let summary = diverged.summary();
        assert_eq!(
            summary.status.pause_reason(),
            Some(PauseReason::PullRequestHeadMismatch)
        );
        let detail = summary.detail.unwrap();
        assert!(detail.contains(oid('a').as_str()), "{detail}");
        assert!(detail.contains(oid('d').as_str()), "{detail}");

        let mut rebasing = run;
        rebasing.handle(FlowEvent::PrSnapshot {
            snapshot: pr(
                'a',
                PrState::Open,
                Mergeable::Mergeable,
                MergeStateStatus::Behind,
                0,
                0,
                1,
            ),
            now_secs: 1100,
        });
        let mut behind_own_stack = rebasing.clone();
        behind_own_stack.batch_pushed_head = Some(oid('d'));
        assert_eq!(
            behind_own_stack.handle(FlowEvent::RebaseFinished(RebaseOutcome::Diverged {
                local_head: oid('a'),
                remote_head: oid('d'),
            })),
            vec![FlowEffect::RunRebase { worktree: wt(9) }],
            "a stack this flow pushed after its rebase began is no divergence"
        );
        assert!(matches!(
            behind_own_stack.phase,
            FlowPhase::Landing(LandState::Rebasing { .. })
        ));
        let effects = behind_own_stack.handle(FlowEvent::RebaseFinished(RebaseOutcome::Diverged {
            local_head: oid('a'),
            remote_head: oid('e'),
        }));
        assert!(
            matches!(effects.as_slice(), [FlowEffect::Alert { .. }]),
            "a head past the stack still stops the flow: {effects:?}"
        );

        let mut diverged_at_rebase = rebasing.clone();
        let effects =
            diverged_at_rebase.handle(FlowEvent::RebaseFinished(RebaseOutcome::Diverged {
                local_head: oid('a'),
                remote_head: oid('d'),
            }));
        assert!(
            matches!(effects.as_slice(), [FlowEffect::Alert { .. }]),
            "no agent runs on diverged heads: {effects:?}"
        );
        let summary = diverged_at_rebase.summary();
        assert_eq!(
            summary.status.pause_reason(),
            Some(PauseReason::PullRequestHeadMismatch)
        );
        let detail = summary.detail.unwrap();
        assert!(detail.contains(oid('a').as_str()), "{detail}");
        assert!(detail.contains(oid('d').as_str()), "{detail}");

        rebasing.handle(FlowEvent::RebaseFinished(RebaseOutcome::Clean {
            new_head: oid('c'),
        }));
        let effects = rebasing.handle(FlowEvent::LeasePushFinished {
            result: Ok(pushed(oid('e'))),
            now_secs: 1120,
        });
        assert_eq!(effects, vec![FlowEffect::PollPr { worktree: wt(9) }]);
        assert!(matches!(
            rebasing.phase,
            FlowPhase::Landing(LandState::WaitingPr {
                ref expected_head,
                pushed_at_secs: 1120,
                ..
            }) if *expected_head == oid('e')
        ));

        let mut bad_checked = serde_json::to_value(&rebasing).unwrap();
        bad_checked["phase"]["Landing"]["WaitingPr"]["checked_remote_head"] =
            serde_json::Value::String(oid('e').as_str().to_owned());
        assert!(serde_json::from_value::<FlowRun>(bad_checked).is_err());

        let mut reconciling = land_only(FlowMode::Unattended);
        reconciling.handle(FlowEvent::PushFinished {
            result: Ok(pushed(oid('a'))),
            now_secs: 1000,
        });
        reconciling.handle(FlowEvent::PrSnapshot {
            snapshot: pr(
                'b',
                PrState::Open,
                Mergeable::Mergeable,
                MergeStateStatus::Clean,
                1,
                0,
                0,
            ),
            now_secs: 1010,
        });
        let mut bad_inline = serde_json::to_value(&reconciling).unwrap();
        bad_inline["phase"]["Landing"]["ReconcilingRemoteHead"]["turn"] = serde_json::json!({
            "InLine": {
                "pr": "https://github.com/lorenzolfm/lune/pull/1",
                "since_secs": 1010
            }
        });
        assert!(serde_json::from_value::<FlowRun>(bad_inline).is_err());

        let mut same_observed = serde_json::to_value(&reconciling).unwrap();
        same_observed["phase"]["Landing"]["ReconcilingRemoteHead"]["observed_head"] =
            serde_json::Value::String(oid('a').as_str().to_owned());
        assert!(serde_json::from_value::<FlowRun>(same_observed).is_err());
    }

    #[test]
    fn waiting_for_the_pull_request_times_out_into_a_pause() {
        let mut run = land_only(FlowMode::Unattended);
        run.handle(FlowEvent::PushFinished {
            result: Ok(pushed(oid('c'))),
            now_secs: 1000,
        });
        let open = |head: char, mergeable, merge_state, pending| {
            pr(head, PrState::Open, mergeable, merge_state, pending, 0, 0)
        };
        let early = 1000 + PR_INDEX_SECS_MAX - 1;
        let late = 1000 + PR_INDEX_SECS_MAX;

        let mut behind = run.clone();
        let theirs = open('9', Mergeable::Mergeable, MergeStateStatus::Clean, 0);
        let effects = behind.handle(FlowEvent::PrSnapshot {
            snapshot: theirs.clone(),
            now_secs: early,
        });
        assert_eq!(
            effects,
            vec![FlowEffect::ReconcileRemoteHead {
                worktree: wt(9),
                expected_head: oid('c'),
                base_name: "main".to_owned(),
            }]
        );
        let effects = behind.handle(FlowEvent::RemoteHeadReconciled {
            outcome: RemoteHeadOutcome::MatchesLocal,
            now_secs: early,
        });
        assert_eq!(effects, Vec::new());
        behind.handle(FlowEvent::PrSnapshot {
            snapshot: theirs,
            now_secs: late,
        });
        assert_eq!(
            behind.summary().status.pause_reason(),
            Some(PauseReason::PullRequestHeadMismatch)
        );

        let unknown_state = open('c', Mergeable::Unknown, MergeStateStatus::Unknown, 0);
        let known_state = open('c', Mergeable::Mergeable, MergeStateStatus::Clean, 1);
        let mut unknown = run.clone();
        let mut heard = vec![(unknown_state.clone(), early), (known_state, early + 1)];
        let mut polled_secs = late;
        while polled_secs < late + PR_INDEX_SECS_MAX {
            heard.push((unknown_state.clone(), polled_secs));
            polled_secs += POLL_SECS;
        }
        heard.push((unknown_state.clone(), late + PR_INDEX_SECS_MAX - 1));
        for (snapshot, now_secs) in heard {
            let effects = unknown.handle(FlowEvent::PrSnapshot { snapshot, now_secs });
            assert_eq!(
                effects,
                Vec::new(),
                "unknown for under the limit at {now_secs}"
            );
            assert_eq!(unknown.summary().status.pause_reason(), None);
        }
        unknown.handle(FlowEvent::PrSnapshot {
            snapshot: unknown_state,
            now_secs: late + PR_INDEX_SECS_MAX,
        });
        assert_eq!(
            unknown.summary().status.pause_reason(),
            Some(PauseReason::PullRequestStateUnknown)
        );

        let mut blocked = run.clone();
        let unreported = pr(
            'c',
            PrState::Open,
            Mergeable::Mergeable,
            MergeStateStatus::Blocked(Blocker::Unsaid),
            0,
            0,
            1,
        );
        let effects = blocked.handle(FlowEvent::PrSnapshot {
            snapshot: unreported.clone(),
            now_secs: early,
        });
        assert_eq!(effects, Vec::new());
        blocked.handle(FlowEvent::PrSnapshot {
            snapshot: unreported,
            now_secs: late,
        });
        assert_eq!(
            blocked.summary().status.pause_reason(),
            Some(PauseReason::PullRequestBlocked)
        );

        let mut pending = run.clone();
        let running = open(
            'c',
            Mergeable::Mergeable,
            MergeStateStatus::Blocked(Blocker::Unsaid),
            2,
        );
        let effects = pending.handle(FlowEvent::PrSnapshot {
            snapshot: running.clone(),
            now_secs: 1000 + CHECKS_WAIT_SECS_MAX - 1,
        });
        assert_eq!(effects, Vec::new());
        pending.handle(FlowEvent::PrSnapshot {
            snapshot: running,
            now_secs: 1000 + CHECKS_WAIT_SECS_MAX,
        });
        assert_eq!(
            pending.summary().status.pause_reason(),
            Some(PauseReason::ChecksTimedOut)
        );

        run.handle(FlowEvent::PrMissing);
        assert_eq!(
            run.summary().status.pause_reason(),
            Some(PauseReason::NoPullRequest)
        );
    }

    #[test]
    fn pausing_an_interactive_wait_resumes_into_the_same_view() {
        let (mut run, _) = FlowRun::start(
            wt(10),
            FlowSpec::default_spec(),
            FlowMode::Interactive,
            FlowHarness::ClaudeCode,
            FlowEntry::PullRequest,
        )
        .unwrap();
        run.handle(FlowEvent::ViewOpened { view: view(100) });
        let waiting = run.phase.clone();
        assert_eq!(run.control(FlowControl::Pause).unwrap(), Vec::new());
        assert_eq!(run.control(FlowControl::Resume).unwrap(), Vec::new());
        assert_eq!(run.phase, waiting);

        run.control(FlowControl::Pause).unwrap();
        let effects = run.control(FlowControl::AutoRest).unwrap();
        assert_eq!(run.mode, FlowMode::Unattended);
        assert_eq!(
            effects,
            vec![FlowEffect::CheckStagePostConditions {
                worktree: wt(10),
                require_open_pr: false,
            }]
        );
    }

    #[test]
    fn an_unusable_session_id_is_reported_instead_of_dropped() {
        let (mut run, _) = FlowRun::start(
            wt(11),
            FlowSpec::default_spec(),
            FlowMode::Unattended,
            FlowHarness::ClaudeCode,
            FlowEntry::PullRequest,
        )
        .unwrap();
        run.handle(FlowEvent::ViewOpened { view: view(110) });
        let effects = run.handle(FlowEvent::SessionCaptured {
            view: view(110),
            session_id: "bad\nid".to_owned(),
        });
        assert!(matches!(
            effects.as_slice(),
            [FlowEffect::Alert { urgent: false, .. }]
        ));
        assert_eq!(run.resume_session(), None);
    }

    #[test]
    fn loading_rejects_a_phase_that_disagrees_with_its_stage() {
        let mut run = land_only(FlowMode::Unattended);
        run.stages.insert(
            0,
            RunStage {
                effort: None,
                label: FlowLabel::parse("stage label", "tigerstyle").unwrap(),
                kind: RunStageKind::Agent(AgentStage::ReviewSkill(single_review_skill(
                    "tigerstyle",
                ))),
            },
        );
        assert!(run.validate().is_err());
        let mut rebasing = land_only(FlowMode::Unattended);
        rebasing.last_pr_url = Some(page());
        rebasing.phase = FlowPhase::Landing(LandState::Rebasing {
            turn: TurnTicket {
                pr: page(),
                since_secs: 100,
            },
        });
        assert!(rebasing.validate().is_err());
    }

    #[test]
    fn a_step_view_that_opens_after_its_pause_is_kept_on_the_pause() {
        let (mut run, _) = FlowRun::start(
            wt(1),
            FlowSpec::default_spec(),
            FlowMode::Unattended,
            FlowHarness::ClaudeCode,
            FlowEntry::PullRequest,
        )
        .unwrap();
        run.control(FlowControl::Pause).unwrap();
        let FlowPhase::Paused(paused) = &run.phase else {
            panic!("pause pauses: {:?}", run.phase);
        };
        let name = paused.held_step().unwrap().view_name.to_owned();
        assert_eq!(paused.paused_view(), Some(PausedView::None));
        assert_eq!(
            run.late_view_opened(view(6), "fix-checks 1"),
            LateView::Unheld,
            "a pause takes no view another step opened"
        );
        assert_eq!(run.active_view(), None);
        assert_eq!(run.late_view_opened(view(7), &name), LateView::HeldByPause);
        assert_eq!(run.active_view(), Some(view(7)));
        assert_eq!(
            run.late_view_opened(view(8), &name),
            LateView::Unheld,
            "a pause keeps its first view"
        );
        assert_eq!(run.active_view(), Some(view(7)));
    }

    fn paused_after_retrying_a_rebase_whose_view_was_opening() -> FlowRun {
        let mut run = land_only(FlowMode::Unattended);
        run.handle(FlowEvent::PushFinished {
            result: Ok(pushed(oid('1'))),
            now_secs: 100,
        });
        run.handle(FlowEvent::PrSnapshot {
            snapshot: conflicting('1'),
            now_secs: 101,
        });
        run.handle(FlowEvent::RebaseFinished(RebaseOutcome::Stopped {
            onto: "refs/remotes/origin/main".to_owned(),
            prompt: "resolve".to_owned(),
        }));
        run.control(FlowControl::Pause).unwrap();
        run.control(FlowControl::RetryStep).unwrap();
        run
    }

    #[test]
    fn a_late_view_from_a_step_the_flow_left_is_not_held_by_a_later_pause() {
        let mut run = paused_after_retrying_a_rebase_whose_view_was_opening();
        run.handle(FlowEvent::PushFinished {
            result: Err("offline".to_owned()),
            now_secs: 102,
        });
        assert_eq!(
            run.late_view_opened(view(90), "rebase 1"),
            LateView::Unheld,
            "a failed push's pause holds no step"
        );
        assert_eq!(run.active_view(), None);
        let mut registry = FlowRegistry::default();
        registry.flows.insert(wt(9), run);
        registry.on_daemon_restarted();
        registry.control(wt(9), FlowControl::Abort, 0).unwrap();

        let mut run = paused_after_retrying_a_rebase_whose_view_was_opening();
        run.handle(FlowEvent::PushFinished {
            result: Ok(pushed(oid('1'))),
            now_secs: 102,
        });
        run.handle(FlowEvent::PrSnapshot {
            snapshot: conflicting('1'),
            now_secs: 103,
        });
        run.handle(FlowEvent::WorkerFailed {
            why: "the rebase worker died".to_owned(),
        });
        assert_eq!(
            run.late_view_opened(view(90), "rebase 1"),
            LateView::Unheld,
            "a pause before a rebase runs holds no step"
        );
        assert_eq!(run.active_view(), None);
        run.control(FlowControl::Resume).unwrap();
    }

    #[test]
    fn a_pause_saved_before_steps_were_named_is_named_on_load() {
        let mut run = resolving_rebase();
        run.control(FlowControl::Pause).unwrap();
        let mut saved = serde_json::to_value(&run).unwrap();
        let pause = &mut saved["phase"]["Paused"];
        assert_eq!(pause["view_name"], "rebase 1");
        assert_eq!(
            pause["view"], 90,
            "a luned from before still reads the view"
        );
        pause.as_object_mut().unwrap().remove("view_name");
        let loaded: FlowRun = serde_json::from_value(saved.clone()).unwrap();
        assert_eq!(loaded, run);

        saved["fix_checks_attempts"] = serde_json::json!(0);
        saved["phase"]["Paused"]["resumes"] = serde_json::json!("Restart");
        let unexplained = serde_json::from_value::<FlowRun>(saved);
        assert!(
            unexplained.is_err(),
            "a landing pause that holds a view no attempt explains is refused, not guessed"
        );
    }

    #[test]
    fn loading_refuses_a_step_named_as_no_stage_could_be() {
        let run = resolving_rebase();
        assert_eq!(run.validate(), Ok(()));
        let mut saved = serde_json::to_value(&run).unwrap();
        saved["phase"]["Landing"]["ResolvingRebase"]["step"]["view_name"] =
            serde_json::json!("x".repeat(NAME_BYTES_MAX + 1));
        assert!(serde_json::from_value::<FlowRun>(saved).is_err());
    }

    #[test]
    fn past_steps_parse_off_the_wire_only_within_their_bounds() {
        let step = |session_id: &str| api::FlowPastStep {
            name: "review".to_owned(),
            session_id: session_id.to_owned(),
            harness: None,
        };
        assert_eq!(
            PastStep::list_of_api(&[step("s-1")]),
            Ok(vec![PastStep {
                name: FlowLabel::parse("past step name", "review").unwrap(),
                session_id: session("s-1"),
                harness: None,
            }])
        );
        let on_agy = api::FlowPastStep {
            harness: Some(api::Harness::Antigravity.into()),
            ..step("s-2")
        };
        assert_eq!(
            PastStep::list_of_api(&[on_agy]).map(|steps| steps[0].harness),
            Ok(Some(FlowHarness::Antigravity)),
            "a past step names the harness that ran it"
        );
        let on_custom = api::FlowPastStep {
            harness: Some(api::Harness::Custom.into()),
            ..step("s-3")
        };
        assert!(PastStep::list_of_api(&[on_custom]).is_err());
        assert!(
            PastStep::list_of_api(&[step("--dangerously-skip-permissions")]).is_err(),
            "a session that reads as a flag is refused"
        );
        assert!(PastStep::list_of_api(&vec![step("s-1"); PAST_STEPS_MAX + 1]).is_err());
    }

    #[test]
    fn a_label_padded_with_whitespace_is_refused() {
        let mut spec = FlowSpec::default_spec();
        spec.stages[1].label = format!("tigerstyle{}", " ".repeat(80));
        assert!(spec.validate().unwrap_err().contains("whitespace"));
        let mut named = FlowSpec::default_spec();
        named.name = " default".to_owned();
        assert!(named.validate().unwrap_err().contains("whitespace"));
    }

    #[test]
    fn taking_over_a_ship_names_its_step_and_skill_from_running_or_paused() {
        let (mut run, _) = FlowRun::start(
            wt(1),
            three_review_spec(),
            FlowMode::Unattended,
            FlowHarness::ClaudeCode,
            FlowEntry::PullRequest,
        )
        .unwrap();
        run.handle(FlowEvent::ViewOpened { view: view(10) });
        run.handle(FlowEvent::TerminalExited {
            view: view(10),
            exit: TerminalExit::Code(0),
            failure: None,
        });
        run.handle(FlowEvent::StagePostConditionsChecked(Ok(
            StageGatePass::Clean,
        )));
        run.handle(FlowEvent::ViewOpened { view: view(11) });
        run.handle(FlowEvent::SessionCaptured {
            view: view(11),
            session_id: "sess-illegal".to_owned(),
        });

        let running = run.summary();
        assert_eq!(running.step, StepAt::of(2, 4).unwrap());
        assert_eq!(running.stage_label.as_str(), "illegal-states");
        assert_eq!(
            running
                .stage_skills
                .as_ref()
                .and_then(ReviewSkills::single_skill)
                .map(SkillName::as_str),
            Some("make-illegal-states-unrepresentable")
        );
        assert!(!running.status.is_taken_over());

        let mut from_running = run.clone();
        from_running.control(FlowControl::TakeOver).unwrap();
        assert!(matches!(
            from_running.phase(),
            FlowPhase::StoppingForTakeOver {
                target: TakeOverTarget::Stage,
                ..
            }
        ));
        assert!(from_running.summary().status.is_stopping_for_take_over());
        assert!(!from_running.summary().status.is_taken_over());
        assert_eq!(from_running.available_controls(), vec![FlowControl::Abort]);
        assert!(from_running.control(FlowControl::Resume).is_err());

        let mut restarted_mid_takeover = from_running.clone();
        restarted_mid_takeover.handle(FlowEvent::DaemonRestarted);
        assert!(!restarted_mid_takeover.summary().status.is_taken_over());
        assert!(matches!(
            restarted_mid_takeover
                .control(FlowControl::Resume)
                .unwrap()
                .as_slice(),
            [FlowEffect::OpenUnattendedStage { resume: None, .. }]
        ));

        let mut failed_stop = from_running.clone();
        failed_stop.handle(FlowEvent::TakeOverFailed { why: None });
        assert!(!failed_stop.summary().status.is_taken_over());
        assert_eq!(
            failed_stop.summary().detail.as_deref(),
            Some("you paused it at illegal-states; resume when ready")
        );

        let mut failed_async = from_running.clone();
        failed_async.handle(FlowEvent::TakeOverFailed {
            why: Some("no room for the view".to_owned()),
        });
        assert!(!failed_async.summary().status.is_taken_over());
        assert_eq!(
            failed_async.summary().detail.as_deref(),
            Some(
                "the takeover did not open at illegal-states: no room for the view; \
                 resume when ready"
            )
        );

        from_running.handle(FlowEvent::TakeOverOpened(TakeOverConfirmed::Agent));
        let taken = from_running.summary();
        assert!(taken.status.is_taken_over());
        assert_eq!(
            taken
                .stage_skills
                .as_ref()
                .and_then(ReviewSkills::single_skill)
                .map(SkillName::as_str),
            Some("make-illegal-states-unrepresentable")
        );
        assert_eq!(
            taken.detail.as_deref(),
            Some(
                "you took over at step 2/4 illegal-states \
                 (skill make-illegal-states-unrepresentable); resume when ready"
            )
        );
        let saved = serde_json::to_value(&from_running).unwrap();
        assert_eq!(saved["phase"]["Paused"]["take_over"], "Agent");
        assert_eq!(saved["phase"]["Paused"]["took_over_here"], true);
        let loaded: FlowRun = serde_json::from_value(saved.clone()).unwrap();
        assert_eq!(loaded, from_running);

        let mut conflict = saved.clone();
        conflict["phase"]["Paused"]["taken_over"] = serde_json::json!(true);
        assert!(serde_json::from_value::<FlowRun>(conflict).is_err());

        let mut unknown = saved.clone();
        unknown["phase"]["Paused"]["taken_over_agent"] = serde_json::json!(true);
        assert!(serde_json::from_value::<FlowRun>(unknown).is_err());

        let mut no_view = saved["phase"]["Paused"].clone();
        no_view["take_over"] = serde_json::json!("PausedView");
        no_view["view"] = serde_json::Value::Null;
        assert!(serde_json::from_value::<PauseState>(no_view).is_err());

        let mut not_taken_over = saved["phase"]["Paused"].clone();
        not_taken_over.as_object_mut().unwrap().remove("take_over");
        assert!(serde_json::from_value::<PauseState>(not_taken_over).is_err());

        let mut broken = from_running.clone();
        let FlowPhase::Paused(paused) = &mut broken.phase else {
            panic!("stays paused");
        };
        let PauseBody::Stopped {
            taken_over_agent, ..
        } = &mut paused.body
        else {
            panic!("stopped pause");
        };
        *taken_over_agent = false;
        assert!(broken.validate().is_err());

        run.handle(FlowEvent::TerminalExited {
            view: view(11),
            exit: TerminalExit::Code(0),
            failure: None,
        });
        run.handle(FlowEvent::StagePostConditionsChecked(Err(
            StageGateFailure::DirtyTree,
        )));
        let before = run.summary();
        assert!(!before.status.is_taken_over());
        assert_eq!(
            before.detail.as_deref(),
            Some(
                "illegal-states left uncommitted changes in the worktree; \
                 take over to commit or drop them, then resume"
            )
        );

        run.control(FlowControl::TakeOver).unwrap();
        run.handle(FlowEvent::TakeOverOpened(TakeOverConfirmed::Agent));
        let after = run.summary();
        assert!(after.status.is_taken_over());
        assert_eq!(
            after.detail.as_deref(),
            Some(
                "step 2/4 illegal-states (skill make-illegal-states-unrepresentable): \
                 illegal-states left uncommitted changes in the worktree; \
                 take over to commit or drop them, then resume"
            )
        );
        run.control(FlowControl::TakeOver).unwrap();
        run.handle(FlowEvent::TakeOverOpened(TakeOverConfirmed::Agent));
        assert_eq!(
            run.summary().detail,
            after.detail,
            "taking over a second time does not repeat the step and skill"
        );
        run.control(FlowControl::Resume).unwrap();
        assert!(!run.summary().status.is_taken_over());

        let (mut impl_run, _) = FlowRun::start(
            wt(2),
            FlowSpec::default_spec(),
            FlowMode::Unattended,
            FlowHarness::ClaudeCode,
            FlowEntry::Implement {
                prompt: "Tackle #986".to_owned(),
                pr: PrOpening::Draft,
            },
        )
        .unwrap();
        impl_run.handle(FlowEvent::ViewOpened { view: view(20) });
        impl_run.control(FlowControl::TakeOver).unwrap();
        impl_run.handle(FlowEvent::TakeOverOpened(TakeOverConfirmed::Agent));
        let taken = impl_run.summary();
        assert!(taken.status.is_taken_over());
        assert_eq!(taken.stage_skills, None);
        assert_eq!(
            taken.detail.as_deref(),
            Some("you took over at step 1/3 implement; resume when ready")
        );
    }

    #[test]
    fn paused_view_take_over_preserves_ownership_if_agent_take_over_follows() {
        let (mut run, _) = FlowRun::start(
            wt(1),
            FlowSpec::default_spec(),
            FlowMode::Interactive,
            FlowHarness::Antigravity,
            FlowEntry::PullRequest,
        )
        .unwrap();
        run.handle(FlowEvent::ViewOpened { view: view(20) });
        run.control(FlowControl::Pause).unwrap();
        run.control(FlowControl::TakeOver).unwrap();
        run.handle(FlowEvent::TakeOverOpened(TakeOverConfirmed::PausedView(
            view(20),
        )));
        run.handle(FlowEvent::SessionCaptured {
            view: view(20),
            session_id: "sess-later".to_owned(),
        });
        let effects = run.control(FlowControl::TakeOver).unwrap();
        assert!(matches!(
            effects.as_slice(),
            [FlowEffect::OpenTakeOver {
                opens: TakeOverOpens::Agent {
                    session_id: Some(_),
                    ..
                },
                ..
            }]
        ));
        run.handle(FlowEvent::TakeOverOpened(TakeOverConfirmed::Agent));
        let FlowPhase::Paused(paused) = &run.phase else {
            panic!("stays paused");
        };
        assert!(paused.holds_paused_view());
        assert!(paused.taken_over_agent());
        let saved = serde_json::to_value(&run).unwrap();
        assert_eq!(saved["phase"]["Paused"]["take_over"], "PausedViewAndAgent");
        let loaded: FlowRun = serde_json::from_value(saved).unwrap();
        assert_eq!(loaded, run);
    }

    #[test]
    fn dismissing_a_paused_notice_keeps_the_pause_until_the_flow_pauses_again() {
        let (mut run, _) = FlowRun::start(
            wt(1),
            FlowSpec::default_spec(),
            FlowMode::Unattended,
            FlowHarness::ClaudeCode,
            FlowEntry::PullRequest,
        )
        .unwrap();
        run.handle(FlowEvent::ViewOpened { view: view(10) });
        assert!(
            !run.available_controls()
                .contains(&FlowControl::DismissNotice)
        );
        assert!(run.control(FlowControl::DismissNotice).is_err());

        run.handle(FlowEvent::TerminalExited {
            view: view(10),
            exit: TerminalExit::Code(1),
            failure: None,
        });
        let before = run.summary();
        assert_eq!(before.status.pause_reason(), Some(PauseReason::StepFailed));
        assert!(!before.status.is_notice_dismissed());
        assert!(before.status.needs_you());
        assert!(before.controls.contains(&FlowControl::DismissNotice));

        let legacy = serde_json::to_value(&run).unwrap();
        assert!(legacy["phase"]["Paused"].get("notice_dismissed").is_none());
        assert_eq!(serde_json::from_value::<FlowRun>(legacy).unwrap(), run);

        let effects = run.control(FlowControl::DismissNotice).unwrap();
        assert!(effects.is_empty(), "dismissing emits no side effects");

        let dismissed = run.summary();
        assert_eq!(
            dismissed.status.pause_reason(),
            Some(PauseReason::StepFailed)
        );
        assert!(dismissed.status.is_notice_dismissed());
        assert!(!dismissed.status.needs_you());
        assert_eq!(dismissed.status.hue(), Hue::Mute);
        assert_eq!(dismissed.detail, before.detail);
        assert_eq!(dismissed.active_view, Some(view(10)));
        assert!(!dismissed.controls.contains(&FlowControl::DismissNotice));
        assert!(run.control(FlowControl::DismissNotice).is_err());

        let saved = serde_json::to_value(&run).unwrap();
        assert_eq!(saved["phase"]["Paused"]["notice_dismissed"], true);
        let mut reloaded: FlowRun = serde_json::from_value(saved).unwrap();
        assert_eq!(reloaded, run);
        assert_eq!(reloaded.handle(FlowEvent::DaemonRestarted), []);
        assert!(reloaded.summary().status.is_notice_dismissed());

        reloaded.control(FlowControl::Resume).unwrap();
        reloaded.handle(FlowEvent::ViewOpened { view: view(11) });
        reloaded.handle(FlowEvent::TerminalExited {
            view: view(11),
            exit: TerminalExit::Code(2),
            failure: None,
        });
        let again = reloaded.summary();
        assert_eq!(again.status.pause_reason(), Some(PauseReason::StepFailed));
        assert!(!again.status.is_notice_dismissed());
        assert!(again.status.needs_you());
        assert!(again.controls.contains(&FlowControl::DismissNotice));

        let (running, _) = FlowRun::start(
            wt(2),
            FlowSpec::default_spec(),
            FlowMode::Unattended,
            FlowHarness::ClaudeCode,
            FlowEntry::PullRequest,
        )
        .unwrap();
        let mut stray_in_step = serde_json::to_value(&running).unwrap();
        stray_in_step["phase"]["RunningStage"]["notice_dismissed"] = serde_json::json!(true);
        assert!(serde_json::from_value::<FlowRun>(stray_in_step).is_err());

        let mut stray_on_run = serde_json::to_value(&running).unwrap();
        stray_on_run["notice_dismissed"] = serde_json::json!(true);
        assert!(serde_json::from_value::<FlowRun>(stray_on_run).is_err());
    }

    #[test]
    fn a_timed_out_step_with_a_session_continues_it_on_resume_with_raised_limits_and_retries_fresh()
    {
        let limit = |secs| NonZeroU64::new(secs).unwrap();
        for (failure, expected_lead) in [
            (
                StepFailure::TimedOut {
                    limit_secs: limit(30),
                },
                "review ran past its 30s limit",
            ),
            (
                StepFailure::Said(StepSaid::folded("claude exited with exit status: 1")),
                "review failed: claude exited with exit status: 1",
            ),
        ] {
            let (mut run, _) = FlowRun::start(
                wt(1),
                FlowSpec::default_spec(),
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::PullRequest,
            )
            .unwrap();
            assert!(
                run.set_step_limits(StepLimitsUpdate::of(Some(3600), None).unwrap())
                    .is_err()
            );
            run.handle(FlowEvent::ViewOpened { view: view(10) });
            run.handle(FlowEvent::SessionCaptured {
                view: view(10),
                session_id: "sess-1".to_owned(),
            });
            let effects = run.handle(FlowEvent::TerminalExited {
                view: view(10),
                exit: TerminalExit::Code(1),
                failure: Some(failure.clone()),
            });
            let expected_detail = format!("{expected_lead}; {CONTINUE_ADVICE}");
            let [FlowEffect::Alert { detail, .. }] = effects.as_slice() else {
                panic!("a timed-out step alerts once: {effects:?}");
            };
            assert_eq!(detail, &expected_detail);
            let summary = run.summary();
            assert_eq!(summary.detail.as_deref(), Some(expected_detail.as_str()));
            assert_eq!(summary.controls.first(), Some(&FlowControl::Resume));

            let saved = serde_json::to_value(&run).unwrap();
            let loaded: FlowRun = serde_json::from_value(saved.clone()).unwrap();
            assert_eq!(loaded, run);

            let mut no_session = saved.clone();
            no_session["phase"]["Paused"]["resume_session"] = serde_json::Value::Null;
            assert!(
                serde_json::from_value::<PauseState>(no_session["phase"]["Paused"].clone())
                    .is_err()
            );
            assert!(serde_json::from_value::<FlowRun>(no_session).is_err());

            let mut taken_over_and_continuing = saved.clone();
            taken_over_and_continuing["phase"]["Paused"]["take_over"] = serde_json::json!("Agent");
            assert!(
                serde_json::from_value::<PauseState>(
                    taken_over_and_continuing["phase"]["Paused"].clone()
                )
                .is_err()
            );
            assert!(serde_json::from_value::<FlowRun>(taken_over_and_continuing).is_err());

            let update = StepLimitsUpdate::of(Some(7200), Some(1800)).unwrap();
            let updated = run.set_step_limits(update).unwrap();
            let expected_limits =
                StepLimits::of(StepTimeout::of(7200).unwrap(), StepIdle::of(1800).unwrap());
            assert_eq!(updated, expected_limits);
            assert_eq!(run.summary().step_limits, updated);

            let mut retried = run.clone();
            let retry_effects = retried.control(FlowControl::RetryStep).unwrap();
            assert!(
                matches!(
                    retry_effects.as_slice(),
                    [FlowEffect::OpenUnattendedStage {
                        limits,
                        resume: None,
                        replaces: Some(replaced),
                        ..
                    }] if *limits == updated && *replaced == view(10)
                ),
                "{retry_effects:?}"
            );
            assert_eq!(retried.past_steps.len(), 1);
            assert_eq!(retried.past_steps[0].session_id.as_str(), "sess-1");

            let resume_effects = run.control(FlowControl::Resume).unwrap();
            assert!(
                matches!(
                    resume_effects.as_slice(),
                    [FlowEffect::OpenUnattendedStage {
                        limits,
                        resume: Some(resumed),
                        replaces: Some(replaced),
                        ..
                    }] if *limits == updated && resumed.session.as_str() == "sess-1" && *replaced == view(10)
                ),
                "{resume_effects:?}"
            );
            assert_eq!(
                run.past_steps,
                Vec::new(),
                "continuing the same session does not duplicate it into past steps"
            );
            assert_eq!(run.resume_session().map(SessionId::as_str), Some("sess-1"));
            assert!(
                !run.available_controls().contains(&FlowControl::TakeOver),
                "take over waits until the resumed step's view opens"
            );
            run.handle(FlowEvent::ViewOpened { view: view(11) });
            assert!(run.available_controls().contains(&FlowControl::TakeOver));
        }
        assert!(StepLimitsUpdate::of(None, None).is_err());
        assert!(StepLimitsUpdate::of(Some(10), None).is_err());
        assert!(StepLimitsUpdate::of(None, Some(10)).is_err());
        assert_eq!(
            StepFailure::decode(
                &StepFailure::Idle {
                    limit_secs: limit(90)
                }
                .encoded()
            ),
            Ok(StepFailure::Idle {
                limit_secs: limit(90)
            })
        );
    }

    fn failed_on_agy(session: Option<&str>) -> FlowRun {
        let (mut run, _) = FlowRun::start(
            wt(1),
            FlowSpec::default_spec(),
            FlowMode::Unattended,
            FlowHarness::Antigravity,
            FlowEntry::PullRequest,
        )
        .unwrap();
        run.handle(FlowEvent::ViewOpened { view: view(10) });
        if let Some(session) = session {
            run.handle(FlowEvent::SessionCaptured {
                view: view(10),
                session_id: session.to_owned(),
            });
        }
        run.handle(FlowEvent::TerminalExited {
            view: view(10),
            exit: TerminalExit::Code(1),
            failure: Some(StepFailure::Said(StepSaid::folded(
                "Individual quota reached. Resets in 57h",
            ))),
        });
        assert_eq!(
            run.summary().status.pause_reason(),
            Some(PauseReason::AgentQuotaLimited)
        );
        run
    }

    fn switched(run: &FlowRun, then: FlowControl) -> (FlowRegistry, SwitchedHarness) {
        let mut registry = FlowRegistry::default();
        registry.flows.insert(wt(1), run.clone());
        let switched = registry
            .switch_harness(wt(1), FlowHarness::ClaudeCode, then, 0)
            .unwrap();
        (registry, switched)
    }

    #[test]
    fn a_failed_step_switched_to_another_harness_reruns_there_briefed_and_keeps_its_progress() {
        for then in [FlowControl::Resume, FlowControl::RetryStep] {
            let mut run = failed_on_agy(Some("agy-1"));
            run.rebase_attempts = 1;
            run.last_pr_url = Some(page());
            let (registry, switched) = switched(&run, then);
            assert_eq!(
                switched.switch,
                HarnessSwitch::Now {
                    from: FlowHarness::Antigravity
                }
            );
            assert!(switched.controlled, "{then:?} runs once the flow switched");
            let [
                FlowEffect::OpenUnattendedStage {
                    view_name,
                    harness: FlowHarness::ClaudeCode,
                    resume: None,
                    handoff: Some(handoff),
                    replaces: Some(replaced),
                    ..
                },
            ] = switched.effects.as_slice()
            else {
                panic!("{then:?} reruns the step on Claude: {:?}", switched.effects);
            };
            assert_eq!(view_name, "review");
            assert_eq!(*replaced, view(10));
            assert_eq!(handoff.from(), FlowHarness::Antigravity);
            let lead = handoff.lead();
            assert!(lead.contains("Individual quota reached"), "{lead}");
            assert!(lead.contains("`git status`"), "{lead}");

            let after = registry.get(wt(1)).unwrap();
            assert_eq!(after.harness(), FlowHarness::ClaudeCode);
            assert_eq!(after.summary().harness, FlowHarness::ClaudeCode);
            assert_eq!(after.harness_next(), None);
            assert_eq!(
                after.handoff(),
                None,
                "the brief went to the step it opened"
            );
            assert_eq!(after.stage_index, run.stage_index);
            assert_eq!(after.rebase_attempts, 1);
            assert_eq!(after.last_pr_url, run.last_pr_url);
            assert_eq!(
                after.past_steps,
                [PastStep {
                    name: FlowLabel::parse("past step name", "review").unwrap(),
                    session_id: session("agy-1"),
                    harness: Some(FlowHarness::Antigravity),
                }],
                "the agy session stays resumable with agy"
            );
            assert_eq!(after.resume_session(), None);
        }
    }

    #[test]
    fn a_step_out_of_agent_quota_points_at_another_harness() {
        let run = failed_on_agy(Some("agy-1"));
        let summary = run.summary();
        assert_eq!(summary.badge, "agent quota limit");
        assert!(summary.status.waits_for_agent_quota());
        assert!(!summary.status.needs_you());
        assert_eq!(summary.status.hue(), Hue::Mute);
        assert_eq!(summary.controls.first(), Some(&FlowControl::Resume));
        assert!(summary.controls.contains(&FlowControl::RetryStep));
        assert!(summary.controls.contains(&FlowControl::Pause));
        assert!(summary.controls.contains(&FlowControl::Abort));
        let detail = summary.detail.unwrap();
        assert!(detail.ends_with(CONTINUE_AGENT_QUOTA_ADVICE), "{detail}");
        assert!(!detail.contains("lune flow"), "{detail}");

        let stopped = failed_on_agy(None);
        let stopped_summary = stopped.summary();
        assert_eq!(
            stopped_summary.controls.first(),
            Some(&FlowControl::RetryStep)
        );
        assert!(
            stopped_summary
                .detail
                .unwrap()
                .ends_with(PauseReason::AgentQuotaLimited.remedy().1)
        );

        for said in [
            "Individual quota reached. Resets in 57h",
            "Claude usage limit reached|1766000000",
            "API Error: 429 {\"type\":\"rate_limit_error\"}",
            "5-hour limit reached ∙ resets 3pm",
            "You've hit your limit · resets 6pm",
        ] {
            assert!(StepFailure::said(said).is_agent_quota(), "{said}");
        }
        for said in [
            "error: unknown option '--bogus'",
            "claude exited with exit status: 1",
            "write /tmp/out: Disk quota exceeded (os error 122)",
        ] {
            assert!(!StepFailure::said(said).is_agent_quota(), "{said}");
        }
    }

    #[test]
    fn only_an_agent_s_own_last_words_start_a_quota_wait() {
        let ended = |label: &str, failure: StepFailure| {
            let mut spec = FlowSpec::default_spec();
            spec.stages[0].label = label.to_owned();
            let (mut run, _) = FlowRun::start(
                wt(1),
                spec,
                FlowMode::Unattended,
                FlowHarness::Antigravity,
                FlowEntry::PullRequest,
            )
            .unwrap();
            run.handle(FlowEvent::ViewOpened { view: view(10) });
            run.handle(FlowEvent::TerminalExited {
                view: view(10),
                exit: TerminalExit::Code(1),
                failure: Some(failure),
            });
            run
        };
        let quota = "Individual quota reached";
        let waiting = ended("review", StepFailure::said(quota));
        assert_eq!(waiting.agent_quota_limit(), Some(AgentQuotaLimit::Unread));
        for (label, failure, reason) in [
            (
                "review",
                StepFailure::reported("the deploy quota needs raising").unwrap(),
                PauseReason::StepFailed,
            ),
            (
                "review",
                StepFailure::auth("this API requires a quota project"),
                PauseReason::AuthFailed,
            ),
            (
                "quota",
                StepFailure::said("cargo test failed"),
                PauseReason::StepFailed,
            ),
        ] {
            let run = ended(label, failure.clone());
            assert_eq!(run.agent_quota_limit(), None, "{failure:?}");
            assert_eq!(run.agent_quota_attempts(), 0, "{failure:?}");
            let status = run.summary().status;
            assert_eq!(status.pause_reason(), Some(reason), "{failure:?}");
            assert!(status.needs_you(), "{failure:?}");
        }
    }

    #[test]
    fn a_pending_harness_switch_is_not_held_back_by_the_old_agent_s_quota() {
        let (mut run, _) = FlowRun::start(
            wt(1),
            FlowSpec::default_spec(),
            FlowMode::Unattended,
            FlowHarness::Antigravity,
            FlowEntry::PullRequest,
        )
        .unwrap();
        run.handle(FlowEvent::ViewOpened { view: view(10) });
        run.switch_harness(FlowHarness::ClaudeCode).unwrap();
        run.handle(FlowEvent::TerminalExited {
            view: view(10),
            exit: TerminalExit::Code(1),
            failure: Some(StepFailure::said("Individual quota reached")),
        });
        assert_eq!(run.harness(), FlowHarness::ClaudeCode);
        assert_eq!(run.agent_quota_limit(), None);
        assert!(run.summary().status.needs_you());
    }

    #[test]
    fn a_daemon_restart_does_not_refill_the_quota_resumes() {
        let mut run = failed_on_agy(Some("agy-1"));
        run.control(FlowControl::Resume).unwrap();
        run.handle(FlowEvent::ViewOpened { view: view(11) });
        run.handle(FlowEvent::DaemonRestarted);
        assert!(run.paused_for_daemon_restart());
        run.control(FlowControl::Resume).unwrap();
        assert_eq!(run.agent_quota_attempts(), 1);
    }

    #[test]
    fn a_dismissed_quota_wait_is_cancelled_even_with_no_room_for_another_flow() {
        let mut registry = FlowRegistry::default();
        registry.flows.insert(wt(1), failed_on_agy(Some("agy-1")));
        registry
            .control(wt(1), FlowControl::DismissNotice, 0)
            .unwrap();
        registry.slots = FlowSlots {
            machine: 0,
            project: 0,
        };
        assert!(registry.control(wt(1), FlowControl::Resume, 1).is_err());
        registry.control(wt(1), FlowControl::Pause, 1).unwrap();
        let run = registry.get(wt(1)).unwrap();
        assert_eq!(run.agent_quota_limit(), None);
        assert!(!run.holds_slot(), "a dismissed pause stays dismissed");
    }

    #[test]
    fn a_quota_reset_names_its_weekday() {
        assert_eq!(utc_day_clock(0), "Thu 00:00");
        assert_eq!(utc_day_clock(1_766_000_000), "Wed 19:33");
    }

    #[test]
    fn agent_quota_auto_resume_tracks_reset_caps_retries_and_allows_cancel() {
        let (mut run, _) = FlowRun::start(
            wt(1),
            FlowSpec::default_spec(),
            FlowMode::Unattended,
            FlowHarness::ClaudeCode,
            FlowEntry::PullRequest,
        )
        .unwrap();
        let mut next_view = 10u64;
        for attempt in 1..=AGENT_QUOTA_RESUMES_MAX {
            let v = view(next_view);
            next_view += 1;
            run.handle(FlowEvent::ViewOpened { view: v });
            let effects = run.handle(FlowEvent::TerminalExited {
                view: v,
                exit: TerminalExit::Code(1),
                failure: Some(StepFailure::Said(StepSaid::folded(
                    "5-hour limit reached ∙ resets 3pm",
                ))),
            });
            assert!(
                effects.iter().any(|effect| matches!(
                    effect,
                    FlowEffect::Alert {
                        urgent: false,
                        about: Alerted::Paused(PauseReason::AgentQuotaLimited),
                        ..
                    }
                )),
                "attempt {attempt} emits non-urgent alert: {effects:?}"
            );
            assert_eq!(run.agent_quota_attempts(), attempt);
            assert_eq!(run.agent_quota_limit(), Some(AgentQuotaLimit::Unread));

            let reset_at = 1_700_000_000 + u64::from(attempt) * 300;
            run.handle(FlowEvent::AgentQuotaLimitRead {
                resets_at_secs: reset_at,
            });
            assert_eq!(
                run.agent_quota_limit(),
                Some(AgentQuotaLimit::Resets { at_secs: reset_at })
            );
            let detail = run.summary().detail.unwrap();
            assert!(
                detail.starts_with(&format!(
                    "waiting for agent quota until {} UTC:",
                    utc_day_clock(reset_at)
                )),
                "{detail}"
            );

            let kept = serde_json::to_value(&run).unwrap();
            let reloaded: FlowRun = serde_json::from_value(kept).unwrap();
            assert_eq!(reloaded.agent_quota_limit(), run.agent_quota_limit());
            assert_eq!(reloaded.agent_quota_attempts(), attempt);

            run.control(FlowControl::Resume).unwrap();
            assert_eq!(run.agent_quota_limit(), None);
            assert_eq!(run.agent_quota_attempts(), attempt);
        }

        let v = view(next_view);
        run.handle(FlowEvent::ViewOpened { view: v });
        let exhausted = run.handle(FlowEvent::TerminalExited {
            view: v,
            exit: TerminalExit::Code(1),
            failure: Some(StepFailure::Said(StepSaid::folded(
                "5-hour limit reached ∙ resets 3pm",
            ))),
        });
        assert!(
            exhausted.iter().any(|effect| matches!(
                effect,
                FlowEffect::Alert {
                    urgent: true,
                    about: Alerted::Paused(PauseReason::StepFailed),
                    ..
                }
            )),
            "exhausted retries emit urgent manual pause: {exhausted:?}"
        );
        let summary = run.summary();
        assert_eq!(summary.status.pause_reason(), Some(PauseReason::StepFailed));
        assert!(summary.status.needs_you());
        assert!(summary.detail.unwrap().ends_with(QUOTA_ADVICE));
        assert_eq!(run.agent_quota_limit(), None);

        let mut cancel_run = failed_on_agy(Some("agy-1"));
        cancel_run.handle(FlowEvent::AgentQuotaLimitRead {
            resets_at_secs: 1_700_000_900,
        });
        assert!(
            cancel_run
                .available_controls()
                .contains(&FlowControl::Pause)
        );
        cancel_run.control(FlowControl::Pause).unwrap();
        assert_eq!(
            cancel_run.summary().status.pause_reason(),
            Some(PauseReason::UserPaused)
        );
        assert_eq!(cancel_run.agent_quota_limit(), None);
        assert_eq!(cancel_run.agent_quota_attempts(), 0);
    }

    #[test]
    fn a_paused_flow_switches_at_once_and_resumes_fresh_on_its_new_harness() {
        let mut run = failed_on_agy(Some("agy-1"));
        let switch = run.switch_harness(FlowHarness::ClaudeCode).unwrap();
        assert_eq!(
            switch,
            HarnessSwitch::Now {
                from: FlowHarness::Antigravity
            }
        );
        assert_eq!(run.harness(), FlowHarness::ClaudeCode);
        assert_eq!(
            run.resume_session(),
            None,
            "claude cannot resume agy's session"
        );
        assert!(run.handoff().is_some());
        assert_eq!(
            run.summary().controls.first(),
            Some(&FlowControl::RetryStep),
            "with no session left, retry is the remedy"
        );

        let saved = serde_json::to_value(&run).unwrap();
        let loaded: FlowRun = serde_json::from_value(saved).unwrap();
        assert_eq!(loaded, run, "a switched pause saves and loads whole");

        let effects = run.control(FlowControl::Resume).unwrap();
        assert!(
            matches!(
                effects.as_slice(),
                [FlowEffect::OpenUnattendedStage {
                    harness: FlowHarness::ClaudeCode,
                    resume: None,
                    handoff: Some(_),
                    ..
                }]
            ),
            "{effects:?}"
        );
        assert_eq!(
            run.past_steps
                .iter()
                .map(|step| step.harness)
                .collect::<Vec<_>>(),
            [Some(FlowHarness::Antigravity)]
        );
    }

    #[test]
    fn a_running_flow_switches_at_its_next_step_not_mid_step() {
        let (mut run, _) = FlowRun::start(
            wt(1),
            FlowSpec::default_spec(),
            FlowMode::Unattended,
            FlowHarness::Antigravity,
            FlowEntry::PullRequest,
        )
        .unwrap();
        run.handle(FlowEvent::ViewOpened { view: view(10) });
        run.handle(FlowEvent::SessionCaptured {
            view: view(10),
            session_id: "agy-1".to_owned(),
        });
        let mut registry = FlowRegistry::default();
        registry.flows.insert(wt(1), run);
        let switched = registry
            .switch_harness(wt(1), FlowHarness::ClaudeCode, FlowControl::RetryStep, 0)
            .unwrap();
        assert_eq!(
            switched,
            SwitchedHarness {
                switch: HarnessSwitch::AtNextStep {
                    from: FlowHarness::Antigravity
                },
                controlled: false,
                effects: Vec::new(),
            },
            "the running step is left to finish"
        );
        let mut run = registry.get(wt(1)).unwrap().clone();
        assert_eq!(run.harness(), FlowHarness::Antigravity);
        assert_eq!(run.summary().harness_next, Some(FlowHarness::ClaudeCode));
        assert_eq!(run.resume_session().map(SessionId::as_str), Some("agy-1"));
        let saved = serde_json::to_value(&run).unwrap();
        assert_eq!(serde_json::from_value::<FlowRun>(saved).unwrap(), run);

        run.handle(FlowEvent::TerminalExited {
            view: view(10),
            exit: TerminalExit::Code(1),
            failure: Some(StepFailure::Said(StepSaid::folded("quota reached"))),
        });
        assert_eq!(
            run.harness(),
            FlowHarness::ClaudeCode,
            "the step's end is the boundary the switch waited for"
        );
        assert_eq!(run.harness_next(), None);
        assert_eq!(run.resume_session(), None);
        assert_eq!(
            run.past_steps,
            [PastStep {
                name: FlowLabel::parse("past step name", "review").unwrap(),
                session_id: session("agy-1"),
                harness: Some(FlowHarness::Antigravity),
            }]
        );
        let effects = run.control(FlowControl::Resume).unwrap();
        assert!(
            matches!(
                effects.as_slice(),
                [FlowEffect::OpenUnattendedStage {
                    harness: FlowHarness::ClaudeCode,
                    resume: None,
                    handoff: Some(_),
                    ..
                }]
            ),
            "{effects:?}"
        );
    }

    #[test]
    fn a_switch_waiting_for_the_next_stage_opens_it_on_the_new_harness() {
        let (mut run, _) = FlowRun::start(
            wt(1),
            three_review_spec(),
            FlowMode::Unattended,
            FlowHarness::Antigravity,
            FlowEntry::PullRequest,
        )
        .unwrap();
        run.handle(FlowEvent::ViewOpened { view: view(10) });
        assert_eq!(
            run.switch_harness(FlowHarness::Codex).unwrap(),
            HarnessSwitch::AtNextStep {
                from: FlowHarness::Antigravity
            }
        );
        let mut effects = Vec::new();
        run.enter_stage(run.stage_index + 1, &mut effects);
        assert!(
            matches!(
                effects.as_slice(),
                [FlowEffect::OpenUnattendedStage {
                    harness: FlowHarness::Codex,
                    handoff: None,
                    ..
                }]
            ),
            "a step that passed hands nothing over: {effects:?}"
        );
        assert_eq!(run.harness(), FlowHarness::Codex);
        assert_eq!(run.harness_next(), None);
    }

    #[test]
    fn a_switch_the_flow_cannot_honour_changes_nothing() {
        let mut run = failed_on_agy(Some("agy-1"));
        run.stages[0].effort = Some("none".parse().unwrap());
        let before = run.clone();
        let mut registry = FlowRegistry::default();
        registry.flows.insert(wt(1), run.clone());
        let refused = registry
            .switch_harness(wt(1), FlowHarness::ClaudeCode, FlowControl::RetryStep, 0)
            .unwrap_err();
        assert!(
            refused.contains("claude does not support effort \"none\""),
            "{refused}"
        );
        assert!(refused.contains("stays on agy"), "{refused}");
        assert_eq!(registry.get(wt(1)), Some(&before));
        assert_eq!(run.switch_harness(FlowHarness::ClaudeCode), Err(refused));
        assert_eq!(run, before);

        let mut repeated = failed_on_agy(Some("agy-1"));
        let FlowPhase::Paused(paused) = &mut repeated.phase else {
            panic!("the step failed into a pause");
        };
        paused.repeated = true;
        let mut registry = FlowRegistry::default();
        registry.flows.insert(wt(1), repeated.clone());
        assert!(
            registry
                .switch_harness(wt(1), FlowHarness::ClaudeCode, FlowControl::Resume, 0)
                .is_err(),
            "resume is not offered after it led back to the same pause"
        );
        assert_eq!(
            registry.get(wt(1)),
            Some(&repeated),
            "a refused control takes the switch back"
        );

        let mut kept = failed_on_agy(None);
        let unchanged = kept.clone();
        assert_eq!(
            kept.switch_harness(FlowHarness::Antigravity),
            Ok(HarnessSwitch::Kept)
        );
        assert_eq!(kept, unchanged);

        let mut done = failed_on_agy(None);
        done.phase = FlowPhase::Done(FlowDone::PrOpen);
        assert!(done.switch_harness(FlowHarness::ClaudeCode).is_err());
    }

    #[test]
    fn a_landing_flow_whose_pull_request_merges_drops_its_pending_switch() {
        let mut registry = FlowRegistry::default();
        landing_in(&mut registry, 1, FlowMode::Unattended, 'a');
        let switched = registry
            .switch_harness(wt(1), FlowHarness::Codex, FlowControl::RetryStep, 1050)
            .unwrap();
        assert_eq!(
            switched.switch,
            HarnessSwitch::AtNextStep {
                from: FlowHarness::ClaudeCode
            }
        );
        let merged = pr(
            'a',
            PrState::Merged,
            Mergeable::Unknown,
            MergeStateStatus::Unknown,
            0,
            0,
            0,
        );
        polled(&mut registry, 1, merged, 1100);
        let run = registry.get(wt(1)).unwrap();
        assert!(!run.is_active(), "the pull request merged");
        assert_eq!(run.harness_next(), None, "a finished flow switches no more");
        assert_eq!(run.handoff(), None);
        assert!(registry.validate().is_ok());
    }

    #[test]
    fn a_pending_switch_or_handoff_that_breaks_the_flow_does_not_load() {
        let run = failed_on_agy(None);
        let mut saved = serde_json::to_value(&run).unwrap();
        saved["harness_next"] = serde_json::json!("agy");
        assert!(serde_json::from_value::<FlowRun>(saved.clone()).is_err());
        saved["harness_next"] = serde_json::json!("custom");
        assert!(serde_json::from_value::<FlowRun>(saved.clone()).is_err());
        saved["harness_next"] = serde_json::json!("claude");
        assert!(serde_json::from_value::<FlowRun>(saved.clone()).is_ok());

        let mut handoff = serde_json::to_value(&run).unwrap();
        handoff["handoff"] = serde_json::json!({
            "from": "agy",
            "stage_index": 99,
            "detail": null,
        });
        assert!(serde_json::from_value::<FlowRun>(handoff.clone()).is_err());
        handoff["handoff"]["stage_index"] = serde_json::json!(run.stage_index);
        handoff["handoff"]["detail"] = serde_json::json!("x".repeat(REASON_BYTES_MAX + 1));
        assert!(serde_json::from_value::<FlowRun>(handoff).is_err());

        let mut past = serde_json::to_value(failed_on_agy(Some("agy-1"))).unwrap();
        past["past_steps"] = serde_json::json!([
            {"name": "review", "session_id": "old"},
            {"name": "review", "session_id": "new", "harness": "codex"},
        ]);
        let loaded: FlowRun = serde_json::from_value(past).unwrap();
        assert_eq!(
            loaded
                .past_steps
                .iter()
                .map(|step| step.ran_on(loaded.harness()))
                .collect::<Vec<_>>(),
            [FlowHarness::Antigravity, FlowHarness::Codex],
            "a step saved before switches ran on the flow's harness"
        );
    }

    #[test]
    fn a_timed_out_rebase_or_fix_checks_step_continues_the_same_session_and_take_over_switches_to_checking()
     {
        let timed_out = Some(StepFailure::TimedOut {
            limit_secs: NonZeroU64::new(60).unwrap(),
        });

        let mut rebase = resolving_rebase();
        rebase.handle(FlowEvent::SessionCaptured {
            view: view(90),
            session_id: "sess-rebase".to_owned(),
        });
        rebase.handle(FlowEvent::TerminalExited {
            view: view(90),
            exit: TerminalExit::Code(1),
            failure: timed_out.clone(),
        });
        assert_eq!(
            rebase.summary().controls.first(),
            Some(&FlowControl::Resume)
        );

        let mut taken_rebase = rebase.clone();
        taken_rebase.control(FlowControl::TakeOver).unwrap();
        taken_rebase.handle(FlowEvent::TakeOverOpened(TakeOverConfirmed::Agent));
        let check_effects = taken_rebase.control(FlowControl::Resume).unwrap();
        assert_eq!(
            check_effects,
            vec![FlowEffect::CheckRebasePostConditions {
                worktree: wt(9),
                onto: "refs/remotes/origin/main".to_owned(),
            }]
        );

        let resume_rebase = rebase.control(FlowControl::Resume).unwrap();
        assert!(
            matches!(
                resume_rebase.as_slice(),
                [FlowEffect::OpenUnattendedHelper {
                    resume_session: Some(resumed),
                    replaces: Some(replaced),
                    ..
                }] if resumed.as_str() == "sess-rebase" && *replaced == view(90)
            ),
            "{resume_rebase:?}"
        );

        let mut fix = land_only(FlowMode::Unattended);
        fix.handle(FlowEvent::PushFinished {
            result: Ok(pushed(oid('1'))),
            now_secs: 100,
        });
        fix.handle(FlowEvent::PrSnapshot {
            snapshot: pr(
                '1',
                PrState::Open,
                Mergeable::Mergeable,
                MergeStateStatus::Unstable,
                0,
                1,
                0,
            ),
            now_secs: 150,
        });
        fix.handle(FlowEvent::ChecksFetched(Ok(FetchedChecks::Fixable {
            prompt: Said::new("fix ci".to_owned()).unwrap(),
        })));
        fix.handle(FlowEvent::ViewOpened { view: view(91) });
        fix.handle(FlowEvent::SessionCaptured {
            view: view(91),
            session_id: "sess-ci".to_owned(),
        });
        fix.handle(FlowEvent::TerminalExited {
            view: view(91),
            exit: TerminalExit::Code(1),
            failure: timed_out,
        });
        assert_eq!(fix.fix_checks_attempts, 1);
        assert_eq!(fix.summary().controls.first(), Some(&FlowControl::Resume));

        let mut taken_fix = fix.clone();
        taken_fix.control(FlowControl::TakeOver).unwrap();
        taken_fix.handle(FlowEvent::TakeOverOpened(TakeOverConfirmed::Agent));
        let push_effects = taken_fix.control(FlowControl::Resume).unwrap();
        assert!(
            matches!(
                push_effects.as_slice(),
                [
                    FlowEffect::PushIfAhead { .. },
                    FlowEffect::CloseStepView { view: closed, .. }
                ] if *closed == view(91)
            ),
            "{push_effects:?}"
        );

        let resume_fix = fix.control(FlowControl::Resume).unwrap();
        assert_eq!(
            fix.fix_checks_attempts, 1,
            "continuing a timed-out CI fix spends no extra attempt"
        );
        assert!(
            matches!(
                resume_fix.as_slice(),
                [FlowEffect::OpenUnattendedHelper {
                    resume_session: Some(resumed),
                    replaces: Some(replaced),
                    ..
                }] if resumed.as_str() == "sess-ci" && *replaced == view(91)
            ),
            "{resume_fix:?}"
        );
    }

    #[test]
    fn taking_over_a_running_or_paused_stage_resumes_by_checking_and_advancing_not_rerunning() {
        let (mut running, _) = FlowRun::start(
            wt(1),
            three_review_spec(),
            FlowMode::Unattended,
            FlowHarness::ClaudeCode,
            FlowEntry::PullRequest,
        )
        .unwrap();
        running.handle(FlowEvent::ViewOpened { view: view(10) });
        running.handle(FlowEvent::SessionCaptured {
            view: view(10),
            session_id: "sess-1".to_owned(),
        });

        let mut from_running = running.clone();
        from_running.control(FlowControl::TakeOver).unwrap();
        from_running.handle(FlowEvent::TakeOverOpened(TakeOverConfirmed::Agent));
        assert_eq!(
            from_running.control(FlowControl::Resume).unwrap(),
            vec![FlowEffect::CheckStagePostConditions {
                worktree: wt(1),
                require_open_pr: false,
            }]
        );
        let next = from_running.handle(FlowEvent::StagePostConditionsChecked(Ok(
            StageGatePass::Clean,
        )));
        assert!(
            matches!(
                next.as_slice(),
                [FlowEffect::OpenUnattendedStage {
                    view_name,
                    resume: None,
                    replaces: Some(replaced),
                    ..
                }] if view_name == "illegal-states" && *replaced == view(10)
            ),
            "{next:?}"
        );

        let mut from_failed = running.clone();
        from_failed.handle(FlowEvent::TerminalExited {
            view: view(10),
            exit: TerminalExit::Code(1),
            failure: Some(StepFailure::TimedOut {
                limit_secs: NonZeroU64::new(30).unwrap(),
            }),
        });
        from_failed.control(FlowControl::TakeOver).unwrap();
        let mut unconfirmed = from_failed.clone();
        assert!(!unconfirmed.summary().status.is_taken_over());
        let resumed_unconfirmed = unconfirmed.control(FlowControl::Resume).unwrap();
        assert!(
            matches!(
                resumed_unconfirmed.as_slice(),
                [FlowEffect::OpenUnattendedStage {
                    resume: Some(resumed),
                    ..
                }] if resumed.session.as_str() == "sess-1"
            ),
            "{resumed_unconfirmed:?}"
        );

        from_failed.handle(FlowEvent::TakeOverOpened(TakeOverConfirmed::Agent));
        assert_eq!(
            from_failed.summary().controls.first(),
            Some(&FlowControl::Resume)
        );
        assert_eq!(
            from_failed.control(FlowControl::Resume).unwrap(),
            vec![FlowEffect::CheckStagePostConditions {
                worktree: wt(1),
                require_open_pr: false,
            }]
        );
        let next = from_failed.handle(FlowEvent::StagePostConditionsChecked(Ok(
            StageGatePass::Clean,
        )));
        assert!(
            matches!(
                next.as_slice(),
                [FlowEffect::OpenUnattendedStage { view_name, .. }]
                    if view_name == "illegal-states"
            ),
            "{next:?}"
        );

        let mut bare_paused = running.clone();
        bare_paused.phase = FlowPhase::Paused(PauseState::bare_restart(
            PauseReason::UserPaused,
            "you paused it at tigerstyle".to_owned(),
        ));
        bare_paused.control(FlowControl::TakeOver).unwrap();
        assert!(matches!(
            bare_paused.phase(),
            FlowPhase::Paused(PauseState {
                body: PauseBody::Stopped {
                    resumes: StoppedResumes::Restart { step: None },
                    taken_over_agent: false,
                    ..
                },
                ..
            })
        ));
        bare_paused.handle(FlowEvent::TakeOverOpened(TakeOverConfirmed::Agent));
        assert!(matches!(
            bare_paused.phase(),
            FlowPhase::Paused(PauseState {
                body: PauseBody::Stopped {
                    resumes: StoppedResumes::CheckStage { step: None },
                    taken_over_agent: true,
                    ..
                },
                ..
            })
        ));
        assert_eq!(
            bare_paused.control(FlowControl::Resume).unwrap(),
            vec![FlowEffect::CheckStagePostConditions {
                worktree: wt(1),
                require_open_pr: false,
            }]
        );

        let mut interactive_open = serde_json::to_value(&running).unwrap();
        interactive_open["mode"] = serde_json::json!("Interactive");
        assert!(serde_json::from_value::<FlowRun>(interactive_open).is_err());

        let missing_rebase_session = serde_json::json!({
            "ContinueRebase": {
                "onto": "origin/main",
                "step": {
                    "view": null,
                    "view_name": "rebase 1",
                    "session_id": null,
                }
            }
        });
        assert!(serde_json::from_value::<RebaseResume>(missing_rebase_session).is_err());
    }

    #[test]
    fn review_flow_runs_three_read_only_stages_and_finishes_as_reviewed() {
        let pr = GitHubPullPage::parse("https://github.com/acme/widget/pull/42").unwrap();
        let head_sha = GitOid::parse(&"a".repeat(40)).unwrap();
        let ctx = ReviewContext::new(pr.clone(), head_sha);
        let default_skills = default_review_skills();
        let correctness =
            ReviewArtifact::new(SkillName::parse(BUILTIN_CORRECTNESS_REVIEW).unwrap());
        let invariants =
            ReviewArtifact::new(SkillName::parse(BUILTIN_STATE_INVARIANTS_REVIEW).unwrap());

        let (mut run, effects) = FlowRun::start_review(
            wt(1),
            FlowPolicy::default_policy(),
            FlowHarness::ClaudeCode,
            ctx.clone(),
            &default_skills,
        )
        .unwrap();
        assert_eq!(run.flow_name.as_str(), FLOW_NAME_REVIEW);
        assert_eq!(run.stages.len(), 3);
        assert_eq!(run.review(), Some(&ctx));
        let mut saved = serde_json::to_value(&run).unwrap();
        saved["stages"][0]["effort"] = serde_json::json!("high");
        let why = serde_json::from_value::<FlowRun>(saved).unwrap_err();
        assert!(why.to_string().contains("only ship stages"), "{why}");
        assert_eq!(run.last_pr_url(), Some(pr.as_pull_page()));
        assert!(matches!(
            effects.as_slice(),
            [FlowEffect::OpenUnattendedStage {
                view_name,
                stage: UnattendedStage::Review {
                    stage: ReviewStage::Audit(artifact),
                    ..
                },
                ..
            }] if view_name == "correctness" && *artifact == correctness
        ));
        assert_eq!(run.summary().badge, "1/3 correctness");

        run.handle(FlowEvent::ViewOpened { view: view(10) });
        let check1 = run.handle(FlowEvent::TerminalExited {
            view: view(10),
            exit: TerminalExit::Code(0),
            failure: None,
        });
        assert_eq!(
            check1,
            vec![FlowEffect::CheckReviewStage {
                worktree: wt(1),
                review: ctx.clone(),
                stage: ReviewStage::Audit(correctness.clone()),
            }]
        );

        let step2 = run.handle(FlowEvent::StagePostConditionsChecked(Ok(
            StageGatePass::Clean,
        )));
        assert!(matches!(
            step2.as_slice(),
            [FlowEffect::OpenUnattendedStage {
                view_name,
                stage: UnattendedStage::Review {
                    stage: ReviewStage::Audit(artifact),
                    audits,
                    ..
                },
                replaces: Some(replaced),
                ..
            }] if view_name == "state-invariants"
                && *artifact == invariants
                && *replaced == view(10)
                && audits == &[(correctness.clone(), AuditOutcome::Produced), (invariants.clone(), AuditOutcome::Pending)]
        ));
        assert_eq!(run.summary().badge, "2/3 state-invariants");

        run.handle(FlowEvent::ViewOpened { view: view(11) });
        let check2 = run.handle(FlowEvent::TerminalExited {
            view: view(11),
            exit: TerminalExit::Code(0),
            failure: None,
        });
        assert_eq!(
            check2,
            vec![FlowEffect::CheckReviewStage {
                worktree: wt(1),
                review: ctx.clone(),
                stage: ReviewStage::Audit(invariants.clone()),
            }]
        );

        let step3 = run.handle(FlowEvent::StagePostConditionsChecked(Ok(
            StageGatePass::Clean,
        )));
        assert!(matches!(
            step3.as_slice(),
            [FlowEffect::OpenUnattendedStage {
                view_name,
                stage: UnattendedStage::Review {
                    stage: ReviewStage::Triage,
                    audits,
                    ..
                },
                replaces: Some(replaced),
                ..
            }] if view_name == "triage"
                && *replaced == view(11)
                && audits == &[(correctness.clone(), AuditOutcome::Produced), (invariants.clone(), AuditOutcome::Produced)]
        ));
        assert_eq!(run.summary().badge, "3/3 triage");

        run.handle(FlowEvent::ViewOpened { view: view(12) });
        let check3 = run.handle(FlowEvent::TerminalExited {
            view: view(12),
            exit: TerminalExit::Code(0),
            failure: None,
        });
        assert_eq!(
            check3,
            vec![FlowEffect::CheckReviewStage {
                worktree: wt(1),
                review: ctx.clone(),
                stage: ReviewStage::Triage,
            }]
        );

        let paused_effects = run.handle(FlowEvent::StagePostConditionsChecked(Err(
            StageGateFailure::Failed("review.json: invalid".to_owned()),
        )));
        assert!(matches!(run.phase(), FlowPhase::Paused(_)));
        assert!(
            !run.available_controls().contains(&FlowControl::SkipStep),
            "triage cannot be skipped to finish as reviewed without valid artifacts"
        );
        assert!(run.control(FlowControl::SkipStep).is_err());
        assert!(matches!(
            paused_effects.as_slice(),
            [FlowEffect::Alert { .. }]
        ));

        let round_tripped: FlowRun =
            serde_json::from_str(&serde_json::to_string(&run).unwrap()).unwrap();
        assert_eq!(round_tripped, run);

        let resumed = run.control(FlowControl::Resume).unwrap();
        assert_eq!(
            resumed,
            vec![FlowEffect::CheckReviewStage {
                worktree: wt(1),
                review: ctx,
                stage: ReviewStage::Triage,
            }]
        );

        let done = run.handle(FlowEvent::StagePostConditionsChecked(Ok(
            StageGatePass::Clean,
        )));
        assert_eq!(run.phase(), &FlowPhase::Done(FlowDone::Reviewed));
        assert_eq!(run.summary().badge, "reviewed");
        assert_eq!(run.summary().status, FlowStatus::Reviewed);
        assert!(done.iter().any(|e| matches!(
            e,
            FlowEffect::CloseStepView { view: v, .. } if *v == view(12)
        )));
        assert!(done.iter().any(|e| matches!(
            e,
            FlowEffect::Alert { title, .. } if title == "Review complete"
        )));
    }

    #[test]
    fn review_skip_audit_emits_clear_artifact_and_tracks_skipped_outcome() {
        let pr = GitHubPullPage::parse("https://github.com/acme/widget/pull/42").unwrap();
        let head_sha = GitOid::parse(&"a".repeat(40)).unwrap();
        let ctx = ReviewContext::new(pr, head_sha);
        let default_skills = default_review_skills();
        let correctness =
            ReviewArtifact::new(SkillName::parse(BUILTIN_CORRECTNESS_REVIEW).unwrap());
        let invariants =
            ReviewArtifact::new(SkillName::parse(BUILTIN_STATE_INVARIANTS_REVIEW).unwrap());
        let (mut run, _) = FlowRun::start_review(
            wt(1),
            FlowPolicy::default_policy(),
            FlowHarness::ClaudeCode,
            ctx.clone(),
            &default_skills,
        )
        .unwrap();

        run.handle(FlowEvent::ViewOpened { view: view(10) });
        run.control(FlowControl::Pause).unwrap();
        let skipped = run.control(FlowControl::SkipStep).unwrap();
        assert!(skipped.iter().any(|effect| matches!(
            effect,
            FlowEffect::ClearReviewArtifact {
                review,
                artifact,
                ..
            } if *review == ctx && *artifact == correctness
        )));
        assert!(skipped.iter().any(|effect| matches!(
            effect,
            FlowEffect::OpenUnattendedStage {
                stage: UnattendedStage::Review {
                    stage: ReviewStage::Audit(artifact),
                    audits,
                    ..
                },
                ..
            } if *artifact == invariants
                && audits == &[(correctness.clone(), AuditOutcome::Skipped), (invariants.clone(), AuditOutcome::Pending)]
        )));
    }

    #[test]
    fn review_validation_rejects_illegal_states_and_concurrent_same_head() {
        let default_skills = default_review_skills();
        let mut bad_triage_order = review_stages(&default_skills);
        bad_triage_order.swap(0, 2);
        assert!(
            validate_run_stages(FLOW_NAME_REVIEW, &bad_triage_order, FlowKind::Review).is_err()
        );

        let mut missing_triage = review_stages(&default_skills);
        missing_triage.pop();
        assert!(validate_run_stages(FLOW_NAME_REVIEW, &missing_triage, FlowKind::Review).is_err());

        let mut duplicate_audit = review_stages(&default_skills);
        duplicate_audit[1] = duplicate_audit[0].clone();
        assert!(validate_run_stages(FLOW_NAME_REVIEW, &duplicate_audit, FlowKind::Review).is_err());

        let triage_only = vec![RunStage {
            effort: None,
            label: FlowLabel::parse("stage label", "triage").unwrap(),
            kind: RunStageKind::Review(ReviewStage::Triage),
        }];
        assert!(validate_run_stages(FLOW_NAME_REVIEW, &triage_only, FlowKind::Review).is_err());

        let non_github = serde_json::json!({
            "pr": "https://ghe.example.com/acme/widget/pull/42",
            "head_sha": "a".repeat(40),
        });
        assert!(serde_json::from_value::<ReviewContext>(non_github).is_err());

        let pr = GitHubPullPage::parse("https://github.com/acme/widget/pull/42").unwrap();
        let head_sha = GitOid::parse(&"a".repeat(40)).unwrap();
        let review = ReviewContext::new(pr.clone(), head_sha);
        let (mut review_run, _) = FlowRun::start_review(
            wt(1),
            FlowPolicy::default_policy(),
            FlowHarness::ClaudeCode,
            review.clone(),
            &default_skills,
        )
        .unwrap();
        review_run.phase = FlowPhase::Done(FlowDone::PrOpen);
        assert!(review_run.validate().is_err());

        review_run.phase = FlowPhase::RunningStage(RunningStep::fresh(
            FlowLabel::parse("step name", "illegal-states").unwrap(),
        ));
        review_run.flow_name = FlowLabel::parse("flow name", "other").unwrap();
        assert!(review_run.validate().is_err());
        review_run.flow_name = FlowLabel::parse("flow name", FLOW_NAME_REVIEW).unwrap();

        review_run.last_pr_url = Some(pr.into_pull_page());
        assert!(review_run.validate().is_err());
        review_run.last_pr_url = None;

        review_run.rebase_attempts = 1;
        assert!(review_run.validate().is_err());
        review_run.rebase_attempts = 0;

        review_run.phase = FlowPhase::Paused(PauseState::stopped(
            PauseReason::UserPaused,
            "paused".to_owned(),
            StoppedResumes::WaitInteractive {
                view: PausedViewId::FlowOwned(view(1)),
                view_name: "illegal-states".to_owned(),
                session_id: None,
            },
        ));
        assert!(review_run.validate().is_err());

        let mut ship_run = land_only(FlowMode::Unattended);
        ship_run.phase = FlowPhase::Done(FlowDone::Reviewed);
        assert!(ship_run.validate().is_err());

        let mut registry = FlowRegistry::default();
        registry
            .start_review(
                wt(1),
                FlowPolicy::default_policy(),
                FlowHarness::ClaudeCode,
                review.clone(),
                &default_skills,
            )
            .unwrap();
        assert!(
            registry
                .start_review(
                    wt(2),
                    FlowPolicy::default_policy(),
                    FlowHarness::ClaudeCode,
                    review,
                    &default_skills,
                )
                .is_err(),
            "two worktrees cannot concurrently review the same PR head"
        );
    }

    #[test]
    fn codex_persistent_effort_survives_reload_and_is_rejected_for_other_harnesses() {
        let level: Effort = "persistent".parse().unwrap();
        assert_eq!(
            level.args(FlowHarness::Codex),
            ["-c", "model_reasoning_effort=persistent"]
        );
        let mut spec = FlowSpec::default_spec();
        spec.stages[1].effort = Some(level);
        let start = |harness| {
            FlowRun::start(
                wt(1),
                spec.clone(),
                FlowMode::Unattended,
                harness,
                FlowEntry::PullRequest,
            )
        };
        let (run, _) = start(FlowHarness::Codex).unwrap();
        let saved = serde_json::to_value(&run).unwrap();
        let restored = serde_json::from_value::<FlowRun>(saved).unwrap();
        assert_eq!(restored.summary().effort, Some(level));
        for harness in [
            FlowHarness::ClaudeCode,
            FlowHarness::Pi,
            FlowHarness::Antigravity,
        ] {
            let why = start(harness).unwrap_err();
            assert!(why.contains("persistent"), "{why}");
            assert!(why.contains(harness.program()), "{why}");
        }
        let too_long = "x".repeat(NAME_BYTES_MAX + 1);
        assert!(!too_long.parse::<Effort>().unwrap_err().contains(&too_long));
    }

    #[test]
    fn ship_effort_follows_the_stage_through_skill_selection_and_implicit_implementation() {
        let mut spec = FlowSpec::default_spec();
        spec.stages.remove(0);
        let high = Some("high".parse().unwrap());
        let low = Some("low".parse().unwrap());
        spec.stages[0].effort = high;
        spec.stages[1].effort = low;
        let mut picked = spec
            .with_review_skills(&ShipReviewSkills::Selected(single_review_skill(
                "tigerstyle",
            )))
            .unwrap();
        let entry = FlowEntry::Implement {
            prompt: "build it".to_owned(),
            pr: PrOpening::Ready,
        };
        let stages = picked.effective_stages(entry.clone()).unwrap();
        assert_eq!(stages[0].effort, None);
        assert_eq!(stages[1].effort, high);
        assert_eq!(stages[2].effort, low);
        let saved = serde_json::to_value(&stages).unwrap();
        assert!(saved[0].get("effort").is_none());
        assert_eq!(
            serde_json::from_value::<Vec<RunStage>>(saved).unwrap(),
            stages
        );

        picked.effort_override = Some("medium".parse().unwrap());
        for stage in picked.effective_stages(entry).unwrap() {
            assert_eq!(stage.effort, picked.effort_override);
        }
    }

    #[test]
    fn flow_spec_with_review_skills_replaces_or_skips_review_stage() {
        let skill = |raw: &str| SkillName::parse(raw).unwrap();
        let default = FlowSpec::default_spec();
        assert_eq!(
            default.default_review_skills(),
            vec![
                skill(BUILTIN_CORRECTNESS_REVIEW),
                skill(BUILTIN_STATE_INVARIANTS_REVIEW),
            ]
        );
        for name in [BUILTIN_CORRECTNESS_REVIEW, BUILTIN_STATE_INVARIANTS_REVIEW] {
            let prompt = builtin_review_prompt(name).expect("built-in review prompt exists");
            assert!(prompt.description.starts_with("Audit "));
            assert!(prompt.body.starts_with("Audit "));
            assert!(prompt.description.len() < prompt.body.len());
        }
        assert!(builtin_review_prompt("custom-review").is_none());
        assert_eq!(
            default_skill_label(BUILTIN_CORRECTNESS_REVIEW),
            "correctness"
        );
        assert_eq!(
            default_skill_label(BUILTIN_STATE_INVARIANTS_REVIEW),
            "state-invariants"
        );

        let unchanged = default
            .with_review_skills(&ShipReviewSkills::Default)
            .unwrap();
        assert_eq!(unchanged, default);

        let skipped = default.with_review_skills(&ShipReviewSkills::Skip).unwrap();
        assert_eq!(skipped.stages.len(), 2);
        assert_eq!(skipped.stages[0].kind, StageKind::Implement);
        assert_eq!(skipped.stages[1].kind, StageKind::Land);

        let one = default
            .with_review_skills(&ShipReviewSkills::Selected(ReviewSkills::single(skill(
                "tigerstyle",
            ))))
            .unwrap();
        assert_eq!(one.stages.len(), 3);
        assert_eq!(one.stages[1].label, "tigerstyle");
        assert_eq!(
            one.stages[1].kind,
            StageKind::ReviewSkill(ReviewSkills::single(skill("tigerstyle")))
        );

        let two_skills = ReviewSkills::parse(skill("tigerstyle"), vec![skill("simplify")]).unwrap();
        let two = default
            .with_review_skills(&ShipReviewSkills::Selected(two_skills.clone()))
            .unwrap();
        assert_eq!(two.stages.len(), 3);
        assert_eq!(two.stages[1].label, "review");
        assert_eq!(two.stages[1].kind, StageKind::ReviewSkill(two_skills));

        assert!(SkillName::parse("a,b").is_err());
        assert!(SkillName::parse("a,").is_err());

        let three_review = ReviewSkills::from_list(vec![
            skill("make-illegal-states-unrepresentable"),
            skill("thermo-nuclear-review"),
            skill("tigerstyle"),
        ])
        .unwrap();
        let stages = review_stages(&three_review);
        assert_eq!(stages.len(), 4);
        assert_eq!(stages[0].label.as_str(), "illegal-states");
        assert_eq!(stages[1].label.as_str(), "thermo-nuclear");
        assert_eq!(stages[2].label.as_str(), "tigerstyle");
        assert_eq!(stages[3].label.as_str(), "triage");

        let legacy_outcomes: ReviewAuditOutcomes = serde_json::from_value(serde_json::json!({
            "illegal_states": "Produced",
            "thermo_nuclear": "Skipped",
        }))
        .unwrap();
        assert_eq!(
            legacy_outcomes.get(&ReviewArtifact::new(skill(
                "make-illegal-states-unrepresentable"
            ))),
            AuditOutcome::Produced
        );
        assert_eq!(
            legacy_outcomes.get(&ReviewArtifact::new(skill("thermo-nuclear-review"))),
            AuditOutcome::Skipped
        );

        assert!(
            serde_json::from_value::<ReviewAuditOutcomes>(serde_json::json!({
                "by_skill": { "bad skill": "Produced" }
            }))
            .is_err()
        );
        assert!(
            serde_json::from_value::<ReviewAuditOutcomes>(serde_json::json!({
                "by_skill": "corrupt"
            }))
            .is_err()
        );
        assert!(
            serde_json::from_value::<ReviewAuditOutcomes>(serde_json::json!({
                "by_skill": {},
                "extra": true
            }))
            .is_err()
        );
        assert!(
            serde_json::from_value::<ReviewAuditOutcomes>(serde_json::json!({
                "illegal_states": "Produced",
                "extra": true
            }))
            .is_err()
        );
        let too_many: BTreeMap<String, &str> = (0..=STAGE_SKILLS_MAX)
            .map(|i| (format!("skill-{i}"), "Produced"))
            .collect();
        assert!(
            serde_json::from_value::<ReviewAuditOutcomes>(serde_json::json!({
                "by_skill": too_many
            }))
            .is_err()
        );
    }

    #[test]
    fn step_prompt_text_and_implement_prompt_reject_invalid_values() {
        assert!(StepPromptText::parse("   \n ".to_owned()).is_err());
        assert!(StepPromptText::parse("a".repeat(STEP_PROMPT_BYTES_MAX + 1)).is_err());
        assert!(StepPromptText::parse("ok\0bad".to_owned()).is_err());
        assert_eq!(
            StepPromptText::parse("review this".to_owned())
                .unwrap()
                .as_str(),
            "review this"
        );

        assert!(serde_json::from_str::<ImplementPrompt>("\"   \"").is_err());
        assert!(serde_json::from_str::<ImplementPrompt>("\"a\\u0000b\"").is_err());
        let valid: ImplementPrompt = serde_json::from_str("\"ship it\"").unwrap();
        assert_eq!(valid.as_str(), "ship it");
    }

    #[test]
    fn a_reported_step_pauses_with_its_report_over_success_and_timeout_and_survives_restart() {
        let reported = StepFailure::reported("gh login expired;\n  run gh auth login").unwrap();
        assert!(StepFailure::reported("  \n\t ").is_err());
        assert_eq!(
            StepFailure::decode(&reported.encoded()),
            Ok(reported.clone())
        );
        assert_eq!(
            reported.of_step("implement"),
            "implement reported: gh login expired; run gh auth login"
        );
        assert_eq!(reported.to_string(), "gh login expired; run gh auth login");
        assert!(StepSaid::parse("  \n\t ").is_err());

        let (mut run, _) = FlowRun::start(
            wt(1),
            FlowSpec::default_spec(),
            FlowMode::Unattended,
            FlowHarness::ClaudeCode,
            FlowEntry::PullRequest,
        )
        .unwrap();
        run.handle(FlowEvent::ViewOpened { view: view(10) });
        run.handle(FlowEvent::SessionCaptured {
            view: view(10),
            session_id: "sess-r1".to_owned(),
        });
        let recorded = run
            .report_step(StepSaid::parse("gh auth token expired").unwrap())
            .unwrap();
        assert_eq!(recorded.step_name.as_str(), "review");
        assert_eq!(recorded.effect, ReportStepEffect::Recorded);
        assert_eq!(
            run.summary().detail.as_deref(),
            Some("review reported: gh auth token expired")
        );
        let idempotent = run
            .report_step(StepSaid::parse("gh auth token expired").unwrap())
            .unwrap();
        assert_eq!(idempotent.effect, ReportStepEffect::AlreadyRecorded);
        assert!(
            run.report_step(StepSaid::parse("a different reason").unwrap())
                .is_err(),
            "a second conflicting report on the same step must be refused"
        );
        let round_tripped: FlowRun =
            serde_json::from_str(&serde_json::to_string(&run).unwrap()).unwrap();
        assert_eq!(round_tripped, run);

        let effects = run.handle(FlowEvent::TerminalExited {
            view: view(10),
            exit: TerminalExit::Code(0),
            failure: None,
        });
        let [FlowEffect::Alert { title, detail, .. }] = effects.as_slice() else {
            panic!("a reported step pauses immediately without post-condition checks: {effects:?}");
        };
        assert_eq!(title, "Flow paused: step failed");
        assert_eq!(
            detail,
            "review reported: gh auth token expired; retry the step, or take over to see what went wrong"
        );
        let summary = run.summary();
        assert_eq!(summary.status.pause_reason(), Some(PauseReason::StepFailed));
        assert_eq!(summary.detail.as_deref(), Some(detail.as_str()));
        assert_eq!(
            summary.resume_session.as_ref().map(SessionId::as_str),
            Some("sess-r1")
        );
        assert!(
            run.report_step(StepSaid::parse("too late").unwrap())
                .is_err(),
            "a paused flow refuses step reports"
        );

        let (mut idle_after_report, _) = FlowRun::start(
            wt(2),
            FlowSpec::default_spec(),
            FlowMode::Unattended,
            FlowHarness::ClaudeCode,
            FlowEntry::PullRequest,
        )
        .unwrap();
        idle_after_report.handle(FlowEvent::ViewOpened { view: view(20) });
        idle_after_report.handle(FlowEvent::SessionCaptured {
            view: view(20),
            session_id: "sess-r2".to_owned(),
        });
        idle_after_report
            .report_step(StepSaid::parse("postgres unreachable").unwrap())
            .unwrap();
        let effects = idle_after_report.handle(FlowEvent::TerminalExited {
            view: view(20),
            exit: TerminalExit::Code(1),
            failure: Some(StepFailure::Idle {
                limit_secs: NonZeroU64::new(60).unwrap(),
            }),
        });
        let [FlowEffect::Alert { detail, .. }] = effects.as_slice() else {
            panic!("expected pause alert: {effects:?}");
        };
        assert!(
            detail.starts_with("review reported: postgres unreachable; "),
            "{detail}"
        );
        assert_eq!(
            idle_after_report.summary().controls[0],
            FlowControl::RetryStep
        );

        let (mut restarted, _) = FlowRun::start(
            wt(3),
            FlowSpec::default_spec(),
            FlowMode::Unattended,
            FlowHarness::ClaudeCode,
            FlowEntry::PullRequest,
        )
        .unwrap();
        restarted.handle(FlowEvent::ViewOpened { view: view(30) });
        restarted
            .report_step(StepSaid::parse("missing tool: protoc").unwrap())
            .unwrap();
        let restart_effects = restarted.handle(FlowEvent::DaemonRestarted);
        let [FlowEffect::Alert { detail, .. }] = restart_effects.as_slice() else {
            panic!("expected restart alert: {restart_effects:?}");
        };
        assert!(
            detail.starts_with("review reported: missing tool: protoc; "),
            "{detail}"
        );
        assert_eq!(
            restarted.summary().status.pause_reason(),
            Some(PauseReason::StepFailed)
        );

        let (mut interactive, _) = FlowRun::start(
            wt(4),
            FlowSpec::default_spec(),
            FlowMode::Interactive,
            FlowHarness::ClaudeCode,
            FlowEntry::PullRequest,
        )
        .unwrap();
        assert!(matches!(
            interactive.phase,
            FlowPhase::OpeningInteractive { .. }
        ));
        assert!(
            interactive
                .report_step(StepSaid::parse("blocked").unwrap())
                .is_err(),
            "interactive stages do not accept unattended reports"
        );
        let mut bogus_interactive_json = serde_json::to_value(&interactive).unwrap();
        bogus_interactive_json["phase"] = serde_json::json!({
            "RunningStage": {
                "view": null,
                "view_name": "review",
                "session_id": null,
                "reported": "bogus"
            }
        });
        assert!(
            serde_json::from_value::<FlowRun>(bogus_interactive_json).is_err(),
            "legacy interactive RunningStage with reported must fail deserialization"
        );
        let mut legacy_interactive_json = serde_json::to_value(&interactive).unwrap();
        legacy_interactive_json["phase"] = serde_json::json!({
            "RunningStage": {
                "view": null,
                "view_name": "review",
                "session_id": null
            }
        });
        let migrated_interactive: FlowRun =
            serde_json::from_value(legacy_interactive_json).unwrap();
        assert_eq!(migrated_interactive, interactive);

        let mut rebase_run = land_only(FlowMode::Unattended);
        rebase_run.handle(FlowEvent::PushFinished {
            result: Ok(pushed(oid('a'))),
            now_secs: 1,
        });
        rebase_run.handle(FlowEvent::PrSnapshot {
            snapshot: PrSnapshot {
                location: location("feature"),
                url: page(),
                state: PrState::Open,
                head_oid: oid('a'),
                base_name: "main".to_owned(),
                mergeable: Mergeable::Conflicting,
                merge_state: MergeStateStatus::Dirty,
                checks: Some(Checks {
                    pending: 0,
                    failed: 0,
                    passed: 1,
                }),
            },
            now_secs: 30,
        });
        rebase_run.handle(FlowEvent::RebaseFinished(RebaseOutcome::Stopped {
            onto: "origin/main".to_owned(),
            prompt: "resolve conflicts".to_owned(),
        }));
        rebase_run.handle(FlowEvent::ViewOpened { view: view(40) });
        let helper = rebase_run
            .report_step(StepSaid::parse("binary file conflict needs human decision").unwrap())
            .unwrap();
        assert_eq!(helper.step_name.as_str(), "rebase 1");
        assert_eq!(
            rebase_run.summary().detail.as_deref(),
            Some("rebase 1 reported: binary file conflict needs human decision")
        );
        let effects = rebase_run.handle(FlowEvent::TerminalExited {
            view: view(40),
            exit: TerminalExit::Code(0),
            failure: None,
        });
        let [FlowEffect::Alert { detail, .. }] = effects.as_slice() else {
            panic!("expected rebase helper report alert: {effects:?}");
        };
        assert!(
            detail.starts_with("rebase 1 reported: binary file conflict needs human decision; "),
            "{detail}"
        );
        assert_eq!(
            rebase_run.summary().status.pause_reason(),
            Some(PauseReason::StepFailed)
        );
        let controls = rebase_run.summary().controls;
        assert_eq!(controls[0], FlowControl::Resume);
        assert!(detail.contains(RESOLVE_REBASE_ADVICE), "{detail}");
        assert!(!controls.contains(&FlowControl::SkipStep));
        assert!(rebase_run.control(FlowControl::SkipStep).is_err());
        assert!(matches!(
            rebase_run.control(FlowControl::Resume).unwrap().as_slice(),
            [FlowEffect::CheckRebasePostConditions { onto, .. }] if onto == "origin/main"
        ));

        let report_payload = StepReport::new(StepSaid::parse("missing tool").unwrap());
        assert_eq!(
            StepReport::decode(&report_payload.encoded()),
            Ok(report_payload)
        );
        assert!(StepReport::decode(r#"{"said":"not a report"}"#).is_err());
        assert!(StepReport::decode(r#"{"reported":"ok","extra":1}"#).is_err());

        let stamp = StepStamp::for_step(42, wt(7), 3);
        assert_eq!(StepStamp::parse(stamp.as_str()), Ok(stamp));
        assert!(StepStamp::parse("").is_err());
        assert!(StepStamp::parse("42-0-3").is_err());
        assert!(StepStamp::parse("42-7-3-extra").is_err());
        assert!(StepStamp::parse("bad-7-3").is_err());

        let (mut worker_failed, _) = FlowRun::start(
            wt(5),
            FlowSpec::default_spec(),
            FlowMode::Unattended,
            FlowHarness::ClaudeCode,
            FlowEntry::PullRequest,
        )
        .unwrap();
        worker_failed.handle(FlowEvent::ViewOpened { view: view(50) });
        worker_failed
            .report_step(StepSaid::parse("db unreachable").unwrap())
            .unwrap();
        let effects = worker_failed.handle(FlowEvent::WorkerFailed {
            why: "worker panic".to_owned(),
        });
        let [FlowEffect::Alert { detail, .. }] = effects.as_slice() else {
            panic!("expected worker-failed pause alert: {effects:?}");
        };
        assert!(
            detail.starts_with("review reported: db unreachable; "),
            "worker failure must preserve an already-recorded report: {detail}"
        );

        let (mut reverted, _) = FlowRun::start(
            wt(6),
            FlowSpec::default_spec(),
            FlowMode::Unattended,
            FlowHarness::ClaudeCode,
            FlowEntry::PullRequest,
        )
        .unwrap();
        reverted.handle(FlowEvent::ViewOpened { view: view(60) });
        reverted
            .report_step(StepSaid::parse("transient save failure").unwrap())
            .unwrap();
        reverted.revert_report_step();
        assert!(reverted.summary().detail.is_none());
        reverted
            .report_step(StepSaid::parse("fresh report after revert").unwrap())
            .unwrap();
    }

    #[test]
    fn default_flow_loads_all_three_review_skills_in_one_stage() {
        let spec = FlowSpec::default_spec();
        assert_eq!(spec.validate(), Ok(()));
        let stages = spec
            .effective_stages(FlowEntry::Implement {
                prompt: "Tackle #1102".to_owned(),
                pr: PrOpening::Draft,
            })
            .unwrap();
        assert_eq!(stages.len(), 3);
        assert_eq!(stages[0].label.as_str(), "implement");
        assert_eq!(stages[1].label.as_str(), "review");
        let summary_skills = stages[1].skills().expect("review stage reports its skills");
        assert_eq!(summary_skills.single_skill(), None);
        let RunStageKind::Agent(AgentStage::ReviewSkill(skills)) = &stages[1].kind else {
            panic!("expected combined review stage: {:?}", stages[1].kind);
        };
        assert_eq!(skills, &summary_skills);
        assert_eq!(skills.primary().as_str(), BUILTIN_CORRECTNESS_REVIEW);
        let extras: Vec<&str> = skills.extra().iter().map(SkillName::as_str).collect();
        assert_eq!(extras, [BUILTIN_STATE_INVARIANTS_REVIEW]);
        assert_eq!(stages[2].label.as_str(), "land");
    }

    #[test]
    fn review_skills_enforces_invariants_on_construction_and_deserialization() {
        assert!(SkillName::parse("").is_err());
        assert!(SkillName::parse("   ").is_err());
        assert!(SkillName::parse("/tigerstyle").is_err());
        assert!(SkillName::parse("foo bar").is_err());
        assert!(SkillName::parse("a`b").is_err());
        assert!(SkillName::parse("a'b").is_err());
        assert!(SkillName::parse("a\"b").is_err());
        assert_eq!(
            SkillName::parse("plugin:skill").unwrap().as_str(),
            "plugin:skill"
        );

        let skill = |raw: &str| SkillName::parse(raw).unwrap();
        assert!(
            ReviewSkills::parse(skill("tigerstyle"), vec![skill("tigerstyle")])
                .unwrap_err()
                .contains("duplicate")
        );
        assert!(
            ReviewSkills::parse(
                skill("thermo-nuclear-review"),
                vec![skill("tigerstyle"), skill("tigerstyle")],
            )
            .unwrap_err()
            .contains("duplicate")
        );
        assert!(
            ReviewSkills::parse(
                skill("s0"),
                (1..=STAGE_SKILLS_MAX)
                    .map(|i| skill(&format!("s{i}")))
                    .collect(),
            )
            .unwrap_err()
            .contains("exceeding limit")
        );

        let legacy: AgentStage =
            serde_json::from_str(r#"{"ReviewSkill":{"skill":"tigerstyle"}}"#).unwrap();
        assert_eq!(
            legacy,
            AgentStage::ReviewSkill(single_review_skill("tigerstyle"))
        );
        let encoded_single = serde_json::to_string(&legacy).unwrap();
        assert!(!encoded_single.contains("extra_skills"), "{encoded_single}");

        assert!(
            serde_json::from_str::<AgentStage>(
                r#"{"ReviewSkill":{"skill":"tigerstyle","extra_skills":["tigerstyle"]}}"#
            )
            .is_err(),
            "standalone AgentStage deserialization rejects duplicate skills"
        );
        assert!(
            serde_json::from_str::<AgentStage>(
                r#"{"ReviewSkill":{"skill":"tigerstyle","skills":["other"]}}"#
            )
            .is_err(),
            "unknown field `skills` on AgentStage::ReviewSkill is rejected rather than ignored"
        );
        assert!(
            serde_json::from_str::<AgentStage>(r#"{"ReviewSkill":{"skill":"/tigerstyle"}}"#)
                .is_err(),
            "slash-prefixed skill name is rejected on disk"
        );
        assert!(
            serde_json::from_str::<RunStage>(r#"{"label":"land","kind":"Land","extra":1}"#)
                .is_err(),
            "unknown field on RunStage is rejected"
        );

        let (run, _) = FlowRun::start(
            wt(1),
            FlowSpec::default_spec(),
            FlowMode::Unattended,
            FlowHarness::ClaudeCode,
            FlowEntry::PullRequest,
        )
        .unwrap();
        let saved = serde_json::to_value(&run).unwrap();
        let loaded: FlowRun = serde_json::from_value(saved.clone()).unwrap();
        assert_eq!(loaded, run);

        let mut dup_disk = saved;
        dup_disk["stages"][0]["kind"]["Agent"]["ReviewSkill"]["extra_skills"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!(BUILTIN_STATE_INVARIANTS_REVIEW));
        assert!(
            serde_json::from_value::<FlowRun>(dup_disk).is_err(),
            "duplicate extra skill on disk fails deserialization"
        );
    }

    #[test]
    fn review_fix_flow_lifecycle_checks_outcomes_and_opens_findings_with_fixed_badge() {
        let pr = GitHubPullPage::parse("https://github.com/acme/widget/pull/42").unwrap();
        let reviewed = oid('a');
        let f1 = crate::reviews::FindingId::parse("f1").unwrap();
        assert!(
            ReviewFixContext::new(pr.clone(), reviewed.clone(), Vec::new()).is_err(),
            "fix context requires at least one finding id"
        );

        let fix = ReviewFixContext::new(pr, reviewed, vec![f1.clone()]).unwrap();
        let (run, start_effects) = FlowRun::start_review_fix(
            wt(7),
            FlowPolicy::default_policy(),
            FlowHarness::ClaudeCode,
            fix.clone(),
        )
        .unwrap();
        assert_eq!(run.flow_name.as_str(), FLOW_NAME_FIX);
        assert_eq!(run.review_fix().unwrap().finding_ids(), &[f1]);
        assert!(matches!(
            start_effects.as_slice(),
            [FlowEffect::OpenUnattendedStage {
                stage: UnattendedStage::ReviewFix(_),
                ..
            }]
        ));

        let roundtrip: FlowRun =
            serde_json::from_value(serde_json::to_value(&run).unwrap()).unwrap();
        assert_eq!(roundtrip, run);

        let mut registry = FlowRegistry::default();
        let effects = registry
            .start_review_fix(
                wt(7),
                FlowPolicy::default_policy(),
                FlowHarness::ClaudeCode,
                fix,
            )
            .unwrap();
        assert!(matches!(
            effects.as_slice(),
            [FlowEffect::OpenUnattendedStage {
                stage: UnattendedStage::ReviewFix(_),
                ..
            }]
        ));
        let view = ViewId::of(1).unwrap();
        let after_open = registry.handle(wt(7), FlowEvent::ViewOpened { view }, 0);
        assert_eq!(after_open, []);

        let after_exit = registry.handle(
            wt(7),
            FlowEvent::TerminalExited {
                view,
                exit: TerminalExit::Code(0),
                failure: None,
            },
            0,
        );
        assert!(matches!(
            after_exit.as_slice(),
            [FlowEffect::CheckReviewFix { .. }]
        ));

        let finished = registry.handle(
            wt(7),
            FlowEvent::StagePostConditionsChecked(Ok(StageGatePass::Clean)),
            0,
        );
        assert!(
            finished
                .iter()
                .any(|effect| matches!(effect, FlowEffect::OpenFindingsView { .. })),
            "completed fix flow opens Findings view in background: {finished:?}"
        );
        assert!(
            finished
                .iter()
                .any(|effect| matches!(effect, FlowEffect::Alert { .. })),
            "completed fix flow sends alert: {finished:?}"
        );
        let row = registry.get(wt(7)).unwrap().summary();
        assert_eq!(row.status, FlowStatus::Reviewed);
        assert_eq!(row.badge, "fixed");
    }

    #[test]
    fn review_and_review_fix_dedup_same_pr_head_and_reject_dual_context_on_disk() {
        let pr = GitHubPullPage::parse("https://github.com/acme/widget/pull/42").unwrap();
        let reviewed = oid('a');
        let f1 = crate::reviews::FindingId::parse("f1").unwrap();
        let fix = ReviewFixContext::new(pr.clone(), reviewed.clone(), vec![f1]).unwrap();
        let review = ReviewContext::new(pr, reviewed);

        let mut registry = FlowRegistry::default();
        registry
            .start_review_fix(
                wt(1),
                FlowPolicy::default_policy(),
                FlowHarness::ClaudeCode,
                fix.clone(),
            )
            .unwrap();
        assert!(
            registry
                .start_review_fix(
                    wt(2),
                    FlowPolicy::default_policy(),
                    FlowHarness::ClaudeCode,
                    fix.clone(),
                )
                .is_err(),
            "two worktrees must not concurrently fix the same review"
        );
        let default_skills = default_review_skills();
        assert!(
            registry
                .start_review(
                    wt(2),
                    FlowPolicy::default_policy(),
                    FlowHarness::ClaudeCode,
                    review.clone(),
                    &default_skills,
                )
                .is_err(),
            "cannot start review on same PR head while fix flow is active"
        );

        let (run, _) = FlowRun::start_review_fix(
            wt(3),
            FlowPolicy::default_policy(),
            FlowHarness::ClaudeCode,
            fix,
        )
        .unwrap();
        let mut raw = serde_json::to_value(&run).unwrap();
        raw["review"] = serde_json::to_value(ReviewRun::new(review)).unwrap();
        assert!(
            serde_json::from_value::<FlowRun>(raw).is_err(),
            "FlowRun on disk with both review and review_fix must be rejected"
        );
    }

    #[test]
    fn start_review_and_start_review_fix_preserve_error_precedence_and_no_mutation_on_build_error()
    {
        let pr = GitHubPullPage::parse("https://github.com/acme/widget/pull/42").unwrap();
        let head = oid('a');
        let f1 = crate::reviews::FindingId::parse("f1").unwrap();
        let fix = ReviewFixContext::new(pr.clone(), head.clone(), vec![f1]).unwrap();
        let review = ReviewContext::new(pr, head);
        let default_skills = default_review_skills();
        let invalid_policy = FlowPolicy {
            rebase_attempts_max: RETRY_ATTEMPTS_MAX + 1,
            ..FlowPolicy::default_policy()
        };

        let mut registry = FlowRegistry::default();
        assert!(
            registry
                .start_review(
                    wt(1),
                    invalid_policy.clone(),
                    FlowHarness::ClaudeCode,
                    review.clone(),
                    &default_skills,
                )
                .is_err()
        );
        assert!(registry.get(wt(1)).is_none());
        assert!(
            registry
                .start_review_fix(
                    wt(1),
                    invalid_policy.clone(),
                    FlowHarness::ClaudeCode,
                    fix.clone(),
                )
                .is_err()
        );
        assert!(registry.get(wt(1)).is_none());

        registry
            .start_review(
                wt(1),
                FlowPolicy::default_policy(),
                FlowHarness::ClaudeCode,
                review.clone(),
                &default_skills,
            )
            .unwrap();
        assert_eq!(
            registry
                .start_review(
                    wt(1),
                    invalid_policy.clone(),
                    FlowHarness::ClaudeCode,
                    review.clone(),
                    &default_skills,
                )
                .unwrap_err(),
            "worktree already has an active flow"
        );
        assert_eq!(
            registry
                .start_review_fix(
                    wt(1),
                    invalid_policy.clone(),
                    FlowHarness::ClaudeCode,
                    fix.clone(),
                )
                .unwrap_err(),
            "worktree already has an active flow"
        );

        let spec = FlowSpec::default_spec();
        for id in 2..=FLOWS_MAX as u64 {
            registry
                .start(
                    wt(id),
                    spec.clone(),
                    FlowMode::Unattended,
                    FlowHarness::ClaudeCode,
                    FlowEntry::PullRequest,
                )
                .unwrap();
        }
        let overflow_wt = wt(FLOWS_MAX as u64 + 1);
        let limit_err = format!("active flow limit of {FLOWS_MAX} reached");
        assert_eq!(
            registry
                .start_review(
                    overflow_wt,
                    invalid_policy.clone(),
                    FlowHarness::ClaudeCode,
                    review,
                    &default_skills,
                )
                .unwrap_err(),
            limit_err
        );
        assert_eq!(
            registry
                .start_review_fix(overflow_wt, invalid_policy, FlowHarness::ClaudeCode, fix)
                .unwrap_err(),
            limit_err
        );
        assert!(registry.get(overflow_wt).is_none());
    }

    #[test]
    fn review_flow_takeover_uses_review_only_access_while_ship_and_fix_use_standard() {
        let pr = GitHubPullPage::parse("https://github.com/acme/widget/pull/42").unwrap();
        let head_sha = GitOid::parse(&"a".repeat(40)).unwrap();
        let review = ReviewContext::new(pr.clone(), head_sha.clone());
        let (mut review_run, _) = FlowRun::start_review(
            wt(1),
            FlowPolicy::default_policy(),
            FlowHarness::ClaudeCode,
            review,
            &default_review_skills(),
        )
        .unwrap();
        review_run.handle(FlowEvent::ViewOpened { view: view(10) });
        let effects = review_run.control(FlowControl::TakeOver).unwrap();
        assert!(
            matches!(
                effects.as_slice(),
                [
                    FlowEffect::StopStep { .. },
                    FlowEffect::OpenTakeOver {
                        opens: TakeOverOpens::Agent {
                            access: StepAccess::ReviewOnly,
                            ..
                        },
                        ..
                    }
                ]
            ),
            "review-only flow takeover must keep ReviewOnly access: {effects:?}"
        );

        let follow_up = ReviewContext::follow_up(
            pr.clone(),
            head_sha.clone(),
            head_sha.clone(),
            ReviewMode::OthersPr,
        );
        let (mut follow_up_run, _) = FlowRun::start_review(
            wt(3),
            FlowPolicy::default_policy(),
            FlowHarness::ClaudeCode,
            follow_up,
            &default_review_skills(),
        )
        .unwrap();
        follow_up_run.handle(FlowEvent::ViewOpened { view: view(30) });
        let effects = follow_up_run.control(FlowControl::TakeOver).unwrap();
        assert!(
            matches!(
                effects.as_slice(),
                [
                    FlowEffect::StopStep { .. },
                    FlowEffect::OpenTakeOver {
                        opens: TakeOverOpens::Agent {
                            access: StepAccess::ReviewOnly,
                            ..
                        },
                        ..
                    }
                ]
            ),
            "review follow-up flow takeover must keep ReviewOnly access: {effects:?}"
        );

        let f1 = crate::reviews::FindingId::parse("f1").unwrap();
        let fix = ReviewFixContext::new(pr, head_sha, vec![f1]).unwrap();
        let (mut fix_run, _) = FlowRun::start_review_fix(
            wt(2),
            FlowPolicy::default_policy(),
            FlowHarness::ClaudeCode,
            fix,
        )
        .unwrap();
        fix_run.handle(FlowEvent::ViewOpened { view: view(20) });
        let effects = fix_run.control(FlowControl::TakeOver).unwrap();
        assert!(
            matches!(
                effects.as_slice(),
                [
                    FlowEffect::StopStep { .. },
                    FlowEffect::OpenTakeOver {
                        opens: TakeOverOpens::Agent {
                            access: StepAccess::Standard,
                            ..
                        },
                        ..
                    }
                ]
            ),
            "review-fix flow takeover must use Standard access: {effects:?}"
        );
    }

    #[test]
    fn in_line_flows_skip_polling_behind_holder_and_wake_next_on_turn_release() {
        let mut registry = FlowRegistry::default();
        registry.set_slots(FlowSlots::of(FLOWS_MAX, FLOWS_MAX).unwrap());
        let flow_count = 40_u64;
        for id in 1..=flow_count {
            let head_char = char::from(b'a' + (id % 6) as u8);
            landing_in(&mut registry, id, FlowMode::Unattended, head_char);
            let mut snapshot = green(head_char, MergeStateStatus::Clean);
            snapshot.url =
                PullPage::parse(&format!("https://github.com/acme/widget/pull/{id}")).unwrap();
            polled(&mut registry, id, snapshot, 1100 + id);
        }

        assert!(
            !registry.awaits_turn_behind_another(wt(1), 2000),
            "holder must not be marked waiting behind another"
        );
        for id in 2..=flow_count {
            assert!(
                registry.awaits_turn_behind_another(wt(id), 2000),
                "in-line flow {id} must skip polling while behind holder"
            );
        }
        assert_eq!(registry.next_in_line_due(2000), Vec::new());

        registry.control(wt(1), FlowControl::Abort, 2001).unwrap();
        assert_eq!(registry.next_in_line_due(2001), vec![wt(2)]);
        assert!(!registry.awaits_turn_behind_another(wt(2), 2001));
        for id in 3..=flow_count {
            assert!(
                registry.awaits_turn_behind_another(wt(id), 2001),
                "flow {id} remains behind flow 2"
            );
        }
    }

    #[test]
    fn in_line_flows_batch_eight_green_prs_into_two_ci_cycles() {
        let pr_url = |id: u64| {
            PullPage::parse(&format!("https://github.com/acme/widget/pull/{id}")).unwrap()
        };
        let snap = |id: u64, head: GitOid, merge_state: MergeStateStatus| PrSnapshot {
            location: location("feature"),
            url: pr_url(id),
            state: PrState::Open,
            head_oid: head,
            base_name: "main".to_owned(),
            mergeable: Mergeable::Mergeable,
            merge_state,
            checks: Some(Checks {
                pending: 0,
                failed: 0,
                passed: 3,
            }),
        };

        let mut registry = FlowRegistry::default();
        registry.set_slots(FlowSlots::of(FLOWS_MAX, FLOWS_MAX).unwrap());

        landing_in(&mut registry, 99, FlowMode::Unattended, 'f');
        assert_eq!(
            polled(
                &mut registry,
                99,
                snap(99, oid('f'), MergeStateStatus::Behind),
                1050
            ),
            rebases(99)
        );
        for id in 1..=8_u64 {
            let head_char = char::from(b'a' + (id % 6) as u8);
            landing_in(&mut registry, id, FlowMode::Unattended, head_char);
            assert_eq!(
                polled(
                    &mut registry,
                    id,
                    snap(id, oid(head_char), MergeStateStatus::Behind),
                    1100 + id,
                ),
                vec![]
            );
            assert!(registry.awaits_turn_behind_another(wt(id), 1200));
        }

        registry.control(wt(99), FlowControl::Abort, 1300).unwrap();
        assert_eq!(registry.next_in_line_due(1300), vec![wt(1)]);

        let mut ci_cycles = 0_u32;
        for (leader_id, rider_ids, stack_char, t_base) in [
            (1_u64, [2_u64, 3, 4], 'a', 1400_u64),
            (5_u64, [6_u64, 7, 8], 'b', 2400_u64),
        ] {
            let leader_head_char = char::from(b'a' + (leader_id % 6) as u8);
            let effects = polled(
                &mut registry,
                leader_id,
                snap(leader_id, oid(leader_head_char), MergeStateStatus::Behind),
                t_base,
            );
            let [
                FlowEffect::StackBatch {
                    worktree, riders, ..
                },
            ] = effects.as_slice()
            else {
                panic!("expected StackBatch for leader {leader_id}: {effects:?}");
            };
            assert_eq!(*worktree, wt(leader_id));
            let rider_wts: Vec<WorktreeId> = riders.iter().map(|m| m.worktree).collect();
            assert_eq!(rider_wts, rider_ids.map(wt).to_vec());

            let stack_head = oid(stack_char);
            let stacked_effects = registry.handle(
                wt(leader_id),
                FlowEvent::BatchStacked {
                    outcome: BatchStackOutcome::Stacked {
                        leader_checkout: checkout(leader_id),
                        stack_head: stack_head.clone(),
                        included: rider_ids
                            .into_iter()
                            .map(|id| stacked(id, pr_url(id)))
                            .collect(),
                        excluded: Vec::new(),
                    },
                    now_secs: t_base + 10,
                },
                t_base + 10,
            );
            assert_eq!(
                stacked_effects,
                vec![FlowEffect::PollPr {
                    worktree: wt(leader_id),
                }]
            );
            ci_cycles += 1;

            let saved = serde_json::to_value(&registry).unwrap();
            let mut reloaded: FlowRegistry = serde_json::from_value(saved).unwrap();
            assert_eq!(reloaded, registry);
            let mut other_pr = snap(99, stack_head.clone(), MergeStateStatus::Clean);
            other_pr.state = PrState::Merged;
            polled(&mut reloaded, leader_id, other_pr, t_base + 90);
            for id in [leader_id].into_iter().chain(rider_ids) {
                assert!(reloaded.get(wt(id)).unwrap().merged_cleanup().is_none());
            }
            assert_eq!(
                registry
                    .summary(wt(rider_ids[0]))
                    .unwrap()
                    .detail
                    .as_deref(),
                Some(format!("landing in batch with !{leader_id}").as_str())
            );

            let merge_effects = polled(
                &mut registry,
                leader_id,
                snap(leader_id, stack_head.clone(), MergeStateStatus::Clean),
                t_base + 100,
            );
            assert!(
                matches!(
                    merge_effects.as_slice(),
                    [FlowEffect::MergeBatch {
                        worktree,
                        expected_head,
                        riders,
                        ..
                    }] if *worktree == wt(leader_id)
                        && *expected_head == stack_head
                        && riders.len() == 3
                ),
                "{merge_effects:?}"
            );

            let done_effects = registry.handle(
                wt(leader_id),
                FlowEvent::MergeFinished {
                    outcome: MergeOutcome::Merged,
                    now_secs: t_base + 110,
                },
                t_base + 110,
            );
            assert_eq!(done_effects.len(), 4, "all 4 flows alert merged");
            assert!(!registry.get(wt(leader_id)).unwrap().is_active());
            for id in [leader_id].into_iter().chain(rider_ids) {
                assert_eq!(
                    registry.get(wt(id)).unwrap().merged_cleanup(),
                    Some(&MergedCleanup::Confirm {
                        submitted: SubmittedMerge {
                            pr: pr_url(leader_id),
                            head: stack_head.clone()
                        },
                        checkout: checkout(id)
                    })
                );
            }
        }

        assert_eq!(
            ci_cycles, 2,
            "8 green flows must land in 2 CI cycles, not 8"
        );
    }

    #[test]
    fn in_line_flows_bisect_red_batch_and_isolate_failing_pr_without_pushing_waiters() {
        let pr_url = |id: u64| {
            PullPage::parse(&format!("https://github.com/acme/widget/pull/{id}")).unwrap()
        };
        let snap = |id: u64, head: GitOid, merge_state: MergeStateStatus, failed: u32| PrSnapshot {
            location: location("feature"),
            url: pr_url(id),
            state: PrState::Open,
            head_oid: head,
            base_name: "main".to_owned(),
            mergeable: Mergeable::Mergeable,
            merge_state,
            checks: Some(Checks {
                pending: 0,
                failed,
                passed: if failed == 0 { 3 } else { 2 },
            }),
        };

        let mut registry = FlowRegistry::default();
        landing_in(&mut registry, 99, FlowMode::Unattended, 'f');
        polled(
            &mut registry,
            99,
            snap(99, oid('f'), MergeStateStatus::Behind, 0),
            1050,
        );
        for id in 1..=4_u64 {
            let c = char::from(b'a' + (id as u8));
            landing_in(&mut registry, id, FlowMode::Unattended, c);
            polled(
                &mut registry,
                id,
                snap(id, oid(c), MergeStateStatus::Behind, 0),
                1100 + id,
            );
        }
        registry.control(wt(99), FlowControl::Abort, 1200).unwrap();

        let effects = polled(
            &mut registry,
            1,
            snap(1, oid('b'), MergeStateStatus::Behind, 0),
            1210,
        );
        assert!(
            matches!(effects.as_slice(), [FlowEffect::StackBatch { riders, .. }] if riders.len() == 3)
        );
        let stack_4 = oid('e');
        registry.handle(
            wt(1),
            FlowEvent::BatchStacked {
                outcome: BatchStackOutcome::Stacked {
                    leader_checkout: checkout(1),
                    stack_head: stack_4.clone(),
                    included: [2, 3, 4]
                        .into_iter()
                        .map(|id| stacked(id, pr_url(id)))
                        .collect(),
                    excluded: Vec::new(),
                },
                now_secs: 1220,
            },
            1220,
        );

        let bisect_1 = polled(
            &mut registry,
            1,
            snap(1, stack_4.clone(), MergeStateStatus::Unstable, 1),
            1300,
        );
        assert!(
            matches!(
                bisect_1.as_slice(),
                [FlowEffect::StackBatch {
                    worktree,
                    riders,
                    replacing_head: Some(prev),
                    ..
                }] if *worktree == wt(1)
                    && riders.len() == 1
                    && riders[0].worktree == wt(2)
                    && *prev == stack_4
            ),
            "{bisect_1:?}"
        );
        assert!(registry.get(wt(3)).unwrap().awaits_turn());
        assert!(registry.get(wt(4)).unwrap().awaits_turn());
        assert!(registry.awaits_turn_behind_another(wt(3), 1300));
        assert!(registry.awaits_turn_behind_another(wt(4), 1300));

        let stack_2 = oid('d');
        registry.handle(
            wt(1),
            FlowEvent::BatchStacked {
                outcome: BatchStackOutcome::Stacked {
                    leader_checkout: checkout(1),
                    stack_head: stack_2.clone(),
                    included: vec![stacked(2, pr_url(2))],
                    excluded: Vec::new(),
                },
                now_secs: 1320,
            },
            1320,
        );

        let bisect_2 = polled(
            &mut registry,
            1,
            snap(1, stack_2.clone(), MergeStateStatus::Unstable, 1),
            1400,
        );
        assert_eq!(bisect_2, rebases(1));
        assert_eq!(
            registry.get(wt(1)).unwrap().batch_pushed_head(),
            Some(&stack_2)
        );
        assert!(registry.get(wt(2)).unwrap().awaits_turn());

        registry.handle(
            wt(1),
            FlowEvent::RebaseFinished(RebaseOutcome::Clean { new_head: oid('a') }),
            1410,
        );
        registry.handle(
            wt(1),
            FlowEvent::LeasePushFinished {
                result: Ok(pushed(oid('a'))),
                now_secs: 1420,
            },
            1420,
        );
        assert_eq!(registry.get(wt(1)).unwrap().batch_pushed_head(), None);
        let fix_effects = polled(
            &mut registry,
            1,
            snap(1, oid('a'), MergeStateStatus::Unstable, 1),
            1450,
        );
        assert!(matches!(
            fix_effects.as_slice(),
            [FlowEffect::KeepChecks { .. }]
        ));

        assert_eq!(registry.next_in_line_due(1460), vec![wt(2)]);
        let next_batch = polled(
            &mut registry,
            2,
            snap(2, oid('c'), MergeStateStatus::Behind, 0),
            1470,
        );
        assert!(
            matches!(
                next_batch.as_slice(),
                [FlowEffect::StackBatch { worktree, riders, .. }]
                    if *worktree == wt(2)
                        && riders.iter().map(|m| m.worktree).collect::<Vec<_>>() == vec![wt(3), wt(4)]
            ),
            "{next_batch:?}"
        );
    }

    #[test]
    fn in_line_flows_defer_push_behind_holder_and_batch_directly_on_turn_release() {
        let project = ProjectId::of(1).unwrap();
        let mut spec = FlowSpec::default_spec();
        spec.stages = vec![StageSpec {
            effort: None,
            label: "land".to_owned(),
            kind: StageKind::Land,
        }];
        let mut registry = FlowRegistry::default();
        registry.set_slots(FlowSlots::of(FLOWS_MAX, FLOWS_MAX).unwrap());
        registry.place((1..=9_u64).map(|id| (wt(id), project)).collect());

        let first = registry
            .start_at(
                wt(1),
                spec.clone(),
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::PullRequest,
                1000,
            )
            .unwrap();
        assert_eq!(
            first,
            vec![FlowEffect::PushIfAhead {
                worktree: wt(1),
                mark_ready: None,
            }]
        );

        for id in 2..=9_u64 {
            let effects = registry
                .start_at(
                    wt(id),
                    spec.clone(),
                    FlowMode::Unattended,
                    FlowHarness::ClaudeCode,
                    FlowEntry::PullRequest,
                    1000 + id,
                )
                .unwrap();
            assert_eq!(
                effects,
                vec![],
                "waiting flow {id} must not push or queue CI behind active landing flow"
            );
            assert!(registry.get(wt(id)).unwrap().phase.awaits_push());
            assert!(registry.awaits_turn_behind_another(wt(id), 1050));
            assert_eq!(registry.summary(wt(id)).unwrap().badge, "1/1 in line");
        }
        assert_eq!(registry.next_in_line_due(1050), Vec::new());

        let pr_url = |id: u64| {
            PullPage::parse(&format!("https://github.com/acme/widget/pull/{id}")).unwrap()
        };
        registry.handle(
            wt(1),
            FlowEvent::PushFinished {
                result: Ok(pushed(oid('a'))),
                now_secs: 1060,
            },
            1060,
        );
        let mut snap_1 = green('a', MergeStateStatus::Clean);
        snap_1.url = pr_url(1);
        let merge_1 = polled(&mut registry, 1, snap_1, 1070);
        assert!(matches!(merge_1.as_slice(), [FlowEffect::MergePr { .. }]));
        registry.handle(
            wt(1),
            FlowEvent::MergeFinished {
                outcome: MergeOutcome::Merged,
                now_secs: 1080,
            },
            1080,
        );

        assert_eq!(registry.next_in_line_due(1090), vec![wt(2)]);
        for id in 3..=9_u64 {
            assert!(registry.awaits_turn_behind_another(wt(id), 1090));
        }

        let mut snap_2 = green('b', MergeStateStatus::Behind);
        snap_2.url = pr_url(2);
        let batch_1 = polled(&mut registry, 2, snap_2, 1100);
        assert!(
            matches!(
                batch_1.as_slice(),
                [FlowEffect::StackBatch { worktree, riders, .. }]
                    if *worktree == wt(2)
                        && riders.iter().map(|m| m.worktree).collect::<Vec<_>>()
                            == vec![wt(3), wt(4), wt(5)]
            ),
            "{batch_1:?}"
        );

        let mut solo_reg = FlowRegistry::default();
        solo_reg.place(BTreeMap::from([(wt(1), project), (wt(2), project)]));
        assert_eq!(
            solo_reg
                .start_at(
                    wt(1),
                    spec.clone(),
                    FlowMode::Unattended,
                    FlowHarness::ClaudeCode,
                    FlowEntry::PullRequest,
                    2000,
                )
                .unwrap(),
            vec![FlowEffect::PushIfAhead {
                worktree: wt(1),
                mark_ready: None,
            }]
        );
        assert_eq!(
            solo_reg
                .start_at(
                    wt(2),
                    spec,
                    FlowMode::Unattended,
                    FlowHarness::ClaudeCode,
                    FlowEntry::PullRequest,
                    2005,
                )
                .unwrap(),
            vec![]
        );
        solo_reg.control(wt(1), FlowControl::Abort, 2010).unwrap();
        assert_eq!(solo_reg.next_in_line_due(2015), vec![wt(2)]);
        let mut solo_snap = green('b', MergeStateStatus::Behind);
        solo_snap.url = pr_url(2);
        assert_eq!(polled(&mut solo_reg, 2, solo_snap, 2020), rebases(2));
    }

    #[test]
    fn in_line_flows_handle_batch_exclusions_rider_abort_and_non_batchable_flows() {
        let pr_url = |id: u64| {
            PullPage::parse(&format!("https://github.com/acme/widget/pull/{id}")).unwrap()
        };
        let snap = |id: u64, head: GitOid, merge_state: MergeStateStatus| PrSnapshot {
            location: location("feature"),
            url: pr_url(id),
            state: PrState::Open,
            head_oid: head,
            base_name: "main".to_owned(),
            mergeable: Mergeable::Mergeable,
            merge_state,
            checks: Some(Checks {
                pending: 0,
                failed: 0,
                passed: 3,
            }),
        };

        let mut registry = FlowRegistry::default();
        landing_in(&mut registry, 99, FlowMode::Unattended, 'f');
        polled(
            &mut registry,
            99,
            snap(99, oid('f'), MergeStateStatus::Behind),
            1050,
        );

        for (id, mode, c) in [
            (1_u64, FlowMode::Unattended, 'a'),
            (2, FlowMode::Unattended, 'b'),
            (3, FlowMode::Unattended, 'c'),
            (4, FlowMode::Interactive, 'd'),
        ] {
            landing_in(&mut registry, id, mode, c);
            polled(
                &mut registry,
                id,
                snap(id, oid(c), MergeStateStatus::Behind),
                1100 + id,
            );
        }
        registry.control(wt(99), FlowControl::Abort, 1200).unwrap();

        let effects = polled(
            &mut registry,
            1,
            snap(1, oid('a'), MergeStateStatus::Behind),
            1210,
        );
        assert!(
            matches!(
                effects.as_slice(),
                [FlowEffect::StackBatch { worktree, riders, .. }]
                    if *worktree == wt(1)
                        && riders.iter().map(|m| m.worktree).collect::<Vec<_>>() == vec![wt(2), wt(3)]
            ),
            "interactive flow 4 must not be pulled into a batch: {effects:?}"
        );

        registry.handle(
            wt(1),
            FlowEvent::BatchStacked {
                outcome: BatchStackOutcome::Stacked {
                    leader_checkout: checkout(1),
                    stack_head: oid('e'),
                    included: vec![stacked(3, pr_url(3))],
                    excluded: vec![wt(2)],
                },
                now_secs: 1220,
            },
            1220,
        );
        assert!(registry.get(wt(2)).unwrap().awaits_turn());
        assert_eq!(
            registry
                .get(wt(2))
                .unwrap()
                .phase
                .in_line_turn()
                .unwrap()
                .since_secs,
            1102,
            "excluded rider keeps its original FIFO place"
        );

        let abort_effects = registry.control(wt(3), FlowControl::Abort, 1230).unwrap();
        assert_eq!(abort_effects, rebases(1));
        assert!(registry.get(wt(1)).unwrap().holds_turn());
        assert!(registry.validate().is_ok());

        let _ = registry.on_daemon_restarted();
        assert!(registry.validate().is_ok());
    }

    #[test]
    fn in_line_flows_handle_rider_removal_detached_merge_race_and_cross_repo_queue_summary() {
        let pr_url = |id: u64| {
            PullPage::parse(&format!("https://github.com/acme/widget/pull/{id}")).unwrap()
        };
        let snap = |url: PullPage, head: GitOid, merge_state: MergeStateStatus| PrSnapshot {
            location: location("feature"),
            url,
            state: PrState::Open,
            head_oid: head,
            base_name: "main".to_owned(),
            mergeable: Mergeable::Mergeable,
            merge_state,
            checks: Some(Checks {
                pending: 0,
                failed: 0,
                passed: 3,
            }),
        };

        let mut reg = FlowRegistry::default();
        landing_in(&mut reg, 99, FlowMode::Unattended, 'f');
        polled(
            &mut reg,
            99,
            snap(pr_url(99), oid('f'), MergeStateStatus::Behind),
            1050,
        );
        for (id, c) in [(1_u64, 'a'), (2, 'b'), (3, 'c')] {
            landing_in(&mut reg, id, FlowMode::Unattended, c);
            polled(
                &mut reg,
                id,
                snap(pr_url(id), oid(c), MergeStateStatus::Behind),
                1100 + id,
            );
        }
        reg.control(wt(99), FlowControl::Abort, 1200).unwrap();
        let started = polled(
            &mut reg,
            1,
            snap(pr_url(1), oid('a'), MergeStateStatus::Behind),
            1210,
        );
        assert!(
            matches!(started.as_slice(), [FlowEffect::StackBatch { riders, .. }] if riders.len() == 2)
        );

        let upper_pr2 = PullPage::parse("https://github.com/Acme/Widget/pull/2").unwrap();
        reg.handle(
            wt(1),
            FlowEvent::BatchStacked {
                outcome: BatchStackOutcome::Stacked {
                    leader_checkout: checkout(1),
                    stack_head: oid('e'),
                    included: vec![stacked(2, upper_pr2.clone()), stacked(3, pr_url(3))],
                    excluded: Vec::new(),
                },
                now_secs: 1220,
            },
            1220,
        );
        assert_eq!(reg.get(wt(2)).unwrap().last_pr_url(), Some(&upper_pr2));

        let retain_effects = reg.retain_worktrees(|id| id == wt(1));
        assert_eq!(retain_effects, rebases(1));
        assert!(reg.validate().is_ok());

        let mut merge_reg = FlowRegistry::default();
        landing_in(&mut merge_reg, 99, FlowMode::Unattended, 'f');
        polled(
            &mut merge_reg,
            99,
            snap(pr_url(99), oid('f'), MergeStateStatus::Behind),
            1050,
        );
        for (id, c) in [(1_u64, 'a'), (2, 'b'), (3, 'c')] {
            landing_in(&mut merge_reg, id, FlowMode::Unattended, c);
            polled(
                &mut merge_reg,
                id,
                snap(pr_url(id), oid(c), MergeStateStatus::Behind),
                1100 + id,
            );
        }
        merge_reg.control(wt(99), FlowControl::Abort, 1200).unwrap();
        polled(
            &mut merge_reg,
            1,
            snap(pr_url(1), oid('a'), MergeStateStatus::Behind),
            1210,
        );
        merge_reg.handle(
            wt(1),
            FlowEvent::BatchStacked {
                outcome: BatchStackOutcome::Stacked {
                    leader_checkout: checkout(1),
                    stack_head: oid('e'),
                    included: vec![stacked(2, pr_url(2)), stacked(3, pr_url(3))],
                    excluded: Vec::new(),
                },
                now_secs: 1220,
            },
            1220,
        );
        let merge_eff = polled(
            &mut merge_reg,
            1,
            snap(pr_url(1), oid('e'), MergeStateStatus::Clean),
            1260,
        );
        assert!(matches!(
            merge_eff.as_slice(),
            [FlowEffect::MergeBatch { .. }]
        ));
        merge_reg.control(wt(2), FlowControl::Abort, 1270).unwrap();
        let saved = serde_json::to_value(&merge_reg).unwrap();
        let reloaded: FlowRegistry = serde_json::from_value(saved).unwrap();
        assert_eq!(reloaded, merge_reg);
        let race_effects = merge_reg.handle(
            wt(1),
            FlowEvent::MergeFinished {
                outcome: MergeOutcome::BaseUpdatedRace,
                now_secs: 1280,
            },
            1280,
        );
        assert!(
            matches!(
                race_effects.as_slice(),
                [FlowEffect::StackBatch { worktree, riders, replacing_head: Some(prev), .. }]
                    if *worktree == wt(1)
                        && riders.len() == 1
                        && riders[0].worktree == wt(3)
                        && *prev == oid('e')
            ),
            "{race_effects:?}"
        );
        let fallback_effects = merge_reg.handle(
            wt(1),
            FlowEvent::BatchStacked {
                outcome: BatchStackOutcome::Stacked {
                    leader_checkout: checkout(1),
                    stack_head: oid('d'),
                    included: Vec::new(),
                    excluded: vec![wt(3)],
                },
                now_secs: 1290,
            },
            1290,
        );
        assert_eq!(fallback_effects, rebases(1));
        assert_eq!(
            merge_reg.get(wt(1)).unwrap().batch_pushed_head(),
            Some(&oid('d'))
        );

        let project = ProjectId::of(1).unwrap();
        let mut cross_reg = FlowRegistry::default();
        let mut land_only = FlowSpec::default_spec();
        land_only.stages = vec![StageSpec {
            effort: None,
            label: "land".to_owned(),
            kind: StageKind::Land,
        }];
        landing_in(&mut cross_reg, 1, FlowMode::Unattended, 'a');
        landing_in(&mut cross_reg, 2, FlowMode::Unattended, 'b');
        let repo_a = PullPage::parse("https://github.com/org/repo-a/pull/1").unwrap();
        let repo_b = PullPage::parse("https://github.com/fork/repo-b/pull/2").unwrap();
        assert_eq!(
            polled(
                &mut cross_reg,
                1,
                snap(repo_a, oid('a'), MergeStateStatus::Behind),
                1000
            ),
            rebases(1)
        );
        assert_eq!(
            polled(
                &mut cross_reg,
                2,
                snap(repo_b, oid('b'), MergeStateStatus::Behind),
                1005
            ),
            rebases(2)
        );
        cross_reg.place(BTreeMap::from([
            (wt(1), project),
            (wt(2), project),
            (wt(3), project),
        ]));
        assert_eq!(
            cross_reg
                .start_at(
                    wt(3),
                    land_only,
                    FlowMode::Unattended,
                    FlowHarness::ClaudeCode,
                    FlowEntry::PullRequest,
                    1010,
                )
                .unwrap(),
            vec![]
        );
        let summary = cross_reg.summary(wt(3)).unwrap();
        assert_eq!(summary.badge, "1/1 in line");
        assert!(
            summary
                .detail
                .as_deref()
                .is_some_and(|detail| detail.contains("then 1 more")),
            "expected detail naming holder and extra ahead flow, got {:?}",
            summary.detail
        );
    }

    #[test]
    fn in_line_flows_guard_cross_repo_batch_turn_contaminated_stack_and_blocked_waiting_push() {
        let pr_url = |repo: &str, id: u64| {
            PullPage::parse(&format!("https://github.com/acme/{repo}/pull/{id}")).unwrap()
        };
        let snap = |url: PullPage, head: GitOid, merge_state: MergeStateStatus| PrSnapshot {
            location: location("feature"),
            url,
            state: PrState::Open,
            head_oid: head,
            base_name: "main".to_owned(),
            mergeable: Mergeable::Mergeable,
            merge_state,
            checks: Some(Checks {
                pending: 0,
                failed: 0,
                passed: 3,
            }),
        };

        let mut cross_reg = FlowRegistry::default();
        landing_in(&mut cross_reg, 1, FlowMode::Unattended, 'a');
        assert_eq!(
            polled(
                &mut cross_reg,
                1,
                snap(pr_url("repo-a", 1), oid('a'), MergeStateStatus::Behind),
                1000,
            ),
            rebases(1)
        );
        cross_reg.handle(
            wt(1),
            FlowEvent::RebaseFinished(RebaseOutcome::Clean { new_head: oid('b') }),
            1005,
        );
        cross_reg.handle(
            wt(1),
            FlowEvent::LeasePushFinished {
                result: Ok(pushed(oid('b'))),
                now_secs: 1010,
            },
            1010,
        );
        landing_in(&mut cross_reg, 2, FlowMode::Unattended, 'c');
        assert_eq!(
            polled(
                &mut cross_reg,
                2,
                snap(pr_url("repo-b", 2), oid('c'), MergeStateStatus::Behind),
                1015,
            ),
            rebases(2)
        );
        landing_in(&mut cross_reg, 3, FlowMode::Unattended, 'd');
        assert_eq!(
            polled(
                &mut cross_reg,
                3,
                snap(pr_url("repo-b", 3), oid('d'), MergeStateStatus::Behind),
                1020,
            ),
            vec![]
        );
        let moved_repo = polled(
            &mut cross_reg,
            1,
            snap(pr_url("repo-b", 10), oid('b'), MergeStateStatus::Behind),
            1030,
        );
        assert_eq!(
            moved_repo,
            vec![],
            "a held turn in repo-a must not steal or batch on repo-b while repo-b is held"
        );
        assert!(cross_reg.get(wt(1)).unwrap().awaits_turn());
        assert!(cross_reg.validate().is_ok());

        let mut contam_reg = FlowRegistry::default();
        landing_in(&mut contam_reg, 99, FlowMode::Unattended, 'f');
        polled(
            &mut contam_reg,
            99,
            snap(pr_url("widget", 99), oid('f'), MergeStateStatus::Behind),
            1000,
        );
        for (id, c) in [(1_u64, 'a'), (2, 'b'), (3, 'c')] {
            landing_in(&mut contam_reg, id, FlowMode::Unattended, c);
            polled(
                &mut contam_reg,
                id,
                snap(pr_url("widget", id), oid(c), MergeStateStatus::Behind),
                1010 + id,
            );
        }
        contam_reg
            .control(wt(99), FlowControl::Abort, 1020)
            .unwrap();
        let started = polled(
            &mut contam_reg,
            1,
            snap(pr_url("widget", 1), oid('a'), MergeStateStatus::Behind),
            1030,
        );
        assert!(matches!(
            started.as_slice(),
            [FlowEffect::StackBatch { riders, .. }] if riders.len() == 2
        ));
        let restack = contam_reg.handle(
            wt(1),
            FlowEvent::BatchStacked {
                outcome: BatchStackOutcome::Stacked {
                    leader_checkout: checkout(1),
                    stack_head: oid('e'),
                    included: vec![
                        stacked(2, pr_url("widget", 2)),
                        stacked(77, pr_url("widget", 77)),
                    ],
                    excluded: vec![wt(3)],
                },
                now_secs: 1040,
            },
            1040,
        );
        assert!(
            matches!(
                restack.as_slice(),
                [FlowEffect::StackBatch {
                    worktree,
                    riders,
                    replacing_head: Some(prev),
                    ..
                }] if *worktree == wt(1)
                    && riders.len() == 1
                    && riders[0].worktree == wt(2)
                    && *prev == oid('e')
            ),
            "contaminated stack must record stack_head and restack only valid riders: {restack:?}"
        );
        assert!(matches!(
            contam_reg.get(wt(1)).unwrap().phase,
            FlowPhase::Landing(LandState::StackingBatch { .. })
        ));
        let (_, removed_effects) = contam_reg.remove(wt(2));
        assert_eq!(removed_effects, rebases(1));

        let project = ProjectId::of(1).unwrap();
        let mut land_only = FlowSpec::default_spec();
        land_only.stages = vec![StageSpec {
            effort: None,
            label: "land".to_owned(),
            kind: StageKind::Land,
        }];
        let mut blocked_reg = FlowRegistry::default();
        blocked_reg.place(BTreeMap::from([(wt(1), project), (wt(2), project)]));
        blocked_reg
            .start_at(
                wt(1),
                land_only.clone(),
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::PullRequest,
                2000,
            )
            .unwrap();
        assert_eq!(
            blocked_reg
                .start_at(
                    wt(2),
                    land_only,
                    FlowMode::Unattended,
                    FlowHarness::ClaudeCode,
                    FlowEntry::PullRequest,
                    2005,
                )
                .unwrap(),
            vec![]
        );
        blocked_reg
            .control(wt(1), FlowControl::Abort, 2010)
            .unwrap();
        let push_effects = polled(
            &mut blocked_reg,
            2,
            snap(
                pr_url("widget", 2),
                oid('b'),
                MergeStateStatus::Blocked(Blocker::ChangesRequested),
            ),
            2020,
        );
        assert_eq!(
            push_effects,
            vec![FlowEffect::PushIfAhead {
                worktree: wt(2),
                mark_ready: None,
            }],
            "blocked WaitingPush must push unpushed local commits before WaitingPr pauses"
        );

        let mut disk_reg = FlowRegistry::default();
        landing_in(&mut disk_reg, 99, FlowMode::Unattended, 'f');
        polled(
            &mut disk_reg,
            99,
            snap(pr_url("widget", 99), oid('f'), MergeStateStatus::Behind),
            3000,
        );
        for (id, c) in [(1_u64, 'a'), (2, 'b')] {
            landing_in(&mut disk_reg, id, FlowMode::Unattended, c);
            polled(
                &mut disk_reg,
                id,
                snap(pr_url("widget", id), oid(c), MergeStateStatus::Behind),
                3010 + id,
            );
        }
        disk_reg.control(wt(99), FlowControl::Abort, 3020).unwrap();
        polled(
            &mut disk_reg,
            1,
            snap(pr_url("widget", 1), oid('a'), MergeStateStatus::Behind),
            3030,
        );
        disk_reg.handle(
            wt(1),
            FlowEvent::BatchStacked {
                outcome: BatchStackOutcome::Stacked {
                    leader_checkout: checkout(1),
                    stack_head: oid('e'),
                    included: vec![stacked(2, pr_url("widget", 2))],
                    excluded: Vec::new(),
                },
                now_secs: 3040,
            },
            3040,
        );
        let mut corrupt = serde_json::to_value(&disk_reg).unwrap();
        corrupt["flows"][0]
            .as_object_mut()
            .unwrap()
            .remove("batch_pushed_head");
        assert!(
            serde_json::from_value::<FlowRegistry>(corrupt).is_err(),
            "WaitingBatchPr without matching batch_pushed_head must fail deserialization"
        );
    }

    #[test]
    fn waiting_for_github_summary_preserves_running_status_and_step() {
        let mut registry = FlowRegistry::default();
        let spec = FlowSpec::default_spec();
        registry
            .start(
                wt(1),
                spec,
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::PullRequest,
            )
            .unwrap();
        let base = registry.summary(wt(1)).unwrap();
        let waiting = base.waiting_for_github("waiting for GitHub (retry in 45s)");
        assert_eq!(
            waiting.badge,
            format!("{} waiting for GitHub", waiting.step)
        );
        assert_eq!(waiting.status, FlowStatus::Running);
        assert_eq!(
            waiting.detail.as_deref(),
            Some("waiting for GitHub (retry in 45s)")
        );
    }

    #[test]
    fn awaiting_idle_withholds_idle_controls_and_clamps_long_detail_keeping_note() {
        for control in FlowControl::ALL {
            let expected = !matches!(
                control,
                FlowControl::Pause | FlowControl::DismissNotice | FlowControl::Abort
            );
            assert_eq!(control.awaits_idle(), expected, "{control:?}");
        }

        let mut registry = FlowRegistry::default();
        let spec = FlowSpec::default_spec();
        registry
            .start(
                wt(1),
                spec,
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::PullRequest,
            )
            .unwrap();
        let mut base = registry.summary(wt(1)).unwrap();
        base.controls = FlowControl::ALL.to_vec();
        base.status = FlowStatus::Paused {
            reason: PauseReason::UserPaused,
            taken_over: false,
            notice_dismissed: false,
        };
        let pause_detail = "x".repeat(REASON_BYTES_MAX);
        base.detail = Some(pause_detail.clone());
        let busy = base
            .clone()
            .awaiting_idle("  current step is still ending  ");
        assert_eq!(
            busy.controls,
            vec![
                FlowControl::Pause,
                FlowControl::DismissNotice,
                FlowControl::Abort,
            ]
        );
        assert_eq!(busy.detail.as_deref(), Some(pause_detail.as_str()));
        assert_eq!(
            busy.awaiting_idle.as_deref(),
            Some("current step is still ending")
        );

        let long_wait = "w".repeat(REASON_BYTES_MAX + 40);
        let clamped = base.clone().awaiting_idle(&long_wait);
        let note = clamped.awaiting_idle.as_deref().unwrap();
        assert!(note.len() <= REASON_BYTES_MAX, "{note}");
        assert!(note.ends_with(ELLIPSIS), "{note}");

        base.detail = None;
        let without_detail = base.awaiting_idle("a step is still opening");
        assert_eq!(without_detail.detail, None);
        assert_eq!(
            without_detail.awaiting_idle.as_deref(),
            Some("a step is still opening")
        );
    }

    #[test]
    fn trust_prompt_detected_pauses_interactive_and_running_steps_with_clear_reason() {
        let spec = FlowSpec::default_spec();
        let (mut interactive, _) = FlowRun::start(
            wt(1),
            spec.clone(),
            FlowMode::Interactive,
            FlowHarness::ClaudeCode,
            FlowEntry::Implement {
                prompt: "fix it".to_owned(),
                pr: PrOpening::Draft,
            },
        )
        .unwrap();
        let interactive_view = view(10);
        interactive.handle(FlowEvent::ViewOpened {
            view: interactive_view,
        });
        assert_eq!(
            interactive.active_trust_check_view(),
            Some(interactive_view)
        );

        let effects = interactive.handle(FlowEvent::TrustPromptDetected {
            view: interactive_view,
            why: StepSaid::folded("claude stopped at a folder trust prompt"),
        });
        let FlowPhase::Paused(paused) = interactive.phase() else {
            panic!("expected paused flow, got {:?}", interactive.phase());
        };
        assert_eq!(paused.reason(), PauseReason::TrustPrompt);
        assert_eq!(
            paused.detail(),
            Some("claude stopped at a folder trust prompt")
        );
        assert_eq!(
            paused.paused_view(),
            Some(PausedView::FlowOwned(interactive_view))
        );
        assert!(effects.iter().any(|effect| matches!(
            effect,
            FlowEffect::Alert {
                urgent: true,
                about: Alerted::Paused(PauseReason::TrustPrompt),
                ..
            }
        )));

        let (mut unattended, _) = FlowRun::start(
            wt(2),
            spec,
            FlowMode::Unattended,
            FlowHarness::Antigravity,
            FlowEntry::Implement {
                prompt: "fix it".to_owned(),
                pr: PrOpening::Draft,
            },
        )
        .unwrap();
        let step_view = view(20);
        unattended.handle(FlowEvent::ViewOpened { view: step_view });
        assert_eq!(unattended.active_trust_check_view(), Some(step_view));

        let effects = unattended.handle(FlowEvent::TrustPromptDetected {
            view: step_view,
            why: StepSaid::folded("agy stopped at a folder trust prompt"),
        });
        let FlowPhase::Paused(paused) = unattended.phase() else {
            panic!("expected paused flow, got {:?}", unattended.phase());
        };
        assert_eq!(paused.reason(), PauseReason::TrustPrompt);
        assert!(effects.iter().any(|effect| matches!(
            effect,
            FlowEffect::StopStep { view, .. } if *view == step_view
        )));

        let (mut exited, _) = FlowRun::start(
            wt(3),
            FlowSpec::default_spec(),
            FlowMode::Unattended,
            FlowHarness::Antigravity,
            FlowEntry::Implement {
                prompt: "fix it".to_owned(),
                pr: PrOpening::Draft,
            },
        )
        .unwrap();
        let exit_view = view(30);
        exited.handle(FlowEvent::ViewOpened { view: exit_view });
        exited.handle(FlowEvent::TerminalExited {
            view: exit_view,
            exit: TerminalExit::Code(1),
            failure: Some(StepFailure::trust_prompt(
                "agy stopped at a folder trust prompt",
            )),
        });
        let FlowPhase::Paused(paused) = exited.phase() else {
            panic!("expected paused flow, got {:?}", exited.phase());
        };
        assert_eq!(paused.reason(), PauseReason::TrustPrompt);
    }

    #[test]
    fn active_trust_check_view_stops_after_session_capture_and_skips_pi() {
        let spec = FlowSpec::default_spec();
        let (mut claude, _) = FlowRun::start(
            wt(1),
            spec.clone(),
            FlowMode::Unattended,
            FlowHarness::ClaudeCode,
            FlowEntry::Implement {
                prompt: "fix it".to_owned(),
                pr: PrOpening::Draft,
            },
        )
        .unwrap();
        let step_view = view(40);
        claude.handle(FlowEvent::ViewOpened { view: step_view });
        assert_eq!(claude.active_trust_check_view(), Some(step_view));
        claude.handle(FlowEvent::SessionCaptured {
            view: step_view,
            session_id: "sess-1".to_owned(),
        });
        assert_eq!(claude.active_trust_check_view(), None);

        let (mut pi, _) = FlowRun::start(
            wt(2),
            spec,
            FlowMode::Unattended,
            FlowHarness::Pi,
            FlowEntry::Implement {
                prompt: "fix it".to_owned(),
                pr: PrOpening::Draft,
            },
        )
        .unwrap();
        pi.handle(FlowEvent::ViewOpened { view: view(41) });
        assert_eq!(pi.active_trust_check_view(), None);
    }

    #[test]
    fn network_failures_are_told_from_auth_refusals_and_push_rejections() {
        for passing in [
            "gh pr view in /repo/feat: it did not answer in time",
            "git push --force-with-lease in /repo/feat: it did not answer in time",
            "git push --force-with-lease in /repo/feat: ssh: connect to host github.com port 22: Connection timed out; fatal: Could not read from remote repository.",
            "git push in /repo/feat: ssh: connect to host github.com port 22: Connection refused; fatal: Could not read from remote repository.",
            "git push in /repo/feat: kex_exchange_identification: read: Connection reset by peer; fatal: Could not read from remote repository.",
            "git fetch: ssh: Could not resolve hostname github.com: Temporary failure in name resolution; fatal: Could not read from remote repository.",
            "gh pr view: Post \"https://api.github.com/graphql\": dial tcp: lookup api.github.com: no such host",
            "gh pr merge: Post \"https://api.github.com/graphql\": dial tcp 140.82.121.6:443: i/o timeout",
            "gh pr view: error connecting to api.github.com",
            "fatal: unable to access 'https://github.com/o/r.git/': Failed to connect to github.com:443 after 21000 ms: Could not connect to server",
            "fatal: the remote end hung up unexpectedly",
            "gh pr view: Post \"https://api.github.com/graphql\": net/http: TLS handshake timeout",
            "gh pr view: Post \"https://api.github.com/graphql\": EOF",
        ] {
            assert!(
                is_network_failure(passing),
                "expected network failure: {passing}"
            );
        }

        for real in [
            "git push --force-with-lease in /repo/feat: git@github.com: Permission denied (publickey).; fatal: Could not read from remote repository.",
            "git push --force-with-lease in /repo/feat: fatal: Could not read from remote repository.",
            "git push --force-with-lease in /repo/feat: ! [rejected]        feat -> feat (stale info)",
            "git push in /repo/feat: ! [remote rejected] feat -> feat (protected branch hook declined)",
            "git push in /repo/feat: ! [rejected]        feat -> feat (non-fast-forward)",
            "git push in /repo/feat: Host key verification failed.; fatal: Could not read from remote repository.",
            "git push in /repo/feat: remote: Permission to owner/repo.git denied to user.",
            "gh pr view: no pull requests found for branch \"feat\"",
            "gh pr view: GraphQL: Could not resolve to a PullRequest with the number of 999.",
            "gh pr merge: HTTP 401: Bad credentials",
            "gh pr merge: HTTP 403: Resource not accessible by integration",
            "gh pr merge: GraphQL: API rate limit already exceeded for user ID 1.",
            "gh pr merge: You have exceeded a secondary rate limit.",
            "gh pr merge: refusing to allow an OAuth App to create or update workflow without `workflow` scope",
            "gh pr view 42 of owner/repo: EOF while parsing a value at line 1 column 0",
            "git status in /repo/feat did not answer in time",
            "git rev-parse in /repo/feat did not answer in time",
            "git merge-base in /repo/feat: it did not answer in time",
            "git branch in /repo/feat: it did not answer in time",
        ] {
            assert!(!is_network_failure(real), "must pause at once: {real}");
        }
    }

    #[test]
    fn implement_stage_waits_out_gh_timeouts_and_advances_to_review_without_rerunning_agent() {
        let (mut run, effects) = FlowRun::start(
            wt(1),
            FlowSpec::default_spec(),
            FlowMode::Unattended,
            FlowHarness::ClaudeCode,
            FlowEntry::Implement {
                prompt: "fix issue".to_owned(),
                pr: PrOpening::Draft,
            },
        )
        .unwrap();
        assert!(matches!(
            effects.as_slice(),
            [FlowEffect::OpenUnattendedStage { .. }]
        ));
        let v = view(10);
        run.handle_at(FlowEvent::ViewOpened { view: v }, 1000);
        let check_effects = run.handle_at(
            FlowEvent::TerminalExited {
                view: v,
                exit: TerminalExit::Code(0),
                failure: None,
            },
            1000,
        );
        assert_eq!(
            check_effects,
            vec![FlowEffect::CheckStagePostConditions {
                worktree: wt(1),
                require_open_pr: true,
            }]
        );
        assert!(matches!(run.phase(), FlowPhase::CheckingStage(_)));

        let unanswered = || {
            FlowEvent::StagePostConditionsChecked(Err(StageGateFailure::Failed(
                "gh pr view in /repo/feat: it did not answer in time".to_owned(),
            )))
        };

        let effects1 = run.handle_at(unanswered(), 1000);
        assert!(
            effects1.is_empty(),
            "passing timeout must not pause or alert"
        );
        assert!(matches!(run.phase(), FlowPhase::CheckingStage(_)));
        let wait1 = run.network_wait().unwrap();
        assert_eq!(wait1.started_at_secs(), 1000);
        assert_eq!(wait1.retry_at_secs(), 1005);
        assert_eq!(wait1.attempts(), 1);
        let summary = run.summary();
        assert_eq!(summary.status, FlowStatus::Running);
        assert_eq!(summary.badge, "1/3 waiting for network");
        assert!(
            summary
                .detail
                .as_deref()
                .is_some_and(|d| d.contains("waiting for network")),
            "{:?}",
            summary.detail
        );
        assert_eq!(run.network_retry_effect(1004), None);
        assert_eq!(
            run.network_retry_effect(1005),
            Some(FlowEffect::CheckStagePostConditions {
                worktree: wt(1),
                require_open_pr: true,
            })
        );

        let effects2 = run.handle_at(unanswered(), 1005);
        assert_eq!(effects2, []);
        let wait2 = run.network_wait().unwrap();
        assert_eq!(wait2.attempts(), 2);
        assert_eq!(wait2.retry_at_secs(), 1015);
        assert_eq!(run.network_retry_effect(1014), None);
        assert_eq!(
            run.network_retry_effect(1015),
            Some(FlowEffect::CheckStagePostConditions {
                worktree: wt(1),
                require_open_pr: true,
            })
        );

        let effects3 = run.handle_at(unanswered(), 1015);
        assert_eq!(effects3, []);
        let wait3 = run.network_wait().unwrap();
        assert_eq!(wait3.attempts(), 3);
        assert_eq!(wait3.retry_at_secs(), 1035);

        let advance_effects = run.handle_at(
            FlowEvent::StagePostConditionsChecked(Ok(StageGatePass::Clean)),
            1035,
        );
        assert_eq!(run.network_wait(), None);
        assert_eq!(run.current_step().number(), 2);
        assert_eq!(run.current_stage().label.as_str(), "review");
        assert!(
            advance_effects.iter().any(|effect| matches!(
                effect,
                FlowEffect::OpenUnattendedStage { view_name, .. } if view_name == "review"
            )),
            "must advance to review: {advance_effects:?}"
        );
        assert!(
            !advance_effects
                .iter()
                .any(|effect| matches!(effect, FlowEffect::Alert { .. })),
            "must not emit any pause alert: {advance_effects:?}"
        );
    }

    #[test]
    fn push_and_lease_push_wait_out_connection_failures_and_land_with_no_pause() {
        let mut spec = FlowSpec::default_spec();
        spec.stages = vec![StageSpec {
            effort: None,
            label: "land".to_owned(),
            kind: StageKind::Land,
        }];
        let (mut run, start_effects) = FlowRun::start(
            wt(2),
            spec,
            FlowMode::Unattended,
            FlowHarness::ClaudeCode,
            FlowEntry::PullRequest,
        )
        .unwrap();
        assert_eq!(
            start_effects,
            vec![FlowEffect::PushIfAhead {
                worktree: wt(2),
                mark_ready: None,
            }]
        );

        let push_drop = "git push in /repo/feat: ssh: connect to host github.com port 22: Connection timed out; fatal: Could not read from remote repository.";
        let effects = run.handle_at(
            FlowEvent::PushFinished {
                result: Err(push_drop.to_owned()),
                now_secs: 2000,
            },
            2000,
        );
        assert_eq!(effects, []);
        assert!(matches!(
            run.phase(),
            FlowPhase::Landing(LandState::Pushing { .. })
        ));
        assert_eq!(run.summary().badge, "1/1 waiting for network");
        assert_eq!(
            run.network_retry_effect(2005),
            Some(FlowEffect::PushIfAhead {
                worktree: wt(2),
                mark_ready: None,
            })
        );

        let waiting = run.clone();
        let stale = run.handle(FlowEvent::LeasePushFinished {
            result: Ok(pushed(oid('c'))),
            now_secs: 2003,
        });
        assert_eq!(stale, []);
        assert_eq!(run, waiting);

        let after_push = run.handle_at(
            FlowEvent::PushFinished {
                result: Ok(pushed(oid('a'))),
                now_secs: 2005,
            },
            2005,
        );
        assert_eq!(run.network_wait(), None);
        assert_eq!(after_push, vec![FlowEffect::PollPr { worktree: wt(2) }]);

        let rebase_effects = run.handle_at(
            FlowEvent::PrSnapshot {
                snapshot: pr(
                    'a',
                    PrState::Open,
                    Mergeable::Mergeable,
                    MergeStateStatus::Behind,
                    0,
                    0,
                    1,
                ),
                now_secs: 2010,
            },
            2010,
        );
        assert_eq!(
            rebase_effects,
            vec![FlowEffect::RunRebase { worktree: wt(2) }]
        );

        let lease_effects = run.handle_at(
            FlowEvent::RebaseFinished(RebaseOutcome::Clean { new_head: oid('b') }),
            2015,
        );
        assert_eq!(
            lease_effects,
            vec![FlowEffect::PushForceWithLease {
                worktree: wt(2),
                expected_head: oid('b'),
            }]
        );

        let lease_drop = "git push --force-with-lease in /repo/feat: kex_exchange_identification: read: Connection reset by peer; fatal: Could not read from remote repository.";
        let wait_effects = run.handle_at(
            FlowEvent::LeasePushFinished {
                result: Err(lease_drop.to_owned()),
                now_secs: 2020,
            },
            2020,
        );
        assert_eq!(wait_effects, []);
        assert!(matches!(
            run.phase(),
            FlowPhase::Landing(LandState::PushingRebase { expected_head, .. }) if *expected_head == oid('b')
        ));
        assert_eq!(run.summary().badge, "1/1 waiting for network");
        assert_eq!(
            run.network_retry_effect(2025),
            Some(FlowEffect::PushForceWithLease {
                worktree: wt(2),
                expected_head: oid('b'),
            })
        );

        let waiting = run.clone();
        let stale = run.handle(FlowEvent::PushFinished {
            result: Ok(pushed(oid('c'))),
            now_secs: 2023,
        });
        assert_eq!(stale, []);
        assert_eq!(run, waiting);

        let after_lease = run.handle_at(
            FlowEvent::LeasePushFinished {
                result: Ok(pushed(oid('b'))),
                now_secs: 2025,
            },
            2025,
        );
        assert_eq!(run.network_wait(), None);
        assert_eq!(after_lease, vec![FlowEffect::PollPr { worktree: wt(2) }]);

        let merge_effects = run.handle_at(
            FlowEvent::PrSnapshot {
                snapshot: pr(
                    'b',
                    PrState::Open,
                    Mergeable::Mergeable,
                    MergeStateStatus::Clean,
                    0,
                    0,
                    1,
                ),
                now_secs: 2030,
            },
            2030,
        );
        assert!(matches!(
            merge_effects.as_slice(),
            [FlowEffect::MergePr { expected_head, .. }] if *expected_head == oid('b')
        ));

        let done_effects = run.handle_at(
            FlowEvent::MergeFinished {
                outcome: MergeOutcome::Merged,
                now_secs: 2035,
            },
            2035,
        );
        assert_eq!(run.phase(), &FlowPhase::Done(FlowDone::Merged));
        assert!(matches!(
            done_effects.as_slice(),
            [FlowEffect::Alert {
                about: Alerted::Done(FlowDone::Merged),
                ..
            }]
        ));
    }

    #[test]
    fn refused_key_stale_lease_and_rejected_push_pause_at_once() {
        let mut spec = FlowSpec::default_spec();
        spec.stages = vec![StageSpec {
            effort: None,
            label: "land".to_owned(),
            kind: StageKind::Land,
        }];
        for real_error in [
            "git push --force-with-lease in /repo/feat: git@github.com: Permission denied (publickey).; fatal: Could not read from remote repository.",
            "git push --force-with-lease in /repo/feat: fatal: Could not read from remote repository.",
            "git push --force-with-lease in /repo/feat: ! [rejected]        feat -> feat (stale info)",
            "git push in /repo/feat: ! [remote rejected] feat -> feat (protected branch hook declined)",
        ] {
            let (mut run, _) = FlowRun::start(
                wt(3),
                spec.clone(),
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::PullRequest,
            )
            .unwrap();
            let effects = run.handle_at(
                FlowEvent::PushFinished {
                    result: Err(real_error.to_owned()),
                    now_secs: 3000,
                },
                3000,
            );
            assert_eq!(run.network_wait(), None, "must not wait on: {real_error}");
            let FlowPhase::Paused(paused) = run.phase() else {
                panic!(
                    "expected immediate pause for {real_error}, got {:?}",
                    run.phase()
                );
            };
            assert_eq!(paused.reason(), PauseReason::PushFailed);
            assert!(matches!(
                effects.as_slice(),
                [FlowEffect::Alert {
                    urgent: true,
                    about: Alerted::Paused(PauseReason::PushFailed),
                    ..
                }]
            ));
        }
    }

    #[test]
    fn network_down_past_bound_pauses_with_elapsed_time_and_resume_retries_only_the_op() {
        let (mut run, _) = FlowRun::start(
            wt(4),
            FlowSpec::default_spec(),
            FlowMode::Unattended,
            FlowHarness::ClaudeCode,
            FlowEntry::Implement {
                prompt: "fix issue".to_owned(),
                pr: PrOpening::Draft,
            },
        )
        .unwrap();
        let v = view(14);
        run.handle_at(FlowEvent::ViewOpened { view: v }, 10_000);
        run.handle_at(
            FlowEvent::TerminalExited {
                view: v,
                exit: TerminalExit::Code(0),
                failure: None,
            },
            10_000,
        );

        let mut now = 10_000u64;
        let mut delays = Vec::new();
        let mut paused_on_exhaustion = false;
        for _ in 0..=NETWORK_RETRY_ATTEMPTS_MAX {
            let effects = run.handle_at(
                FlowEvent::StagePostConditionsChecked(Err(StageGateFailure::Failed(
                    "gh pr view in /repo/feat: it did not answer in time".to_owned(),
                ))),
                now,
            );
            if let Some(wait) = run.network_wait() {
                assert_eq!(effects, []);
                assert!(wait.retry_at_secs() > now);
                delays.push(wait.retry_at_secs() - now);
                now = wait.retry_at_secs();
            } else {
                assert!(matches!(
                    effects.as_slice(),
                    [FlowEffect::Alert {
                        urgent: true,
                        about: Alerted::Paused(PauseReason::NetworkFailed),
                        ..
                    }]
                ));
                paused_on_exhaustion = true;
                break;
            }
        }
        assert!(paused_on_exhaustion);
        assert_eq!(&delays[..5], &[5, 10, 20, 40, 60]);
        assert_eq!(now - 10_000, NETWORK_WAIT_MAX_SECS);
        let FlowPhase::Paused(paused) = run.phase() else {
            panic!("expected NetworkFailed pause, got {:?}", run.phase());
        };
        assert_eq!(paused.reason(), PauseReason::NetworkFailed);
        assert_eq!(run.summary().badge, "network failed");
        let detail = run.summary().detail.unwrap();
        assert!(
            detail.contains("15m"),
            "detail must say how long it tried: {detail}"
        );
        assert!(detail.contains("did not answer in time"), "{detail}");
        assert_eq!(run.summary().controls.first(), Some(&FlowControl::Resume));

        let resumed = run
            .control_at(FlowControl::Resume, now + 5, TurnAccess::Free)
            .unwrap();
        assert_eq!(
            resumed,
            vec![FlowEffect::CheckStagePostConditions {
                worktree: wt(4),
                require_open_pr: true,
            }]
        );
        assert!(matches!(run.phase(), FlowPhase::CheckingStage(_)));
        let advanced = run.handle_at(
            FlowEvent::StagePostConditionsChecked(Ok(StageGatePass::Clean)),
            now + 10,
        );
        assert_eq!(run.current_stage().label.as_str(), "review");
        assert!(matches!(
            advanced.as_slice(),
            [FlowEffect::OpenUnattendedStage { view_name, .. }] if view_name == "review"
        ));
    }

    #[test]
    fn daemon_restart_keeps_network_wait_persisted_and_rejects_corrupt_network_waits() {
        let mut registry = FlowRegistry::default();
        registry
            .start_at(
                wt(5),
                FlowSpec::default_spec(),
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::Implement {
                    prompt: "fix issue".to_owned(),
                    pr: PrOpening::Draft,
                },
                5000,
            )
            .unwrap();
        let v = view(50);
        registry.handle(wt(5), FlowEvent::ViewOpened { view: v }, 5000);
        registry.handle(
            wt(5),
            FlowEvent::TerminalExited {
                view: v,
                exit: TerminalExit::Code(0),
                failure: None,
            },
            5000,
        );
        registry.handle(
            wt(5),
            FlowEvent::StagePostConditionsChecked(Err(StageGateFailure::Failed(
                "gh pr view in /repo/feat: it did not answer in time".to_owned(),
            ))),
            5000,
        );
        let saved = serde_json::to_string(&registry).unwrap();
        let mut reloaded: FlowRegistry = serde_json::from_str(&saved).unwrap();
        reloaded.validate().unwrap();

        let restart_effects = reloaded.on_daemon_restarted();
        assert!(
            restart_effects.is_empty(),
            "restart during network wait must not pause the flow: {restart_effects:?}"
        );
        let run = reloaded.get(wt(5)).unwrap();
        assert!(matches!(run.phase(), FlowPhase::CheckingStage(_)));
        assert_eq!(run.network_wait().unwrap().retry_at_secs(), 5005);
        assert_eq!(run.summary().badge, "1/3 waiting for network");
        assert_eq!(reloaded.network_retry_effect(wt(5), 5004), None);
        assert_eq!(
            reloaded.network_retry_effect(wt(5), 5005),
            Some(FlowEffect::CheckStagePostConditions {
                worktree: wt(5),
                require_open_pr: true,
            })
        );

        let mut bad_attempts: serde_json::Value = serde_json::from_str(&saved).unwrap();
        bad_attempts["flows"][0]["network_wait"]["attempts"] = serde_json::json!(0);
        assert!(serde_json::from_value::<FlowRegistry>(bad_attempts).is_err());

        let mut bad_window: serde_json::Value = serde_json::from_str(&saved).unwrap();
        bad_window["flows"][0]["network_wait"]["retry_at_secs"] =
            serde_json::json!(5000 + NETWORK_WAIT_MAX_SECS + 1);
        assert!(serde_json::from_value::<FlowRegistry>(bad_window).is_err());

        let mut bad_phase: serde_json::Value = serde_json::from_str(&saved).unwrap();
        bad_phase["flows"][0]["phase"] = serde_json::json!({ "Queued": { "order": 1 } });
        assert!(serde_json::from_value::<FlowRegistry>(bad_phase).is_err());
    }

    #[test]
    fn pushing_flow_in_network_wait_is_not_deferred_behind_waiting_push_peer() {
        let project = ProjectId::of(7).unwrap();
        let mut land_only = FlowSpec::default_spec();
        land_only.stages = vec![StageSpec {
            effort: None,
            label: "land".to_owned(),
            kind: StageKind::Land,
        }];
        let mut registry = FlowRegistry::default();
        registry.place(BTreeMap::from([(wt(1), project), (wt(2), project)]));
        let first = registry
            .start_at(
                wt(1),
                land_only.clone(),
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::PullRequest,
                1000,
            )
            .unwrap();
        assert_eq!(
            first,
            vec![FlowEffect::PushIfAhead {
                worktree: wt(1),
                mark_ready: None,
            }]
        );

        let second = registry
            .start_at(
                wt(2),
                land_only,
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::PullRequest,
                1001,
            )
            .unwrap();
        assert_eq!(second, []);
        assert!(matches!(
            registry.get(wt(2)).unwrap().phase(),
            FlowPhase::Landing(LandState::WaitingPush { .. })
        ));

        let wait_effects = registry.handle(
            wt(1),
            FlowEvent::PushFinished {
                result: Err(
                    "git push in /repo/feat: ssh: connect to host github.com port 22: Connection timed out; fatal: Could not read from remote repository."
                        .to_owned(),
                ),
                now_secs: 1002,
            },
            1002,
        );
        assert_eq!(wait_effects, []);
        assert!(matches!(
            registry.get(wt(1)).unwrap().phase(),
            FlowPhase::Landing(LandState::Pushing { .. })
        ));
        assert!(registry.get(wt(1)).unwrap().is_waiting_for_network());
        assert_eq!(
            registry.network_retry_effect(wt(1), 1007),
            Some(FlowEffect::PushIfAhead {
                worktree: wt(1),
                mark_ready: None,
            })
        );
    }

    #[test]
    fn daemon_restart_preserves_batch_riders_when_leader_waits_for_network() {
        let project = ProjectId::of(9).unwrap();
        let mut land_only = FlowSpec::default_spec();
        land_only.stages = vec![StageSpec {
            effort: None,
            label: "land".to_owned(),
            kind: StageKind::Land,
        }];
        let mut registry = FlowRegistry::default();
        registry.place(BTreeMap::from([(wt(1), project), (wt(2), project)]));
        registry
            .start_at(
                wt(1),
                land_only.clone(),
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::PullRequest,
                1000,
            )
            .unwrap();
        registry.handle(
            wt(1),
            FlowEvent::PushFinished {
                result: Ok(pushed(oid('a'))),
                now_secs: 1001,
            },
            1001,
        );
        registry
            .start_at(
                wt(2),
                land_only,
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::PullRequest,
                1002,
            )
            .unwrap();
        assert!(matches!(
            registry.get(wt(2)).unwrap().phase(),
            FlowPhase::Landing(LandState::WaitingPush { .. })
        ));

        let pr_url = |id: u64| {
            PullPage::parse(&format!("https://github.com/owner/widget/pull/{id}")).unwrap()
        };
        let mut leader_snap = pr(
            'a',
            PrState::Open,
            Mergeable::Mergeable,
            MergeStateStatus::Behind,
            0,
            0,
            1,
        );
        leader_snap.url = pr_url(1);
        let batch_effects = registry.handle(
            wt(1),
            FlowEvent::PrSnapshot {
                snapshot: leader_snap,
                now_secs: 1010,
            },
            1010,
        );
        assert!(matches!(
            batch_effects.as_slice(),
            [FlowEffect::StackBatch { worktree, .. }] if *worktree == wt(1)
        ));
        assert!(matches!(
            registry.get(wt(2)).unwrap().phase(),
            FlowPhase::Landing(LandState::InBatch { leader, .. }) if *leader == wt(1)
        ));

        let wait_effects = registry.handle(
            wt(1),
            FlowEvent::BatchStacked {
                outcome: BatchStackOutcome::Failed(
                    "git fetch: ssh: connect to host github.com port 22: Connection timed out; fatal: Could not read from remote repository."
                        .to_owned(),
                ),
                now_secs: 1020,
            },
            1020,
        );
        assert_eq!(wait_effects, []);
        assert!(registry.get(wt(1)).unwrap().is_waiting_for_network());

        let saved = serde_json::to_string(&registry).unwrap();
        let mut reloaded: FlowRegistry = serde_json::from_str(&saved).unwrap();
        reloaded.validate().unwrap();
        let restart_effects = reloaded.on_daemon_restarted();
        assert!(restart_effects.is_empty(), "{restart_effects:?}");
        assert!(matches!(
            reloaded.get(wt(1)).unwrap().phase(),
            FlowPhase::Landing(LandState::StackingBatch { .. })
        ));
        assert!(matches!(
            reloaded.get(wt(2)).unwrap().phase(),
            FlowPhase::Landing(LandState::InBatch { leader, .. }) if *leader == wt(1)
        ));
        assert!(reloaded.network_retry_effect(wt(1), 1025).is_some());

        reloaded.handle(
            wt(1),
            FlowEvent::BatchStacked {
                outcome: BatchStackOutcome::Stacked {
                    leader_checkout: checkout(1),
                    stack_head: oid('e'),
                    included: vec![stacked(2, pr_url(2))],
                    excluded: Vec::new(),
                },
                now_secs: 1030,
            },
            1030,
        );
        let mut clean_batch = pr(
            'e',
            PrState::Open,
            Mergeable::Mergeable,
            MergeStateStatus::Clean,
            0,
            0,
            1,
        );
        clean_batch.url = pr_url(1);
        reloaded.handle(
            wt(1),
            FlowEvent::PrSnapshot {
                snapshot: clean_batch,
                now_secs: 1035,
            },
            1035,
        );
        reloaded.handle(
            wt(1),
            FlowEvent::MergeFinished {
                outcome: MergeOutcome::Failed(
                    "gh pr merge: Post \"https://api.github.com/graphql\": dial tcp: i/o timeout"
                        .to_owned(),
                ),
                now_secs: 1040,
            },
            1040,
        );
        assert!(reloaded.get(wt(1)).unwrap().is_waiting_for_network());
        let saved_merge = serde_json::to_string(&reloaded).unwrap();
        let mut reloaded_merge: FlowRegistry = serde_json::from_str(&saved_merge).unwrap();
        let merge_restart = reloaded_merge.on_daemon_restarted();
        assert!(merge_restart.is_empty(), "{merge_restart:?}");
        assert!(matches!(
            reloaded_merge.get(wt(1)).unwrap().phase(),
            FlowPhase::Landing(LandState::MergingBatch { .. })
        ));
        assert!(matches!(
            reloaded_merge.get(wt(2)).unwrap().phase(),
            FlowPhase::Landing(LandState::InBatch { leader, .. }) if *leader == wt(1)
        ));

        let mut bad_detached: serde_json::Value = serde_json::from_str(&saved_merge).unwrap();
        let riders_val =
            bad_detached["flows"][0]["phase"]["Landing"]["MergingBatch"]["riders"]["Intact"]
                .clone();
        bad_detached["flows"][0]["phase"]["Landing"]["MergingBatch"]["riders"] =
            serde_json::json!({ "Detached": { "remaining": riders_val } });
        assert!(serde_json::from_value::<FlowRegistry>(bad_detached).is_err());
    }

    #[test]
    fn network_wait_exposes_retry_and_pause_and_retries_without_restarting_across_phases() {
        let net_err = "Post \"https://api.github.com/graphql\": dial tcp: lookup api.github.com: no such host";
        let git_net_err = "git push: ssh: connect to host github.com port 22: Connection timed out; fatal: Could not read from remote repository.";
        let wait_controls = vec![
            FlowControl::RetryStep,
            FlowControl::Pause,
            FlowControl::Abort,
        ];
        let pr_url = |id: u64| {
            PullPage::parse(&format!("https://github.com/owner/widget/pull/{id}")).unwrap()
        };

        let mut implement_run = {
            let (mut run, _) = FlowRun::start(
                wt(1),
                FlowSpec::default_spec(),
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::Implement {
                    prompt: "build it".to_owned(),
                    pr: PrOpening::Ready,
                },
            )
            .unwrap();
            run.handle(FlowEvent::ViewOpened { view: view(1) });
            run.handle(FlowEvent::TerminalExited {
                view: view(1),
                exit: TerminalExit::Code(0),
                failure: None,
            });
            run
        };
        assert_eq!(implement_run.available_controls(), vec![FlowControl::Abort]);
        implement_run.handle_at(
            FlowEvent::StagePostConditionsChecked(Err(StageGateFailure::Failed(
                net_err.to_owned(),
            ))),
            1000,
        );
        assert_eq!(implement_run.available_controls(), wait_controls);
        assert_eq!(implement_run.summary().controls, wait_controls);
        assert_eq!(implement_run.network_retry_effect(1002), None);
        let check_effects = implement_run
            .control_at(FlowControl::RetryStep, 1002, TurnAccess::Free)
            .unwrap();
        assert_eq!(
            check_effects,
            vec![FlowEffect::CheckStagePostConditions {
                worktree: wt(1),
                require_open_pr: true,
            }]
        );
        assert!(matches!(implement_run.phase(), FlowPhase::CheckingStage(_)));
        assert_eq!(implement_run.network_wait().unwrap().retry_at_secs(), 1002);
        assert_eq!(implement_run.current_step().number(), 1);
        let clamped_late = implement_run
            .control_at(
                FlowControl::RetryStep,
                1000 + NETWORK_WAIT_MAX_SECS + 50,
                TurnAccess::Free,
            )
            .unwrap();
        assert_eq!(clamped_late, check_effects);
        assert_eq!(
            implement_run.network_wait().unwrap().retry_at_secs(),
            1000 + NETWORK_WAIT_MAX_SECS
        );
        let clamped_early = implement_run
            .control_at(FlowControl::RetryStep, 900, TurnAccess::Free)
            .unwrap();
        assert_eq!(clamped_early, check_effects);
        assert_eq!(implement_run.network_wait().unwrap().retry_at_secs(), 1000);
        let saved_check = serde_json::to_string(&implement_run).unwrap();
        let reloaded_check: FlowRun = serde_json::from_str(&saved_check).unwrap();
        assert_eq!(reloaded_check.network_wait().unwrap().retry_at_secs(), 1000);

        let land_only = || {
            let mut spec = FlowSpec::default_spec();
            spec.stages = vec![StageSpec {
                effort: None,
                label: "land".to_owned(),
                kind: StageKind::Land,
            }];
            spec
        };

        let (mut push_run, _) = FlowRun::start(
            wt(2),
            land_only(),
            FlowMode::Unattended,
            FlowHarness::ClaudeCode,
            FlowEntry::PullRequest,
        )
        .unwrap();
        assert_eq!(push_run.available_controls(), vec![FlowControl::Abort]);
        push_run.handle_at(
            FlowEvent::PushFinished {
                result: Err(git_net_err.to_owned()),
                now_secs: 2000,
            },
            2000,
        );
        assert_eq!(push_run.available_controls(), wait_controls);
        let push_effects = push_run
            .control_at(FlowControl::RetryStep, 2001, TurnAccess::Free)
            .unwrap();
        assert_eq!(
            push_effects,
            vec![FlowEffect::PushIfAhead {
                worktree: wt(2),
                mark_ready: None,
            }]
        );
        assert_eq!(push_run.network_wait().unwrap().retry_at_secs(), 2001);

        push_run.handle_at(
            FlowEvent::PushFinished {
                result: Ok(pushed(oid('a'))),
                now_secs: 2002,
            },
            2002,
        );
        let mut mismatch_snap = pr(
            'b',
            PrState::Open,
            Mergeable::Mergeable,
            MergeStateStatus::Clean,
            0,
            0,
            1,
        );
        mismatch_snap.url = pr_url(2);
        push_run.handle_at(
            FlowEvent::PrSnapshot {
                snapshot: mismatch_snap,
                now_secs: 2005,
            },
            2005,
        );
        assert_eq!(push_run.available_controls(), vec![FlowControl::Abort]);
        push_run.handle_at(
            FlowEvent::RemoteHeadReconciled {
                outcome: RemoteHeadOutcome::Failed(git_net_err.to_owned()),
                now_secs: 2006,
            },
            2006,
        );
        assert_eq!(push_run.available_controls(), wait_controls);
        let reconcile_effects = push_run
            .control_at(FlowControl::RetryStep, 2007, TurnAccess::Free)
            .unwrap();
        assert_eq!(
            reconcile_effects,
            vec![FlowEffect::ReconcileRemoteHead {
                worktree: wt(2),
                expected_head: oid('a'),
                base_name: "main".to_owned(),
            }]
        );

        push_run.handle_at(
            FlowEvent::RemoteHeadReconciled {
                outcome: RemoteHeadOutcome::MatchesLocal,
                now_secs: 2008,
            },
            2008,
        );
        let mut behind_snap = pr(
            'a',
            PrState::Open,
            Mergeable::Mergeable,
            MergeStateStatus::Behind,
            0,
            0,
            1,
        );
        behind_snap.url = pr_url(2);
        push_run.handle_at(
            FlowEvent::PrSnapshot {
                snapshot: behind_snap,
                now_secs: 2010,
            },
            2010,
        );
        assert_eq!(push_run.available_controls(), vec![FlowControl::Abort]);
        push_run.handle_at(
            FlowEvent::RebaseFinished(RebaseOutcome::Failed(git_net_err.to_owned())),
            2011,
        );
        assert_eq!(push_run.available_controls(), wait_controls);
        assert_eq!(push_run.rebase_attempts, 1);
        let rebase_effects = push_run
            .control_at(FlowControl::RetryStep, 2012, TurnAccess::Free)
            .unwrap();
        assert_eq!(
            rebase_effects,
            vec![FlowEffect::RunRebase { worktree: wt(2) }]
        );
        assert_eq!(push_run.rebase_attempts, 1);

        push_run.handle_at(
            FlowEvent::RebaseFinished(RebaseOutcome::Clean { new_head: oid('c') }),
            2013,
        );
        assert_eq!(push_run.available_controls(), vec![FlowControl::Abort]);
        push_run.handle_at(
            FlowEvent::LeasePushFinished {
                result: Err(git_net_err.to_owned()),
                now_secs: 2014,
            },
            2014,
        );
        assert_eq!(push_run.available_controls(), wait_controls);
        let lease_effects = push_run
            .control_at(FlowControl::RetryStep, 2015, TurnAccess::Free)
            .unwrap();
        assert_eq!(
            lease_effects,
            vec![FlowEffect::PushForceWithLease {
                worktree: wt(2),
                expected_head: oid('c'),
            }]
        );
        assert_eq!(push_run.rebase_attempts, 1);

        push_run.handle_at(
            FlowEvent::LeasePushFinished {
                result: Ok(pushed(oid('c'))),
                now_secs: 2016,
            },
            2016,
        );
        let mut failed_checks_snap = pr(
            'c',
            PrState::Open,
            Mergeable::Mergeable,
            MergeStateStatus::Clean,
            0,
            1,
            0,
        );
        failed_checks_snap.url = pr_url(2);
        push_run.handle_at(
            FlowEvent::PrSnapshot {
                snapshot: failed_checks_snap,
                now_secs: 2017,
            },
            2017,
        );
        assert_eq!(push_run.available_controls(), vec![FlowControl::Abort]);
        push_run.handle_at(FlowEvent::ChecksFetched(Err(net_err.to_owned())), 2018);
        assert_eq!(push_run.available_controls(), wait_controls);
        assert_eq!(push_run.fix_checks_attempts, 1);
        let fetch_effects = push_run
            .control_at(FlowControl::RetryStep, 2019, TurnAccess::Free)
            .unwrap();
        assert_eq!(
            fetch_effects,
            vec![FlowEffect::KeepChecks {
                worktree: wt(2),
                pr_url: pr_url(2),
            }]
        );
        assert_eq!(push_run.fix_checks_attempts, 1);

        push_run.handle_at(
            FlowEvent::ChecksFetched(Ok(FetchedChecks::Fixable {
                prompt: said("fix ci"),
            })),
            2020,
        );
        push_run.handle(FlowEvent::ViewOpened { view: view(2) });
        push_run.handle(FlowEvent::TerminalExited {
            view: view(2),
            exit: TerminalExit::Code(0),
            failure: None,
        });
        assert_eq!(push_run.available_controls(), vec![FlowControl::Abort]);
        push_run.handle_at(
            FlowEvent::FixChecksPostConditionsChecked(Err(FixChecksGateFailure::Failed(
                net_err.to_owned(),
            ))),
            2021,
        );
        assert_eq!(push_run.available_controls(), wait_controls);
        let fix_gate_effects = push_run
            .control_at(FlowControl::RetryStep, 2022, TurnAccess::Free)
            .unwrap();
        assert_eq!(
            fix_gate_effects,
            vec![FlowEffect::CheckFixChecksPostConditions {
                worktree: wt(2),
                previous_head: oid('c'),
            }]
        );

        push_run.handle_at(
            FlowEvent::FixChecksPostConditionsChecked(Ok(FixedChecks::Committed {
                new_head: oid('d'),
            })),
            2023,
        );
        push_run.handle_at(
            FlowEvent::PushFinished {
                result: Ok(pushed(oid('d'))),
                now_secs: 2024,
            },
            2024,
        );
        let mut clean_snap = pr(
            'd',
            PrState::Open,
            Mergeable::Mergeable,
            MergeStateStatus::Clean,
            0,
            0,
            1,
        );
        clean_snap.url = pr_url(2);
        push_run.handle_at(
            FlowEvent::PrSnapshot {
                snapshot: clean_snap,
                now_secs: 2025,
            },
            2025,
        );
        assert_eq!(push_run.available_controls(), vec![FlowControl::Abort]);
        push_run.handle_at(
            FlowEvent::MergeFinished {
                outcome: MergeOutcome::Failed(net_err.to_owned()),
                now_secs: 2026,
            },
            2026,
        );
        assert_eq!(push_run.available_controls(), wait_controls);
        let merge_effects = push_run
            .control_at(FlowControl::RetryStep, 2027, TurnAccess::Free)
            .unwrap();
        assert_eq!(
            merge_effects,
            vec![FlowEffect::MergePr {
                worktree: wt(2),
                pr_url: pr_url(2),
                merge_method: MergeMethod::Squash,
                expected_head: oid('d'),
            }]
        );

        let project = ProjectId::of(9).unwrap();
        let mut registry = FlowRegistry::default();
        registry.place(BTreeMap::from([(wt(10), project), (wt(11), project)]));
        registry
            .start_at(
                wt(10),
                land_only(),
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::PullRequest,
                3000,
            )
            .unwrap();
        registry.handle(
            wt(10),
            FlowEvent::PushFinished {
                result: Ok(pushed(oid('a'))),
                now_secs: 3001,
            },
            3001,
        );
        registry
            .start_at(
                wt(11),
                land_only(),
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::PullRequest,
                3002,
            )
            .unwrap();
        let mut leader_behind = pr(
            'a',
            PrState::Open,
            Mergeable::Mergeable,
            MergeStateStatus::Behind,
            0,
            0,
            1,
        );
        leader_behind.url = pr_url(10);
        registry.handle(
            wt(10),
            FlowEvent::PrSnapshot {
                snapshot: leader_behind,
                now_secs: 3005,
            },
            3005,
        );
        assert_eq!(
            registry.get(wt(10)).unwrap().available_controls(),
            vec![FlowControl::Abort]
        );
        registry.handle(
            wt(10),
            FlowEvent::BatchStacked {
                outcome: BatchStackOutcome::Failed(git_net_err.to_owned()),
                now_secs: 3006,
            },
            3006,
        );
        assert_eq!(
            registry.get(wt(10)).unwrap().available_controls(),
            wait_controls
        );
        let stack_retry = registry
            .control(wt(10), FlowControl::RetryStep, 3007)
            .unwrap();
        assert!(matches!(
            stack_retry.as_slice(),
            [FlowEffect::StackBatch { worktree, .. }] if *worktree == wt(10)
        ));

        registry.handle(
            wt(10),
            FlowEvent::BatchStacked {
                outcome: BatchStackOutcome::Stacked {
                    leader_checkout: pushed(oid('a')),
                    stack_head: oid('e'),
                    included: vec![stacked(11, pr_url(11))],
                    excluded: Vec::new(),
                },
                now_secs: 3010,
            },
            3010,
        );
        let mut leader_clean = pr(
            'e',
            PrState::Open,
            Mergeable::Mergeable,
            MergeStateStatus::Clean,
            0,
            0,
            1,
        );
        leader_clean.url = pr_url(10);
        registry.handle(
            wt(10),
            FlowEvent::PrSnapshot {
                snapshot: leader_clean,
                now_secs: 3011,
            },
            3011,
        );
        assert_eq!(
            registry.get(wt(10)).unwrap().available_controls(),
            vec![FlowControl::Abort]
        );
        registry.handle(
            wt(10),
            FlowEvent::MergeFinished {
                outcome: MergeOutcome::Failed(net_err.to_owned()),
                now_secs: 3012,
            },
            3012,
        );
        assert_eq!(
            registry.get(wt(10)).unwrap().available_controls(),
            wait_controls
        );
        let merge_batch_retry = registry
            .control(wt(10), FlowControl::RetryStep, 3013)
            .unwrap();
        assert!(matches!(
            merge_batch_retry.as_slice(),
            [FlowEffect::MergeBatch { worktree, .. }] if *worktree == wt(10)
        ));
        registry.control(wt(10), FlowControl::Pause, 3014).unwrap();
        let leader = registry.get(wt(10)).unwrap();
        assert_eq!(leader.network_wait(), None);
        assert!(matches!(
            leader.phase(),
            FlowPhase::Paused(paused) if paused.reason() == PauseReason::UserPaused
        ));
        assert!(
            !matches!(
                registry.get(wt(11)).unwrap().phase(),
                FlowPhase::Landing(LandState::InBatch { .. })
            ),
            "pausing a merging batch leader must release its rider"
        );
    }

    #[test]
    fn pause_during_a_landing_network_wait_resumes_at_the_push_and_keeps_fix_attempts() {
        let net_err = "Post \"https://api.github.com/graphql\": dial tcp: lookup api.github.com: no such host";
        let git_net_err = "git push: ssh: connect to host github.com port 22: Connection timed out; fatal: Could not read from remote repository.";
        let open_pr = |head| FlowEvent::PrSnapshot {
            snapshot: pr(
                head,
                PrState::Open,
                Mergeable::Mergeable,
                MergeStateStatus::Clean,
                0,
                0,
                1,
            ),
            now_secs: 1100,
        };
        let pushed_at_c = || {
            let mut run = land_only(FlowMode::Unattended);
            run.handle(FlowEvent::PushFinished {
                result: Ok(pushed(oid('c'))),
                now_secs: 1000,
            });
            run
        };

        let pushing = (
            land_only(FlowMode::Unattended),
            FlowEvent::PushFinished {
                result: Err(git_net_err.to_owned()),
                now_secs: 1200,
            },
            0,
        );
        let mut reconciling = pushed_at_c();
        reconciling.handle(open_pr('b'));
        let reconciling = (
            reconciling,
            FlowEvent::RemoteHeadReconciled {
                outcome: RemoteHeadOutcome::Failed(git_net_err.to_owned()),
                now_secs: 1200,
            },
            0,
        );
        let fetching = (
            fixing_failed_checks(),
            FlowEvent::ChecksFetched(Err(net_err.to_owned())),
            0,
        );
        let mut checking_fix = fixing_failed_checks();
        checking_fix.handle(FlowEvent::ChecksFetched(Ok(FetchedChecks::Fixable {
            prompt: said("fix ci"),
        })));
        checking_fix.handle(FlowEvent::ViewOpened { view: view(2) });
        checking_fix.handle(FlowEvent::TerminalExited {
            view: view(2),
            exit: TerminalExit::Code(0),
            failure: None,
        });
        let checking_fix = (
            checking_fix,
            FlowEvent::FixChecksPostConditionsChecked(Err(FixChecksGateFailure::Failed(
                net_err.to_owned(),
            ))),
            1,
        );
        let mut merging = pushed_at_c();
        merging.handle(open_pr('c'));
        let merging = (
            merging,
            FlowEvent::MergeFinished {
                outcome: MergeOutcome::Failed(net_err.to_owned()),
                now_secs: 1200,
            },
            0,
        );

        for (mut run, failed, fix_attempts) in
            [pushing, reconciling, fetching, checking_fix, merging]
        {
            let waiting_in = run.phase().clone();
            run.handle_at(failed, 1200);
            assert!(run.is_waiting_for_network(), "{waiting_in:?}");
            run.control_at(FlowControl::Pause, 1201, TurnAccess::Free)
                .unwrap();
            assert_eq!(run.network_wait(), None, "{waiting_in:?}");
            assert!(
                matches!(
                    run.phase(),
                    FlowPhase::Paused(paused) if paused.reason() == PauseReason::UserPaused
                ),
                "{waiting_in:?}"
            );
            assert_eq!(run.fix_checks_attempts, fix_attempts, "{waiting_in:?}");
            let saved = serde_json::to_string(&run).unwrap();
            assert_eq!(serde_json::from_str::<FlowRun>(&saved).unwrap(), run);
            let resumed = run
                .control_at(FlowControl::Resume, 1202, TurnAccess::Free)
                .unwrap();
            assert!(
                resumed.contains(&FlowEffect::PushIfAhead {
                    worktree: wt(9),
                    mark_ready: None,
                }),
                "{waiting_in:?} resumed with {resumed:?}"
            );
        }
    }

    #[test]
    fn pause_during_network_wait_clears_wait_and_resumes_cleanly_across_phases() {
        let net_err = "Post \"https://api.github.com/graphql\": dial tcp: lookup api.github.com: no such host";
        let git_net_err = "git push: ssh: connect to host github.com port 22: Connection timed out; fatal: Could not read from remote repository.";
        let pr_url = |id: u64| {
            PullPage::parse(&format!("https://github.com/owner/widget/pull/{id}")).unwrap()
        };
        let land_only = || {
            let mut spec = FlowSpec::default_spec();
            spec.stages = vec![StageSpec {
                effort: None,
                label: "land".to_owned(),
                kind: StageKind::Land,
            }];
            spec
        };

        let mut check_run = {
            let (mut run, _) = FlowRun::start(
                wt(1),
                FlowSpec::default_spec(),
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::Implement {
                    prompt: "build it".to_owned(),
                    pr: PrOpening::Ready,
                },
            )
            .unwrap();
            run.handle(FlowEvent::ViewOpened { view: view(1) });
            run.handle(FlowEvent::TerminalExited {
                view: view(1),
                exit: TerminalExit::Code(0),
                failure: None,
            });
            run.handle_at(
                FlowEvent::StagePostConditionsChecked(Err(StageGateFailure::Failed(
                    net_err.to_owned(),
                ))),
                1000,
            );
            run
        };
        check_run
            .control_at(FlowControl::Pause, 1001, TurnAccess::Free)
            .unwrap();
        assert_eq!(check_run.network_wait(), None);
        assert!(matches!(
            check_run.phase(),
            FlowPhase::Paused(paused) if paused.reason() == PauseReason::UserPaused
        ));
        let resumed_check = check_run
            .control_at(FlowControl::Resume, 1002, TurnAccess::Free)
            .unwrap();
        assert_eq!(
            resumed_check,
            vec![FlowEffect::CheckStagePostConditions {
                worktree: wt(1),
                require_open_pr: true,
            }]
        );
        assert!(matches!(check_run.phase(), FlowPhase::CheckingStage(_)));

        let mut rebase_run = {
            let (mut run, _) = FlowRun::start(
                wt(2),
                land_only(),
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::PullRequest,
            )
            .unwrap();
            run.handle_at(
                FlowEvent::PushFinished {
                    result: Ok(pushed(oid('a'))),
                    now_secs: 2000,
                },
                2000,
            );
            let mut behind = pr(
                'a',
                PrState::Open,
                Mergeable::Mergeable,
                MergeStateStatus::Behind,
                0,
                0,
                1,
            );
            behind.url = pr_url(2);
            run.handle_at(
                FlowEvent::PrSnapshot {
                    snapshot: behind,
                    now_secs: 2001,
                },
                2001,
            );
            run.handle_at(
                FlowEvent::RebaseFinished(RebaseOutcome::Failed(git_net_err.to_owned())),
                2002,
            );
            run
        };
        rebase_run
            .control_at(FlowControl::Pause, 2003, TurnAccess::Free)
            .unwrap();
        assert_eq!(rebase_run.network_wait(), None);
        assert!(matches!(
            rebase_run.phase(),
            FlowPhase::Paused(paused) if paused.reason() == PauseReason::UserPaused
        ));
        let resumed_rebase = rebase_run
            .control_at(FlowControl::Resume, 2004, TurnAccess::Free)
            .unwrap();
        assert_eq!(
            resumed_rebase,
            vec![FlowEffect::RunRebase { worktree: wt(2) }]
        );
        assert!(matches!(
            rebase_run.phase(),
            FlowPhase::Landing(LandState::Rebasing { .. })
        ));

        rebase_run.handle_at(
            FlowEvent::RebaseFinished(RebaseOutcome::Clean { new_head: oid('c') }),
            2005,
        );
        rebase_run.handle_at(
            FlowEvent::LeasePushFinished {
                result: Err(git_net_err.to_owned()),
                now_secs: 2006,
            },
            2006,
        );
        rebase_run
            .control_at(FlowControl::Pause, 2007, TurnAccess::Free)
            .unwrap();
        assert_eq!(rebase_run.network_wait(), None);
        assert!(matches!(
            rebase_run.phase(),
            FlowPhase::Paused(paused) if paused.reason() == PauseReason::UserPaused
        ));
        let resumed_lease = rebase_run
            .control_at(FlowControl::Resume, 2008, TurnAccess::Free)
            .unwrap();
        assert_eq!(
            resumed_lease,
            vec![FlowEffect::PushForceWithLease {
                worktree: wt(2),
                expected_head: oid('c'),
            }]
        );
        assert!(matches!(
            rebase_run.phase(),
            FlowPhase::Landing(LandState::PushingRebase { .. })
        ));

        let project = ProjectId::of(9).unwrap();
        let mut registry = FlowRegistry::default();
        registry.place(BTreeMap::from([(wt(3), project), (wt(4), project)]));
        registry
            .start_at(
                wt(3),
                land_only(),
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::PullRequest,
                3000,
            )
            .unwrap();
        registry.handle(
            wt(3),
            FlowEvent::PushFinished {
                result: Ok(pushed(oid('a'))),
                now_secs: 3001,
            },
            3001,
        );
        registry
            .start_at(
                wt(4),
                land_only(),
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::PullRequest,
                3002,
            )
            .unwrap();
        let mut leader_behind = pr(
            'a',
            PrState::Open,
            Mergeable::Mergeable,
            MergeStateStatus::Behind,
            0,
            0,
            1,
        );
        leader_behind.url = pr_url(3);
        registry.handle(
            wt(3),
            FlowEvent::PrSnapshot {
                snapshot: leader_behind,
                now_secs: 3003,
            },
            3003,
        );
        registry.handle(
            wt(3),
            FlowEvent::BatchStacked {
                outcome: BatchStackOutcome::Failed(git_net_err.to_owned()),
                now_secs: 3004,
            },
            3004,
        );
        registry.control(wt(3), FlowControl::Pause, 3005).unwrap();
        assert_eq!(registry.get(wt(3)).unwrap().network_wait(), None);
        assert!(matches!(
            registry.get(wt(3)).unwrap().phase(),
            FlowPhase::Paused(paused) if paused.reason() == PauseReason::UserPaused
        ));
        assert!(
            !matches!(
                registry.get(wt(4)).unwrap().phase(),
                FlowPhase::Landing(LandState::InBatch { .. })
            ),
            "pausing a stacking batch leader must release its rider"
        );
        let resumed_batch = registry.control(wt(3), FlowControl::Resume, 3006).unwrap();
        assert_eq!(resumed_batch, []);
        assert!(matches!(
            registry.get(wt(3)).unwrap().phase(),
            FlowPhase::Landing(LandState::WaitingPush { .. })
        ));
    }

    fn land_only_spec() -> FlowSpec {
        FlowSpec {
            effort_override: None,
            name: "land".to_owned(),
            stages: vec![StageSpec {
                effort: None,
                label: "land".to_owned(),
                kind: StageKind::Land,
            }],
            policy: FlowPolicy::default_policy(),
        }
    }

    fn pull_url(num: u32) -> PullPage {
        PullPage::parse(&format!("https://github.com/acme/repo/pull/{num}")).unwrap()
    }

    #[test]
    fn manual_hold_stops_before_land_survives_restart_and_advances_in_one_flow() {
        let mut registry = FlowRegistry::default();
        registry.set_slots(FlowSlots::of(1, 1).unwrap());
        let project = ProjectId::of(1).unwrap();
        registry.place(BTreeMap::from([(wt(1), project), (wt(2), project)]));

        let reason = HoldReason::parse("waiting for deploy").unwrap();
        let spec = FlowSpec {
            effort_override: None,
            name: FLOW_NAME_DEFAULT.to_owned(),
            stages: vec![
                StageSpec {
                    effort: None,
                    label: "review".to_owned(),
                    kind: StageKind::ReviewSkill(ReviewSkills::single(
                        SkillName::parse("tigerstyle").unwrap(),
                    )),
                },
                StageSpec {
                    effort: None,
                    label: "land".to_owned(),
                    kind: StageKind::Land,
                },
            ],
            policy: FlowPolicy::default_policy(),
        };

        let effects = registry
            .start_at_with_hold(
                wt(1),
                spec.clone(),
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::PullRequest,
                100,
                Some(LandHold::Manual {
                    reason: Some(reason.clone()),
                }),
            )
            .unwrap();
        assert!(matches!(
            effects.as_slice(),
            [FlowEffect::OpenUnattendedStage { .. }]
        ));
        assert!(registry.get(wt(1)).unwrap().holds_slot());

        registry.handle(wt(1), FlowEvent::ViewOpened { view: view(10) }, 101);
        registry.handle(
            wt(1),
            FlowEvent::TerminalExited {
                view: view(10),
                exit: TerminalExit::Code(0),
                failure: None,
            },
            102,
        );
        let held_effects = registry.handle(
            wt(1),
            FlowEvent::StagePostConditionsChecked(Ok(StageGatePass::Clean)),
            103,
        );
        assert!(held_effects.iter().any(|effect| matches!(
            effect,
            FlowEffect::Alert {
                title,
                detail,
                urgent: false,
                about: Alerted::Notice,
                ..
            } if title == "Flow held before land" && detail == "waiting for deploy"
        )));
        assert!(
            !held_effects
                .iter()
                .any(|effect| matches!(effect, FlowEffect::PushIfAhead { .. })),
            "holding before land must not push or start landing"
        );

        let run = registry.get(wt(1)).unwrap();
        assert!(run.is_held());
        assert!(!run.holds_slot());
        assert!(!run.expects_pr_snapshots());
        assert_eq!(run.active_view(), None);
        assert_eq!(run.phase().held_turn(), None);

        let summary = registry.summary(wt(1)).unwrap();
        assert_eq!(summary.badge, "held");
        assert_eq!(
            summary.status,
            FlowStatus::Held {
                notice_dismissed: false
            }
        );
        assert_eq!(summary.detail.as_deref(), Some("waiting for deploy"));
        assert!(!summary.landing);
        assert_eq!(
            summary.controls,
            vec![
                FlowControl::Advance,
                FlowControl::DismissNotice,
                FlowControl::Abort,
            ]
        );
        assert_eq!(
            registry.log_line(wt(1)).unwrap().said(),
            "Held before land · waiting for deploy"
        );

        let admitted = registry
            .start_at(
                wt(2),
                land_only_spec(),
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::PullRequest,
                104,
            )
            .unwrap();
        assert!(
            admitted
                .iter()
                .any(|effect| matches!(effect, FlowEffect::PushIfAhead { worktree, .. } if *worktree == wt(2))),
            "a held flow frees its slot and takes no landing turn, so another flow can land"
        );
        registry.control(wt(2), FlowControl::Abort, 105).unwrap();

        let restart = registry.on_daemon_restarted_detailed();
        assert!(!restart.changed);
        assert!(registry.get(wt(1)).unwrap().is_held());

        let saved = serde_json::to_string(&registry).unwrap();
        let mut reloaded: FlowRegistry = serde_json::from_str(&saved).unwrap();
        assert_eq!(reloaded.summary(wt(1)).unwrap().badge, "held");

        let dismissed = reloaded
            .control(wt(1), FlowControl::DismissNotice, 106)
            .unwrap();
        assert_eq!(dismissed, []);
        let after_dismiss = reloaded.summary(wt(1)).unwrap();
        assert_eq!(
            after_dismiss.status,
            FlowStatus::Held {
                notice_dismissed: true
            }
        );
        assert_eq!(
            after_dismiss.controls,
            vec![FlowControl::Advance, FlowControl::Abort]
        );
        reloaded.revert_dismiss_notice(wt(1));
        assert!(
            !reloaded
                .summary(wt(1))
                .unwrap()
                .status
                .is_notice_dismissed()
        );

        let released = reloaded.control(wt(1), FlowControl::Advance, 107).unwrap();
        assert!(
            released
                .iter()
                .any(|effect| matches!(effect, FlowEffect::PushIfAhead { worktree, .. } if *worktree == wt(1)))
        );
        assert!(matches!(
            reloaded.get(wt(1)).unwrap().phase(),
            FlowPhase::Landing(LandState::Pushing { .. })
        ));
    }

    #[test]
    fn land_after_pr_releases_on_merge_and_pauses_on_close() {
        let dep_pr = pull_url(99);
        let mut registry = FlowRegistry::default();
        let effects = registry
            .start_at_with_hold(
                wt(1),
                land_only_spec(),
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::PullRequest,
                200,
                Some(LandHold::After(LandAfter::PullRequest {
                    pr: dep_pr.clone(),
                })),
            )
            .unwrap();
        assert!(effects.iter().any(|effect| matches!(
            effect,
            FlowEffect::CheckLandAfter { worktree, pr } if *worktree == wt(1) && *pr == dep_pr
        )));
        assert_eq!(registry.watched_pulls(), vec![(dep_pr.clone(), false)]);
        assert_eq!(registry.summary(wt(1)).unwrap().badge, "held");

        let still_open = registry.handle(
            wt(1),
            FlowEvent::LandAfterChecked {
                pr: dep_pr.clone(),
                state: PrState::Open,
            },
            201,
        );
        assert_eq!(still_open, []);
        assert!(registry.get(wt(1)).unwrap().is_held());

        let merged = registry.handle(
            wt(1),
            FlowEvent::LandAfterChecked {
                pr: dep_pr.clone(),
                state: PrState::Merged,
            },
            202,
        );
        assert!(
            merged
                .iter()
                .any(|effect| matches!(effect, FlowEffect::PushIfAhead { worktree, .. } if *worktree == wt(1)))
        );
        assert!(matches!(
            registry.get(wt(1)).unwrap().phase(),
            FlowPhase::Landing(LandState::Pushing { .. })
        ));

        let closed_pr = pull_url(100);
        registry
            .start_at_with_hold(
                wt(2),
                land_only_spec(),
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::PullRequest,
                203,
                Some(LandHold::After(LandAfter::PullRequest {
                    pr: closed_pr.clone(),
                })),
            )
            .unwrap();
        let paused = registry.handle(
            wt(2),
            FlowEvent::LandAfterChecked {
                pr: closed_pr.clone(),
                state: PrState::Closed,
            },
            204,
        );
        assert!(paused.iter().any(|effect| matches!(
            effect,
            FlowEffect::Alert {
                urgent: true,
                about: Alerted::Paused(PauseReason::LandAfterFailed),
                ..
            }
        )));
        let summary = registry.summary(wt(2)).unwrap();
        assert_eq!(
            summary.status.pause_reason(),
            Some(PauseReason::LandAfterFailed)
        );
        assert!(
            summary
                .detail
                .as_deref()
                .is_some_and(|detail| detail.contains("was closed without merging"))
        );

        let resumed = registry.control(wt(2), FlowControl::Resume, 205).unwrap();
        assert!(
            resumed
                .iter()
                .any(|effect| matches!(effect, FlowEffect::PushIfAhead { worktree, .. } if *worktree == wt(2)))
        );
    }

    #[test]
    fn land_after_worktree_releases_on_land_and_pauses_on_abort_even_while_earlier_stage_runs() {
        let mut registry = FlowRegistry::default();
        registry
            .start_at(
                wt(1),
                land_only_spec(),
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::PullRequest,
                300,
            )
            .unwrap();
        let label = FlowLabel::parse("worktree", "issue-41").unwrap();
        registry
            .start_at_with_hold(
                wt(2),
                land_only_spec(),
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::PullRequest,
                301,
                Some(LandHold::After(LandAfter::Worktree {
                    worktree: wt(1),
                    label: label.clone(),
                })),
            )
            .unwrap();
        assert!(registry.get(wt(2)).unwrap().is_held());

        registry.handle(
            wt(1),
            FlowEvent::PushFinished {
                result: Ok(pushed(oid('a'))),
                now_secs: 302,
            },
            302,
        );
        let mut clean = pr(
            'a',
            PrState::Open,
            Mergeable::Mergeable,
            MergeStateStatus::Clean,
            0,
            0,
            1,
        );
        clean.url = pull_url(41);
        registry.handle(
            wt(1),
            FlowEvent::PrSnapshot {
                snapshot: clean,
                now_secs: 303,
            },
            303,
        );
        let released = registry.handle(
            wt(1),
            FlowEvent::MergeFinished {
                outcome: MergeOutcome::Merged,
                now_secs: 304,
            },
            304,
        );
        assert!(
            released
                .iter()
                .any(|effect| matches!(effect, FlowEffect::PushIfAhead { worktree, .. } if *worktree == wt(2)))
        );
        assert!(matches!(
            registry.get(wt(2)).unwrap().phase(),
            FlowPhase::Landing(LandState::Pushing { .. })
        ));

        let mut reg_abort = FlowRegistry::default();
        reg_abort
            .start_at(
                wt(3),
                land_only_spec(),
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::PullRequest,
                400,
            )
            .unwrap();
        let two_stage = FlowSpec {
            effort_override: None,
            name: FLOW_NAME_DEFAULT.to_owned(),
            stages: vec![
                StageSpec {
                    effort: None,
                    label: "review".to_owned(),
                    kind: StageKind::ReviewSkill(ReviewSkills::single(
                        SkillName::parse("tigerstyle").unwrap(),
                    )),
                },
                StageSpec {
                    effort: None,
                    label: "land".to_owned(),
                    kind: StageKind::Land,
                },
            ],
            policy: FlowPolicy::default_policy(),
        };
        reg_abort
            .start_at_with_hold(
                wt(4),
                two_stage,
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::PullRequest,
                401,
                Some(LandHold::After(LandAfter::Worktree {
                    worktree: wt(3),
                    label: FlowLabel::parse("worktree", "dep-wt").unwrap(),
                })),
            )
            .unwrap();
        reg_abort.handle(wt(4), FlowEvent::ViewOpened { view: view(40) }, 402);
        reg_abort.control(wt(3), FlowControl::Abort, 403).unwrap();
        reg_abort.handle(
            wt(4),
            FlowEvent::TerminalExited {
                view: view(40),
                exit: TerminalExit::Code(0),
                failure: None,
            },
            404,
        );
        reg_abort.handle(
            wt(4),
            FlowEvent::StagePostConditionsChecked(Ok(StageGatePass::Clean)),
            405,
        );
        let paused = reg_abort.summary(wt(4)).unwrap();
        assert_eq!(
            paused.status.pause_reason(),
            Some(PauseReason::LandAfterFailed)
        );
        assert!(
            paused
                .detail
                .as_deref()
                .is_some_and(|detail| detail.contains("dep-wt was aborted"))
        );
    }

    #[test]
    fn hold_rejects_no_land_stage_missing_non_landing_self_dependency_and_cycles() {
        let mut registry = FlowRegistry::default();
        let no_land = FlowSpec {
            effort_override: None,
            name: "review-only".to_owned(),
            stages: vec![StageSpec {
                effort: None,
                label: "review".to_owned(),
                kind: StageKind::ReviewSkill(ReviewSkills::single(
                    SkillName::parse("tigerstyle").unwrap(),
                )),
            }],
            policy: FlowPolicy::default_policy(),
        };
        assert!(
            registry
                .start_at_with_hold(
                    wt(1),
                    no_land.clone(),
                    FlowMode::Unattended,
                    FlowHarness::ClaudeCode,
                    FlowEntry::PullRequest,
                    500,
                    Some(LandHold::Manual { reason: None }),
                )
                .is_err()
        );
        assert!(
            registry
                .start_at_with_hold(
                    wt(1),
                    land_only_spec(),
                    FlowMode::Unattended,
                    FlowHarness::ClaudeCode,
                    FlowEntry::PullRequest,
                    501,
                    Some(LandHold::After(LandAfter::Worktree {
                        worktree: wt(1),
                        label: FlowLabel::parse("worktree", "self").unwrap(),
                    })),
                )
                .is_err()
        );
        assert!(
            registry
                .start_at_with_hold(
                    wt(1),
                    land_only_spec(),
                    FlowMode::Unattended,
                    FlowHarness::ClaudeCode,
                    FlowEntry::PullRequest,
                    502,
                    Some(LandHold::After(LandAfter::Worktree {
                        worktree: wt(2),
                        label: FlowLabel::parse("worktree", "missing").unwrap(),
                    })),
                )
                .is_err(),
            "start rejects --land-after targeting a worktree with no flow"
        );

        registry
            .start_at(
                wt(2),
                no_land,
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::PullRequest,
                503,
            )
            .unwrap();
        assert!(
            registry
                .start_at_with_hold(
                    wt(1),
                    land_only_spec(),
                    FlowMode::Unattended,
                    FlowHarness::ClaudeCode,
                    FlowEntry::PullRequest,
                    504,
                    Some(LandHold::After(LandAfter::Worktree {
                        worktree: wt(2),
                        label: FlowLabel::parse("worktree", "no-land").unwrap(),
                    })),
                )
                .is_err(),
            "start rejects --land-after targeting an active ship flow without a land stage"
        );
        registry.handle(wt(2), FlowEvent::ViewOpened { view: view(20) }, 505);
        registry.handle(
            wt(2),
            FlowEvent::TerminalExited {
                view: view(20),
                exit: TerminalExit::Code(0),
                failure: None,
            },
            506,
        );
        registry.handle(
            wt(2),
            FlowEvent::StagePostConditionsChecked(Ok(StageGatePass::Clean)),
            507,
        );
        assert_eq!(
            registry.get(wt(2)).unwrap().phase(),
            &FlowPhase::Done(FlowDone::PrOpen)
        );
        assert!(
            registry
                .start_at_with_hold(
                    wt(1),
                    land_only_spec(),
                    FlowMode::Unattended,
                    FlowHarness::ClaudeCode,
                    FlowEntry::PullRequest,
                    508,
                    Some(LandHold::After(LandAfter::Worktree {
                        worktree: wt(2),
                        label: FlowLabel::parse("worktree", "finished").unwrap(),
                    })),
                )
                .is_err(),
            "start rejects --land-after targeting a finished Done(PrOpen) flow"
        );

        let mut cyclic = FlowRegistry::default();
        cyclic
            .start_at_with_hold(
                wt(10),
                land_only_spec(),
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::PullRequest,
                509,
                Some(LandHold::Manual { reason: None }),
            )
            .unwrap();
        cyclic
            .start_at_with_hold(
                wt(11),
                land_only_spec(),
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::PullRequest,
                510,
                Some(LandHold::After(LandAfter::Worktree {
                    worktree: wt(10),
                    label: FlowLabel::parse("worktree", "ten").unwrap(),
                })),
            )
            .unwrap();
        let mut json_val: serde_json::Value = serde_json::to_value(&cyclic).unwrap();
        for entry in json_val["flows"].as_array_mut().unwrap() {
            if entry["worktree"] == 10 {
                entry["phase"] = serde_json::json!({
                    "HeldLand": {
                        "hold": {
                            "After": {
                                "Worktree": {
                                    "worktree": 11,
                                    "label": "eleven"
                                }
                            }
                        }
                    }
                });
            }
        }
        let err = serde_json::from_value::<FlowRegistry>(json_val).unwrap_err();
        assert!(err.to_string().contains("cyclic"), "{err}");
    }

    #[test]
    fn dismiss_notice_on_land_after_held_flow_emits_no_effects() {
        let dep_pr = pull_url(77);
        let mut registry = FlowRegistry::default();
        registry
            .start_at_with_hold(
                wt(1),
                land_only_spec(),
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::PullRequest,
                600,
                Some(LandHold::After(LandAfter::PullRequest { pr: dep_pr })),
            )
            .unwrap();
        let effects = registry
            .control(wt(1), FlowControl::DismissNotice, 601)
            .unwrap();
        assert_eq!(effects, []);
        assert!(
            registry
                .summary(wt(1))
                .unwrap()
                .status
                .is_notice_dismissed()
        );
    }

    #[test]
    fn land_after_auto_release_respects_flow_slots_and_admits_when_slot_frees() {
        let project = ProjectId::of(1).unwrap();
        let dep_pr = pull_url(88);
        let mut registry = FlowRegistry::default();
        registry.set_slots(FlowSlots::of(1, 1).unwrap());
        registry.place(BTreeMap::from([
            (wt(1), project),
            (wt(2), project),
            (wt(3), project),
        ]));

        registry
            .start_at_with_hold(
                wt(1),
                land_only_spec(),
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::PullRequest,
                700,
                Some(LandHold::After(LandAfter::PullRequest {
                    pr: dep_pr.clone(),
                })),
            )
            .unwrap();
        assert!(!registry.get(wt(1)).unwrap().holds_slot());

        registry
            .start_at(
                wt(2),
                land_only_spec(),
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::PullRequest,
                701,
            )
            .unwrap();
        assert!(registry.get(wt(2)).unwrap().holds_slot());

        let effects = registry.handle(
            wt(1),
            FlowEvent::LandAfterChecked {
                pr: dep_pr.clone(),
                state: PrState::Merged,
            },
            702,
        );
        assert_eq!(effects, [], "auto-release must not exceed machine_max");
        assert!(registry.get(wt(1)).unwrap().is_waiting_slot_after_hold());
        assert_eq!(registry.watched_land_after_pr(wt(1)), None);
        assert_eq!(registry.waiting_for_slot(), vec![wt(1)]);
        assert!(
            registry
                .summary(wt(1))
                .unwrap()
                .detail
                .as_deref()
                .is_some_and(|detail| detail.contains("waiting for a free slot"))
        );

        registry.control(wt(2), FlowControl::Abort, 703).unwrap();
        let admitted = registry.admit_at(704);
        assert!(
            admitted
                .iter()
                .any(|effect| matches!(effect, FlowEffect::PushIfAhead { worktree, .. } if *worktree == wt(1))),
            "{admitted:?}"
        );
        assert!(matches!(
            registry.get(wt(1)).unwrap().phase(),
            FlowPhase::Landing(LandState::Pushing { .. })
        ));
        assert!(registry.get(wt(1)).unwrap().holds_slot());
        assert_eq!(registry.waiting_for_slot(), Vec::<WorktreeId>::new());
    }

    #[test]
    fn land_after_worktree_merge_respects_flow_slots_across_multiple_waiters() {
        let project = ProjectId::of(1).unwrap();
        let mut registry = FlowRegistry::default();
        registry.set_slots(FlowSlots::of(1, 1).unwrap());
        registry.place(BTreeMap::from([
            (wt(1), project),
            (wt(2), project),
            (wt(3), project),
        ]));

        registry
            .start_at(
                wt(1),
                land_only_spec(),
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::PullRequest,
                800,
            )
            .unwrap();
        for id in [wt(2), wt(3)] {
            registry
                .start_at_with_hold(
                    id,
                    land_only_spec(),
                    FlowMode::Unattended,
                    FlowHarness::ClaudeCode,
                    FlowEntry::PullRequest,
                    801,
                    Some(LandHold::After(LandAfter::Worktree {
                        worktree: wt(1),
                        label: FlowLabel::parse("worktree", "dep").unwrap(),
                    })),
                )
                .unwrap();
        }
        registry.set_slots(FlowSlots::of(2, 2).unwrap());
        registry.admit_at(802);
        registry.set_slots(FlowSlots::of(1, 1).unwrap());
        assert!(registry.get(wt(2)).unwrap().is_held());
        assert!(registry.get(wt(3)).unwrap().is_held());

        registry.handle(
            wt(1),
            FlowEvent::PushFinished {
                result: Ok(pushed(oid('a'))),
                now_secs: 803,
            },
            803,
        );
        let mut clean = pr(
            'a',
            PrState::Open,
            Mergeable::Mergeable,
            MergeStateStatus::Clean,
            0,
            0,
            1,
        );
        clean.url = pull_url(90);
        registry.handle(
            wt(1),
            FlowEvent::PrSnapshot {
                snapshot: clean,
                now_secs: 804,
            },
            804,
        );
        let merged = registry.handle(
            wt(1),
            FlowEvent::MergeFinished {
                outcome: MergeOutcome::Merged,
                now_secs: 805,
            },
            805,
        );
        assert!(
            merged
                .iter()
                .any(|effect| matches!(effect, FlowEffect::PushIfAhead { worktree, .. } if *worktree == wt(2)))
        );
        assert!(
            !merged
                .iter()
                .any(|effect| matches!(effect, FlowEffect::PushIfAhead { worktree, .. } if *worktree == wt(3))),
            "second waiter must wait for a free slot instead of exceeding machine_max"
        );
        assert!(registry.get(wt(2)).unwrap().holds_slot());
        assert!(registry.get(wt(3)).unwrap().is_waiting_slot_after_hold());

        registry.control(wt(2), FlowControl::Abort, 806).unwrap();
        let next = registry.admit_at(807);
        assert!(
            next.iter()
                .any(|effect| matches!(effect, FlowEffect::PushIfAhead { worktree, .. } if *worktree == wt(3)))
        );
    }

    #[test]
    fn stale_land_after_pr_event_and_aborted_dep_restart_behave_cleanly() {
        let mut registry = FlowRegistry::default();
        let two_stage = FlowSpec {
            effort_override: None,
            name: FLOW_NAME_DEFAULT.to_owned(),
            stages: vec![
                StageSpec {
                    effort: None,
                    label: "review".to_owned(),
                    kind: StageKind::ReviewSkill(ReviewSkills::single(
                        SkillName::parse("tigerstyle").unwrap(),
                    )),
                },
                StageSpec {
                    effort: None,
                    label: "land".to_owned(),
                    kind: StageKind::Land,
                },
            ],
            policy: FlowPolicy::default_policy(),
        };
        registry
            .start_at(
                wt(1),
                land_only_spec(),
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::PullRequest,
                900,
            )
            .unwrap();
        registry
            .start_at_with_hold(
                wt(2),
                two_stage,
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::PullRequest,
                901,
                Some(LandHold::After(LandAfter::Worktree {
                    worktree: wt(1),
                    label: FlowLabel::parse("worktree", "dep").unwrap(),
                })),
            )
            .unwrap();
        registry.control(wt(1), FlowControl::Abort, 902).unwrap();
        assert_eq!(registry.get(wt(2)).unwrap().land_after_worktree(), None);
        registry
            .start_at_with_hold(
                wt(1),
                land_only_spec(),
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::PullRequest,
                903,
                Some(LandHold::After(LandAfter::Worktree {
                    worktree: wt(2),
                    label: FlowLabel::parse("worktree", "child").unwrap(),
                })),
            )
            .unwrap();

        let stale = registry.handle(
            wt(1),
            FlowEvent::LandAfterChecked {
                pr: pull_url(999),
                state: PrState::Closed,
            },
            904,
        );
        assert_eq!(
            stale,
            [],
            "stale PR event for a worktree dep with no matching PR is ignored"
        );
        assert!(registry.get(wt(1)).unwrap().is_held());
    }

    #[test]
    fn pending_land_hold_is_exposed_during_queued_running_and_paused_phases_and_cleared_in_held() {
        let mut registry = FlowRegistry::default();
        let two_stage = FlowSpec {
            effort_override: None,
            name: FLOW_NAME_DEFAULT.to_owned(),
            stages: vec![
                StageSpec {
                    effort: None,
                    label: "review".to_owned(),
                    kind: StageKind::ReviewSkill(ReviewSkills::single(
                        SkillName::parse("tigerstyle").unwrap(),
                    )),
                },
                StageSpec {
                    effort: None,
                    label: "land".to_owned(),
                    kind: StageKind::Land,
                },
            ],
            policy: FlowPolicy::default_policy(),
        };
        registry.place(BTreeMap::from([
            (wt(1), ProjectId::of(1).unwrap()),
            (wt(2), ProjectId::of(1).unwrap()),
        ]));
        registry.set_slots(FlowSlots::of(1, 1).unwrap());
        registry
            .start_at(
                wt(1),
                two_stage.clone(),
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::PullRequest,
                100,
            )
            .unwrap();
        registry
            .start_at_with_hold(
                wt(2),
                two_stage,
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::PullRequest,
                101,
                Some(LandHold::Manual {
                    reason: Some(HoldReason::parse("wait for QA").unwrap()),
                }),
            )
            .unwrap();

        let queued = registry.summary(wt(2)).unwrap();
        assert_eq!(queued.status, FlowStatus::Queued);
        assert_eq!(queued.pending_land_hold.as_deref(), Some("wait for QA"));

        registry.control(wt(1), FlowControl::Abort, 102).unwrap();
        registry.admit_at(102);
        let running = registry.summary(wt(2)).unwrap();
        assert_eq!(running.status, FlowStatus::Running);
        assert_eq!(running.pending_land_hold.as_deref(), Some("wait for QA"));

        registry.control(wt(2), FlowControl::Pause, 103).unwrap();
        let paused = registry.summary(wt(2)).unwrap();
        assert!(matches!(paused.status, FlowStatus::Paused { .. }));
        assert_eq!(paused.pending_land_hold.as_deref(), Some("wait for QA"));

        let effects = registry
            .set_land_hold(wt(2), Some(LandHold::Manual { reason: None }))
            .unwrap();
        assert_eq!(effects, LandHoldChange::Kept(Vec::new()));
        assert_eq!(
            registry
                .summary(wt(2))
                .unwrap()
                .pending_land_hold
                .as_deref(),
            Some("manual hold before land")
        );

        let effects = registry.set_land_hold(wt(2), None).unwrap();
        assert_eq!(effects, LandHoldChange::Kept(Vec::new()));
        assert_eq!(registry.summary(wt(2)).unwrap().pending_land_hold, None);
    }

    #[test]
    fn set_land_hold_updates_a_held_flow_leaves_its_release_to_advance_and_rejects_landing() {
        let mut registry = FlowRegistry::default();
        registry
            .start_at_with_hold(
                wt(1),
                land_only_spec(),
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                FlowEntry::PullRequest,
                200,
                Some(LandHold::Manual {
                    reason: Some(HoldReason::parse("wait for deploy").unwrap()),
                }),
            )
            .unwrap();

        let held = registry.summary(wt(1)).unwrap();
        assert!(matches!(held.status, FlowStatus::Held { .. }));
        assert_eq!(held.pending_land_hold, None);
        assert_eq!(held.detail.as_deref(), Some("wait for deploy"));

        let effects = registry
            .set_land_hold(
                wt(1),
                Some(LandHold::Manual {
                    reason: Some(HoldReason::parse("wait for sign-off").unwrap()),
                }),
            )
            .unwrap();
        assert_eq!(effects, LandHoldChange::Kept(Vec::new()));
        let updated = registry.summary(wt(1)).unwrap();
        assert!(matches!(updated.status, FlowStatus::Held { .. }));
        assert_eq!(updated.detail.as_deref(), Some("wait for sign-off"));

        let before = registry.clone();
        assert_eq!(
            registry.set_land_hold(wt(1), None),
            Ok(LandHoldChange::Releases)
        );
        assert_eq!(registry, before);
        assert!(held.land_hold_editable);
        assert_eq!(
            registry.set_land_hold(
                wt(1),
                Some(LandHold::After(LandAfter::PullRequest {
                    pr: PullPage::parse("https://github.com/acme/repo/pull/9").unwrap()
                })),
            ),
            Ok(LandHoldChange::Kept(vec![FlowEffect::CheckLandAfter {
                worktree: wt(1),
                pr: PullPage::parse("https://github.com/acme/repo/pull/9").unwrap(),
            }]))
        );
        registry.control(wt(1), FlowControl::Advance, 202).unwrap();
        let landing = registry.summary(wt(1)).unwrap();
        assert_eq!(landing.status, FlowStatus::Running);
        assert!(landing.landing);
        assert!(!landing.land_hold_editable);

        let rejected = registry.set_land_hold(wt(1), Some(LandHold::Manual { reason: None }));
        assert!(rejected.is_err());
        assert!(
            rejected
                .unwrap_err()
                .contains("landing has already started")
        );
    }
}

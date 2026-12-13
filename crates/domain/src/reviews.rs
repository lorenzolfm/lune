use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Write as _};
use std::hash::{Hash, Hasher};
use std::num::{NonZeroU32, NonZeroU64};
use std::path::{Component, Path, PathBuf};

use lune_protocol::git::GitOid;
use lune_protocol::github::{
    GitHubIssuePage, GitHubPullPage, ISSUE_PAGE_BYTES_MAX, IssueNumber, NameWithOwner,
};
use serde::{Deserialize, Serialize};

use crate::flows::{NAME_BYTES_MAX, STAGE_SKILLS_MAX, SkillName, default_skill_label};
use crate::review_watch::CycleStepReady;

pub const REVIEWS_DIR: &str = "reviews";

pub const AUDIT_FILE_PREFIX: &str = "audit-";

pub const AUDIT_FILE_SUFFIX: &str = ".md";

pub const FINDINGS_FILE: &str = "findings.md";

pub const CONTEXT_FILE: &str = "context.md";

pub const REVIEW_JSON_FILE: &str = "review.json";

pub const FINDINGS_INCOMING_FILE: &str = "findings.incoming.md";

pub const REVIEW_INCOMING_JSON_FILE: &str = "review.incoming.json";

pub const FIX_OUTCOMES_INCOMING_FILE: &str = "fix-outcomes.incoming.json";

pub const REVIEW_LOCK_FILE: &str = ".review.lock";

pub const REVIEW_JSON_BYTES_MAX: usize = 4 * 1024 * 1024;

pub const MARKDOWN_BYTES_MAX: usize = 4 * 1024 * 1024;

pub const FINDINGS_MAX: usize = 512;

pub const THREAD_REPLIES_MAX: usize = 256;

pub const THREAD_ID_BYTES_MAX: usize = 128;

pub const FINDING_ID_BYTES_MAX: usize = 64;

pub const FINDING_SKILL_BYTES_MAX: usize =
    STAGE_SKILLS_MAX * NAME_BYTES_MAX + (STAGE_SKILLS_MAX - 1) * 2;

const FINDING_SKILL_RAW_BYTES_MAX: usize = FINDING_SKILL_BYTES_MAX + STAGE_SKILLS_MAX * 4;

pub const FINDING_PATH_BYTES_MAX: usize = 1024;

pub const FINDING_SUMMARY_BYTES_MAX: usize = 1024;

pub const FINDING_BODY_BYTES_MAX: usize = 32 * 1024;

pub const PR_SUMMARY_BYTES_MAX: usize = 8 * 1024;

pub const POSTED_URL_BYTES_MAX: usize = 2048;

pub const REPORT_DIGEST_HEX_LEN: usize = 64;

pub const REPORT_TEXT_BYTES_TOTAL_MAX: usize = 768 * 1024;

const SUMMARY_LINES_MAX: usize = 2048;

const FINDING_ID_DEDUPE_ATTEMPTS_MAX: u32 = 1000;

const _: () = assert!(REVIEW_JSON_BYTES_MAX > 0);
const _: () = assert!(MARKDOWN_BYTES_MAX > 0);
const _: () = assert!(FINDINGS_MAX > 0);
const _: () = assert!(FINDINGS_MAX <= u32::MAX as usize);
const _: () = assert!(THREAD_REPLIES_MAX > 0);
const _: () = assert!(THREAD_REPLIES_MAX <= u32::MAX as usize);
const _: () = assert!(THREAD_ID_BYTES_MAX > 0);
const _: () = assert!(FINDING_ID_BYTES_MAX > 0);
const _: () = assert!(FINDING_SKILL_BYTES_MAX >= NAME_BYTES_MAX);
const _: () =
    assert!(AUDIT_FILE_PREFIX.len() + NAME_BYTES_MAX * 3 + AUDIT_FILE_SUFFIX.len() <= 255);
const _: () = assert!(FINDING_PATH_BYTES_MAX > 0);
const _: () = assert!(FINDING_SUMMARY_BYTES_MAX > 0);
const _: () = assert!(FINDING_BODY_BYTES_MAX > 0);
const _: () = assert!(PR_SUMMARY_BYTES_MAX > 0);
const _: () = assert!(POSTED_URL_BYTES_MAX > 0);
const _: () = assert!(ISSUE_PAGE_BYTES_MAX <= POSTED_URL_BYTES_MAX);
const _: () = assert!(REPORT_DIGEST_HEX_LEN == 64);
const _: () = assert!(REPORT_TEXT_BYTES_TOTAL_MAX > 0);
const _: () = assert!(REPORT_TEXT_BYTES_TOTAL_MAX * 4 <= REVIEW_JSON_BYTES_MAX);
const _: () = assert!(REPORT_TEXT_BYTES_TOTAL_MAX * 4 <= MARKDOWN_BYTES_MAX);
const _: () = assert!(SUMMARY_LINES_MAX > 0);
const _: () = assert!(FINDING_ID_DEDUPE_ATTEMPTS_MAX > 1);

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "ReviewArtifactOnDisk", into = "ReviewArtifactOnDisk")]
pub struct ReviewArtifact(SkillName);

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviewArtifactSkillOnDisk {
    skill: SkillName,
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum ReviewArtifactOnDisk {
    Skill(ReviewArtifactSkillOnDisk),
    Legacy(String),
}

impl TryFrom<ReviewArtifactOnDisk> for ReviewArtifact {
    type Error = String;

    fn try_from(raw: ReviewArtifactOnDisk) -> Result<ReviewArtifact, String> {
        match raw {
            ReviewArtifactOnDisk::Skill(ReviewArtifactSkillOnDisk { skill }) => {
                Ok(ReviewArtifact(skill))
            }
            ReviewArtifactOnDisk::Legacy(legacy) => match legacy.as_str() {
                "illegal-states" => Ok(ReviewArtifact(
                    SkillName::parse("make-illegal-states-unrepresentable")
                        .expect("built-in review skill name"),
                )),
                "thermo-nuclear" => Ok(ReviewArtifact(
                    SkillName::parse("thermo-nuclear-review").expect("built-in review skill name"),
                )),
                other => SkillName::parse(other).map(ReviewArtifact),
            },
        }
    }
}

impl From<ReviewArtifact> for ReviewArtifactOnDisk {
    fn from(artifact: ReviewArtifact) -> ReviewArtifactOnDisk {
        ReviewArtifactOnDisk::Skill(ReviewArtifactSkillOnDisk { skill: artifact.0 })
    }
}

impl ReviewArtifact {
    #[must_use]
    pub fn new(skill: SkillName) -> ReviewArtifact {
        ReviewArtifact(skill)
    }

    #[must_use]
    pub fn skill(&self) -> &SkillName {
        &self.0
    }

    #[must_use]
    pub fn skill_name(&self) -> &str {
        self.0.as_str()
    }

    #[must_use]
    pub fn stage_label(&self) -> &str {
        default_skill_label(self.0.as_str())
    }

    #[must_use]
    pub fn legacy_file_name(&self) -> Option<&'static str> {
        match self.0.as_str() {
            "make-illegal-states-unrepresentable" => Some("illegal-states.md"),
            "thermo-nuclear-review" => Some("thermo-nuclear.md"),
            _ => None,
        }
    }

    #[must_use]
    pub fn file_name(&self) -> String {
        let raw = self.0.as_str();
        let mut out =
            String::with_capacity(AUDIT_FILE_PREFIX.len() + raw.len() + AUDIT_FILE_SUFFIX.len());
        out.push_str(AUDIT_FILE_PREFIX);
        for &byte in raw.as_bytes() {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_') {
                out.push(char::from(byte));
            } else {
                write!(out, "%{byte:02x}").expect("writing to String is infallible");
            }
        }
        out.push_str(AUDIT_FILE_SUFFIX);
        assert!(out.starts_with(AUDIT_FILE_PREFIX));
        assert!(out.ends_with(AUDIT_FILE_SUFFIX));
        assert!(!out.contains('/') && !out.contains('\\'));
        assert!(out.len() <= 255);
        out
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReviewMode {
    #[default]
    OthersPr,
    OwnPr,
}

impl ReviewMode {
    #[must_use]
    pub const fn is_own_pr(self) -> bool {
        matches!(self, ReviewMode::OwnPr)
    }

    #[must_use]
    pub const fn is_others_pr(self) -> bool {
        matches!(self, ReviewMode::OthersPr)
    }

    #[must_use]
    pub const fn primary_tag(self) -> FindingTag {
        match self {
            ReviewMode::OthersPr => FindingTag::Comment,
            ReviewMode::OwnPr => FindingTag::Fix,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            ReviewMode::OthersPr => "others-pr",
            ReviewMode::OwnPr => "own-pr",
        }
    }
}

impl fmt::Display for ReviewMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FindingTag {
    Comment,
    Fix,
    FollowUp,
    Drop,
}

impl FindingTag {
    pub const ALL: [FindingTag; 4] = [
        FindingTag::Comment,
        FindingTag::Fix,
        FindingTag::FollowUp,
        FindingTag::Drop,
    ];

    #[must_use]
    pub const fn ordered_for(mode: ReviewMode) -> [FindingTag; 4] {
        match mode {
            ReviewMode::OthersPr => [
                FindingTag::Comment,
                FindingTag::Fix,
                FindingTag::FollowUp,
                FindingTag::Drop,
            ],
            ReviewMode::OwnPr => [
                FindingTag::Fix,
                FindingTag::Comment,
                FindingTag::FollowUp,
                FindingTag::Drop,
            ],
        }
    }

    #[must_use]
    pub const fn default_picked(self) -> bool {
        matches!(self, FindingTag::Comment | FindingTag::Fix)
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            FindingTag::Comment => "comment",
            FindingTag::Fix => "fix",
            FindingTag::FollowUp => "follow-up",
            FindingTag::Drop => "drop",
        }
    }

    #[must_use]
    pub const fn section_heading(self) -> &'static str {
        match self {
            FindingTag::Comment => "Comments",
            FindingTag::Fix => "Fixes",
            FindingTag::FollowUp => "Follow-ups",
            FindingTag::Drop => "Dropped",
        }
    }
}

impl fmt::Display for FindingTag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct FindingSkill(String);

impl FindingSkill {
    pub fn parse(raw: &str) -> Result<FindingSkill, String> {
        if raw.len() > FINDING_SKILL_RAW_BYTES_MAX {
            return Err(format!(
                "finding skill exceeds {FINDING_SKILL_RAW_BYTES_MAX} bytes"
            ));
        }
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("finding skill must not be empty".to_owned());
        }
        let mut items: Vec<SkillName> = Vec::new();
        for part in trimmed.split(',') {
            let piece = part.trim();
            let normalized = piece.strip_prefix('/').unwrap_or(piece);
            if items.len() >= STAGE_SKILLS_MAX {
                return Err(format!(
                    "finding skill lists more than {STAGE_SKILLS_MAX} skills"
                ));
            }
            let parsed = SkillName::parse(normalized)
                .map_err(|why| format!("finding skill {raw:?}: {why}"))?;
            if items.contains(&parsed) {
                return Err(format!(
                    "finding skill {raw:?} repeats skill {:?}",
                    parsed.as_str()
                ));
            }
            items.push(parsed);
        }
        assert_ne!(items.len(), 0);
        assert!(items.len() <= STAGE_SKILLS_MAX);
        let canonical = items
            .iter()
            .map(SkillName::as_str)
            .collect::<Vec<_>>()
            .join(", ");
        assert!(canonical.len() <= FINDING_SKILL_BYTES_MAX);
        Ok(FindingSkill(canonical))
    }

    #[must_use]
    pub fn from_skill(skill: &SkillName) -> FindingSkill {
        assert!(!skill.as_str().contains(','));
        FindingSkill(skill.as_str().to_owned())
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for FindingSkill {
    type Error = String;

    fn try_from(raw: String) -> Result<FindingSkill, String> {
        FindingSkill::parse(&raw)
    }
}

impl From<FindingSkill> for String {
    fn from(skill: FindingSkill) -> String {
        skill.0
    }
}

impl fmt::Display for FindingSkill {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum DiffSide {
    Right,
    Left,
}

impl DiffSide {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            DiffSide::Right => "RIGHT",
            DiffSide::Left => "LEFT",
        }
    }
}

impl fmt::Display for DiffSide {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct FindingId(String);

impl FindingId {
    pub fn parse(raw: &str) -> Result<FindingId, String> {
        if raw.len() > FINDING_ID_BYTES_MAX {
            return Err(format!("finding id exceeds {FINDING_ID_BYTES_MAX} bytes"));
        }
        if raw.trim().is_empty() {
            return Err("finding id must not be empty".to_owned());
        }
        if raw.trim() != raw {
            return Err("finding id must not start or end with whitespace".to_owned());
        }
        if raw.chars().any(char::is_control) {
            return Err("finding id must not contain control characters".to_owned());
        }
        assert_ne!(raw, "");
        assert!(raw.len() <= FINDING_ID_BYTES_MAX);
        Ok(FindingId(raw.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for FindingId {
    type Error = String;

    fn try_from(raw: String) -> Result<FindingId, String> {
        FindingId::parse(&raw)
    }
}

impl From<FindingId> for String {
    fn from(id: FindingId) -> String {
        id.0
    }
}

impl fmt::Display for FindingId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ReviewPath(String);

impl ReviewPath {
    pub fn parse(raw: &str) -> Result<ReviewPath, String> {
        if raw.len() > FINDING_PATH_BYTES_MAX {
            return Err(format!(
                "finding path exceeds {FINDING_PATH_BYTES_MAX} bytes"
            ));
        }
        if raw.trim().is_empty() {
            return Err("finding path must not be empty".to_owned());
        }
        if raw.trim() != raw {
            return Err("finding path must not start or end with whitespace".to_owned());
        }
        if raw.chars().any(char::is_control) {
            return Err("finding path must not contain control characters".to_owned());
        }
        if raw.starts_with('/') || raw.contains('\\') {
            return Err(format!(
                "finding path {raw:?} must be a relative POSIX path"
            ));
        }
        for segment in raw.split('/') {
            if segment.is_empty() || segment == "." || segment == ".." {
                return Err(format!(
                    "finding path {raw:?} contains an invalid path segment"
                ));
            }
        }
        assert_ne!(raw, "");
        assert!(raw.len() <= FINDING_PATH_BYTES_MAX);
        Ok(ReviewPath(raw.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for ReviewPath {
    type Error = String;

    fn try_from(raw: String) -> Result<ReviewPath, String> {
        ReviewPath::parse(&raw)
    }
}

impl From<ReviewPath> for String {
    fn from(path: ReviewPath) -> String {
        path.0
    }
}

impl fmt::Display for ReviewPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct LineRange {
    start: Option<NonZeroU32>,
    end: NonZeroU32,
}

impl LineRange {
    #[must_use]
    pub const fn single(line: NonZeroU32) -> LineRange {
        LineRange {
            start: None,
            end: line,
        }
    }

    pub fn span(start: NonZeroU32, end: NonZeroU32) -> Result<LineRange, String> {
        if start >= end {
            return Err(format!(
                "start_line ({start}) must be less than line ({end})"
            ));
        }
        Ok(LineRange {
            start: Some(start),
            end,
        })
    }

    pub fn of(start: Option<NonZeroU32>, end: NonZeroU32) -> Result<LineRange, String> {
        match start {
            Some(start) => LineRange::span(start, end),
            None => Ok(LineRange::single(end)),
        }
    }

    #[must_use]
    pub const fn line(self) -> NonZeroU32 {
        self.end
    }

    #[must_use]
    pub const fn start_line(self) -> Option<NonZeroU32> {
        self.start
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LineSpan {
    Single(NonZeroU32),
    Multi { start: NonZeroU32, end: NonZeroU32 },
}

impl LineSpan {
    pub fn of(line: NonZeroU32, start_line: Option<NonZeroU32>) -> Result<LineSpan, String> {
        match start_line {
            None => Ok(LineSpan::Single(line)),
            Some(start) => {
                if start >= line {
                    return Err(format!(
                        "start_line ({start}) must be less than line ({line})"
                    ));
                }
                Ok(LineSpan::Multi { start, end: line })
            }
        }
    }

    #[must_use]
    pub const fn from_range(range: LineRange) -> LineSpan {
        match range.start_line() {
            None => LineSpan::Single(range.line()),
            Some(start) => LineSpan::Multi {
                start,
                end: range.line(),
            },
        }
    }

    #[must_use]
    pub const fn line(self) -> NonZeroU32 {
        match self {
            LineSpan::Single(line) => line,
            LineSpan::Multi { end, .. } => end,
        }
    }

    #[must_use]
    pub const fn start_line(self) -> Option<NonZeroU32> {
        match self {
            LineSpan::Single(_) => None,
            LineSpan::Multi { start, .. } => Some(start),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct FindingSummary(String);

impl FindingSummary {
    pub fn parse(raw: &str) -> Result<FindingSummary, String> {
        if raw.len() > FINDING_SUMMARY_BYTES_MAX {
            return Err(format!("summary exceeds {FINDING_SUMMARY_BYTES_MAX} bytes"));
        }
        if raw.trim().is_empty() {
            return Err("summary must not be empty".to_owned());
        }
        if raw.chars().any(char::is_control) {
            return Err("summary must not contain control characters".to_owned());
        }
        Ok(FindingSummary(raw.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for FindingSummary {
    type Error = String;

    fn try_from(raw: String) -> Result<FindingSummary, String> {
        FindingSummary::parse(&raw)
    }
}

impl From<FindingSummary> for String {
    fn from(summary: FindingSummary) -> String {
        summary.0
    }
}

impl fmt::Display for FindingSummary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

fn has_disallowed_multiline_control(raw: &str) -> bool {
    raw.chars()
        .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\t' | '\r'))
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct FindingBody(String);

impl FindingBody {
    pub fn parse(raw: &str) -> Result<FindingBody, String> {
        if raw.len() > FINDING_BODY_BYTES_MAX {
            return Err(format!("body exceeds {FINDING_BODY_BYTES_MAX} bytes"));
        }
        if raw.trim().is_empty() {
            return Err("body must not be empty".to_owned());
        }
        if has_disallowed_multiline_control(raw) {
            return Err("body must not contain control characters".to_owned());
        }
        Ok(FindingBody(raw.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for FindingBody {
    type Error = String;

    fn try_from(raw: String) -> Result<FindingBody, String> {
        FindingBody::parse(&raw)
    }
}

impl From<FindingBody> for String {
    fn from(body: FindingBody) -> String {
        body.0
    }
}

impl fmt::Display for FindingBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ReviewLink(String);

impl ReviewLink {
    pub fn parse(raw: &str) -> Result<ReviewLink, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("review URL must not be empty".to_owned());
        }
        if trimmed.len() > POSTED_URL_BYTES_MAX {
            return Err(format!("review URL exceeds {POSTED_URL_BYTES_MAX} bytes"));
        }
        if trimmed
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '(' | ')' | '[' | ']'))
        {
            return Err(format!(
                "review URL {trimmed:?} contains invalid characters"
            ));
        }
        let (before_hash, fragment) = match trimmed.split_once('#') {
            Some((base, frag)) => (base, Some(frag)),
            None => (trimmed, None),
        };
        if let Some(frag) = fragment
            && frag.is_empty()
        {
            return Err(format!(
                "review URL {trimmed:?} is not a valid GitHub pull URL"
            ));
        }
        let page = GitHubPullPage::parse(before_hash)
            .map_err(|_| format!("review URL {trimmed:?} is not a valid GitHub pull URL"))?;
        let canonical = match fragment {
            Some(frag) => format!("{}#{frag}", page.url()),
            None => page.url().to_owned(),
        };
        if canonical.len() > POSTED_URL_BYTES_MAX {
            return Err(format!("review URL exceeds {POSTED_URL_BYTES_MAX} bytes"));
        }
        Ok(ReviewLink(canonical))
    }

    pub fn parse_for_pull(raw: &str, page: &GitHubPullPage) -> Result<ReviewLink, String> {
        let link = ReviewLink::parse(raw)?;
        if !link.belongs_to(page) {
            return Err(format!(
                "review URL {:?} does not belong to {}",
                link.url(),
                page.url()
            ));
        }
        Ok(link)
    }

    #[must_use]
    pub fn belongs_to(&self, page: &GitHubPullPage) -> bool {
        let before_hash = self.0.split('#').next().unwrap_or("");
        GitHubPullPage::parse(before_hash).is_ok_and(|link_page| link_page == *page)
    }

    #[must_use]
    pub fn url(&self) -> &str {
        &self.0
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for ReviewLink {
    type Error = String;

    fn try_from(raw: String) -> Result<ReviewLink, String> {
        ReviewLink::parse(&raw)
    }
}

impl From<ReviewLink> for String {
    fn from(link: ReviewLink) -> String {
        link.0
    }
}

impl fmt::Display for ReviewLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct IssueLink(GitHubIssuePage);

impl IssueLink {
    #[must_use]
    pub fn on_github(repository: NameWithOwner, number: IssueNumber) -> IssueLink {
        let page = GitHubIssuePage::on_github(repository, number);
        assert!(page.is_on_github());
        assert!(page.url().len() <= POSTED_URL_BYTES_MAX);
        IssueLink(page)
    }

    pub fn parse(raw: &str) -> Result<IssueLink, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("issue URL must not be empty".to_owned());
        }
        if trimmed.len() > POSTED_URL_BYTES_MAX {
            return Err(format!("issue URL exceeds {POSTED_URL_BYTES_MAX} bytes"));
        }
        if trimmed
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '(' | ')' | '[' | ']'))
        {
            return Err(format!("issue URL {trimmed:?} contains invalid characters"));
        }
        let page = GitHubIssuePage::parse(trimmed)
            .map_err(|_| format!("issue URL {trimmed:?} is not a valid GitHub issue URL"))?;
        if !page.is_on_github() {
            return Err(format!("issue URL {trimmed:?} must be on github.com"));
        }
        Ok(IssueLink::on_github(
            page.repository().clone(),
            page.number(),
        ))
    }

    #[must_use]
    pub fn url(&self) -> &str {
        self.0.url()
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        self.0.url()
    }

    #[must_use]
    pub const fn issue_number(&self) -> IssueNumber {
        self.0.number()
    }

    #[must_use]
    pub fn repository(&self) -> &NameWithOwner {
        self.0.repository()
    }

    #[must_use]
    pub fn belongs_to_repository(&self, repository: &NameWithOwner) -> bool {
        self.0.repository() == repository
    }
}

impl Hash for IssueLink {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.repository().hash(state);
        self.0.number().hash(state);
    }
}

impl TryFrom<String> for IssueLink {
    type Error = String;

    fn try_from(raw: String) -> Result<IssueLink, String> {
        IssueLink::parse(&raw)
    }
}

impl From<IssueLink> for String {
    fn from(link: IssueLink) -> String {
        link.0.url().to_owned()
    }
}

impl fmt::Display for IssueLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0.url())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ReportDigest(String);

impl ReportDigest {
    pub fn parse(raw: &str) -> Result<ReportDigest, String> {
        let hex = raw
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
        if raw.len() != REPORT_DIGEST_HEX_LEN || !hex {
            return Err(format!("{raw:?} is not a valid review report digest"));
        }
        Ok(ReportDigest(raw.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for ReportDigest {
    type Error = String;

    fn try_from(raw: String) -> Result<ReportDigest, String> {
        ReportDigest::parse(&raw)
    }
}

impl From<ReportDigest> for String {
    fn from(digest: ReportDigest) -> String {
        digest.0
    }
}

impl fmt::Display for ReportDigest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ReportSummary(String);

impl ReportSummary {
    pub fn parse(raw: &str) -> Result<ReportSummary, String> {
        if raw.len() > PR_SUMMARY_BYTES_MAX {
            return Err(format!(
                "review summary exceeds {PR_SUMMARY_BYTES_MAX} bytes"
            ));
        }
        if raw.trim().is_empty() {
            return Err("review summary must not be empty when present".to_owned());
        }
        if has_disallowed_multiline_control(raw) {
            return Err("review summary must not contain control characters".to_owned());
        }
        Ok(ReportSummary(raw.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for ReportSummary {
    type Error = String;

    fn try_from(raw: String) -> Result<ReportSummary, String> {
        ReportSummary::parse(&raw)
    }
}

impl From<ReportSummary> for String {
    fn from(summary: ReportSummary) -> String {
        summary.0
    }
}

impl fmt::Display for ReportSummary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FixOutcome {
    Fixed { sha: GitOid },
    NotFixed { reason: FindingSummary },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FindingState {
    Pending {
        picked: bool,
    },
    Posted {
        url: ReviewLink,
    },
    Fixed {
        sha: GitOid,
    },
    NotFixed {
        reason: FindingSummary,
        picked: bool,
    },
    Filed {
        url: IssueLink,
    },
}

impl FindingState {
    #[must_use]
    pub const fn is_picked(&self) -> bool {
        match self {
            FindingState::Pending { picked } | FindingState::NotFixed { picked, .. } => *picked,
            FindingState::Posted { .. }
            | FindingState::Fixed { .. }
            | FindingState::Filed { .. } => false,
        }
    }

    #[must_use]
    pub const fn is_posted(&self) -> bool {
        matches!(self, FindingState::Posted { .. })
    }

    #[must_use]
    pub const fn is_fixed(&self) -> bool {
        matches!(self, FindingState::Fixed { .. })
    }

    #[must_use]
    pub const fn is_filed(&self) -> bool {
        matches!(self, FindingState::Filed { .. })
    }

    #[must_use]
    pub const fn is_terminal(&self) -> bool {
        matches!(
            self,
            FindingState::Posted { .. } | FindingState::Fixed { .. } | FindingState::Filed { .. }
        )
    }

    #[must_use]
    pub fn posted_url(&self) -> Option<&ReviewLink> {
        match self {
            FindingState::Posted { url } => Some(url),
            FindingState::Pending { .. }
            | FindingState::Fixed { .. }
            | FindingState::NotFixed { .. }
            | FindingState::Filed { .. } => None,
        }
    }

    #[must_use]
    pub fn fixed_sha(&self) -> Option<&GitOid> {
        match self {
            FindingState::Fixed { sha } => Some(sha),
            FindingState::Pending { .. }
            | FindingState::Posted { .. }
            | FindingState::NotFixed { .. }
            | FindingState::Filed { .. } => None,
        }
    }

    #[must_use]
    pub fn not_fixed_reason(&self) -> Option<&FindingSummary> {
        match self {
            FindingState::NotFixed { reason, .. } => Some(reason),
            FindingState::Pending { .. }
            | FindingState::Posted { .. }
            | FindingState::Fixed { .. }
            | FindingState::Filed { .. } => None,
        }
    }

    #[must_use]
    pub fn issue_url(&self) -> Option<&IssueLink> {
        match self {
            FindingState::Filed { url } => Some(url),
            FindingState::Pending { .. }
            | FindingState::Posted { .. }
            | FindingState::Fixed { .. }
            | FindingState::NotFixed { .. } => None,
        }
    }

    #[must_use]
    pub const fn has_fix_outcome(&self) -> bool {
        matches!(
            self,
            FindingState::Fixed { .. } | FindingState::NotFixed { .. }
        )
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviewFindingOnDisk {
    id: FindingId,
    tag: FindingTag,
    skill: FindingSkill,
    path: ReviewPath,
    line: NonZeroU32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    start_line: Option<NonZeroU32>,
    side: DiffSide,
    summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    body: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    picked: Option<bool>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    skipped: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    edited: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    posted_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "git_oid_opt")]
    fixed_sha: Option<GitOid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    not_fixed_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    issue_url: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "ReviewFindingOnDisk", into = "ReviewFindingOnDisk")]
pub struct ReviewFinding {
    id: FindingId,
    tag: FindingTag,
    skill: FindingSkill,
    path: ReviewPath,
    lines: LineRange,
    side: DiffSide,
    summary: FindingSummary,
    body: Option<FindingBody>,
    edited: bool,
    state: FindingState,
}

impl TryFrom<ReviewFindingOnDisk> for ReviewFinding {
    type Error = String;

    fn try_from(raw: ReviewFindingOnDisk) -> Result<ReviewFinding, String> {
        let id = raw.id;
        let lines = LineRange::of(raw.start_line, raw.line)
            .map_err(|why| format!("finding {id}: {why}"))?;
        let summary =
            FindingSummary::parse(&raw.summary).map_err(|why| format!("finding {id}: {why}"))?;
        let body = match raw.body {
            Some(text) => {
                Some(FindingBody::parse(&text).map_err(|why| format!("finding {id}: {why}"))?)
            }
            None => None,
        };
        let posted_url = match raw.posted_url {
            Some(url) => {
                Some(ReviewLink::parse(&url).map_err(|why| format!("finding {id}: {why}"))?)
            }
            None => None,
        };
        let not_fixed_reason = match raw.not_fixed_reason {
            Some(reason) => {
                Some(FindingSummary::parse(&reason).map_err(|why| format!("finding {id}: {why}"))?)
            }
            None => None,
        };
        let issue_url = match raw.issue_url {
            Some(url) => {
                Some(IssueLink::parse(&url).map_err(|why| format!("finding {id}: {why}"))?)
            }
            None => None,
        };
        if raw.tag == FindingTag::Comment && body.is_none() {
            return Err(format!(
                "finding {id}: comment finding must include a non-empty draft body"
            ));
        }
        if raw.picked == Some(true) && raw.skipped {
            return Err(format!(
                "finding {id}: finding cannot be both picked and skipped"
            ));
        }
        let outcome_count = usize::from(posted_url.is_some())
            + usize::from(raw.fixed_sha.is_some())
            + usize::from(not_fixed_reason.is_some())
            + usize::from(issue_url.is_some());
        if outcome_count > 1 {
            return Err(format!(
                "finding {id}: finding cannot carry multiple outcomes"
            ));
        }
        let state = if let Some(url) = posted_url {
            if body.is_none() {
                return Err(format!(
                    "finding {id}: posted finding must include a non-empty draft body"
                ));
            }
            if raw.skipped || raw.picked == Some(true) {
                return Err(format!(
                    "finding {id}: posted comment cannot also be marked skipped or picked"
                ));
            }
            FindingState::Posted { url }
        } else if let Some(sha) = raw.fixed_sha {
            if raw.skipped || raw.picked == Some(true) {
                return Err(format!(
                    "finding {id}: fixed finding cannot also be marked picked or skipped"
                ));
            }
            FindingState::Fixed { sha }
        } else if let Some(url) = issue_url {
            if raw.tag != FindingTag::FollowUp {
                return Err(format!(
                    "finding {id}: only follow-up findings can carry an issue_url"
                ));
            }
            if raw.skipped || raw.picked == Some(true) {
                return Err(format!(
                    "finding {id}: filed finding cannot also be marked picked or skipped"
                ));
            }
            FindingState::Filed { url }
        } else if let Some(reason) = not_fixed_reason {
            let picked = raw.picked.unwrap_or_default();
            FindingState::NotFixed { reason, picked }
        } else {
            let picked = match raw.picked {
                Some(value) => value,
                None if raw.skipped => false,
                None => raw.tag.default_picked(),
            };
            FindingState::Pending { picked }
        };
        Ok(ReviewFinding {
            id,
            tag: raw.tag,
            skill: raw.skill,
            path: raw.path,
            lines,
            side: raw.side,
            summary,
            body,
            edited: raw.edited,
            state,
        })
    }
}

impl From<ReviewFinding> for ReviewFindingOnDisk {
    fn from(finding: ReviewFinding) -> ReviewFindingOnDisk {
        let (picked, posted_url, fixed_sha, not_fixed_reason, issue_url) = match finding.state {
            FindingState::Pending { picked } => (Some(picked), None, None, None, None),
            FindingState::Posted { url } => (None, Some(url.0), None, None, None),
            FindingState::Fixed { sha } => (None, None, Some(sha), None, None),
            FindingState::NotFixed { reason, picked } => {
                (Some(picked), None, None, Some(reason.0), None)
            }
            FindingState::Filed { url } => (None, None, None, None, Some(url.url().to_owned())),
        };
        ReviewFindingOnDisk {
            id: finding.id,
            tag: finding.tag,
            skill: finding.skill,
            path: finding.path,
            line: finding.lines.line(),
            start_line: finding.lines.start_line(),
            side: finding.side,
            summary: finding.summary.0,
            body: finding.body.map(|b| b.0),
            picked,
            skipped: false,
            edited: finding.edited,
            posted_url,
            fixed_sha,
            not_fixed_reason,
            issue_url,
        }
    }
}

impl ReviewFinding {
    pub fn new(
        id: FindingId,
        tag: FindingTag,
        skill: FindingSkill,
        path: ReviewPath,
        lines: LineRange,
        side: DiffSide,
        summary: FindingSummary,
        body: Option<FindingBody>,
        edited: bool,
        state: FindingState,
    ) -> Result<ReviewFinding, String> {
        if tag == FindingTag::Comment && body.is_none() {
            return Err(format!(
                "finding {id}: comment finding must include a non-empty draft body"
            ));
        }
        if state.is_posted() && body.is_none() {
            return Err(format!(
                "finding {id}: posted finding must include a non-empty draft body"
            ));
        }
        if state.is_filed() && tag != FindingTag::FollowUp {
            return Err(format!(
                "finding {id}: only follow-up findings can be marked filed"
            ));
        }
        Ok(ReviewFinding {
            id,
            tag,
            skill,
            path,
            lines,
            side,
            summary,
            body,
            edited,
            state,
        })
    }

    #[must_use]
    pub fn id(&self) -> &FindingId {
        &self.id
    }

    #[must_use]
    pub const fn tag(&self) -> FindingTag {
        self.tag
    }

    #[must_use]
    pub fn skill(&self) -> &FindingSkill {
        &self.skill
    }

    #[must_use]
    pub fn path(&self) -> &ReviewPath {
        &self.path
    }

    #[must_use]
    pub const fn lines(&self) -> LineRange {
        self.lines
    }

    #[must_use]
    pub const fn span(&self) -> LineSpan {
        LineSpan::from_range(self.lines)
    }

    #[must_use]
    pub const fn line(&self) -> NonZeroU32 {
        self.lines.line()
    }

    #[must_use]
    pub const fn start_line(&self) -> Option<NonZeroU32> {
        self.lines.start_line()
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
    pub fn state(&self) -> &FindingState {
        &self.state
    }

    #[must_use]
    pub fn body(&self) -> Option<&FindingBody> {
        self.body.as_ref()
    }

    #[must_use]
    pub fn comment_body(&self) -> Option<&FindingBody> {
        self.body.as_ref()
    }

    #[must_use]
    pub fn body_str(&self) -> Option<&str> {
        self.body.as_ref().map(FindingBody::as_str)
    }

    #[must_use]
    pub const fn is_edited(&self) -> bool {
        self.edited
    }

    #[must_use]
    pub const fn is_picked(&self) -> bool {
        self.state.is_picked()
    }

    #[must_use]
    pub const fn is_skipped(&self) -> bool {
        matches!(self.state, FindingState::Pending { picked: false }) && self.tag.default_picked()
    }

    #[must_use]
    pub fn posted_url(&self) -> Option<&ReviewLink> {
        self.state.posted_url()
    }

    #[must_use]
    pub fn fixed_sha(&self) -> Option<&GitOid> {
        self.state.fixed_sha()
    }

    #[must_use]
    pub fn not_fixed_reason(&self) -> Option<&FindingSummary> {
        self.state.not_fixed_reason()
    }

    #[must_use]
    pub fn issue_url(&self) -> Option<&IssueLink> {
        self.state.issue_url()
    }

    #[must_use]
    pub const fn is_posted(&self) -> bool {
        self.state.is_posted()
    }

    #[must_use]
    pub const fn is_fixed(&self) -> bool {
        self.state.is_fixed()
    }

    #[must_use]
    pub const fn is_filed(&self) -> bool {
        self.state.is_filed()
    }

    #[must_use]
    pub const fn is_terminal(&self) -> bool {
        self.state.is_terminal()
    }

    #[must_use]
    pub const fn is_user_curated(&self) -> bool {
        self.edited
            || self.state.is_posted()
            || self.state.is_filed()
            || self.state.has_fix_outcome()
            || self.state.is_picked() != self.tag.default_picked()
    }

    #[must_use]
    pub fn is_postable(&self) -> bool {
        matches!(self.state, FindingState::Pending { picked: true }) && self.body.is_some()
    }

    #[must_use]
    pub const fn is_fixable(&self) -> bool {
        self.state.is_picked()
    }

    #[must_use]
    pub fn needs_draft_to_pick(&self, mode: ReviewMode) -> bool {
        if mode != ReviewMode::OthersPr || self.is_picked() || self.is_terminal() {
            return false;
        }
        self.body.is_none() || (self.tag != FindingTag::Comment && !self.edited)
    }

    #[must_use]
    pub fn location_label(&self) -> String {
        match self.lines.start_line() {
            Some(start) => format!("{}:{start}-{}", self.path, self.lines.line()),
            None => format!("{}:{}", self.path, self.lines.line()),
        }
    }

    pub fn set_draft(&mut self, draft: &str, mode: ReviewMode) -> Result<(), String> {
        if self.is_posted() {
            return Err(format!(
                "finding {}: already posted to GitHub and cannot be edited",
                self.id
            ));
        }
        if self.is_fixed() {
            return Err(format!(
                "finding {}: already fixed and cannot be edited",
                self.id
            ));
        }
        if self.is_filed() {
            return Err(format!(
                "finding {}: already filed as an issue and cannot be edited",
                self.id
            ));
        }
        let requires_non_empty =
            self.tag == FindingTag::Comment || (mode == ReviewMode::OthersPr && self.is_picked());
        if requires_non_empty {
            self.body = Some(FindingBody::parse(draft).map_err(|why| {
                if draft.trim().is_empty() {
                    format!(
                        "finding {}: comment finding must include a non-empty draft body",
                        self.id
                    )
                } else {
                    format!("finding {}: {why}", self.id)
                }
            })?);
        } else {
            self.body = parse_optional_draft(&self.id, draft)?;
        }
        self.edited = true;
        assert!(self.is_edited());
        Ok(())
    }

    pub fn set_picked(&mut self, next_picked: bool, mode: ReviewMode) -> Result<(), String> {
        match &mut self.state {
            FindingState::Posted { .. } => Err(format!(
                "finding {}: already posted to GitHub and cannot change picked state",
                self.id
            )),
            FindingState::Fixed { .. } => Err(format!(
                "finding {}: already fixed and cannot change picked state",
                self.id
            )),
            FindingState::Filed { .. } => Err(format!(
                "finding {}: already filed as an issue and cannot change picked state",
                self.id
            )),
            FindingState::Pending { picked } | FindingState::NotFixed { picked, .. } => {
                if next_picked && mode == ReviewMode::OthersPr && self.body.is_none() {
                    return Err(format!(
                        "finding {}: must include a non-empty draft comment before picking",
                        self.id
                    ));
                }
                *picked = next_picked;
                Ok(())
            }
        }
    }

    pub fn pick_with_draft(&mut self, draft: &str) -> Result<(), String> {
        match &mut self.state {
            FindingState::Posted { .. } => Err(format!(
                "finding {}: already posted to GitHub and cannot be edited",
                self.id
            )),
            FindingState::Fixed { .. } => Err(format!(
                "finding {}: already fixed and cannot be edited",
                self.id
            )),
            FindingState::Filed { .. } => Err(format!(
                "finding {}: already filed as an issue and cannot be edited",
                self.id
            )),
            FindingState::Pending { picked } | FindingState::NotFixed { picked, .. } => {
                let parsed = FindingBody::parse(draft).map_err(|why| {
                    if draft.trim().is_empty() {
                        format!(
                            "finding {}: comment finding must include a non-empty draft body",
                            self.id
                        )
                    } else {
                        format!("finding {}: {why}", self.id)
                    }
                })?;
                self.body = Some(parsed);
                self.edited = true;
                *picked = true;
                Ok(())
            }
        }
    }

    pub fn toggle_picked(&mut self, mode: ReviewMode) -> Result<bool, String> {
        let next = !self.is_picked();
        self.set_picked(next, mode)?;
        Ok(next)
    }

    fn apply_fix_outcome(&mut self, outcome: FixOutcome) -> Result<(), String> {
        match &self.state {
            FindingState::Posted { .. } => {
                return Err(format!(
                    "finding {}: already posted and cannot record a fix outcome",
                    self.id
                ));
            }
            FindingState::Fixed { .. } => {
                return Err(format!(
                    "finding {}: already fixed and cannot overwrite fix outcome",
                    self.id
                ));
            }
            FindingState::Filed { .. } => {
                return Err(format!(
                    "finding {}: already filed as an issue and cannot record a fix outcome",
                    self.id
                ));
            }
            FindingState::Pending { .. } | FindingState::NotFixed { .. } => {}
        }
        self.state = match outcome {
            FixOutcome::Fixed { sha } => FindingState::Fixed { sha },
            FixOutcome::NotFixed { reason } => FindingState::NotFixed {
                reason,
                picked: false,
            },
        };
        Ok(())
    }

    fn mark_posted(&mut self, link: ReviewLink) -> Result<(), String> {
        if self.body.is_none() {
            return Err(format!(
                "finding {} has no comment body and cannot be marked posted",
                self.id
            ));
        }
        match &self.state {
            FindingState::Pending { picked: true } => {
                self.state = FindingState::Posted { url: link };
                Ok(())
            }
            FindingState::Pending { picked: false } => Err(format!(
                "finding {} is not picked and cannot be marked posted",
                self.id
            )),
            FindingState::Posted { .. } => {
                Err(format!("finding {} is already marked posted", self.id))
            }
            FindingState::Fixed { .. } | FindingState::NotFixed { .. } => Err(format!(
                "finding {} has a fix outcome and cannot be marked posted",
                self.id
            )),
            FindingState::Filed { .. } => Err(format!(
                "finding {} is already filed as an issue and cannot be marked posted",
                self.id
            )),
        }
    }

    fn mark_filed(&mut self, link: IssueLink) -> Result<(), String> {
        if self.tag != FindingTag::FollowUp {
            return Err(format!(
                "finding {} is tagged {} and cannot be marked filed",
                self.id, self.tag
            ));
        }
        match &self.state {
            FindingState::Filed { url } => Err(format!(
                "finding {} is already filed as {}",
                self.id,
                url.url()
            )),
            FindingState::Posted { .. } => Err(format!(
                "finding {} is already posted to GitHub and cannot be marked filed",
                self.id
            )),
            FindingState::Fixed { .. } => Err(format!(
                "finding {} is already fixed and cannot be marked filed",
                self.id
            )),
            FindingState::Pending { .. } | FindingState::NotFixed { .. } => {
                self.state = FindingState::Filed { url: link };
                assert!(self.is_filed());
                assert!(!self.is_picked());
                assert_eq!(self.tag, FindingTag::FollowUp);
                Ok(())
            }
        }
    }

    fn text_bytes(&self) -> usize {
        self.id
            .as_str()
            .len()
            .saturating_add(self.skill.as_str().len())
            .saturating_add(self.path.as_str().len())
            .saturating_add(self.summary.as_str().len())
            .saturating_add(self.body_str().map_or(0, str::len))
            .saturating_add(self.posted_url().map_or(0, |url| url.as_str().len()))
            .saturating_add(self.fixed_sha().map_or(0, |sha| sha.as_str().len()))
            .saturating_add(
                self.not_fixed_reason()
                    .map_or(0, |reason| reason.as_str().len()),
            )
            .saturating_add(self.issue_url().map_or(0, |url| url.as_str().len()))
    }
}

fn parse_optional_draft(id: &FindingId, raw: &str) -> Result<Option<FindingBody>, String> {
    if raw.len() > FINDING_BODY_BYTES_MAX {
        return Err(format!(
            "finding {id}: body exceeds {FINDING_BODY_BYTES_MAX} bytes"
        ));
    }
    if has_disallowed_multiline_control(raw) {
        return Err(format!(
            "finding {id}: body must not contain control characters"
        ));
    }
    if raw.trim().is_empty() {
        return Ok(None);
    }
    FindingBody::parse(raw)
        .map(Some)
        .map_err(|why| format!("finding {id}: {why}"))
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde skip_serializing_if passes by reference"
)]
fn is_zero(value: &u64) -> bool {
    *value == 0
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReviewNextStep {
    Reply,
    Ack,
    Nothing,
}

impl ReviewNextStep {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            ReviewNextStep::Reply => "reply",
            ReviewNextStep::Ack => "ack",
            ReviewNextStep::Nothing => "nothing",
        }
    }
}

impl fmt::Display for ReviewNextStep {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ReviewStage {
    Findings,
    ReadyToPost,
    Posted,
    Acked,
}

impl ReviewStage {
    pub const ALL: [ReviewStage; 4] = [
        ReviewStage::Findings,
        ReviewStage::ReadyToPost,
        ReviewStage::Posted,
        ReviewStage::Acked,
    ];

    #[must_use]
    pub const fn needs_you(self) -> bool {
        match self {
            ReviewStage::Findings | ReviewStage::ReadyToPost => true,
            ReviewStage::Posted | ReviewStage::Acked => false,
        }
    }

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            ReviewStage::Findings => "Findings to act on",
            ReviewStage::ReadyToPost => "Ready to post",
            ReviewStage::Posted => "Posted",
            ReviewStage::Acked => "ACKed",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ThreadStatus {
    Addressed,
    Answered,
    Ignored,
    Open,
}

impl ThreadStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            ThreadStatus::Addressed => "addressed",
            ThreadStatus::Answered => "answered",
            ThreadStatus::Ignored => "ignored",
            ThreadStatus::Open => "open",
        }
    }
}

impl fmt::Display for ThreadStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ThreadReplyState {
    Pending { picked: bool },
    Posted { url: ReviewLink },
}

impl ThreadReplyState {
    #[must_use]
    pub const fn is_picked(&self) -> bool {
        matches!(self, ThreadReplyState::Pending { picked: true })
    }

    #[must_use]
    pub const fn is_posted(&self) -> bool {
        matches!(self, ThreadReplyState::Posted { .. })
    }

    #[must_use]
    pub fn posted_url(&self) -> Option<&ReviewLink> {
        match self {
            ThreadReplyState::Posted { url } => Some(url),
            ThreadReplyState::Pending { .. } => None,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ThreadReplyOnDisk {
    id: FindingId,
    comment_id: NonZeroU64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    thread_id: Option<String>,
    path: ReviewPath,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    line: Option<NonZeroU32>,
    status: ThreadStatus,
    reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    body: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    picked: Option<bool>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    edited: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    posted_url: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "ThreadReplyOnDisk", into = "ThreadReplyOnDisk")]
pub struct ThreadReply {
    id: FindingId,
    comment_id: NonZeroU64,
    thread_id: Option<String>,
    path: ReviewPath,
    line: Option<NonZeroU32>,
    status: ThreadStatus,
    reason: FindingSummary,
    body: Option<FindingBody>,
    edited: bool,
    state: ThreadReplyState,
}

impl TryFrom<ThreadReplyOnDisk> for ThreadReply {
    type Error = String;

    fn try_from(raw: ThreadReplyOnDisk) -> Result<ThreadReply, String> {
        let id = raw.id;
        let thread_id = match raw.thread_id {
            Some(tid) => {
                let trimmed = tid.trim();
                if trimmed.is_empty() {
                    None
                } else if trimmed.len() > THREAD_ID_BYTES_MAX {
                    return Err(format!(
                        "reply {id}: thread_id exceeds {THREAD_ID_BYTES_MAX} bytes"
                    ));
                } else if trimmed.chars().any(char::is_control) {
                    return Err(format!(
                        "reply {id}: thread_id must not contain control characters"
                    ));
                } else {
                    Some(trimmed.to_owned())
                }
            }
            None => None,
        };
        let reason =
            FindingSummary::parse(&raw.reason).map_err(|why| format!("reply {id}: {why}"))?;
        let body = match raw.body {
            Some(text) => parse_optional_draft(&id, &text)?,
            None => None,
        };
        let posted_url = match raw.posted_url {
            Some(url) => Some(ReviewLink::parse(&url).map_err(|why| format!("reply {id}: {why}"))?),
            None => None,
        };
        let state = if let Some(url) = posted_url {
            if body.is_none() {
                return Err(format!(
                    "reply {id}: posted reply must include a non-empty body"
                ));
            }
            if raw.picked == Some(true) {
                return Err(format!(
                    "reply {id}: posted reply cannot also be marked picked"
                ));
            }
            ThreadReplyState::Posted { url }
        } else {
            let picked = raw.picked.unwrap_or_else(|| body.is_some());
            if picked && body.is_none() {
                return Err(format!(
                    "reply {id}: picked reply must include a non-empty draft body"
                ));
            }
            ThreadReplyState::Pending { picked }
        };
        Ok(ThreadReply {
            id,
            comment_id: raw.comment_id,
            thread_id,
            path: raw.path,
            line: raw.line,
            status: raw.status,
            reason,
            body,
            edited: raw.edited,
            state,
        })
    }
}

impl From<ThreadReply> for ThreadReplyOnDisk {
    fn from(reply: ThreadReply) -> ThreadReplyOnDisk {
        let (picked, posted_url) = match reply.state {
            ThreadReplyState::Pending { picked } => (Some(picked), None),
            ThreadReplyState::Posted { url } => (None, Some(url.0)),
        };
        ThreadReplyOnDisk {
            id: reply.id,
            comment_id: reply.comment_id,
            thread_id: reply.thread_id,
            path: reply.path,
            line: reply.line,
            status: reply.status,
            reason: reply.reason.0,
            body: reply.body.map(|b| b.0),
            picked,
            edited: reply.edited,
            posted_url,
        }
    }
}

impl ThreadReply {
    #[must_use]
    pub fn id(&self) -> &FindingId {
        &self.id
    }

    #[must_use]
    pub const fn comment_id(&self) -> NonZeroU64 {
        self.comment_id
    }

    #[must_use]
    pub fn thread_id(&self) -> Option<&str> {
        self.thread_id.as_deref()
    }

    #[must_use]
    pub fn path(&self) -> &ReviewPath {
        &self.path
    }

    #[must_use]
    pub const fn line(&self) -> Option<NonZeroU32> {
        self.line
    }

    #[must_use]
    pub const fn status(&self) -> ThreadStatus {
        self.status
    }

    #[must_use]
    pub fn reason(&self) -> &FindingSummary {
        &self.reason
    }

    #[must_use]
    pub fn body(&self) -> Option<&FindingBody> {
        self.body.as_ref()
    }

    #[must_use]
    pub fn body_str(&self) -> Option<&str> {
        self.body.as_ref().map(FindingBody::as_str)
    }

    #[must_use]
    pub const fn is_edited(&self) -> bool {
        self.edited
    }

    #[must_use]
    pub const fn is_picked(&self) -> bool {
        self.state.is_picked()
    }

    #[must_use]
    pub const fn is_posted(&self) -> bool {
        self.state.is_posted()
    }

    #[must_use]
    pub fn posted_url(&self) -> Option<&ReviewLink> {
        self.state.posted_url()
    }

    #[must_use]
    pub fn is_postable(&self) -> bool {
        self.state.is_picked() && self.body.is_some()
    }

    #[must_use]
    pub const fn is_user_curated(&self) -> bool {
        self.edited || self.state.is_posted() || (self.state.is_picked() != self.body.is_some())
    }

    #[must_use]
    pub fn location_label(&self) -> String {
        match self.line {
            Some(line) => format!("{}:{line}", self.path),
            None => self.path.as_str().to_owned(),
        }
    }

    pub fn set_draft(&mut self, draft: &str) -> Result<(), String> {
        if self.is_posted() {
            return Err(format!(
                "reply {}: already posted to GitHub and cannot be edited",
                self.id
            ));
        }
        let parsed = parse_optional_draft(&self.id, draft)?;
        if parsed.is_none() && self.is_picked() {
            self.state = ThreadReplyState::Pending { picked: false };
        }
        self.body = parsed;
        self.edited = true;
        Ok(())
    }

    pub fn pick_with_draft(&mut self, draft: &str) -> Result<(), String> {
        if self.is_posted() {
            return Err(format!(
                "reply {}: already posted to GitHub and cannot be edited",
                self.id
            ));
        }
        let parsed =
            FindingBody::parse(draft).map_err(|why| format!("reply {}: {why}", self.id))?;
        self.body = Some(parsed);
        self.edited = true;
        self.state = ThreadReplyState::Pending { picked: true };
        Ok(())
    }

    pub fn toggle_picked(&mut self) -> Result<bool, String> {
        match &mut self.state {
            ThreadReplyState::Posted { .. } => Err(format!(
                "reply {}: already posted to GitHub and cannot change picked state",
                self.id
            )),
            ThreadReplyState::Pending { picked } => {
                let next = !*picked;
                if next && self.body.is_none() {
                    return Err(format!(
                        "reply {}: must include a non-empty draft reply before picking",
                        self.id
                    ));
                }
                *picked = next;
                Ok(next)
            }
        }
    }

    fn mark_posted(&mut self, link: ReviewLink) -> Result<(), String> {
        if !self.is_postable() {
            return Err(format!(
                "reply {} is not a postable reply and cannot be marked posted",
                self.id
            ));
        }
        self.state = ThreadReplyState::Posted { url: link };
        Ok(())
    }

    fn text_bytes(&self) -> usize {
        self.id
            .as_str()
            .len()
            .saturating_add(self.thread_id.as_deref().map_or(0, str::len))
            .saturating_add(self.path.as_str().len())
            .saturating_add(self.reason.as_str().len())
            .saturating_add(self.body_str().map_or(0, str::len))
            .saturating_add(self.posted_url().map_or(0, |url| url.as_str().len()))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DraftAckKind {
    #[default]
    Ack,
    #[serde(rename = "utack")]
    UtAck,
}

impl DraftAckKind {
    #[must_use]
    pub const fn tag(self) -> &'static str {
        match self {
            DraftAckKind::Ack => "ACK",
            DraftAckKind::UtAck => "utACK",
        }
    }

    #[must_use]
    pub const fn toggle(self) -> DraftAckKind {
        match self {
            DraftAckKind::Ack => DraftAckKind::UtAck,
            DraftAckKind::UtAck => DraftAckKind::Ack,
        }
    }
}

impl fmt::Display for DraftAckKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.tag())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DraftAckOnDisk {
    #[serde(default)]
    kind: DraftAckKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    note: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    edited: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    posted_url: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "DraftAckOnDisk", into = "DraftAckOnDisk")]
pub struct DraftAck {
    kind: DraftAckKind,
    note: Option<FindingBody>,
    edited: bool,
    posted_url: Option<ReviewLink>,
}

impl TryFrom<DraftAckOnDisk> for DraftAck {
    type Error = String;

    fn try_from(raw: DraftAckOnDisk) -> Result<DraftAck, String> {
        let note = match raw.note {
            Some(text) if !text.trim().is_empty() => {
                Some(FindingBody::parse(&text).map_err(|why| format!("draft_ack note: {why}"))?)
            }
            Some(_) | None => None,
        };
        let posted_url = match raw.posted_url {
            Some(url) => Some(
                ReviewLink::parse(&url).map_err(|why| format!("draft_ack posted_url: {why}"))?,
            ),
            None => None,
        };
        Ok(DraftAck {
            kind: raw.kind,
            note,
            edited: raw.edited,
            posted_url,
        })
    }
}

impl From<DraftAck> for DraftAckOnDisk {
    fn from(ack: DraftAck) -> DraftAckOnDisk {
        DraftAckOnDisk {
            kind: ack.kind,
            note: ack.note.map(|n| n.0),
            edited: ack.edited,
            posted_url: ack.posted_url.map(|u| u.0),
        }
    }
}

impl DraftAck {
    #[must_use]
    pub fn new(kind: DraftAckKind, note: Option<FindingBody>) -> DraftAck {
        DraftAck {
            kind,
            note,
            edited: false,
            posted_url: None,
        }
    }

    #[must_use]
    pub const fn kind(&self) -> DraftAckKind {
        self.kind
    }

    #[must_use]
    pub fn note(&self) -> Option<&FindingBody> {
        self.note.as_ref()
    }

    #[must_use]
    pub fn note_str(&self) -> Option<&str> {
        self.note.as_ref().map(FindingBody::as_str)
    }

    #[must_use]
    pub const fn is_edited(&self) -> bool {
        self.edited
    }

    #[must_use]
    pub const fn is_posted(&self) -> bool {
        self.posted_url.is_some()
    }

    #[must_use]
    pub fn posted_url(&self) -> Option<&ReviewLink> {
        self.posted_url.as_ref()
    }

    #[must_use]
    pub fn ack_line(&self, head: &GitOid) -> String {
        format!("{} {}", self.kind.tag(), head.as_str())
    }

    fn text_bytes(&self) -> usize {
        self.note_str()
            .map_or(0, str::len)
            .saturating_add(self.posted_url().map_or(0, |url| url.as_str().len()))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct PendingPostOnDisk {
    #[serde(default)]
    finding_ids: Vec<FindingId>,
    #[serde(default)]
    reply_ids: Vec<FindingId>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "PendingPostOnDisk")]
pub struct PendingPost {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    finding_ids: Vec<FindingId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    reply_ids: Vec<FindingId>,
}

impl TryFrom<PendingPostOnDisk> for PendingPost {
    type Error = String;

    fn try_from(raw: PendingPostOnDisk) -> Result<PendingPost, String> {
        PendingPost::of(raw.finding_ids, raw.reply_ids)
    }
}

impl PendingPost {
    pub fn new(finding_ids: Vec<FindingId>) -> Result<PendingPost, String> {
        PendingPost::of(finding_ids, Vec::new())
    }

    pub fn of(
        finding_ids: Vec<FindingId>,
        reply_ids: Vec<FindingId>,
    ) -> Result<PendingPost, String> {
        if finding_ids.is_empty() && reply_ids.is_empty() {
            return Err("pending_post must name at least one finding or reply".to_owned());
        }
        if finding_ids.len() > FINDINGS_MAX {
            return Err(format!(
                "pending_post lists {} findings, exceeding limit of {FINDINGS_MAX}",
                finding_ids.len()
            ));
        }
        if reply_ids.len() > THREAD_REPLIES_MAX {
            return Err(format!(
                "pending_post lists {} replies, exceeding limit of {THREAD_REPLIES_MAX}",
                reply_ids.len()
            ));
        }
        let mut seen = BTreeSet::new();
        for id in &finding_ids {
            if !seen.insert(id.as_str()) {
                return Err(format!(
                    "pending_post contains duplicate finding id {:?}",
                    id.as_str()
                ));
            }
        }
        let mut seen_replies = BTreeSet::new();
        for id in &reply_ids {
            if !seen_replies.insert(id.as_str()) {
                return Err(format!(
                    "pending_post contains duplicate reply id {:?}",
                    id.as_str()
                ));
            }
        }
        Ok(PendingPost {
            finding_ids,
            reply_ids,
        })
    }

    #[must_use]
    pub fn finding_ids(&self) -> &[FindingId] {
        &self.finding_ids
    }

    #[must_use]
    pub fn reply_ids(&self) -> &[FindingId] {
        &self.reply_ids
    }
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde skip_serializing_if passes by reference"
)]
fn is_others_pr(mode: &ReviewMode) -> bool {
    mode.is_others_pr()
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviewReportOnDisk {
    #[serde(with = "crate::flows::git_oid")]
    head_sha: GitOid,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "git_oid_opt")]
    previous_head_sha: Option<GitOid>,
    #[serde(default, skip_serializing_if = "is_others_pr")]
    mode: ReviewMode,
    #[serde(default, skip_serializing_if = "is_zero")]
    revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    next_step: Option<ReviewNextStep>,
    findings: Vec<ReviewFinding>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    thread_replies: Vec<ThreadReply>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    draft_ack: Option<DraftAck>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending_post: Option<PendingPost>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "ReviewReportOnDisk", into = "ReviewReportOnDisk")]
pub struct ReviewReport {
    head_sha: GitOid,
    previous_head_sha: Option<GitOid>,
    mode: ReviewMode,
    revision: u64,
    summary: Option<ReportSummary>,
    next_step: Option<ReviewNextStep>,
    findings: Vec<ReviewFinding>,
    thread_replies: Vec<ThreadReply>,
    draft_ack: Option<DraftAck>,
    pending_post: Option<PendingPost>,
}

impl TryFrom<ReviewReportOnDisk> for ReviewReport {
    type Error = String;

    fn try_from(raw: ReviewReportOnDisk) -> Result<ReviewReport, String> {
        let summary = raw
            .summary
            .as_deref()
            .map(ReportSummary::parse)
            .transpose()?;
        ReviewReport::build(
            raw.head_sha,
            raw.previous_head_sha,
            raw.mode,
            raw.revision,
            summary,
            raw.next_step,
            raw.findings,
            raw.thread_replies,
            raw.draft_ack,
            raw.pending_post,
        )
    }
}

impl From<ReviewReport> for ReviewReportOnDisk {
    fn from(report: ReviewReport) -> ReviewReportOnDisk {
        ReviewReportOnDisk {
            head_sha: report.head_sha,
            previous_head_sha: report.previous_head_sha,
            mode: report.mode,
            revision: report.revision,
            summary: report.summary.map(|summary| summary.0),
            next_step: report.next_step,
            findings: report.findings,
            thread_replies: report.thread_replies,
            draft_ack: report.draft_ack,
            pending_post: report.pending_post,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(tag = "status", rename_all = "kebab-case", deny_unknown_fields)]
enum FixOutcomeEntryOnDisk {
    Fixed {
        id: FindingId,
        #[serde(with = "crate::flows::git_oid")]
        sha: GitOid,
    },
    NotFixed {
        id: FindingId,
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct FixOutcomesReportOnDisk {
    outcomes: Vec<FixOutcomeEntryOnDisk>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FixOutcomeEntry {
    pub id: FindingId,
    pub outcome: FixOutcome,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FixOutcomesReport {
    outcomes: Vec<FixOutcomeEntry>,
}

impl FixOutcomesReport {
    pub fn parse(raw: &str) -> Result<FixOutcomesReport, String> {
        if raw.len() > REVIEW_JSON_BYTES_MAX {
            return Err(format!(
                "{FIX_OUTCOMES_INCOMING_FILE} exceeds {REVIEW_JSON_BYTES_MAX} bytes"
            ));
        }
        let disk: FixOutcomesReportOnDisk = serde_json::from_str(raw)
            .map_err(|error| format!("{FIX_OUTCOMES_INCOMING_FILE}: {error}"))?;
        if disk.outcomes.is_empty() {
            return Err(format!(
                "{FIX_OUTCOMES_INCOMING_FILE}: outcomes must not be empty"
            ));
        }
        if disk.outcomes.len() > FINDINGS_MAX {
            return Err(format!(
                "{FIX_OUTCOMES_INCOMING_FILE}: lists {} outcomes, exceeding limit of {FINDINGS_MAX}",
                disk.outcomes.len()
            ));
        }
        let mut seen = BTreeSet::new();
        let mut outcomes = Vec::with_capacity(disk.outcomes.len());
        for entry in disk.outcomes {
            let (id, outcome) = match entry {
                FixOutcomeEntryOnDisk::Fixed { id, sha } => (id, FixOutcome::Fixed { sha }),
                FixOutcomeEntryOnDisk::NotFixed { id, reason } => {
                    let parsed = FindingSummary::parse(&reason)
                        .map_err(|why| format!("finding {id}: {why}"))?;
                    (id, FixOutcome::NotFixed { reason: parsed })
                }
            };
            if !seen.insert(id.as_str().to_owned()) {
                return Err(format!(
                    "{FIX_OUTCOMES_INCOMING_FILE}: duplicate finding id {:?}",
                    id.as_str()
                ));
            }
            outcomes.push(FixOutcomeEntry { id, outcome });
        }
        assert_ne!(outcomes.len(), 0);
        assert!(outcomes.len() <= FINDINGS_MAX);
        Ok(FixOutcomesReport { outcomes })
    }

    #[must_use]
    pub fn outcomes(&self) -> &[FixOutcomeEntry] {
        &self.outcomes
    }
}

impl ReviewReport {
    pub fn new(
        head_sha: GitOid,
        summary: Option<ReportSummary>,
        findings: Vec<ReviewFinding>,
    ) -> Result<ReviewReport, String> {
        ReviewReport::build(
            head_sha,
            None,
            ReviewMode::OthersPr,
            0,
            summary,
            None,
            findings,
            Vec::new(),
            None,
            None,
        )
    }

    pub fn new_with_mode(
        head_sha: GitOid,
        mode: ReviewMode,
        summary: Option<ReportSummary>,
        findings: Vec<ReviewFinding>,
    ) -> Result<ReviewReport, String> {
        ReviewReport::build(
            head_sha,
            None,
            mode,
            0,
            summary,
            None,
            findings,
            Vec::new(),
            None,
            None,
        )
    }

    #[expect(clippy::too_many_arguments, reason = "internal validated constructor")]
    fn build(
        head_sha: GitOid,
        previous_head_sha: Option<GitOid>,
        mode: ReviewMode,
        revision: u64,
        summary: Option<ReportSummary>,
        next_step: Option<ReviewNextStep>,
        findings: Vec<ReviewFinding>,
        thread_replies: Vec<ThreadReply>,
        draft_ack: Option<DraftAck>,
        pending_post: Option<PendingPost>,
    ) -> Result<ReviewReport, String> {
        validate_report_parts(
            mode,
            summary.as_ref(),
            next_step,
            &findings,
            &thread_replies,
            draft_ack.as_ref(),
        )?;
        let pending_post = match pending_post {
            None => None,
            Some(pending) => {
                if mode != ReviewMode::OthersPr {
                    return Err("pending_post is not valid for own-PR reviews".to_owned());
                }
                let validated = PendingPost::of(pending.finding_ids, pending.reply_ids)?;
                for id in validated.finding_ids() {
                    let matched = findings.iter().find(|finding| finding.id() == id);
                    match matched {
                        Some(finding) if finding.is_postable() => {}
                        Some(_) => {
                            return Err(format!(
                                "pending_post references finding {:?}, which is not an unposted comment",
                                id.as_str()
                            ));
                        }
                        None => {
                            return Err(format!(
                                "pending_post references unknown finding {:?}",
                                id.as_str()
                            ));
                        }
                    }
                }
                for id in validated.reply_ids() {
                    let matched = thread_replies.iter().find(|reply| reply.id() == id);
                    match matched {
                        Some(reply) if reply.is_postable() => {}
                        Some(_) => {
                            return Err(format!(
                                "pending_post references reply {:?}, which is not an unposted reply",
                                id.as_str()
                            ));
                        }
                        None => {
                            return Err(format!(
                                "pending_post references unknown reply {:?}",
                                id.as_str()
                            ));
                        }
                    }
                }
                Some(validated)
            }
        };
        Ok(ReviewReport {
            head_sha,
            previous_head_sha,
            mode,
            revision,
            summary,
            next_step,
            findings,
            thread_replies,
            draft_ack,
            pending_post,
        })
    }

    pub fn parse(raw: &str) -> Result<ReviewReport, String> {
        if raw.len() > REVIEW_JSON_BYTES_MAX {
            return Err(format!("review.json exceeds {REVIEW_JSON_BYTES_MAX} bytes"));
        }
        serde_json::from_str(raw).map_err(|error| format!("review.json: {error}"))
    }

    pub fn parse_with_mode(raw: &str, mode: ReviewMode) -> Result<ReviewReport, String> {
        if raw.len() > REVIEW_JSON_BYTES_MAX {
            return Err(format!("review.json exceeds {REVIEW_JSON_BYTES_MAX} bytes"));
        }
        let mut disk: ReviewReportOnDisk =
            serde_json::from_str(raw).map_err(|error| format!("review.json: {error}"))?;
        disk.mode = mode;
        ReviewReport::try_from(disk)
    }

    #[must_use]
    pub fn head_sha(&self) -> &GitOid {
        &self.head_sha
    }

    #[must_use]
    pub fn previous_head_sha(&self) -> Option<&GitOid> {
        self.previous_head_sha.as_ref()
    }

    #[must_use]
    pub const fn next_step(&self) -> Option<ReviewNextStep> {
        self.next_step
    }

    #[must_use]
    pub fn thread_replies(&self) -> &[ThreadReply] {
        &self.thread_replies
    }

    #[must_use]
    pub fn thread_reply(&self, id: &FindingId) -> Option<&ThreadReply> {
        self.thread_replies.iter().find(|reply| reply.id == *id)
    }

    #[must_use]
    pub fn draft_ack(&self) -> Option<&DraftAck> {
        self.draft_ack.as_ref()
    }

    #[must_use]
    pub const fn mode(&self) -> ReviewMode {
        self.mode
    }

    pub fn set_mode(&mut self, mode: ReviewMode) -> Result<(), String> {
        validate_report_parts(
            mode,
            self.summary.as_ref(),
            self.next_step,
            &self.findings,
            &self.thread_replies,
            self.draft_ack.as_ref(),
        )?;
        if mode != ReviewMode::OthersPr && self.pending_post.is_some() {
            return Err("pending_post is not valid for own-PR reviews".to_owned());
        }
        self.mode = mode;
        Ok(())
    }

    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    pub fn bump_revision(&mut self) -> Result<u64, String> {
        let next = self
            .revision
            .checked_add(1)
            .ok_or_else(|| "review revision counter overflowed".to_owned())?;
        self.revision = next;
        Ok(next)
    }

    pub fn set_revision(&mut self, revision: u64) {
        self.revision = revision;
    }

    #[must_use]
    pub fn summary(&self) -> Option<&ReportSummary> {
        self.summary.as_ref()
    }

    #[must_use]
    pub fn summary_str(&self) -> Option<&str> {
        self.summary.as_ref().map(ReportSummary::as_str)
    }

    #[must_use]
    pub fn findings(&self) -> &[ReviewFinding] {
        &self.findings
    }

    #[must_use]
    pub fn finding(&self, id: &FindingId) -> Option<&ReviewFinding> {
        self.findings.iter().find(|finding| finding.id == *id)
    }

    #[must_use]
    pub fn pending_post(&self) -> Option<&PendingPost> {
        self.pending_post.as_ref()
    }

    #[must_use]
    pub fn is_finding_pending_post(&self, id: &FindingId) -> bool {
        self.is_in_pending_post(id)
    }

    pub fn check_finding_fileable(
        &self,
        id: &FindingId,
    ) -> Result<&ReviewFinding, FollowUpBlocked> {
        let Some(finding) = self.finding(id) else {
            return Err(FollowUpBlocked::NotFound);
        };
        if let Some(url) = finding.issue_url() {
            return Err(FollowUpBlocked::AlreadyFiled(url.clone()));
        }
        if finding.is_posted() {
            return Err(FollowUpBlocked::AlreadyPosted);
        }
        if finding.is_fixed() {
            return Err(FollowUpBlocked::AlreadyFixed);
        }
        if self.is_in_pending_post(id) {
            return Err(FollowUpBlocked::PendingPost);
        }
        if finding.tag() != FindingTag::FollowUp {
            return Err(FollowUpBlocked::WrongTag(finding.tag()));
        }
        assert_eq!(finding.tag(), FindingTag::FollowUp);
        assert!(!finding.is_terminal());
        Ok(finding)
    }

    fn is_in_pending_post(&self, id: &FindingId) -> bool {
        self.pending_post.as_ref().is_some_and(|pending| {
            pending
                .finding_ids()
                .iter()
                .any(|pending_id| pending_id == id)
        })
    }

    fn is_reply_in_pending_post(&self, id: &FindingId) -> bool {
        self.pending_post.as_ref().is_some_and(|pending| {
            pending
                .reply_ids()
                .iter()
                .any(|pending_id| pending_id == id)
        })
    }

    pub fn validate(&self) -> Result<(), String> {
        validate_report_parts(
            self.mode,
            self.summary.as_ref(),
            self.next_step,
            &self.findings,
            &self.thread_replies,
            self.draft_ack.as_ref(),
        )
    }

    pub fn validate_for_head(&self, expected_head: &GitOid) -> Result<(), String> {
        self.validate()?;
        if self.head_sha != *expected_head {
            return Err(format!(
                "review.json head_sha ({}) does not match reviewed head ({expected_head})",
                self.head_sha
            ));
        }
        Ok(())
    }

    pub fn validate_for_pull(
        &self,
        page: &GitHubPullPage,
        expected_head: &GitOid,
    ) -> Result<(), String> {
        self.validate_for_head(expected_head)?;
        for finding in &self.findings {
            if let Some(link) = finding.posted_url()
                && !link.belongs_to(page)
            {
                return Err(format!(
                    "finding {}: posted_url {:?} does not belong to {}",
                    finding.id(),
                    link.url(),
                    page.url()
                ));
            }
            if let Some(link) = finding.issue_url()
                && !link.belongs_to_repository(page.repository())
            {
                return Err(format!(
                    "finding {}: issue_url {:?} does not belong to {}",
                    finding.id(),
                    link.url(),
                    page.repository()
                ));
            }
        }
        for reply in &self.thread_replies {
            if let Some(link) = reply.posted_url()
                && !link.belongs_to(page)
            {
                return Err(format!(
                    "reply {}: posted_url {:?} does not belong to {}",
                    reply.id(),
                    link.url(),
                    page.url()
                ));
            }
        }
        if let Some(ack) = &self.draft_ack
            && let Some(link) = ack.posted_url()
            && !link.belongs_to(page)
        {
            return Err(format!(
                "draft_ack: posted_url {:?} does not belong to {}",
                link.url(),
                page.url()
            ));
        }
        Ok(())
    }

    pub fn validate_incoming_posted_urls(
        &self,
        previous: Option<&ReviewReport>,
    ) -> Result<(), String> {
        for finding in &self.findings {
            let Some(url) = finding.posted_url() else {
                continue;
            };
            let matches_previous = previous.is_some_and(|prev| {
                prev.findings.iter().any(|existing| {
                    same_finding_location(existing, finding) && existing.posted_url() == Some(url)
                })
            });
            if !matches_previous {
                return Err(format!(
                    "finding {}: triage output cannot mark unposted finding with posted_url",
                    finding.id
                ));
            }
        }
        for reply in &self.thread_replies {
            let Some(url) = reply.posted_url() else {
                continue;
            };
            let matches_previous = previous.is_some_and(|prev| {
                prev.thread_replies.iter().any(|existing| {
                    existing.comment_id == reply.comment_id && existing.posted_url() == Some(url)
                })
            });
            if !matches_previous {
                return Err(format!(
                    "reply {}: triage output cannot mark unposted reply with posted_url",
                    reply.id
                ));
            }
        }
        if let Some(ack) = &self.draft_ack
            && let Some(url) = ack.posted_url()
        {
            let matches_previous = previous.is_some_and(|prev| {
                prev.draft_ack.as_ref().and_then(DraftAck::posted_url) == Some(url)
            });
            if !matches_previous {
                return Err(
                    "draft_ack: triage output cannot mark unposted ACK with posted_url".to_owned(),
                );
            }
        }
        Ok(())
    }

    pub fn validate_incoming_fix_outcomes(
        &self,
        previous: Option<&ReviewReport>,
    ) -> Result<(), String> {
        for finding in &self.findings {
            if !finding.state.has_fix_outcome() {
                continue;
            }
            let matches_previous = previous.is_some_and(|prev| {
                prev.findings.iter().any(|existing| {
                    same_finding_location(existing, finding)
                        && existing.fixed_sha() == finding.fixed_sha()
                        && existing.not_fixed_reason() == finding.not_fixed_reason()
                })
            });
            if !matches_previous {
                return Err(format!(
                    "finding {}: triage output cannot fabricate fix outcomes",
                    finding.id
                ));
            }
        }
        Ok(())
    }

    pub fn validate_incoming_issue_urls(
        &self,
        previous: Option<&ReviewReport>,
    ) -> Result<(), String> {
        assert!(self.findings.len() <= FINDINGS_MAX);
        for finding in &self.findings {
            let Some(url) = finding.issue_url() else {
                continue;
            };
            let matches_previous = previous.is_some_and(|prev| {
                prev.findings.iter().any(|existing| {
                    same_finding_location(existing, finding) && existing.issue_url() == Some(url)
                })
            });
            if !matches_previous {
                return Err(format!(
                    "finding {}: triage output cannot mark unfiled finding with issue_url",
                    finding.id
                ));
            }
        }
        Ok(())
    }

    pub fn edit_finding_draft(&mut self, id: &FindingId, draft: &str) -> Result<(), String> {
        if self.is_in_pending_post(id) {
            return Err(format!(
                "finding {id}: cannot edit while a review post is pending verification"
            ));
        }
        let index = self
            .findings
            .iter()
            .position(|finding| finding.id == *id)
            .ok_or_else(|| format!("finding {id}: not found"))?;
        let mut candidate = self.findings[index].clone();
        candidate.set_draft(draft, self.mode)?;
        self.check_replacement_budget(index, &candidate)?;
        self.findings[index] = candidate;
        Ok(())
    }

    pub fn toggle_finding_picked(&mut self, id: &FindingId) -> Result<bool, String> {
        if self.is_in_pending_post(id) {
            return Err(format!(
                "finding {id}: cannot change picked state while a review post is pending verification"
            ));
        }
        let index = self
            .findings
            .iter()
            .position(|finding| finding.id == *id)
            .ok_or_else(|| format!("finding {id}: not found"))?;
        self.findings[index].toggle_picked(self.mode)
    }

    pub fn pick_finding_with_draft(&mut self, id: &FindingId, draft: &str) -> Result<(), String> {
        if self.is_in_pending_post(id) {
            return Err(format!(
                "finding {id}: cannot edit while a review post is pending verification"
            ));
        }
        let index = self
            .findings
            .iter()
            .position(|finding| finding.id == *id)
            .ok_or_else(|| format!("finding {id}: not found"))?;
        let mut candidate = self.findings[index].clone();
        candidate.pick_with_draft(draft)?;
        self.check_replacement_budget(index, &candidate)?;
        self.findings[index] = candidate;
        Ok(())
    }

    pub fn set_finding_picked(&mut self, id: &FindingId, picked: bool) -> Result<(), String> {
        if self.is_in_pending_post(id) {
            return Err(format!(
                "finding {id}: cannot change picked state while a review post is pending verification"
            ));
        }
        let index = self
            .findings
            .iter()
            .position(|finding| finding.id == *id)
            .ok_or_else(|| format!("finding {id}: not found"))?;
        self.findings[index].set_picked(picked, self.mode)
    }

    pub fn mark_finding_filed(&mut self, id: &FindingId, link: IssueLink) -> Result<(), String> {
        self.check_finding_fileable(id)
            .map_err(|blocked| blocked.message(id))?;
        let index = self
            .findings
            .iter()
            .position(|finding| finding.id == *id)
            .expect("check_finding_fileable confirmed finding exists");
        let mut candidate = self.findings[index].clone();
        candidate.mark_filed(link)?;
        self.check_replacement_budget(index, &candidate)?;
        self.findings[index] = candidate;
        assert!(self.findings[index].is_filed());
        assert_eq!(self.findings[index].tag(), FindingTag::FollowUp);
        Ok(())
    }

    pub fn apply_fix_outcomes(
        &mut self,
        report: &FixOutcomesReport,
        expected_ids: &[FindingId],
    ) -> Result<usize, String> {
        if self.mode != ReviewMode::OwnPr {
            return Err("fix outcomes can only be applied to an own-PR review".to_owned());
        }
        if expected_ids.is_empty() {
            return Err("expected_ids must not be empty".to_owned());
        }
        let expected_set: BTreeSet<&str> = expected_ids.iter().map(FindingId::as_str).collect();
        let mut seen = BTreeSet::new();
        for entry in report.outcomes() {
            if !expected_set.contains(entry.id.as_str()) {
                return Err(format!(
                    "fix outcomes references unrequested finding {:?}",
                    entry.id.as_str()
                ));
            }
            seen.insert(entry.id.as_str());
        }
        for id in expected_ids {
            if !seen.contains(id.as_str()) {
                return Err(format!(
                    "fix outcomes missing outcome for picked finding {:?}",
                    id.as_str()
                ));
            }
        }
        let mut candidates = self.findings.clone();
        let mut updated = 0usize;
        for entry in report.outcomes() {
            let Some(finding) = candidates.iter_mut().find(|item| item.id == entry.id) else {
                return Err(format!(
                    "fix outcomes references unknown finding {:?}",
                    entry.id.as_str()
                ));
            };
            finding.apply_fix_outcome(entry.outcome.clone())?;
            updated += 1;
        }
        validate_report_parts(
            self.mode,
            self.summary.as_ref(),
            self.next_step,
            &candidates,
            &self.thread_replies,
            self.draft_ack.as_ref(),
        )?;
        self.findings = candidates;
        assert_eq!(updated, expected_set.len());
        Ok(updated)
    }

    pub fn edit_reply_draft(&mut self, id: &FindingId, draft: &str) -> Result<(), String> {
        if self.is_reply_in_pending_post(id) {
            return Err(format!(
                "reply {id}: cannot edit while a review post is pending verification"
            ));
        }
        let index = self
            .thread_replies
            .iter()
            .position(|reply| reply.id == *id)
            .ok_or_else(|| format!("reply {id}: not found"))?;
        let mut candidate = self.thread_replies[index].clone();
        candidate.set_draft(draft)?;
        self.check_reply_replacement_budget(index, &candidate)?;
        self.thread_replies[index] = candidate;
        Ok(())
    }

    pub fn toggle_reply_picked(&mut self, id: &FindingId) -> Result<bool, String> {
        if self.is_reply_in_pending_post(id) {
            return Err(format!(
                "reply {id}: cannot change picked state while a review post is pending verification"
            ));
        }
        let index = self
            .thread_replies
            .iter()
            .position(|reply| reply.id == *id)
            .ok_or_else(|| format!("reply {id}: not found"))?;
        self.thread_replies[index].toggle_picked()
    }

    pub fn pick_reply_with_draft(&mut self, id: &FindingId, draft: &str) -> Result<(), String> {
        if self.is_reply_in_pending_post(id) {
            return Err(format!(
                "reply {id}: cannot edit while a review post is pending verification"
            ));
        }
        let index = self
            .thread_replies
            .iter()
            .position(|reply| reply.id == *id)
            .ok_or_else(|| format!("reply {id}: not found"))?;
        let mut candidate = self.thread_replies[index].clone();
        candidate.pick_with_draft(draft)?;
        self.check_reply_replacement_budget(index, &candidate)?;
        self.thread_replies[index] = candidate;
        Ok(())
    }

    pub fn edit_draft_ack(&mut self, kind: DraftAckKind, note: &str) -> Result<(), String> {
        let Some(existing) = &self.draft_ack else {
            return Err("review has no drafted ACK to edit".to_owned());
        };
        if existing.is_posted() {
            return Err("drafted ACK is already posted and cannot be edited".to_owned());
        }
        let parsed_note = if note.trim().is_empty() {
            None
        } else {
            Some(FindingBody::parse(note).map_err(|why| format!("draft_ack note: {why}"))?)
        };
        let candidate = DraftAck {
            kind,
            note: parsed_note,
            edited: true,
            posted_url: None,
        };
        validate_report_parts(
            self.mode,
            self.summary.as_ref(),
            self.next_step,
            &self.findings,
            &self.thread_replies,
            Some(&candidate),
        )?;
        self.draft_ack = Some(candidate);
        Ok(())
    }

    pub fn mark_draft_ack_posted(&mut self, link: ReviewLink) -> Result<(), String> {
        let Some(existing) = &self.draft_ack else {
            return Err("review has no drafted ACK".to_owned());
        };
        if existing.is_posted() {
            return Err("drafted ACK is already marked posted".to_owned());
        }
        let mut candidate = existing.clone();
        candidate.posted_url = Some(link);
        validate_report_parts(
            self.mode,
            self.summary.as_ref(),
            self.next_step,
            &self.findings,
            &self.thread_replies,
            Some(&candidate),
        )?;
        self.draft_ack = Some(candidate);
        Ok(())
    }

    fn check_reply_replacement_budget(
        &self,
        replace_index: usize,
        replacement: &ThreadReply,
    ) -> Result<(), String> {
        let mut total = self.summary.as_ref().map_or(0, |s| s.as_str().len());
        for finding in &self.findings {
            total = total.saturating_add(finding.text_bytes());
        }
        for (idx, reply) in self.thread_replies.iter().enumerate() {
            let bytes = if idx == replace_index {
                replacement.text_bytes()
            } else {
                reply.text_bytes()
            };
            total = total.saturating_add(bytes);
        }
        if let Some(ack) = &self.draft_ack {
            total = total.saturating_add(ack.text_bytes());
        }
        if total > REPORT_TEXT_BYTES_TOTAL_MAX {
            return Err(format!(
                "review findings exceed total payload limit of {REPORT_TEXT_BYTES_TOTAL_MAX} bytes"
            ));
        }
        Ok(())
    }

    fn check_replacement_budget(
        &self,
        replace_index: usize,
        replacement: &ReviewFinding,
    ) -> Result<(), String> {
        let mut total_text_bytes = self
            .summary
            .as_ref()
            .map_or(0, |summary| summary.as_str().len());
        for (idx, finding) in self.findings.iter().enumerate() {
            let bytes = if idx == replace_index {
                replacement.text_bytes()
            } else {
                finding.text_bytes()
            };
            total_text_bytes = total_text_bytes.saturating_add(bytes);
        }
        for reply in &self.thread_replies {
            total_text_bytes = total_text_bytes.saturating_add(reply.text_bytes());
        }
        if let Some(ack) = &self.draft_ack {
            total_text_bytes = total_text_bytes.saturating_add(ack.text_bytes());
        }
        if total_text_bytes > REPORT_TEXT_BYTES_TOTAL_MAX {
            return Err(format!(
                "review findings exceed total payload limit of {REPORT_TEXT_BYTES_TOTAL_MAX} bytes"
            ));
        }
        Ok(())
    }

    pub fn picked_findings(&self) -> impl Iterator<Item = &ReviewFinding> {
        self.findings.iter().filter(|finding| finding.is_picked())
    }

    #[must_use]
    pub fn picked_count(&self) -> usize {
        self.picked_findings().count()
    }

    pub fn postable_comments(&self) -> impl Iterator<Item = &ReviewFinding> {
        let is_others = self.mode == ReviewMode::OthersPr;
        self.findings
            .iter()
            .filter(move |finding| is_others && finding.is_postable())
    }

    pub fn postable_replies(&self) -> impl Iterator<Item = &ThreadReply> {
        let is_others = self.mode == ReviewMode::OthersPr;
        self.thread_replies
            .iter()
            .filter(move |reply| is_others && reply.is_postable())
    }

    #[must_use]
    pub fn already_posted_replies_count(&self) -> u32 {
        assert!(self.thread_replies.len() <= THREAD_REPLIES_MAX);
        let count = self
            .thread_replies
            .iter()
            .filter(|reply| reply.is_posted())
            .count();
        u32::try_from(count).expect("THREAD_REPLIES_MAX fits u32")
    }

    #[must_use]
    pub fn stage(&self) -> ReviewStage {
        assert!(self.findings.len() <= FINDINGS_MAX);
        assert!(self.thread_replies.len() <= THREAD_REPLIES_MAX);
        if self.draft_ack.as_ref().is_some_and(DraftAck::is_posted) {
            return ReviewStage::Acked;
        }
        let ack_waits = self.mode == ReviewMode::OthersPr
            && self.next_step == Some(ReviewNextStep::Ack)
            && self.draft_ack.is_some();
        let postable =
            self.postable_comments().next().is_some() || self.postable_replies().next().is_some();
        if postable || ack_waits {
            return ReviewStage::ReadyToPost;
        }
        let open = self
            .findings
            .iter()
            .any(|finding| finding.is_picked() && !finding.is_terminal());
        let done = self.findings.iter().any(ReviewFinding::is_terminal)
            || self.thread_replies.iter().any(ThreadReply::is_posted);
        if done && !open {
            ReviewStage::Posted
        } else {
            ReviewStage::Findings
        }
    }

    #[must_use]
    pub fn cycle_step_ready(&self) -> Option<CycleStepReady> {
        if self.mode != ReviewMode::OthersPr {
            return None;
        }
        if self.next_step == Some(ReviewNextStep::Nothing) {
            return None;
        }
        let reply_count =
            u32::try_from(self.postable_replies().count()).expect("THREAD_REPLIES_MAX fits u32");
        let comment_count =
            u32::try_from(self.postable_comments().count()).expect("FINDINGS_MAX fits u32");
        if reply_count > 0 || comment_count > 0 {
            return Some(
                CycleStepReady::reply(reply_count, comment_count)
                    .expect("reply_count or comment_count is non-zero"),
            );
        }
        if self.next_step == Some(ReviewNextStep::Ack)
            && self.draft_ack.as_ref().is_some_and(|ack| !ack.is_posted())
        {
            return Some(CycleStepReady::Ack);
        }
        None
    }

    #[must_use]
    pub fn postable_digest(&self) -> ReportDigest {
        let mut hasher = Sha256::new();
        hasher.update_field(self.head_sha.as_str().as_bytes());
        for finding in self.postable_comments() {
            let body = finding
                .comment_body()
                .expect("every postable finding has a body");
            hasher.update_field(finding.id().as_str().as_bytes());
            hasher.update_field(finding.path().as_str().as_bytes());
            match finding.start_line() {
                Some(start) => hasher.update_field(&start.get().to_be_bytes()),
                None => hasher.update_field(&[]),
            }
            hasher.update_field(&finding.line().get().to_be_bytes());
            hasher.update_field(finding.side().as_str().as_bytes());
            hasher.update_field(body.as_str().as_bytes());
        }
        for reply in self.postable_replies() {
            let body = reply.body().expect("every postable reply has a body");
            hasher.update_field(b"reply");
            hasher.update_field(reply.id().as_str().as_bytes());
            hasher.update_field(&reply.comment_id().get().to_be_bytes());
            hasher.update_field(body.as_str().as_bytes());
        }
        ReportDigest(hasher.finish_hex())
    }

    #[must_use]
    pub fn comment_counts(&self) -> CommentCounts {
        assert!(self.findings.len() <= FINDINGS_MAX);
        let mut already_posted = 0u32;
        let mut skipped = 0u32;
        for finding in &self.findings {
            if finding.is_posted() {
                already_posted += 1;
            } else if finding.is_skipped() {
                skipped += 1;
            }
        }
        let findings_count = u32::try_from(self.findings.len()).expect("FINDINGS_MAX fits u32");
        assert!(already_posted + skipped <= findings_count);
        CommentCounts {
            already_posted,
            skipped,
        }
    }

    pub fn set_comment_skipped(&mut self, id: &FindingId, skipped: bool) -> Result<(), String> {
        self.set_finding_picked(id, !skipped)
    }

    pub fn begin_post(&mut self, finding_ids: Vec<FindingId>) -> Result<(), String> {
        self.begin_post_items(finding_ids, Vec::new())
    }

    pub fn begin_post_items(
        &mut self,
        finding_ids: Vec<FindingId>,
        reply_ids: Vec<FindingId>,
    ) -> Result<(), String> {
        if self.mode != ReviewMode::OthersPr {
            return Err("cannot post comments on an own-PR review".to_owned());
        }
        if self.pending_post.is_some() {
            return Err(
                "a previous review post is still pending verification on GitHub".to_owned(),
            );
        }
        let pending = PendingPost::of(finding_ids, reply_ids)?;
        for id in pending.finding_ids() {
            let matched = self.findings.iter().find(|finding| finding.id() == id);
            match matched {
                Some(finding) if finding.is_postable() => {}
                Some(_) => {
                    return Err(format!(
                        "finding {:?} is not an unposted picked comment",
                        id.as_str()
                    ));
                }
                None => {
                    return Err(format!("unknown finding {:?}", id.as_str()));
                }
            }
        }
        for id in pending.reply_ids() {
            let matched = self.thread_replies.iter().find(|reply| reply.id() == id);
            match matched {
                Some(reply) if reply.is_postable() => {}
                Some(_) => {
                    return Err(format!(
                        "reply {:?} is not an unposted picked reply",
                        id.as_str()
                    ));
                }
                None => {
                    return Err(format!("unknown reply {:?}", id.as_str()));
                }
            }
        }
        self.pending_post = Some(pending);
        Ok(())
    }

    pub fn clear_pending_post(&mut self) {
        self.pending_post = None;
    }

    pub fn mark_posted(
        &mut self,
        posted_urls: &BTreeMap<FindingId, ReviewLink>,
    ) -> Result<usize, String> {
        self.mark_posted_items(posted_urls, &BTreeMap::new())
    }

    pub fn mark_posted_items(
        &mut self,
        posted_findings: &BTreeMap<FindingId, ReviewLink>,
        posted_replies: &BTreeMap<FindingId, ReviewLink>,
    ) -> Result<usize, String> {
        self.mark_posted_items_with_pending(posted_findings, posted_replies, None)
    }

    pub fn mark_posted_items_with_pending(
        &mut self,
        posted_findings: &BTreeMap<FindingId, ReviewLink>,
        posted_replies: &BTreeMap<FindingId, ReviewLink>,
        remaining_pending: Option<PendingPost>,
    ) -> Result<usize, String> {
        if posted_findings.is_empty() && posted_replies.is_empty() {
            return Err("posted_urls must not be empty".to_owned());
        }
        let mut candidate_findings = self.findings.clone();
        let mut candidate_replies = self.thread_replies.clone();
        let mut updated = 0usize;
        for finding in &mut candidate_findings {
            if let Some(link) = posted_findings.get(finding.id()) {
                if !finding.is_postable() {
                    return Err(format!(
                        "finding {} cannot be marked posted in its current state",
                        finding.id()
                    ));
                }
                finding.mark_posted(link.clone())?;
                updated += 1;
            }
        }
        for reply in &mut candidate_replies {
            if let Some(link) = posted_replies.get(reply.id()) {
                if !reply.is_postable() {
                    return Err(format!(
                        "reply {} cannot be marked posted in its current state",
                        reply.id()
                    ));
                }
                reply.mark_posted(link.clone())?;
                updated += 1;
            }
        }
        if let Some(pending) = &remaining_pending {
            for id in pending.finding_ids() {
                if !candidate_findings
                    .iter()
                    .any(|f| f.id() == id && f.is_postable())
                {
                    return Err(format!(
                        "remaining pending_post references finding {:?}, which is not postable",
                        id.as_str()
                    ));
                }
            }
            for id in pending.reply_ids() {
                if !candidate_replies
                    .iter()
                    .any(|r| r.id() == id && r.is_postable())
                {
                    return Err(format!(
                        "remaining pending_post references reply {:?}, which is not postable",
                        id.as_str()
                    ));
                }
            }
        }
        validate_report_parts(
            self.mode,
            self.summary.as_ref(),
            self.next_step,
            &candidate_findings,
            &candidate_replies,
            self.draft_ack.as_ref(),
        )?;
        self.findings = candidate_findings;
        self.thread_replies = candidate_replies;
        self.pending_post = remaining_pending;
        Ok(updated)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FollowUpBlocked {
    NotFound,
    AlreadyFiled(IssueLink),
    AlreadyPosted,
    AlreadyFixed,
    PendingPost,
    WrongTag(FindingTag),
}

impl FollowUpBlocked {
    #[must_use]
    pub fn message(&self, id: &FindingId) -> String {
        match self {
            FollowUpBlocked::NotFound => format!("finding {id} no longer exists in review.json"),
            FollowUpBlocked::AlreadyFiled(url) => format!(
                "finding {id} is already filed as {} ({})",
                url.issue_number(),
                url.url()
            ),
            FollowUpBlocked::AlreadyPosted => format!("finding {id} is already posted to GitHub"),
            FollowUpBlocked::AlreadyFixed => format!("finding {id} is already fixed"),
            FollowUpBlocked::PendingPost => {
                format!("finding {id} cannot be filed while a review post is pending verification")
            }
            FollowUpBlocked::WrongTag(tag) => format!(
                "finding {id} is tagged {tag} — select a follow-up finding to file as an issue"
            ),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CommentCounts {
    pub already_posted: u32,
    pub skipped: u32,
}

fn validate_report_parts(
    mode: ReviewMode,
    summary: Option<&ReportSummary>,
    next_step: Option<ReviewNextStep>,
    findings: &[ReviewFinding],
    thread_replies: &[ThreadReply],
    draft_ack: Option<&DraftAck>,
) -> Result<(), String> {
    let mut total_text_bytes = summary.map_or(0, |text| text.as_str().len());
    if findings.len() > FINDINGS_MAX {
        return Err(format!(
            "review lists {} findings, exceeding limit of {FINDINGS_MAX}",
            findings.len()
        ));
    }
    if thread_replies.len() > THREAD_REPLIES_MAX {
        return Err(format!(
            "review lists {} thread replies, exceeding limit of {THREAD_REPLIES_MAX}",
            thread_replies.len()
        ));
    }
    if mode != ReviewMode::OthersPr && (!thread_replies.is_empty() || draft_ack.is_some()) {
        return Err("thread replies and draft ACK are only valid for others-PR reviews".to_owned());
    }
    if next_step == Some(ReviewNextStep::Ack) && draft_ack.is_none() {
        return Err("next_step \"ack\" requires a draft_ack entry".to_owned());
    }
    let mut seen = BTreeSet::new();
    for finding in findings {
        if !seen.insert(finding.id.as_str()) {
            return Err(format!("duplicate finding id {:?}", finding.id.as_str()));
        }
        match (mode, &finding.state) {
            (ReviewMode::OwnPr, FindingState::Posted { .. }) => {
                return Err(format!(
                    "finding {}: own-PR review cannot carry a posted comment state",
                    finding.id
                ));
            }
            (ReviewMode::OthersPr, FindingState::Fixed { .. } | FindingState::NotFixed { .. }) => {
                return Err(format!(
                    "finding {}: others-PR review cannot carry a local fix outcome",
                    finding.id
                ));
            }
            (ReviewMode::OthersPr, FindingState::Pending { picked: true })
                if finding.body.is_none() =>
            {
                return Err(format!(
                    "finding {}: picked finding on another PR must include a non-empty draft comment",
                    finding.id
                ));
            }
            _ => {}
        }
        total_text_bytes = total_text_bytes.saturating_add(finding.text_bytes());
        if total_text_bytes > REPORT_TEXT_BYTES_TOTAL_MAX {
            return Err(format!(
                "review findings exceed total payload limit of {REPORT_TEXT_BYTES_TOTAL_MAX} bytes"
            ));
        }
    }
    let mut seen_replies = BTreeSet::new();
    let mut seen_reply_comments = BTreeSet::new();
    for reply in thread_replies {
        if !seen_replies.insert(reply.id.as_str()) {
            return Err(format!("duplicate reply id {:?}", reply.id.as_str()));
        }
        if !seen_reply_comments.insert(reply.comment_id) {
            return Err(format!(
                "duplicate reply for thread comment_id {}",
                reply.comment_id
            ));
        }
        total_text_bytes = total_text_bytes.saturating_add(reply.text_bytes());
        if total_text_bytes > REPORT_TEXT_BYTES_TOTAL_MAX {
            return Err(format!(
                "review findings exceed total payload limit of {REPORT_TEXT_BYTES_TOTAL_MAX} bytes"
            ));
        }
    }
    if let Some(ack) = draft_ack {
        total_text_bytes = total_text_bytes.saturating_add(ack.text_bytes());
        if total_text_bytes > REPORT_TEXT_BYTES_TOTAL_MAX {
            return Err(format!(
                "review findings exceed total payload limit of {REPORT_TEXT_BYTES_TOTAL_MAX} bytes"
            ));
        }
    }
    assert!(findings.len() <= FINDINGS_MAX);
    assert!(thread_replies.len() <= THREAD_REPLIES_MAX);
    assert!(total_text_bytes <= REPORT_TEXT_BYTES_TOTAL_MAX);
    Ok(())
}

fn validate_path_component(field: &str, component: &str) -> Result<(), String> {
    let mut parts = Path::new(component).components();
    let single_normal = matches!(parts.next(), Some(Component::Normal(_)))
        && parts.next().is_none()
        && !component.contains('/')
        && !component.contains('\\');
    if !single_normal {
        return Err(format!(
            "review folder {field} {component:?} is not a safe path component"
        ));
    }
    Ok(())
}

pub fn pr_reviews_dir(state_dir: &Path, pr: &GitHubPullPage) -> Result<PathBuf, String> {
    let owner = pr.repository().owner().to_ascii_lowercase();
    let repo = pr.repository().name().to_ascii_lowercase();
    let number = pr.number().get().to_string();
    for (field, component) in [
        ("owner", owner.as_str()),
        ("repo", repo.as_str()),
        ("number", number.as_str()),
    ] {
        validate_path_component(field, component)?;
    }
    let root = state_dir.join(REVIEWS_DIR);
    let dir = root.join(owner).join(repo).join(number);
    assert!(dir.starts_with(state_dir));
    assert!(dir.starts_with(&root));
    Ok(dir)
}

pub fn review_dir(
    state_dir: &Path,
    pr: &GitHubPullPage,
    head_sha: &GitOid,
) -> Result<PathBuf, String> {
    let pr_dir = pr_reviews_dir(state_dir, pr)?;
    let sha = head_sha.as_str();
    validate_path_component("head_sha", sha)?;
    let dir = pr_dir.join(sha);
    assert!(dir.starts_with(state_dir));
    assert!(dir.starts_with(&pr_dir));
    Ok(dir)
}

#[must_use]
pub fn extract_findings_summary(markdown: &str) -> Option<String> {
    let (bounded_input, _) = clamp_utf8(markdown, MARKDOWN_BYTES_MAX);
    let mut lines = bounded_input.lines().take(SUMMARY_LINES_MAX).peekable();
    while let Some(line) = lines.peek() {
        if line.trim().is_empty() {
            lines.next();
        } else {
            break;
        }
    }
    if let Some(first) = lines.peek() {
        let trimmed = first.trim();
        if trimmed.starts_with("# ") || is_summary_heading(trimmed) {
            lines.next();
        }
    }
    while let Some(line) = lines.peek() {
        if line.trim().is_empty() {
            lines.next();
        } else {
            break;
        }
    }
    if let Some(first) = lines.peek()
        && is_summary_heading(first.trim())
    {
        lines.next();
    }

    let mut summary_lines: Vec<String> = Vec::new();
    let mut accumulated_bytes = 0usize;
    let mut saw_text = false;
    let mut saw_blank_after_text = false;
    let mut in_fence: Option<(char, usize)> = None;
    for line in lines {
        let trimmed = line.trim();
        if let Some((fence_char, fence_len)) = in_fence {
            if is_closing_fence(trimmed, fence_char, fence_len) {
                in_fence = None;
            }
        } else if let Some(fence) = opening_fence(trimmed) {
            in_fence = Some(fence);
        } else {
            if trimmed.starts_with('#') {
                break;
            }
            if is_horizontal_rule(trimmed) {
                break;
            }
            if is_list_item(trimmed) && (!saw_text || saw_blank_after_text) {
                break;
            }
        }
        if trimmed.is_empty() && in_fence.is_none() {
            if saw_text {
                saw_blank_after_text = true;
                summary_lines.push(String::new());
                accumulated_bytes = accumulated_bytes.saturating_add(1);
            }
            continue;
        }
        saw_text = true;
        saw_blank_after_text = false;
        let line_clean: String = line
            .trim_end()
            .chars()
            .map(|ch| {
                if ch.is_control() && ch != '\t' {
                    ' '
                } else {
                    ch
                }
            })
            .collect();
        accumulated_bytes = accumulated_bytes.saturating_add(line_clean.len().saturating_add(1));
        summary_lines.push(line_clean);
        if accumulated_bytes >= PR_SUMMARY_BYTES_MAX {
            break;
        }
    }
    while summary_lines.last().is_some_and(String::is_empty) {
        summary_lines.pop();
    }
    let joined = summary_lines.join("\n");
    let trimmed = joined.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (bounded, _) = clamp_utf8(trimmed, PR_SUMMARY_BYTES_MAX);
    assert_ne!(bounded, "");
    assert!(bounded.len() <= PR_SUMMARY_BYTES_MAX);
    Some(bounded.to_owned())
}

fn opening_fence(trimmed: &str) -> Option<(char, usize)> {
    let first = trimmed.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|&ch| ch == first).count();
    (count >= 3).then_some((first, count))
}

fn is_closing_fence(trimmed: &str, fence_char: char, min_len: usize) -> bool {
    let count = trimmed.chars().take_while(|&ch| ch == fence_char).count();
    count >= min_len && trimmed[count * fence_char.len_utf8()..].trim().is_empty()
}

fn is_summary_heading(trimmed: &str) -> bool {
    let Some(rest) = trimmed.strip_prefix("## ") else {
        return false;
    };
    let lower = rest.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "summary" | "pr summary" | "pull request summary" | "overview" | "what this pr does"
    )
}

fn is_horizontal_rule(trimmed: &str) -> bool {
    if trimmed.len() < 3 {
        return false;
    }
    let dashes = trimmed.chars().all(|c| c == '-' || c == ' ') && trimmed.contains("---");
    let stars = trimmed.chars().all(|c| c == '*' || c == ' ') && trimmed.contains("***");
    dashes || stars
}

fn is_list_item(trimmed: &str) -> bool {
    if trimmed.starts_with("- ") || trimmed.starts_with("* ") {
        return true;
    }
    let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
    digits > 0 && trimmed.as_bytes()[digits..].starts_with(b". ")
}

#[must_use]
pub fn clamp_utf8(text: &str, bytes_max: usize) -> (&str, bool) {
    if text.len() <= bytes_max {
        return (text, false);
    }
    let end = text.floor_char_boundary(bytes_max);
    assert!(end <= bytes_max);
    assert!(text.is_char_boundary(end));
    (&text[..end], true)
}

#[must_use]
pub fn render_findings_markdown(report: &ReviewReport, pr_summary: Option<&str>) -> String {
    assert!(report.findings.len() <= FINDINGS_MAX);
    let mut markdown = String::with_capacity(256 + report.findings.len() * 192);
    markdown.push_str("# Review Findings\n\n");
    let summary = pr_summary
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .or_else(|| report.summary_str().map(str::trim));
    if let Some(summary) = summary {
        markdown.push_str(summary);
        markdown.push_str("\n\n");
    }

    for tag in FindingTag::ordered_for(report.mode) {
        let matching: Vec<&ReviewFinding> = report
            .findings
            .iter()
            .filter(|finding| finding.tag() == tag)
            .collect();
        let is_alt_primary = (report.mode == ReviewMode::OwnPr && tag == FindingTag::Comment)
            || (report.mode == ReviewMode::OthersPr && tag == FindingTag::Fix);
        if is_alt_primary && matching.is_empty() {
            continue;
        }
        writeln!(markdown, "## {}\n", tag.section_heading())
            .expect("writing to String is infallible");
        let mut wrote_any = false;
        for finding in matching {
            wrote_any = true;
            let mut flags = String::new();
            if finding.is_picked() {
                flags.push_str(" [picked]");
            }
            if finding.is_edited() {
                flags.push_str(" [edited]");
            }
            if finding.is_skipped() {
                flags.push_str(" [skipped]");
            }
            if finding.is_posted() {
                flags.push_str(" [posted]");
            }
            if let Some(sha) = finding.fixed_sha() {
                let short = &sha.as_str()[..sha.as_str().len().min(7)];
                write!(flags, " [fixed: {short}]").expect("writing to String is infallible");
            }
            if finding.not_fixed_reason().is_some() {
                flags.push_str(" [not-fixed]");
            }
            if let Some(url) = finding.issue_url() {
                write!(flags, " [filed: {}]", url.issue_number())
                    .expect("writing to String is infallible");
            }
            writeln!(
                markdown,
                "- **`{}`** (`{}`, {}, `{}`){} — {}",
                finding.id,
                finding.location_label(),
                finding.side,
                finding.skill,
                flags,
                finding.summary.as_str().trim(),
            )
            .expect("writing to String is infallible");
            if let Some(body) = finding.body_str() {
                for line in body.lines() {
                    if line.is_empty() {
                        markdown.push_str("  >\n");
                    } else {
                        writeln!(markdown, "  > {line}").expect("writing to String is infallible");
                    }
                }
            }
            if let Some(url) = finding.posted_url() {
                writeln!(markdown, "  - Posted: {url}").expect("writing to String is infallible");
            }
            if let Some(sha) = finding.fixed_sha() {
                writeln!(markdown, "  - Fixed in: {sha}").expect("writing to String is infallible");
            }
            if let Some(reason) = finding.not_fixed_reason() {
                writeln!(markdown, "  - Not fixed: {reason}")
                    .expect("writing to String is infallible");
            }
            if let Some(url) = finding.issue_url() {
                writeln!(markdown, "  - Issue: {url}").expect("writing to String is infallible");
            }
        }
        if !wrote_any {
            markdown.push_str("_None._\n");
        }
        markdown.push('\n');
    }
    if let Some(ack) = &report.draft_ack {
        markdown.push_str("## Draft ACK\n\n");
        let mut flags = String::new();
        if ack.is_edited() {
            flags.push_str(" [edited]");
        }
        if ack.is_posted() {
            flags.push_str(" [posted]");
        }
        writeln!(
            markdown,
            "- **`{}`**{}",
            ack.ack_line(&report.head_sha),
            flags
        )
        .expect("writing to String is infallible");
        if let Some(note) = ack.note_str() {
            for line in note.lines() {
                if line.is_empty() {
                    markdown.push_str("  >\n");
                } else {
                    writeln!(markdown, "  > {line}").expect("writing to String is infallible");
                }
            }
        }
        if let Some(url) = ack.posted_url() {
            writeln!(markdown, "  - Posted: {url}").expect("writing to String is infallible");
        }
        markdown.push('\n');
    }

    if !report.thread_replies.is_empty() {
        markdown.push_str("## Thread Replies\n\n");
        for reply in &report.thread_replies {
            let mut flags = String::new();
            if reply.is_picked() {
                flags.push_str(" [picked]");
            }
            if reply.is_edited() {
                flags.push_str(" [edited]");
            }
            if reply.is_posted() {
                flags.push_str(" [posted]");
            }
            writeln!(
                markdown,
                "- **`{}`** (`{}`, comment `{}`, `{}`){} — {}",
                reply.id,
                reply.location_label(),
                reply.comment_id,
                reply.status,
                flags,
                reply.reason.as_str().trim(),
            )
            .expect("writing to String is infallible");
            if let Some(body) = reply.body_str() {
                for line in body.lines() {
                    if line.is_empty() {
                        markdown.push_str("  >\n");
                    } else {
                        writeln!(markdown, "  > {line}").expect("writing to String is infallible");
                    }
                }
            }
            if let Some(url) = reply.posted_url() {
                writeln!(markdown, "  - Posted: {url}").expect("writing to String is infallible");
            }
        }
        markdown.push('\n');
    }

    markdown
}

#[must_use]
pub fn format_followup_issue_body(
    pr: &GitHubPullPage,
    head_sha: &GitOid,
    finding: &ReviewFinding,
) -> String {
    let summary = finding.summary().as_str().trim();
    assert_ne!(summary, "");
    let note = finding
        .body_str()
        .map(str::trim)
        .filter(|text| !text.is_empty());
    let short = &head_sha.as_str()[..head_sha.as_str().len().min(7)];
    let mut out = String::with_capacity(256 + summary.len() + note.map_or(0, str::len));
    out.push_str(summary);
    if let Some(note) = note
        && note != summary
    {
        out.push_str("\n\n");
        out.push_str(note);
    }
    out.push_str("\n\n### Context\n");
    writeln!(out, "- **Pull request**: {} (`{short}`)", pr.url())
        .expect("writing to String is infallible");
    writeln!(
        out,
        "- **Location**: `{}` (`{}`)",
        finding.location_label(),
        finding.side()
    )
    .expect("writing to String is infallible");
    writeln!(
        out,
        "- **Finding**: `{}` (`{}`)",
        finding.id(),
        finding.skill()
    )
    .expect("writing to String is infallible");
    assert!(out.contains(pr.url()));
    assert!(out.contains(finding.path().as_str()));
    out
}

pub fn preserve_edited_findings(
    previous: &ReviewReport,
    incoming: &mut ReviewReport,
) -> Result<bool, String> {
    assert!(previous.findings.len() <= FINDINGS_MAX);
    assert!(incoming.findings.len() <= FINDINGS_MAX);
    if previous.mode != incoming.mode {
        return Ok(false);
    }

    let mut merged = incoming.findings.clone();
    let mut changed = false;
    let mut matched_incoming = BTreeSet::new();
    let mut matched_previous = BTreeSet::new();
    let mut append = Vec::new();

    for (previous_index, previous_finding) in previous.findings.iter().enumerate() {
        if !previous_finding.is_user_curated() {
            continue;
        }
        if let Some(target_index) = merged.iter().enumerate().find_map(|(idx, candidate)| {
            (!matched_incoming.contains(&idx)
                && candidate.id == previous_finding.id
                && same_finding_location(candidate, previous_finding))
            .then_some(idx)
        }) {
            assert!(matched_incoming.insert(target_index));
            assert!(matched_previous.insert(previous_index));
            if merge_preserved_finding(incoming.mode, previous_finding, &mut merged[target_index]) {
                changed = true;
            }
        }
    }

    for (previous_index, previous_finding) in previous.findings.iter().enumerate() {
        if matched_previous.contains(&previous_index) || !previous_finding.is_terminal() {
            continue;
        }
        if let Some(target_index) = merged.iter().enumerate().find_map(|(idx, candidate)| {
            (!matched_incoming.contains(&idx)
                && candidate.id == previous_finding.id
                && same_finding_file(candidate, previous_finding))
            .then_some(idx)
        }) {
            assert!(matched_incoming.insert(target_index));
            assert!(matched_previous.insert(previous_index));
            if merge_preserved_finding(incoming.mode, previous_finding, &mut merged[target_index]) {
                changed = true;
            }
            assert!(merged[target_index].is_terminal());
        }
    }

    for (previous_index, previous_finding) in previous.findings.iter().enumerate() {
        if matched_previous.contains(&previous_index) || !previous_finding.is_user_curated() {
            continue;
        }
        let target_index = merged.iter().enumerate().find_map(|(idx, candidate)| {
            (!matched_incoming.contains(&idx) && same_finding_location(candidate, previous_finding))
                .then_some(idx)
        });

        if let Some(idx) = target_index {
            assert!(matched_incoming.insert(idx));
            if merge_preserved_finding(incoming.mode, previous_finding, &mut merged[idx]) {
                changed = true;
            }
        } else {
            append.push(previous_finding.clone());
        }
    }

    let mut existing_ids: BTreeSet<String> = merged
        .iter()
        .map(|finding| finding.id.as_str().to_owned())
        .collect();

    for mut kept in append {
        if merged.len() >= FINDINGS_MAX {
            return Err(format!(
                "preserving curated findings exceeds limit of {FINDINGS_MAX} findings"
            ));
        }
        if existing_ids.contains(kept.id.as_str()) {
            let mut reassigned = None;
            for suffix in 2u32..=(FINDING_ID_DEDUPE_ATTEMPTS_MAX + 1) {
                let suffix_str = format!("-{suffix}");
                let prefix_bytes_max = FINDING_ID_BYTES_MAX.saturating_sub(suffix_str.len());
                let (prefix, _) = clamp_utf8(kept.id.as_str(), prefix_bytes_max);
                let candidate = format!("{}{suffix_str}", prefix.trim_end());
                if !existing_ids.contains(&candidate)
                    && let Ok(id) = FindingId::parse(&candidate)
                {
                    reassigned = Some(id);
                    break;
                }
            }
            let Some(id) = reassigned else {
                return Err(format!(
                    "finding {}: could not assign unique id while preserving edits",
                    kept.id
                ));
            };
            kept.id = id;
        }
        assert!(existing_ids.insert(kept.id.as_str().to_owned()));
        merged.push(kept);
        changed = true;
    }
    let mut merged_replies = incoming.thread_replies.clone();
    let same_commit_followup = incoming.previous_head_sha.as_ref() == Some(&incoming.head_sha);
    for previous_reply in &previous.thread_replies {
        if !previous_reply.is_user_curated() {
            continue;
        }
        if let Some(target) = merged_replies
            .iter_mut()
            .find(|candidate| candidate.comment_id == previous_reply.comment_id)
        {
            if previous_reply.is_posted()
                && same_commit_followup
                && target.body != previous_reply.body
            {
                continue;
            }
            if target.body != previous_reply.body {
                target.body.clone_from(&previous_reply.body);
                changed = true;
            }
            if target.edited != previous_reply.edited {
                target.edited = previous_reply.edited;
                changed = true;
            }
            if target.state != previous_reply.state {
                target.state = previous_reply.state.clone();
                changed = true;
            }
        }
    }
    let mut merged_ack = incoming.draft_ack.clone();
    if let Some(previous_ack) = &previous.draft_ack
        && (previous_ack.is_posted() || (previous_ack.is_edited() && incoming.draft_ack.is_some()))
        && merged_ack.as_ref() != Some(previous_ack)
    {
        merged_ack = Some(previous_ack.clone());
        changed = true;
    }
    validate_report_parts(
        incoming.mode,
        incoming.summary.as_ref(),
        incoming.next_step,
        &merged,
        &merged_replies,
        merged_ack.as_ref(),
    )?;
    incoming.findings = merged;
    incoming.thread_replies = merged_replies;
    incoming.draft_ack = merged_ack;
    assert!(incoming.findings.len() <= FINDINGS_MAX);
    assert!(incoming.thread_replies.len() <= THREAD_REPLIES_MAX);
    Ok(changed)
}

fn same_finding_location(left: &ReviewFinding, right: &ReviewFinding) -> bool {
    same_finding_file(left, right) && left.lines.line() == right.lines.line()
}

fn same_finding_file(left: &ReviewFinding, right: &ReviewFinding) -> bool {
    left.path == right.path && left.side == right.side
}

fn merge_preserved_finding(
    mode: ReviewMode,
    previous: &ReviewFinding,
    target: &mut ReviewFinding,
) -> bool {
    if previous.is_terminal() || previous.state.has_fix_outcome() {
        let mut changed = false;
        if target.lines != previous.lines {
            target.lines = previous.lines;
            changed = true;
        }
        if target.tag != previous.tag {
            target.tag = previous.tag;
            changed = true;
        }
        if target.body != previous.body {
            target.body.clone_from(&previous.body);
            changed = true;
        }
        if target.edited != previous.edited {
            target.edited = previous.edited;
            changed = true;
        }
        if target.state != previous.state {
            target.state = previous.state.clone();
            changed = true;
        }
        return changed;
    }
    if previous.is_edited() {
        let mut changed = false;
        if target.tag != previous.tag {
            target.tag = previous.tag;
            changed = true;
        }
        if target.body != previous.body {
            target.body.clone_from(&previous.body);
            changed = true;
        }
        if !target.edited {
            target.edited = true;
            changed = true;
        }
        if target.state != previous.state {
            target.state = previous.state.clone();
            changed = true;
        }
        return changed;
    }
    if previous.is_picked() != previous.tag.default_picked() && target.state != previous.state {
        if mode == ReviewMode::OthersPr && previous.is_picked() && target.body.is_none() {
            if previous.body.is_some() {
                target.body.clone_from(&previous.body);
            } else {
                return false;
            }
        }
        target.state = previous.state.clone();
        return true;
    }
    false
}

struct Sha256 {
    state: [u32; 8],
    buffer: [u8; 64],
    buffer_len: usize,
    total_bytes: u64,
}

impl Sha256 {
    const INIT: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    fn new() -> Sha256 {
        Sha256 {
            state: Sha256::INIT,
            buffer: [0; 64],
            buffer_len: 0,
            total_bytes: 0,
        }
    }

    fn update_field(&mut self, bytes: &[u8]) {
        let len = u64::try_from(bytes.len()).expect("usize fits u64");
        self.update(&len.to_be_bytes());
        self.update(bytes);
    }

    fn update(&mut self, mut input: &[u8]) {
        self.total_bytes = self.total_bytes.wrapping_add(input.len() as u64);
        if self.buffer_len > 0 {
            let take = (64 - self.buffer_len).min(input.len());
            self.buffer[self.buffer_len..self.buffer_len + take].copy_from_slice(&input[..take]);
            self.buffer_len += take;
            input = &input[take..];
            if self.buffer_len == 64 {
                let block = self.buffer;
                self.compress(&block);
                self.buffer_len = 0;
            }
        }
        while input.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&input[..64]);
            self.compress(&block);
            input = &input[64..];
        }
        if !input.is_empty() {
            self.buffer[..input.len()].copy_from_slice(input);
            self.buffer_len = input.len();
        }
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut schedule = [0u32; 64];
        for (slot, chunk) in schedule.iter_mut().zip(block.as_chunks::<4>().0) {
            *slot = u32::from_be_bytes(*chunk);
        }
        for i in 16..64 {
            let s0 = schedule[i - 15].rotate_right(7)
                ^ schedule[i - 15].rotate_right(18)
                ^ (schedule[i - 15] >> 3);
            let s1 = schedule[i - 2].rotate_right(17)
                ^ schedule[i - 2].rotate_right(19)
                ^ (schedule[i - 2] >> 10);
            schedule[i] = schedule[i - 16]
                .wrapping_add(s0)
                .wrapping_add(schedule[i - 7])
                .wrapping_add(s1);
        }
        let [
            mut v0,
            mut v1,
            mut v2,
            mut v3,
            mut v4,
            mut v5,
            mut v6,
            mut v7,
        ] = self.state;
        for (&round_k, &word) in Sha256::K.iter().zip(&schedule) {
            let s1 = v4.rotate_right(6) ^ v4.rotate_right(11) ^ v4.rotate_right(25);
            let ch = (v4 & v5) ^ ((!v4) & v6);
            let temp1 = v7
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(round_k)
                .wrapping_add(word);
            let s0 = v0.rotate_right(2) ^ v0.rotate_right(13) ^ v0.rotate_right(22);
            let maj = (v0 & v1) ^ (v0 & v2) ^ (v1 & v2);
            let temp2 = s0.wrapping_add(maj);

            v7 = v6;
            v6 = v5;
            v5 = v4;
            v4 = v3.wrapping_add(temp1);
            v3 = v2;
            v2 = v1;
            v1 = v0;
            v0 = temp1.wrapping_add(temp2);
        }
        for (slot, delta) in self.state.iter_mut().zip([v0, v1, v2, v3, v4, v5, v6, v7]) {
            *slot = slot.wrapping_add(delta);
        }
    }

    fn finish_hex(mut self) -> String {
        let bit_len = self.total_bytes.wrapping_mul(8);
        self.update(&[0x80]);
        if self.buffer_len > 56 {
            let pad = [0u8; 64];
            let rem = 64 - self.buffer_len;
            self.update(&pad[..rem]);
        }
        let pad = [0u8; 56];
        let rem = 56 - self.buffer_len;
        self.update(&pad[..rem]);
        self.update(&bit_len.to_be_bytes());
        assert_eq!(self.buffer_len, 0);

        let mut out = String::with_capacity(REPORT_DIGEST_HEX_LEN);
        for word in self.state {
            let _ = write!(out, "{word:08x}");
        }
        assert_eq!(out.len(), REPORT_DIGEST_HEX_LEN);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA_A: &str = "0123456789abcdef0123456789abcdef01234567";
    const SHA_B: &str = "fedcba9876543210fedcba9876543210fedcba98";

    fn valid_json() -> String {
        format!(
            r#"{{
  "head_sha": "{SHA_A}",
  "summary": "Adds retry backoff to the client.",
  "findings": [
    {{
      "id": "f1",
      "tag": "comment",
      "skill": "thermo-nuclear",
      "path": "src/client.rs",
      "line": 42,
      "side": "RIGHT",
      "summary": "Retry loop overflows shift on attempt >= 64",
      "body": "should we cap the shift or use `saturating_mul` here?"
    }},
    {{
      "id": "f2",
      "tag": "follow-up",
      "skill": "make-illegal-states-unrepresentable",
      "path": "src/config.rs",
      "line": 18,
      "side": "RIGHT",
      "summary": "Timeout should be NonZeroU64",
      "body": "follow-up: make timeout NonZeroU64"
    }},
    {{
      "id": "f3",
      "tag": "drop",
      "skill": "both",
      "path": "src/old.rs",
      "line": 9,
      "side": "LEFT",
      "summary": "Already raised by @alice"
    }}
  ]
}}"#
        )
    }

    #[test]
    fn a_review_s_stage_says_what_is_next_for_it() {
        let fresh = ReviewReport::parse(&valid_json()).unwrap();
        assert_eq!(fresh.stage(), ReviewStage::ReadyToPost);
        assert!(fresh.stage().needs_you());

        let mut own = ReviewReport::parse(&valid_json()).unwrap();
        own.set_mode(ReviewMode::OwnPr).unwrap();
        assert_eq!(own.stage(), ReviewStage::Findings);

        let undrafted = format!(
            r#"{{"head_sha":"{SHA_A}","findings":[{{"id":"f1","tag":"follow-up","skill":"thermo-nuclear","path":"a.rs","line":1,"side":"RIGHT","summary":"later","body":"later","picked":true}}]}}"#
        );
        let mut undrafted = ReviewReport::parse(&undrafted).unwrap();
        assert_eq!(undrafted.stage(), ReviewStage::ReadyToPost);
        undrafted
            .set_finding_picked(&FindingId::parse("f1").unwrap(), false)
            .unwrap();
        assert_eq!(undrafted.stage(), ReviewStage::Findings);

        let posted = format!(
            r#"{{"head_sha":"{SHA_A}","findings":[{{"id":"f1","tag":"comment","skill":"thermo-nuclear","path":"a.rs","line":1,"side":"RIGHT","summary":"bug","body":"fix?","posted_url":"https://github.com/o/r/pull/1#discussion_r1"}}]}}"#
        );
        let posted = ReviewReport::parse(&posted).unwrap();
        assert_eq!(posted.stage(), ReviewStage::Posted);
        assert!(!posted.stage().needs_you());

        let acking = format!(
            r#"{{"head_sha":"{SHA_A}","next_step":"ack","findings":[],"draft_ack":{{"kind":"ack"}}}}"#
        );
        assert_eq!(
            ReviewReport::parse(&acking).unwrap().stage(),
            ReviewStage::ReadyToPost
        );
        let acked = format!(
            r#"{{"head_sha":"{SHA_A}","next_step":"ack","findings":[],"draft_ack":{{"kind":"ack","posted_url":"https://github.com/o/r/pull/1#pullrequestreview-9"}}}}"#
        );
        let acked = ReviewReport::parse(&acked).unwrap();
        assert_eq!(acked.stage(), ReviewStage::Acked);
        let mut stages = ReviewStage::ALL;
        stages.sort();
        assert_eq!(stages, ReviewStage::ALL, "stages sort in the order shown");
    }

    #[test]
    fn parses_valid_review_report_and_canonicalizes_skills() {
        let report = ReviewReport::parse(&valid_json()).unwrap();
        assert_eq!(report.head_sha().as_str(), SHA_A);
        assert_eq!(report.revision(), 0);
        assert_eq!(report.findings().len(), 3);
        assert_eq!(report.findings()[0].tag(), FindingTag::Comment);
        assert_eq!(report.findings()[0].skill().as_str(), "thermo-nuclear");
        assert_eq!(report.findings()[1].tag(), FindingTag::FollowUp);
        assert_eq!(
            report.findings()[1].skill().as_str(),
            "make-illegal-states-unrepresentable"
        );
        assert_eq!(report.findings()[2].tag(), FindingTag::Drop);
        assert_eq!(report.findings()[2].skill().as_str(), "both");
        assert_eq!(report.findings()[2].side(), DiffSide::Left);

        assert_eq!(
            FindingSkill::parse("/tigerstyle").unwrap().as_str(),
            "tigerstyle"
        );
        assert_eq!(
            FindingSkill::parse("tigerstyle, /thermo-nuclear-review")
                .unwrap()
                .as_str(),
            "tigerstyle, thermo-nuclear-review"
        );
        assert!(FindingSkill::parse("").is_err());
        assert!(FindingSkill::parse("tigerstyle, ").is_err());
        assert!(FindingSkill::parse("tigerstyle, tigerstyle").is_err());

        let artifact = ReviewArtifact::new(SkillName::parse("plugin:my-review").unwrap());
        assert_eq!(artifact.file_name(), "audit-plugin%3amy-review.md");
        assert_eq!(artifact.legacy_file_name(), None);
        let legacy: ReviewArtifact = serde_json::from_str("\"illegal-states\"").unwrap();
        assert_eq!(legacy.skill_name(), "make-illegal-states-unrepresentable");
        assert_eq!(legacy.stage_label(), "illegal-states");
        assert_eq!(legacy.legacy_file_name(), Some("illegal-states.md"));
        let encoded_artifact = serde_json::to_string(&artifact).unwrap();
        assert_eq!(
            serde_json::from_str::<ReviewArtifact>(&encoded_artifact).unwrap(),
            artifact
        );
        assert!(
            serde_json::from_value::<ReviewArtifact>(serde_json::json!({
                "skill": "tigerstyle",
                "extra": 1
            }))
            .is_err()
        );
        let from_skill = FindingSkill::from_skill(artifact.skill());
        assert_eq!(
            FindingSkill::parse(from_skill.as_str()).unwrap(),
            from_skill
        );

        let expected = GitOid::parse(SHA_A).unwrap();
        assert_eq!(report.validate_for_head(&expected), Ok(()));
        let other = GitOid::parse(SHA_B).unwrap();
        assert!(report.validate_for_head(&other).is_err());

        let encoded = serde_json::to_string_pretty(&report).unwrap();
        let round_tripped = ReviewReport::parse(&encoded).unwrap();
        assert_eq!(round_tripped, report);
    }

    #[test]
    fn rejects_invalid_review_reports_and_illegal_lifecycle_states() {
        let missing_body = format!(
            r#"{{"head_sha":"{SHA_A}","findings":[{{"id":"f1","tag":"comment","skill":"thermo-nuclear","path":"a.rs","line":1,"side":"RIGHT","summary":"bug"}}]}}"#
        );
        assert!(ReviewReport::parse(&missing_body).is_err());

        let empty_non_comment_body = format!(
            r#"{{"head_sha":"{SHA_A}","findings":[{{"id":"f1","tag":"drop","skill":"thermo-nuclear","path":"a.rs","line":1,"side":"RIGHT","summary":"dup","body":"   "}}]}}"#
        );
        assert!(ReviewReport::parse(&empty_non_comment_body).is_err());

        let posted_drop = format!(
            r#"{{"head_sha":"{SHA_A}","findings":[{{"id":"f1","tag":"drop","skill":"thermo-nuclear","path":"a.rs","line":1,"side":"RIGHT","summary":"dup","posted_url":"https://github.com/o/r/pull/1#r1"}}]}}"#
        );
        assert!(ReviewReport::parse(&posted_drop).is_err());

        let posted_and_skipped = format!(
            r#"{{"head_sha":"{SHA_A}","findings":[{{"id":"f1","tag":"comment","skill":"thermo-nuclear","path":"a.rs","line":1,"side":"RIGHT","summary":"bug","body":"fix?","skipped":true,"posted_url":"https://github.com/o/r/pull/1#r1"}}]}}"#
        );
        assert!(ReviewReport::parse(&posted_and_skipped).is_err());

        let dup_id = format!(
            r#"{{"head_sha":"{SHA_A}","findings":[
                {{"id":"f1","tag":"drop","skill":"thermo-nuclear","path":"a.rs","line":1,"side":"RIGHT","summary":"a"}},
                {{"id":"f1","tag":"drop","skill":"illegal-states","path":"b.rs","line":2,"side":"RIGHT","summary":"b"}}
            ]}}"#
        );
        assert!(ReviewReport::parse(&dup_id).is_err());

        let traversal = format!(
            r#"{{"head_sha":"{SHA_A}","findings":[{{"id":"f1","tag":"drop","skill":"thermo-nuclear","path":"../etc/passwd","line":1,"side":"RIGHT","summary":"a"}}]}}"#
        );
        assert!(ReviewReport::parse(&traversal).is_err());

        let zero_line = format!(
            r#"{{"head_sha":"{SHA_A}","findings":[{{"id":"f1","tag":"drop","skill":"thermo-nuclear","path":"a.rs","line":0,"side":"RIGHT","summary":"a"}}]}}"#
        );
        assert!(ReviewReport::parse(&zero_line).is_err());

        let bad_range = format!(
            r#"{{"head_sha":"{SHA_A}","findings":[{{"id":"f1","tag":"drop","skill":"thermo-nuclear","path":"a.rs","start_line":5,"line":5,"side":"RIGHT","summary":"a"}}]}}"#
        );
        assert!(ReviewReport::parse(&bad_range).is_err());

        let extra = format!(r#"{{"head_sha":"{SHA_A}","findings":[],"unexpected":1}}"#);
        assert!(ReviewReport::parse(&extra).is_err());

        assert!(serde_json::from_str::<ReviewReport>(&missing_body).is_err());
        assert!(serde_json::from_str::<ReviewReport>(&dup_id).is_err());
    }

    #[test]
    fn builds_review_dir_under_state_folder() {
        let pr = GitHubPullPage::parse("https://github.com/lorenzolfm/lune/pull/1085").unwrap();
        let sha = GitOid::parse(SHA_A).unwrap();
        let dir = review_dir(Path::new("/state/lune"), &pr, &sha).unwrap();
        assert_eq!(
            dir,
            PathBuf::from(format!("/state/lune/reviews/lorenzolfm/lune/1085/{SHA_A}"))
        );

        let mixed_case =
            GitHubPullPage::parse("https://github.com/LorenzoLFM/Lune/pull/1085").unwrap();
        let mixed_dir = review_dir(Path::new("/state/lune"), &mixed_case, &sha).unwrap();
        assert_eq!(mixed_dir, dir);
    }

    #[test]
    fn editing_picking_and_outcomes_protect_terminal_findings() {
        let mut report = ReviewReport::parse(&valid_json()).unwrap();
        let f1 = FindingId::parse("f1").unwrap();
        let f2 = FindingId::parse("f2").unwrap();
        let f3 = FindingId::parse("f3").unwrap();
        assert_eq!(report.mode(), ReviewMode::OthersPr);
        assert!(report.finding(&f1).unwrap().is_picked());
        assert!(!report.finding(&f2).unwrap().is_picked());
        assert!(!report.finding(&f3).unwrap().is_picked());
        assert!(
            report
                .finding(&f2)
                .unwrap()
                .needs_draft_to_pick(ReviewMode::OthersPr)
        );
        assert!(
            report
                .finding(&f3)
                .unwrap()
                .needs_draft_to_pick(ReviewMode::OthersPr)
        );
        assert!(!report.finding(&f1).unwrap().is_edited());
        assert!(report.edit_finding_draft(&f1, "   \n ").is_err());
        report.edit_finding_draft(&f1, "line 1\nline 2").unwrap();
        assert!(report.finding(&f1).unwrap().is_edited());
        assert_eq!(
            report.finding(&f1).unwrap().body_str(),
            Some("line 1\nline 2")
        );

        assert_eq!(report.finding(&f3).unwrap().tag(), FindingTag::Drop);
        assert!(report.finding(&f3).unwrap().body().is_none());
        assert!(report.toggle_finding_picked(&f3).is_err());
        report
            .pick_finding_with_draft(&f3, "actually worth mentioning?")
            .unwrap();
        assert_eq!(report.finding(&f3).unwrap().tag(), FindingTag::Drop);
        assert!(report.finding(&f3).unwrap().is_picked());
        assert!(report.finding(&f3).unwrap().is_edited());
        assert!(report.finding(&f3).unwrap().is_postable());
        assert_eq!(
            report.finding(&f3).unwrap().body_str(),
            Some("actually worth mentioning?")
        );

        assert!(!report.toggle_finding_picked(&f1).unwrap());
        assert!(!report.finding(&f1).unwrap().is_picked());
        assert!(report.finding(&f1).unwrap().is_skipped());
        assert!(report.validate().is_ok());

        let posted_json = format!(
            r#"{{"head_sha":"{SHA_A}","findings":[{{"id":"p1","tag":"comment","skill":"thermo-nuclear","path":"a.rs","line":1,"side":"RIGHT","summary":"bug","body":"fix?","posted_url":"https://github.com/o/r/pull/1#r1"}}]}}"#
        );
        let mut posted = ReviewReport::parse(&posted_json).unwrap();
        let p1 = FindingId::parse("p1").unwrap();
        assert!(posted.edit_finding_draft(&p1, "new text").is_err());
        assert!(posted.toggle_finding_picked(&p1).is_err());
        assert!(posted.pick_finding_with_draft(&p1, "new text").is_err());

        let own_json = format!(
            r#"{{"head_sha":"{SHA_A}","mode":"own-pr","findings":[{{"id":"f1","tag":"fix","skill":"thermo-nuclear","path":"a.rs","line":1,"side":"RIGHT","summary":"overflow","body":"use saturating_add"}},{{"id":"f2","tag":"follow-up","skill":"illegal-states","path":"b.rs","line":9,"side":"RIGHT","summary":"tighten type"}}]}}"#
        );
        let mut own = ReviewReport::parse(&own_json).unwrap();
        assert_eq!(own.mode(), ReviewMode::OwnPr);
        assert!(own.finding(&f1).unwrap().is_picked());
        assert!(!own.finding(&f2).unwrap().is_picked());
        assert!(
            !own.finding(&f2)
                .unwrap()
                .needs_draft_to_pick(ReviewMode::OwnPr)
        );
        assert!(own.toggle_finding_picked(&f2).unwrap());
        assert_eq!(own.picked_count(), 2);
        assert_eq!(own.postable_comments().count(), 0);

        let outcomes = FixOutcomesReport::parse(&format!(
            r#"{{"outcomes":[{{"id":"f1","status":"fixed","sha":"{SHA_B}"}},{{"id":"f2","status":"not-fixed","reason":"needs breaking API change"}}]}}"#
        ))
        .unwrap();
        own.apply_fix_outcomes(&outcomes, &[f1.clone(), f2.clone()])
            .unwrap();
        assert!(own.finding(&f1).unwrap().is_fixed());
        assert_eq!(
            own.finding(&f1).unwrap().fixed_sha().map(GitOid::as_str),
            Some(SHA_B)
        );
        assert!(!own.finding(&f1).unwrap().is_picked());
        assert!(own.toggle_finding_picked(&f1).is_err());
        assert!(own.edit_finding_draft(&f1, "nope").is_err());
        assert_eq!(
            own.finding(&f2)
                .unwrap()
                .not_fixed_reason()
                .map(FindingSummary::as_str),
            Some("needs breaking API change")
        );
        assert!(!own.finding(&f2).unwrap().is_picked());
        assert!(own.toggle_finding_picked(&f2).unwrap());
    }

    #[test]
    fn renders_findings_markdown_and_round_trips_pr_summary() {
        let mut report = ReviewReport::parse(&valid_json()).unwrap();
        let f1 = FindingId::parse("f1").unwrap();
        report
            .edit_finding_draft(&f1, "first line\nsecond line")
            .unwrap();
        report.toggle_finding_picked(&f1).unwrap();

        let summary = "Adds retry backoff to the client.\nKeeps jitter bounded.";
        let md = render_findings_markdown(&report, Some(summary));
        assert!(md.contains("## Comments"));
        assert!(md.contains("## Follow-ups"));
        assert!(md.contains("## Dropped"));
        assert!(md.contains("[edited] [skipped]"));
        assert!(md.contains("  > first line\n  > second line"));
        assert_eq!(extract_findings_summary(&md).as_deref(), Some(summary));

        let custom =
            "# PR #42 Findings\n\n## Summary\nFixes a race in shutdown.\n\n## Comments\n- item\n";
        assert_eq!(
            extract_findings_summary(custom).as_deref(),
            Some("Fixes a race in shutdown.")
        );
    }

    #[test]
    fn preserves_edited_skipped_and_posted_findings_across_later_triage_run() {
        let prev_json = format!(
            r#"{{
  "head_sha": "{SHA_A}",
  "summary": "Adds retry backoff.",
  "findings": [
    {{
      "id": "f1",
      "tag": "comment",
      "skill": "thermo-nuclear",
      "path": "src/client.rs",
      "line": 42,
      "side": "RIGHT",
      "summary": "overflow",
      "body": "my hand-written draft",
      "edited": true
    }},
    {{
      "id": "f2",
      "tag": "comment",
      "skill": "illegal-states",
      "path": "src/config.rs",
      "line": 18,
      "side": "RIGHT",
      "summary": "already posted",
      "body": "posted comment",
      "posted_url": "https://github.com/o/r/pull/1#r1"
    }},
    {{
      "id": "f3",
      "tag": "comment",
      "skill": "both",
      "path": "src/old.rs",
      "line": 9,
      "side": "LEFT",
      "summary": "skipped by user",
      "body": "skip this",
      "skipped": true
    }}
  ]
}}"#
        );
        let previous = ReviewReport::parse(&prev_json).unwrap();
        let incoming_json = format!(
            r#"{{
  "head_sha": "{SHA_A}",
  "summary": "Adds retry backoff.",
  "findings": [
    {{
      "id": "f1",
      "tag": "comment",
      "skill": "thermo-nuclear",
      "path": "src/client.rs",
      "line": 42,
      "side": "RIGHT",
      "summary": "overflow",
      "body": "agent rewrote this"
    }}
  ]
}}"#
        );
        let mut incoming = ReviewReport::parse(&incoming_json).unwrap();

        assert!(preserve_edited_findings(&previous, &mut incoming).unwrap());
        let f1 = FindingId::parse("f1").unwrap();
        let f2 = FindingId::parse("f2").unwrap();
        let f3 = FindingId::parse("f3").unwrap();
        assert_eq!(
            incoming.finding(&f1).unwrap().body_str(),
            Some("my hand-written draft")
        );
        assert!(incoming.finding(&f1).unwrap().is_edited());
        assert_eq!(
            incoming
                .finding(&f2)
                .unwrap()
                .posted_url()
                .map(ReviewLink::as_str),
            Some("https://github.com/o/r/pull/1#r1")
        );
        assert!(incoming.finding(&f3).unwrap().is_skipped());
        assert!(incoming.validate().is_ok());
    }

    #[test]
    fn a_posted_finding_the_rerun_moved_a_line_stays_posted_and_is_not_postable_again() {
        let previous = ReviewReport::parse(&format!(
            r#"{{"head_sha":"{SHA_A}","findings":[{{"id":"f1","tag":"comment","skill":"thermo-nuclear","path":"a.rs","line":7,"side":"RIGHT","summary":"bug","body":"fix?","posted_url":"https://github.com/o/r/pull/1#r1"}}]}}"#
        ))
        .unwrap();
        let mut incoming = ReviewReport::parse(&format!(
            r#"{{"head_sha":"{SHA_A}","findings":[{{"id":"f1","tag":"comment","skill":"thermo-nuclear","path":"a.rs","line":8,"side":"RIGHT","summary":"bug","body":"fix?"}}]}}"#
        ))
        .unwrap();

        assert!(preserve_edited_findings(&previous, &mut incoming).unwrap());

        assert_eq!(incoming.findings().len(), 1);
        let kept = &incoming.findings()[0];
        assert!(kept.is_posted());
        assert!(!kept.is_postable());
        assert_eq!(kept.lines.line().get(), 7);
        assert!(incoming.validate().is_ok());

        let mut other_file = ReviewReport::parse(&format!(
            r#"{{"head_sha":"{SHA_A}","findings":[{{"id":"f1","tag":"comment","skill":"thermo-nuclear","path":"b.rs","line":8,"side":"RIGHT","summary":"bug","body":"fix?"}}]}}"#
        ))
        .unwrap();
        assert!(preserve_edited_findings(&previous, &mut other_file).unwrap());
        assert_eq!(other_file.findings().len(), 2);
        assert!(other_file.findings()[0].is_postable());
        assert!(other_file.findings()[1].is_posted());
    }

    #[test]
    fn preserve_edited_findings_matches_location_safely_and_handles_max_len_id_collisions() {
        let prev_json = format!(
            r#"{{
  "head_sha": "{SHA_A}",
  "findings": [
    {{
      "id": "old-id",
      "tag": "comment",
      "skill": "thermo-nuclear",
      "path": "src/client.rs",
      "line": 42,
      "side": "RIGHT",
      "summary": "a",
      "body": "edited via old-id",
      "edited": true
    }},
    {{
      "id": "f1",
      "tag": "comment",
      "skill": "thermo-nuclear",
      "path": "src/other.rs",
      "line": 10,
      "side": "RIGHT",
      "summary": "b",
      "body": "edited via exact f1",
      "edited": true
    }}
  ]
}}"#
        );
        let previous = ReviewReport::parse(&prev_json).unwrap();
        let incoming_json = format!(
            r#"{{
  "head_sha": "{SHA_A}",
  "findings": [
    {{
      "id": "f1",
      "tag": "comment",
      "skill": "thermo-nuclear",
      "path": "src/client.rs",
      "line": 42,
      "side": "RIGHT",
      "summary": "a",
      "body": "agent draft"
    }}
  ]
}}"#
        );
        let mut incoming = ReviewReport::parse(&incoming_json).unwrap();
        assert!(preserve_edited_findings(&previous, &mut incoming).unwrap());
        let f1 = FindingId::parse("f1").unwrap();
        let f1_deduped = FindingId::parse("f1-2").unwrap();
        assert_eq!(incoming.findings().len(), 2);
        assert_eq!(
            incoming.finding(&f1).unwrap().path().as_str(),
            "src/client.rs"
        );
        assert_eq!(
            incoming.finding(&f1).unwrap().body_str(),
            Some("edited via old-id")
        );
        assert_eq!(
            incoming.finding(&f1_deduped).unwrap().path().as_str(),
            "src/other.rs"
        );
        assert_eq!(
            incoming.finding(&f1_deduped).unwrap().body_str(),
            Some("edited via exact f1")
        );

        let max_id = "x".repeat(FINDING_ID_BYTES_MAX);
        let prev_max_json = format!(
            r#"{{
  "head_sha": "{SHA_A}",
  "findings": [
    {{
      "id": "{max_id}",
      "tag": "comment",
      "skill": "thermo-nuclear",
      "path": "src/client.rs",
      "line": 99,
      "side": "RIGHT",
      "summary": "a",
      "body": "kept edited",
      "edited": true
    }}
  ]
}}"#
        );
        let prev_max = ReviewReport::parse(&prev_max_json).unwrap();
        let mut inc_max = ReviewReport::parse(&prev_max_json).unwrap();
        assert!(!preserve_edited_findings(&prev_max, &mut inc_max).unwrap());

        let prev_two_json = format!(
            r#"{{
  "head_sha": "{SHA_A}",
  "findings": [
    {{
      "id": "{max_id}",
      "tag": "comment",
      "skill": "thermo-nuclear",
      "path": "src/client.rs",
      "line": 42,
      "side": "RIGHT",
      "summary": "a",
      "body": "kept edited",
      "edited": true
    }}
  ]
}}"#
        );
        let prev_one = ReviewReport::parse(&prev_two_json).unwrap();
        let inc_same_id_diff_line = format!(
            r#"{{
  "head_sha": "{SHA_A}",
  "findings": [
    {{
      "id": "{max_id}",
      "tag": "comment",
      "skill": "thermo-nuclear",
      "path": "src/client.rs",
      "line": 99,
      "side": "RIGHT",
      "summary": "a",
      "body": "incoming"
    }}
  ]
}}"#
        );
        let mut inc_same = ReviewReport::parse(&inc_same_id_diff_line).unwrap();
        assert!(preserve_edited_findings(&prev_one, &mut inc_same).unwrap());
        assert_eq!(inc_same.findings().len(), 2);
        assert_eq!(
            inc_same
                .finding(&FindingId::parse(&max_id).unwrap())
                .unwrap()
                .body_str(),
            Some("incoming")
        );
        assert_eq!(
            inc_same.findings()[1].id().as_str().len(),
            FINDING_ID_BYTES_MAX
        );
        assert!(inc_same.findings()[1].id().as_str().ends_with("-2"));
        assert_eq!(inc_same.findings()[1].body_str(), Some("kept edited"));
        assert!(inc_same.validate().is_ok());

        let mut prev_other = ReviewReport::parse(&prev_two_json).unwrap();
        let mut second = prev_other.findings[0].clone();
        second.id =
            FindingId::parse(&format!("{}y", "x".repeat(FINDING_ID_BYTES_MAX - 1))).unwrap();
        second.lines = LineRange::single(NonZeroU32::new(88).unwrap());
        prev_other.findings.push(second);
        let mut inc_collide = ReviewReport::parse(&inc_same_id_diff_line).unwrap();
        assert!(preserve_edited_findings(&prev_other, &mut inc_collide).unwrap());
        assert_eq!(inc_collide.findings().len(), 3);
        assert!(inc_collide.validate().is_ok());
    }

    #[test]
    fn rejects_invalid_skill_summary_posted_url_and_total_payload() {
        assert!(FindingSkill::parse("//////both").is_err());
        assert!(FindingSkill::parse(&"a".repeat(FINDING_SKILL_BYTES_MAX + 1)).is_err());
        assert_eq!(FindingSkill::parse("/both").unwrap().as_str(), "both");

        assert!(FindingSummary::parse("line1\nline2").is_err());
        assert!(FindingBody::parse("bad\x1b[31mred").is_err());
        assert!(ReportSummary::parse("bad\x07bell").is_err());
        assert!(ReviewLink::parse("https://").is_err());
        assert!(ReviewLink::parse("https:///path").is_err());
        assert!(ReviewLink::parse("https://?foo").is_err());
        assert!(ReviewLink::parse("https://@evil.com").is_err());
        assert!(
            ReviewLink::parse("https://evil.example/acme/widget/pull/42#discussion_r1").is_err()
        );
        assert!(ReviewLink::parse("https://github.com/o/r/pull/1(x)").is_err());
        assert!(ReviewLink::parse("https://github.com/o/r/pull/1#r1").is_ok());
        assert!(
            ReviewReport::parse(&format!(
                r#"{{"head_sha":"{SHA_A}","findings":[],"pending_post":{{"finding_ids":["f1"]}}}}"#
            ))
            .is_err()
        );

        let head = GitOid::parse(SHA_A).unwrap();
        let chunk = FindingBody::parse(&"a".repeat(FINDING_BODY_BYTES_MAX)).unwrap();
        let needed = REPORT_TEXT_BYTES_TOTAL_MAX / FINDING_BODY_BYTES_MAX + 2;
        let mut findings = Vec::new();
        for index in 0..needed {
            findings.push(
                ReviewFinding::new(
                    FindingId::parse(&format!("f{index}")).unwrap(),
                    FindingTag::Comment,
                    FindingSkill::parse("thermo-nuclear").unwrap(),
                    ReviewPath::parse("src/lib.rs").unwrap(),
                    LineRange::single(NonZeroU32::new(1).unwrap()),
                    DiffSide::Right,
                    FindingSummary::parse("summary").unwrap(),
                    Some(chunk.clone()),
                    false,
                    FindingState::Pending { picked: true },
                )
                .unwrap(),
            );
        }
        assert!(ReviewReport::new(head, None, findings).is_err());
    }

    #[test]
    fn extract_findings_summary_caps_output_at_utf8_boundary_and_handles_fences() {
        let mut huge = String::from("# Review Findings\n\n");
        let line = "é".repeat(500);
        for _ in 0..40 {
            huge.push_str(&line);
            huge.push('\n');
        }
        let summary = extract_findings_summary(&huge).unwrap();
        assert!(summary.len() <= PR_SUMMARY_BYTES_MAX);

        let with_fence = "# Review Findings\n\nAdds check:\n```bash\n# comment inside fence\necho ok\n```\n\n## Comments\n- f1\n";
        let extracted = extract_findings_summary(with_fence).unwrap();
        assert!(extracted.contains("# comment inside fence"), "{extracted}");
        assert!(!extracted.contains("## Comments"), "{extracted}");

        let with_esc = "# Review Findings\n\nClean\x1b]52;c;abc\x07summary.\n";
        let clean = extract_findings_summary(with_esc).unwrap();
        assert!(!clean.contains('\x1b'));
        assert!(!clean.contains('\x07'));
    }

    #[test]
    fn sha256_matches_standard_test_vectors() {
        assert_eq!(
            Sha256::new().finish_hex(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        let mut abc = Sha256::new();
        abc.update(b"abc");
        assert_eq!(
            abc.finish_hex(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn digest_changes_when_postable_comment_body_changes() {
        let a = ReviewReport::parse(&valid_json()).unwrap();
        let edited = valid_json().replace("saturating_mul", "checked_mul");
        let b = ReviewReport::parse(&edited).unwrap();
        assert_ne!(a.postable_digest(), b.postable_digest());
    }

    #[test]
    fn review_link_handles_case_and_www_drift_and_rejects_path_traversal() {
        let lower = GitHubPullPage::parse("https://github.com/acme/widget/pull/42").unwrap();
        let www = GitHubPullPage::parse("https://www.github.com/Acme/Widget/pull/42").unwrap();
        assert_eq!(lower, www);
        assert_eq!(www.url(), "https://github.com/Acme/Widget/pull/42");

        let canonical_link = ReviewLink::parse_for_pull(
            "https://github.com/Acme/Widget/pull/42#pullrequestreview-99",
            &lower,
        )
        .unwrap();
        assert!(canonical_link.belongs_to(&lower));
        assert!(canonical_link.belongs_to(&www));

        let bad_links = [
            "https://github.com/acme/widget/pull/42/../../../../settings/tokens",
            "https://github.com/acme/widget/pull/42/files",
            "https://github.com/acme/widget/pull/42#",
            "https://github.com/acme/widget/pull/0042#discussion_r1",
        ];
        for raw in bad_links {
            assert!(
                ReviewLink::parse(raw).is_err(),
                "expected invalid review link to be rejected: {raw}"
            );
        }
    }

    #[test]
    fn rejects_control_chars_and_holds_a_pending_post_finding() {
        assert!(FindingSummary::parse("bad\x1b[31mred").is_err());
        assert!(FindingSummary::parse("two\nlines").is_err());
        assert!(FindingBody::parse("bad\x1b[31mred").is_err());
        assert!(FindingBody::parse("two\nlines\tok").is_ok());

        assert!(serde_json::from_str::<PendingPost>(r#"{"finding_ids":[]}"#).is_err());
        assert!(serde_json::from_str::<PendingPost>(r#"{"finding_ids":["f1","f1"]}"#).is_err());

        let mut next = ReviewReport::parse(&format!(
            r#"{{"head_sha":"{SHA_A}","findings":[{{"id":"f1","tag":"comment","skill":"thermo-nuclear","path":"src/brand_new.rs","line":99,"side":"RIGHT","summary":"new bug","body":"new body"}}]}}"#
        ))
        .unwrap();
        let f1 = FindingId::parse("f1").unwrap();
        next.begin_post(vec![f1.clone()]).unwrap();
        assert!(
            next.set_comment_skipped(&f1, true).is_err(),
            "cannot skip finding while in pending_post"
        );
        assert!(next.mark_posted(&BTreeMap::new()).is_err());
    }

    #[test]
    fn enforces_mode_state_invariants_terminal_fixed_protection_and_parse_with_mode() {
        let own_with_posted = format!(
            r#"{{"head_sha":"{SHA_A}","mode":"own-pr","findings":[{{"id":"f1","tag":"comment","skill":"thermo-nuclear","path":"a.rs","line":1,"side":"RIGHT","summary":"s","body":"b","posted_url":"https://github.com/acme/widget/pull/1#discussion_r1"}}]}}"#
        );
        assert!(
            ReviewReport::parse(&own_with_posted).is_err(),
            "own-PR review must reject posted finding state"
        );

        let others_with_fixed = format!(
            r#"{{"head_sha":"{SHA_A}","mode":"others-pr","findings":[{{"id":"f1","tag":"fix","skill":"thermo-nuclear","path":"a.rs","line":1,"side":"RIGHT","summary":"s","fixed_sha":"{SHA_B}"}}]}}"#
        );
        assert!(
            ReviewReport::parse(&others_with_fixed).is_err(),
            "others-PR review must reject fixed finding state"
        );

        let own_without_mode_or_body = format!(
            r#"{{"head_sha":"{SHA_A}","findings":[{{"id":"f1","tag":"fix","skill":"thermo-nuclear","path":"a.rs","line":1,"side":"RIGHT","summary":"s"}}]}}"#
        );
        assert!(ReviewReport::parse(&own_without_mode_or_body).is_err());
        let parsed_own =
            ReviewReport::parse_with_mode(&own_without_mode_or_body, ReviewMode::OwnPr).unwrap();
        assert_eq!(parsed_own.mode(), ReviewMode::OwnPr);

        let f1 = FindingId::parse("f1").unwrap();
        let outcomes = FixOutcomesReport::parse(&format!(
            r#"{{"outcomes":[{{"id":"f1","status":"fixed","sha":"{SHA_B}"}}]}}"#
        ))
        .unwrap();

        let mut others = ReviewReport::parse(&valid_json()).unwrap();
        assert!(
            others
                .apply_fix_outcomes(&outcomes, std::slice::from_ref(&f1))
                .is_err(),
            "apply_fix_outcomes must refuse others-PR reviews"
        );

        let mut own = parsed_own;
        own.apply_fix_outcomes(&outcomes, std::slice::from_ref(&f1))
            .unwrap();
        let downgrade = FixOutcomesReport::parse(
            r#"{"outcomes":[{"id":"f1","status":"not-fixed","reason":"retry"}]}"#,
        )
        .unwrap();
        assert!(
            own.apply_fix_outcomes(&downgrade, std::slice::from_ref(&f1))
                .is_err(),
            "already-fixed terminal finding must not be overwritten"
        );

        let prev_others = ReviewReport::parse(&format!(
            r#"{{"head_sha":"{SHA_A}","findings":[{{"id":"f1","tag":"follow-up","skill":"illegal-states","path":"a.rs","line":1,"side":"RIGHT","summary":"s","body":"kept body","picked":true}}]}}"#
        ))
        .unwrap();
        let mut incoming_no_body = ReviewReport::parse(&format!(
            r#"{{"head_sha":"{SHA_A}","findings":[{{"id":"f1","tag":"follow-up","skill":"illegal-states","path":"a.rs","line":1,"side":"RIGHT","summary":"s"}}]}}"#
        ))
        .unwrap();
        assert!(preserve_edited_findings(&prev_others, &mut incoming_no_body).unwrap());
        assert!(incoming_no_body.finding(&f1).unwrap().is_picked());
        assert_eq!(
            incoming_no_body.finding(&f1).unwrap().body_str(),
            Some("kept body")
        );
    }

    #[test]
    fn follow_up_thread_replies_and_draft_ack_lifecycle_and_forged_url_rejection() {
        let page = GitHubPullPage::parse("https://github.com/cashubtc/cdk/pull/2736").unwrap();
        let raw_replies = format!(
            r#"{{
                "head_sha": "{SHA_B}",
                "previous_head_sha": "{SHA_A}",
                "next_step": "reply",
                "findings": [],
                "thread_replies": [
                    {{"id":"r1","comment_id":101,"path":"src/a.rs","line":10,"status":"addressed","reason":"fixed in commit","body":"ty"}},
                    {{"id":"r2","comment_id":102,"path":"src/b.rs","line":20,"status":"answered","reason":"author explained","body":"makes sense, ty"}},
                    {{"id":"r3","comment_id":103,"path":"src/c.rs","status":"ignored","reason":"still missing check","body":"still hits overflow?"}}
                ]
            }}"#
        );
        let mut report = ReviewReport::parse(&raw_replies).unwrap();
        assert_eq!(report.next_step(), Some(ReviewNextStep::Reply));
        assert_eq!(report.previous_head_sha().map(GitOid::as_str), Some(SHA_A));
        assert_eq!(report.postable_replies().count(), 3);
        let step = report.cycle_step_ready().unwrap();
        assert_eq!(
            step,
            crate::review_watch::CycleStepReady::reply(3, 0).unwrap()
        );
        assert_eq!(
            step.notice_text(&page),
            "3 replies drafted on cashubtc/cdk#2736"
        );

        let before_digest = report.postable_digest();
        let r1 = FindingId::parse("r1").unwrap();
        let r2 = FindingId::parse("r2").unwrap();
        let r3 = FindingId::parse("r3").unwrap();
        report.edit_reply_draft(&r1, "thanks!").unwrap();
        assert_ne!(report.postable_digest(), before_digest);
        assert!(report.thread_replies()[0].is_edited());

        assert!(!report.toggle_reply_picked(&r3).unwrap());
        assert_eq!(report.postable_replies().count(), 2);
        report.pick_reply_with_draft(&r3, "follow-up?").unwrap();
        assert_eq!(report.postable_replies().count(), 3);

        let mut posted_replies = BTreeMap::new();
        for (idx, id) in [r1.clone(), r2.clone(), r3.clone()].into_iter().enumerate() {
            posted_replies.insert(
                id,
                ReviewLink::parse_for_pull(
                    &format!(
                        "https://github.com/cashubtc/cdk/pull/2736#discussion_r{}",
                        200 + idx
                    ),
                    &page,
                )
                .unwrap(),
            );
        }
        report
            .begin_post_items(Vec::new(), vec![r1.clone(), r2.clone(), r3.clone()])
            .unwrap();
        assert_eq!(
            report
                .mark_posted_items(&BTreeMap::new(), &posted_replies)
                .unwrap(),
            3
        );
        assert_eq!(report.postable_replies().count(), 0);
        assert_eq!(report.already_posted_replies_count(), 3);
        assert_eq!(report.cycle_step_ready(), None);

        let mut incoming_recheck = ReviewReport::parse(&raw_replies).unwrap();
        assert!(preserve_edited_findings(&report, &mut incoming_recheck).unwrap());
        assert!(incoming_recheck.thread_replies()[0].is_posted());

        let raw_ack = format!(
            r#"{{
                "head_sha": "{SHA_B}",
                "previous_head_sha": "{SHA_A}",
                "next_step": "ack",
                "findings": [],
                "draft_ack": {{"kind":"ack","note":"tested locally"}}
            }}"#
        );
        let mut ack_report = ReviewReport::parse(&raw_ack).unwrap();
        let ack_step = ack_report.cycle_step_ready().unwrap();
        assert_eq!(ack_step, crate::review_watch::CycleStepReady::Ack);
        assert_eq!(
            ack_step.notice_text(&page),
            "ready to ACK cashubtc/cdk#2736"
        );
        ack_report
            .edit_draft_ack(DraftAckKind::UtAck, "code review only")
            .unwrap();
        assert_eq!(ack_report.draft_ack().unwrap().kind(), DraftAckKind::UtAck);
        let ack_link = ReviewLink::parse_for_pull(
            "https://github.com/cashubtc/cdk/pull/2736#pullrequestreview-99",
            &page,
        )
        .unwrap();
        ack_report.mark_draft_ack_posted(ack_link).unwrap();
        assert_eq!(ack_report.cycle_step_ready(), None);

        let forged_reply = ReviewReport::parse(&format!(
            r#"{{"head_sha":"{SHA_B}","findings":[],"thread_replies":[{{"id":"r1","comment_id":101,"path":"src/a.rs","status":"addressed","reason":"fixed","body":"ty","posted_url":"https://github.com/cashubtc/cdk/pull/2736#discussion_r1"}}]}}"#
        ))
        .unwrap();
        assert!(forged_reply.validate_incoming_posted_urls(None).is_err());

        let forged_ack = ReviewReport::parse(&format!(
            r#"{{"head_sha":"{SHA_B}","findings":[],"draft_ack":{{"kind":"ack","posted_url":"https://github.com/cashubtc/cdk/pull/2736#pullrequestreview-1"}}}}"#
        ))
        .unwrap();
        assert!(forged_ack.validate_incoming_posted_urls(None).is_err());

        let dup_comment_id = ReviewReport::parse(&format!(
            r#"{{
                "head_sha": "{SHA_B}",
                "findings": [],
                "thread_replies": [
                    {{"id":"r1","comment_id":101,"path":"src/a.rs","status":"addressed","reason":"fixed","body":"ty"}},
                    {{"id":"r2","comment_id":101,"path":"src/a.rs","status":"open","reason":"again","body":"second"}}
                ]
            }}"#
        ));
        assert!(dup_comment_id.is_err());

        let mut same_commit_followup = ReviewReport::parse(&format!(
            r#"{{
                "head_sha": "{SHA_B}",
                "previous_head_sha": "{SHA_B}",
                "next_step": "reply",
                "findings": [],
                "thread_replies": [
                    {{"id":"r1","comment_id":101,"path":"src/a.rs","status":"open","reason":"author asked a follow-up","body":"yes, please guard overflow"}}
                ]
            }}"#
        ))
        .unwrap();
        assert!(!preserve_edited_findings(&report, &mut same_commit_followup).unwrap());
        assert!(!same_commit_followup.thread_replies()[0].is_posted());
        assert_eq!(
            same_commit_followup.thread_replies()[0].body_str(),
            Some("yes, please guard overflow")
        );
    }

    #[test]
    fn issue_link_and_filed_finding_lifecycle_and_markdown_rendering() {
        let link = IssueLink::parse("https://github.com/acme/widget/issues/123").unwrap();
        assert_eq!(link.url(), "https://github.com/acme/widget/issues/123");
        assert_eq!(link.issue_number().to_string(), "#123");

        assert!(IssueLink::parse("").is_err());
        assert!(IssueLink::parse("https://github.com/acme/widget/pull/123").is_err());
        assert!(IssueLink::parse("https://enterprise.example/acme/widget/issues/123").is_err());
        assert!(IssueLink::parse("https://github.com/acme/widget/issues/123?x=1").is_err());
        assert!(IssueLink::parse("https://github.com/acme/widget/issues/123 (bad)").is_err());

        let pr = GitHubPullPage::parse("https://github.com/acme/widget/pull/42").unwrap();
        let head = GitOid::parse(SHA_A).unwrap();
        let f1 = FindingId::parse("f1").unwrap();
        let f2 = FindingId::parse("f2").unwrap();

        let mut report = ReviewReport::parse(&format!(
            r#"{{"head_sha":"{SHA_A}","mode":"own-pr","summary":"Adds retry backoff","findings":[
                {{"id":"f1","tag":"fix","skill":"thermo-nuclear","path":"src/lib.rs","line":4,"side":"RIGHT","summary":"cap shift","body":"use checked_shl"}},
                {{"id":"f2","tag":"follow-up","skill":"illegal-states","path":"src/client.rs","start_line":10,"line":14,"side":"RIGHT","summary":"Add jitter to retry backoff","body":"Use bounded jitter between attempts."}}
            ]}}"#
        ))
        .unwrap();

        let body = format_followup_issue_body(&pr, &head, report.finding(&f2).unwrap());
        assert!(body.contains("Add jitter to retry backoff"), "{body}");
        assert!(
            body.contains("Use bounded jitter between attempts."),
            "{body}"
        );
        assert!(
            body.contains("https://github.com/acme/widget/pull/42"),
            "{body}"
        );
        assert!(body.contains("src/client.rs:10-14"), "{body}");
        assert!(body.contains("`f2`"), "{body}");

        report.mark_finding_filed(&f2, link.clone()).unwrap();
        let filed = report.finding(&f2).unwrap();
        assert!(filed.is_filed());
        assert!(filed.is_terminal());
        assert!(!filed.is_picked());
        assert_eq!(filed.issue_url(), Some(&link));

        let round_trip = ReviewReport::parse(&serde_json::to_string(&report).unwrap()).unwrap();
        assert_eq!(round_trip.finding(&f2).unwrap().issue_url(), Some(&link));

        assert!(report.mark_finding_filed(&f2, link.clone()).is_err());
        assert!(report.edit_finding_draft(&f2, "new note").is_err());
        assert!(report.toggle_finding_picked(&f2).is_err());
        assert!(report.pick_finding_with_draft(&f2, "draft").is_err());

        let md = render_findings_markdown(&report, None);
        assert!(md.contains("[filed: #123]"), "{md}");
        assert!(
            md.contains("  - Issue: https://github.com/acme/widget/issues/123"),
            "{md}"
        );

        let conflicting = ReviewReport::parse(&format!(
            r#"{{"head_sha":"{SHA_A}","mode":"own-pr","findings":[
                {{"id":"f2","tag":"follow-up","skill":"illegal-states","path":"src/client.rs","line":14,"side":"RIGHT","summary":"s","picked":true,"issue_url":"https://github.com/acme/widget/issues/123"}}
            ]}}"#
        ));
        assert!(conflicting.is_err());

        let wrong_tag_on_disk = ReviewReport::parse(&format!(
            r#"{{"head_sha":"{SHA_A}","mode":"own-pr","findings":[
                {{"id":"f1","tag":"fix","skill":"thermo-nuclear","path":"src/lib.rs","line":4,"side":"RIGHT","summary":"s","issue_url":"https://github.com/acme/widget/issues/123"}}
            ]}}"#
        ));
        assert!(wrong_tag_on_disk.is_err());
        assert_eq!(
            report.check_finding_fileable(&f1),
            Err(FollowUpBlocked::WrongTag(FindingTag::Fix))
        );
        assert!(report.mark_finding_filed(&f1, link.clone()).is_err());

        let other_repo_pr = GitHubPullPage::parse("https://github.com/other/repo/pull/42").unwrap();
        assert!(report.validate_for_pull(&pr, &head).is_ok());
        assert!(report.validate_for_pull(&other_repo_pr, &head).is_err());

        let mut incoming_forged = ReviewReport::parse(&format!(
            r#"{{"head_sha":"{SHA_A}","mode":"own-pr","findings":[
                {{"id":"f2","tag":"follow-up","skill":"illegal-states","path":"src/client.rs","line":14,"side":"RIGHT","summary":"s","issue_url":"https://github.com/acme/widget/issues/999"}}
            ]}}"#
        ))
        .unwrap();
        assert!(incoming_forged.validate_incoming_issue_urls(None).is_err());
        assert!(
            incoming_forged
                .validate_incoming_issue_urls(Some(&report))
                .is_err()
        );

        let mut incoming_shifted = ReviewReport::parse(&format!(
            r#"{{"head_sha":"{SHA_A}","mode":"own-pr","findings":[
                {{"id":"f1","tag":"fix","skill":"thermo-nuclear","path":"src/lib.rs","line":4,"side":"RIGHT","summary":"cap shift","body":"use checked_shl"}},
                {{"id":"f2","tag":"follow-up","skill":"illegal-states","path":"src/client.rs","line":19,"side":"RIGHT","summary":"Add jitter to retry backoff","body":"new triage note"}}
            ]}}"#
        ))
        .unwrap();
        assert!(preserve_edited_findings(&report, &mut incoming_shifted).unwrap());
        assert_eq!(
            incoming_shifted.finding(&f2).unwrap().issue_url(),
            Some(&link)
        );
        assert!(incoming_shifted.finding(&f1).unwrap().is_picked());

        let mut others_report = ReviewReport::parse(&format!(
            r#"{{"head_sha":"{SHA_A}","mode":"others-pr","findings":[
                {{"id":"f1","tag":"comment","skill":"thermo-nuclear","path":"src/lib.rs","line":4,"side":"RIGHT","summary":"cap shift","body":"please use checked_shl"}},
                {{"id":"f2","tag":"follow-up","skill":"illegal-states","path":"src/client.rs","line":14,"side":"RIGHT","summary":"tighten type","body":"consider NonZeroU32","picked":true}},
                {{"id":"f3","tag":"follow-up","skill":"illegal-states","path":"src/client.rs","line":20,"side":"RIGHT","summary":"add metric","body":"emit counter"}}
            ]}}"#
        ))
        .unwrap();
        let f3 = FindingId::parse("f3").unwrap();
        others_report.begin_post(vec![f2.clone()]).unwrap();
        assert_eq!(
            others_report.check_finding_fileable(&f2),
            Err(FollowUpBlocked::PendingPost)
        );
        assert!(others_report.mark_finding_filed(&f2, link.clone()).is_err());
        others_report.mark_finding_filed(&f3, link.clone()).unwrap();
        assert_eq!(others_report.finding(&f3).unwrap().issue_url(), Some(&link));
        assert!(others_report.validate_for_pull(&pr, &head).is_ok());

        incoming_forged = ReviewReport::parse(&format!(
            r#"{{"head_sha":"{SHA_A}","mode":"own-pr","findings":[
                {{"id":"f2","tag":"follow-up","skill":"illegal-states","path":"src/client.rs","line":14,"side":"RIGHT","summary":"s","issue_url":"https://github.com/acme/widget/issues/123"}}
            ]}}"#
        ))
        .unwrap();
        assert!(
            incoming_forged
                .validate_incoming_issue_urls(Some(&report))
                .is_ok()
        );
    }
}

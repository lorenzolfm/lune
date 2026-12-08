use std::collections::BTreeSet;
use std::fmt::{self, Write as _};
use std::num::NonZeroU32;
use std::path::{Component, Path, PathBuf};

use lune_protocol::github::GitHubPullPage;
use serde::{Deserialize, Serialize};

use crate::flows::GitOid;

pub const REVIEWS_DIR: &str = "reviews";

pub const ILLEGAL_STATES_FILE: &str = "illegal-states.md";

pub const THERMO_NUCLEAR_FILE: &str = "thermo-nuclear.md";

pub const FINDINGS_FILE: &str = "findings.md";

pub const CONTEXT_FILE: &str = "context.md";

pub const REVIEW_JSON_FILE: &str = "review.json";

pub const REVIEW_JSON_BYTES_MAX: usize = 4 * 1024 * 1024;

pub const MARKDOWN_BYTES_MAX: usize = 4 * 1024 * 1024;

pub const FINDINGS_MAX: usize = 512;

pub const FINDING_ID_BYTES_MAX: usize = 64;

pub const FINDING_PATH_BYTES_MAX: usize = 1024;

pub const FINDING_SUMMARY_BYTES_MAX: usize = 1024;

pub const FINDING_BODY_BYTES_MAX: usize = 32 * 1024;

pub const REVIEW_SUMMARY_BYTES_MAX: usize = 8 * 1024;

pub const POSTED_URL_BYTES_MAX: usize = 2048;

pub const REPORT_TEXT_BYTES_TOTAL_MAX: usize = 2 * 1024 * 1024;

const SUMMARY_LINES_MAX: usize = 2048;

const FINDING_ID_DEDUPE_ATTEMPTS_MAX: u32 = 1000;

const _: () = assert!(REVIEW_JSON_BYTES_MAX > 0);
const _: () = assert!(MARKDOWN_BYTES_MAX > 0);
const _: () = assert!(FINDINGS_MAX > 0);
const _: () = assert!(FINDING_ID_BYTES_MAX > 0);
const _: () = assert!(FINDING_PATH_BYTES_MAX > 0);
const _: () = assert!(FINDING_SUMMARY_BYTES_MAX > 0);
const _: () = assert!(FINDING_BODY_BYTES_MAX > 0);
const _: () = assert!(REVIEW_SUMMARY_BYTES_MAX > 0);
const _: () = assert!(POSTED_URL_BYTES_MAX > 0);
const _: () = assert!(REPORT_TEXT_BYTES_TOTAL_MAX > 0);
const _: () = assert!(REPORT_TEXT_BYTES_TOTAL_MAX * 2 <= REVIEW_JSON_BYTES_MAX);
const _: () = assert!(REPORT_TEXT_BYTES_TOTAL_MAX * 2 <= MARKDOWN_BYTES_MAX);
const _: () = assert!(SUMMARY_LINES_MAX > 0);
const _: () = assert!(FINDING_ID_DEDUPE_ATTEMPTS_MAX > 1);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReviewArtifact {
    IllegalStates,
    ThermoNuclear,
}

impl ReviewArtifact {
    #[must_use]
    pub const fn file_name(self) -> &'static str {
        match self {
            ReviewArtifact::IllegalStates => ILLEGAL_STATES_FILE,
            ReviewArtifact::ThermoNuclear => THERMO_NUCLEAR_FILE,
        }
    }

    #[must_use]
    pub const fn skill_name(self) -> &'static str {
        match self {
            ReviewArtifact::IllegalStates => "make-illegal-states-unrepresentable",
            ReviewArtifact::ThermoNuclear => "thermo-nuclear-review",
        }
    }

    #[must_use]
    pub const fn stage_label(self) -> &'static str {
        match self {
            ReviewArtifact::IllegalStates => "illegal-states",
            ReviewArtifact::ThermoNuclear => "thermo-nuclear",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FindingTag {
    Comment,
    FollowUp,
    Drop,
}

impl FindingTag {
    pub const ALL: [FindingTag; 3] = [FindingTag::Comment, FindingTag::FollowUp, FindingTag::Drop];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            FindingTag::Comment => "comment",
            FindingTag::FollowUp => "follow-up",
            FindingTag::Drop => "drop",
        }
    }

    #[must_use]
    pub const fn section_heading(self) -> &'static str {
        match self {
            FindingTag::Comment => "Comments",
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum FindingSkill {
    IllegalStates,
    ThermoNuclear,
    Both,
}

impl FindingSkill {
    pub fn parse(raw: &str) -> Result<FindingSkill, String> {
        if raw.len() > FINDING_ID_BYTES_MAX {
            return Err(format!(
                "finding skill exceeds {FINDING_ID_BYTES_MAX} bytes"
            ));
        }
        let trimmed = raw.trim();
        let normalized = trimmed.strip_prefix('/').unwrap_or(trimmed);
        match normalized {
            "illegal-states" | "make-illegal-states-unrepresentable" => {
                Ok(FindingSkill::IllegalStates)
            }
            "thermo-nuclear" | "thermo-nuclear-review" => Ok(FindingSkill::ThermoNuclear),
            "both" => Ok(FindingSkill::Both),
            other => Err(format!(
                "finding skill {other:?} must be \"illegal-states\", \"thermo-nuclear\", or \"both\""
            )),
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            FindingSkill::IllegalStates => "illegal-states",
            FindingSkill::ThermoNuclear => "thermo-nuclear",
            FindingSkill::Both => "both",
        }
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
        skill.as_str().to_owned()
    }
}

impl fmt::Display for FindingSkill {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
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

fn validate_non_empty_text(field: &str, raw: &str, bytes_max: usize) -> Result<(), String> {
    if raw.trim().is_empty() {
        return Err(format!("{field} must not be empty"));
    }
    if raw.len() > bytes_max {
        return Err(format!("{field} exceeds {bytes_max} bytes"));
    }
    if raw.as_bytes().contains(&0) {
        return Err(format!("{field} must not contain NUL bytes"));
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct FindingSummary(String);

impl FindingSummary {
    pub fn parse(raw: &str) -> Result<FindingSummary, String> {
        validate_non_empty_text("summary", raw, FINDING_SUMMARY_BYTES_MAX)?;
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

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct FindingBody(String);

impl FindingBody {
    pub fn parse(raw: &str) -> Result<FindingBody, String> {
        validate_non_empty_text("body", raw, FINDING_BODY_BYTES_MAX)?;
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
pub struct ReviewSummary(String);

impl ReviewSummary {
    pub fn parse(raw: &str) -> Result<ReviewSummary, String> {
        validate_non_empty_text("review summary", raw, REVIEW_SUMMARY_BYTES_MAX)?;
        Ok(ReviewSummary(raw.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for ReviewSummary {
    type Error = String;

    fn try_from(raw: String) -> Result<ReviewSummary, String> {
        ReviewSummary::parse(&raw)
    }
}

impl From<ReviewSummary> for String {
    fn from(summary: ReviewSummary) -> String {
        summary.0
    }
}

impl fmt::Display for ReviewSummary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct PostedUrl(String);

impl PostedUrl {
    pub fn parse(raw: &str) -> Result<PostedUrl, String> {
        let Some(rest) = raw.strip_prefix("https://") else {
            return Err(format!("posted_url {raw:?} is not a valid https URL"));
        };
        if rest.is_empty() || rest.starts_with('/') {
            return Err(format!("posted_url {raw:?} must include a host"));
        }
        if raw.len() > POSTED_URL_BYTES_MAX {
            return Err(format!("posted_url exceeds {POSTED_URL_BYTES_MAX} bytes"));
        }
        if raw.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err(format!(
                "posted_url {raw:?} must not contain control or whitespace characters"
            ));
        }
        Ok(PostedUrl(raw.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for PostedUrl {
    type Error = String;

    fn try_from(raw: String) -> Result<PostedUrl, String> {
        PostedUrl::parse(&raw)
    }
}

impl From<PostedUrl> for String {
    fn from(url: PostedUrl) -> String {
        url.0
    }
}

impl fmt::Display for PostedUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct LineRange {
    start: NonZeroU32,
    end: NonZeroU32,
}

impl LineRange {
    pub fn new(start: NonZeroU32, end: NonZeroU32) -> Result<LineRange, String> {
        if start >= end {
            return Err(format!(
                "start_line ({start}) must be less than line ({end})"
            ));
        }
        assert!(start < end);
        Ok(LineRange { start, end })
    }

    #[must_use]
    pub const fn start(self) -> NonZeroU32 {
        self.start
    }

    #[must_use]
    pub const fn end(self) -> NonZeroU32 {
        self.end
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LineSpan {
    Single(NonZeroU32),
    Range(LineRange),
}

impl LineSpan {
    pub fn of(start_line: Option<NonZeroU32>, line: NonZeroU32) -> Result<LineSpan, String> {
        match start_line {
            Some(start) => LineRange::new(start, line).map(LineSpan::Range),
            None => Ok(LineSpan::Single(line)),
        }
    }

    #[must_use]
    pub const fn line(self) -> NonZeroU32 {
        match self {
            LineSpan::Single(line) => line,
            LineSpan::Range(range) => range.end(),
        }
    }

    #[must_use]
    pub const fn start_line(self) -> Option<NonZeroU32> {
        match self {
            LineSpan::Single(_) => None,
            LineSpan::Range(range) => Some(range.start()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeliveryState {
    Pending,
    Skipped,
    Posted(PostedUrl),
}

impl DeliveryState {
    #[must_use]
    pub const fn is_skipped(&self) -> bool {
        matches!(self, DeliveryState::Skipped)
    }

    #[must_use]
    pub fn posted_url(&self) -> Option<&PostedUrl> {
        match self {
            DeliveryState::Posted(url) => Some(url),
            DeliveryState::Pending | DeliveryState::Skipped => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FindingAction {
    Comment {
        body: FindingBody,
        edited: bool,
        delivery: DeliveryState,
    },
    FollowUp {
        body: Option<FindingBody>,
        edited: bool,
        delivery: DeliveryState,
    },
    Drop {
        reason: Option<FindingBody>,
    },
}

impl FindingAction {
    #[must_use]
    pub const fn tag(&self) -> FindingTag {
        match self {
            FindingAction::Comment { .. } => FindingTag::Comment,
            FindingAction::FollowUp { .. } => FindingTag::FollowUp,
            FindingAction::Drop { .. } => FindingTag::Drop,
        }
    }

    #[must_use]
    pub fn body(&self) -> Option<&FindingBody> {
        match self {
            FindingAction::Comment { body, .. } => Some(body),
            FindingAction::FollowUp { body, .. } => body.as_ref(),
            FindingAction::Drop { reason } => reason.as_ref(),
        }
    }

    #[must_use]
    pub const fn is_skipped(&self) -> bool {
        match self {
            FindingAction::Comment { delivery, .. } | FindingAction::FollowUp { delivery, .. } => {
                delivery.is_skipped()
            }
            FindingAction::Drop { .. } => false,
        }
    }

    #[must_use]
    pub const fn is_edited(&self) -> bool {
        match self {
            FindingAction::Comment { edited, .. } | FindingAction::FollowUp { edited, .. } => {
                *edited
            }
            FindingAction::Drop { .. } => false,
        }
    }

    #[must_use]
    pub fn posted_url(&self) -> Option<&PostedUrl> {
        match self {
            FindingAction::Comment { delivery, .. } | FindingAction::FollowUp { delivery, .. } => {
                delivery.posted_url()
            }
            FindingAction::Drop { .. } => None,
        }
    }

    #[must_use]
    pub fn location_label(&self) -> String {
        match self.start_line {
            Some(start) => {
                assert!(start < self.line);
                format!("{}:{start}-{}", self.path, self.line)
            }
            None => format!("{}:{}", self.path, self.line),
        }
    }

    pub fn set_draft(&mut self, draft: String) -> Result<(), String> {
        validate_body_text(&self.id, self.tag, Some(draft.as_str()))?;
        self.body = if draft.trim().is_empty() {
            None
        } else {
            Some(draft)
        };
        self.edited = true;
        assert!(self.edited);
        if self.tag == FindingTag::Comment {
            assert!(self.body.is_some());
        }
        Ok(())
    }

    pub fn set_tag(&mut self, tag: FindingTag, draft: Option<String>) -> Result<(), String> {
        let next_body = if let Some(text) = draft {
            validate_body_text(&self.id, tag, Some(text.as_str()))?;
            if text.trim().is_empty() {
                None
            } else {
                Some(text)
            }
        } else {
            validate_body_text(&self.id, tag, self.body.as_deref())?;
            self.body.clone()
        };
        self.tag = tag;
        self.body = next_body;
        self.edited = true;
        assert!(self.edited);
        if self.tag == FindingTag::Comment {
            assert!(self.body.is_some());
        }
        Ok(())
    }

    pub fn toggle_skipped(&mut self) -> bool {
        self.skipped = !self.skipped;
        self.skipped
    }

    fn text_bytes(&self) -> usize {
        self.id
            .as_str()
            .len()
            .saturating_add(self.path.as_str().len())
            .saturating_add(self.summary.len())
            .saturating_add(self.body.as_deref().map_or(0, str::len))
            .saturating_add(self.posted_url.as_deref().map_or(0, str::len))
    }
}

fn validate_body_text(id: &FindingId, tag: FindingTag, body: Option<&str>) -> Result<(), String> {
    if let Some(text) = body {
        if text.len() > FINDING_BODY_BYTES_MAX {
            return Err(format!(
                "finding {id}: body exceeds {FINDING_BODY_BYTES_MAX} bytes"
            ));
        }
        if text.as_bytes().contains(&0) {
            return Err(format!("finding {id}: body must not contain NUL bytes"));
        }
    }
    match (tag, body) {
        (FindingTag::Comment, None) => Err(format!(
            "finding {id}: comment finding must include a non-empty draft body"
        )),
        (FindingTag::Comment, Some(text)) if text.trim().is_empty() => Err(format!(
            "finding {id}: comment finding must include a non-empty draft body"
        )),
        (FindingTag::Comment | FindingTag::FollowUp | FindingTag::Drop, _) => Ok(()),
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "ReviewFindingOnDisk", into = "ReviewFindingOnDisk")]
pub struct ReviewFinding {
    id: FindingId,
    skill: FindingSkill,
    path: ReviewPath,
    span: LineSpan,
    side: DiffSide,
    summary: FindingSummary,
    action: FindingAction,
}

impl ReviewFinding {
    #[must_use]
    pub fn new(
        id: FindingId,
        skill: FindingSkill,
        path: ReviewPath,
        span: LineSpan,
        side: DiffSide,
        summary: FindingSummary,
        action: FindingAction,
    ) -> ReviewFinding {
        ReviewFinding {
            id,
            skill,
            path,
            span,
            side,
            summary,
            action,
        }
    }

    #[must_use]
    pub fn id(&self) -> &FindingId {
        &self.id
    }

    #[must_use]
    pub const fn tag(&self) -> FindingTag {
        self.action.tag()
    }

    #[must_use]
    pub const fn skill(&self) -> FindingSkill {
        self.skill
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
    pub fn action(&self) -> &FindingAction {
        &self.action
    }

    #[must_use]
    pub fn body(&self) -> Option<&FindingBody> {
        self.action.body()
    }

    #[must_use]
    pub const fn is_skipped(&self) -> bool {
        self.action.is_skipped()
    }

    #[must_use]
    pub const fn is_edited(&self) -> bool {
        self.action.is_edited()
    }

    #[must_use]
    pub fn posted_url(&self) -> Option<&PostedUrl> {
        self.action.posted_url()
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
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    skipped: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    edited: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    posted_url: Option<String>,
}

impl TryFrom<ReviewFindingOnDisk> for ReviewFinding {
    type Error = String;

    fn try_from(raw: ReviewFindingOnDisk) -> Result<ReviewFinding, String> {
        let id = raw.id;
        let span =
            LineSpan::of(raw.start_line, raw.line).map_err(|why| format!("finding {id}: {why}"))?;
        let summary =
            FindingSummary::parse(&raw.summary).map_err(|why| format!("finding {id}: {why}"))?;
        let body = match raw.body {
            Some(text) => {
                Some(FindingBody::parse(&text).map_err(|why| format!("finding {id}: {why}"))?)
            }
            None => None,
        };
        let action = match raw.tag {
            FindingTag::Drop => {
                if raw.posted_url.is_some() {
                    return Err(format!(
                        "finding {id}: dropped finding cannot carry a posted_url"
                    ));
                }
                if raw.skipped {
                    return Err(format!(
                        "finding {id}: dropped finding cannot be marked skipped"
                    ));
                }
                if raw.edited {
                    return Err(format!(
                        "finding {id}: dropped finding cannot be marked edited"
                    ));
                }
                FindingAction::Drop { reason: body }
            }
            FindingTag::Comment | FindingTag::FollowUp => {
                let delivery = match (raw.skipped, raw.posted_url) {
                    (true, Some(_)) => {
                        return Err(format!(
                            "finding {id}: skipped finding cannot carry a posted_url"
                        ));
                    }
                    (true, None) => DeliveryState::Skipped,
                    (false, Some(url)) => DeliveryState::Posted(
                        PostedUrl::parse(&url).map_err(|why| format!("finding {id}: {why}"))?,
                    ),
                    (false, None) => DeliveryState::Pending,
                };
                match raw.tag {
                    FindingTag::Comment => {
                        let Some(body) = body else {
                            return Err(format!(
                                "finding {id}: comment finding must include a non-empty draft body"
                            ));
                        };
                        FindingAction::Comment {
                            body,
                            edited: raw.edited,
                            delivery,
                        }
                    }
                    FindingTag::FollowUp => FindingAction::FollowUp {
                        body,
                        edited: raw.edited,
                        delivery,
                    },
                    FindingTag::Drop => unreachable!("drop handled in outer match"),
                }
            }
        };
        Ok(ReviewFinding {
            id,
            skill: raw.skill,
            path: raw.path,
            span,
            side: raw.side,
            summary,
            action,
        })
    }
}

impl From<ReviewFinding> for ReviewFindingOnDisk {
    fn from(finding: ReviewFinding) -> ReviewFindingOnDisk {
        let tag = finding.action.tag();
        let (body, skipped, edited, posted_url) = match finding.action {
            FindingAction::Comment {
                body,
                edited,
                delivery,
            } => {
                let (skipped, posted_url) = match delivery {
                    DeliveryState::Pending => (false, None),
                    DeliveryState::Skipped => (true, None),
                    DeliveryState::Posted(url) => (false, Some(url.into())),
                };
                (Some(body.into()), skipped, edited, posted_url)
            }
            FindingAction::FollowUp {
                body,
                edited,
                delivery,
            } => {
                let (skipped, posted_url) = match delivery {
                    DeliveryState::Pending => (false, None),
                    DeliveryState::Skipped => (true, None),
                    DeliveryState::Posted(url) => (false, Some(url.into())),
                };
                (body.map(Into::into), skipped, edited, posted_url)
            }
            FindingAction::Drop { reason } => (reason.map(Into::into), false, false, None),
        };
        ReviewFindingOnDisk {
            id: finding.id,
            tag,
            skill: finding.skill,
            path: finding.path,
            line: finding.span.line(),
            start_line: finding.span.start_line(),
            side: finding.side,
            summary: finding.summary.into(),
            body,
            skipped,
            edited,
            posted_url,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "ReviewReportOnDisk", into = "ReviewReportOnDisk")]
pub struct ReviewReport {
    head_sha: GitOid,
    summary: Option<ReviewSummary>,
    findings: Vec<ReviewFinding>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviewReportOnDisk {
    head_sha: GitOid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    summary: Option<String>,
    findings: Vec<ReviewFinding>,
}

impl TryFrom<ReviewReportOnDisk> for ReviewReport {
    type Error = String;

    fn try_from(raw: ReviewReportOnDisk) -> Result<ReviewReport, String> {
        let summary = raw
            .summary
            .as_deref()
            .map(ReviewSummary::parse)
            .transpose()?;
        ReviewReport::new(raw.head_sha, summary, raw.findings)
    }
}

impl From<ReviewReport> for ReviewReportOnDisk {
    fn from(report: ReviewReport) -> ReviewReportOnDisk {
        ReviewReportOnDisk {
            head_sha: report.head_sha,
            summary: report.summary.map(Into::into),
            findings: report.findings,
        }
    }
}

impl ReviewReport {
    pub fn new(
        head_sha: GitOid,
        summary: Option<ReviewSummary>,
        findings: Vec<ReviewFinding>,
    ) -> Result<ReviewReport, String> {
        if findings.len() > FINDINGS_MAX {
            return Err(format!(
                "review lists {} findings, exceeding limit of {FINDINGS_MAX}",
                findings.len()
            ));
        }
        let mut seen = BTreeSet::new();
        for finding in &findings {
            if !seen.insert(finding.id().as_str()) {
                return Err(format!("duplicate finding id {:?}", finding.id().as_str()));
            }
        }
        assert!(findings.len() <= FINDINGS_MAX);
        assert_eq!(seen.len(), findings.len());
        Ok(ReviewReport {
            head_sha,
            summary,
            findings,
        })
    }

    pub fn parse(raw: &str) -> Result<ReviewReport, String> {
        if raw.len() > REVIEW_JSON_BYTES_MAX {
            return Err(format!("review.json exceeds {REVIEW_JSON_BYTES_MAX} bytes"));
        }
        serde_json::from_str(raw).map_err(|error| format!("review.json: {error}"))
    }

    #[must_use]
    pub fn head_sha(&self) -> &GitOid {
        &self.head_sha
    }

    #[must_use]
    pub fn summary(&self) -> Option<&ReviewSummary> {
        self.summary.as_ref()
    }

    #[must_use]
    pub fn findings(&self) -> &[ReviewFinding] {
        &self.findings
    }

    pub fn validate_for_head(&self, expected_head: &GitOid) -> Result<(), String> {
        if self.head_sha != *expected_head {
            return Err(format!(
                "review.json head_sha ({}) does not match reviewed head ({expected_head})",
                self.head_sha
            ));
        }
        assert_eq!(self.head_sha, *expected_head);
        Ok(())
    }

    pub fn to_json_pretty(&self) -> Result<String, String> {
        let encoded = serde_json::to_string_pretty(self)
            .map_err(|error| format!("review.json did not encode: {error}"))?;
        if encoded.len() > REVIEW_JSON_BYTES_MAX {
            return Err(format!(
                "encoded review.json ({} bytes) exceeds {REVIEW_JSON_BYTES_MAX} bytes",
                encoded.len()
            ));
        }
        assert!(encoded.len() <= REVIEW_JSON_BYTES_MAX);
        Ok(encoded)
    }
}

pub fn review_dir(
    state_dir: &Path,
    pr: &GitHubPullPage,
    head_sha: &GitOid,
) -> Result<PathBuf, String> {
    let owner = pr.repository().owner().to_ascii_lowercase();
    let repo = pr.repository().name().to_ascii_lowercase();
    let number = pr.number().get().to_string();
    let sha = head_sha.as_str();
    for (field, component) in [
        ("owner", owner.as_str()),
        ("repo", repo.as_str()),
        ("number", number.as_str()),
        ("head_sha", sha),
    ] {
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
    }
    let root = state_dir.join(REVIEWS_DIR);
    let dir = root.join(owner).join(repo).join(number).join(sha);
    assert!(dir.starts_with(state_dir));
    assert!(dir.starts_with(&root));
    Ok(dir)
}

#[must_use]
pub fn extract_findings_summary(markdown: &str) -> Option<String> {
    assert!(markdown.len() <= MARKDOWN_BYTES_MAX);
    let mut lines = markdown.lines().take(SUMMARY_LINES_MAX).peekable();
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

    let mut summary_lines = Vec::new();
    let mut accumulated_bytes = 0usize;
    let mut saw_text = false;
    let mut saw_blank_after_text = false;
    for line in lines {
        let trimmed = line.trim();
        if trimmed.starts_with('#') {
            break;
        }
        if is_horizontal_rule(trimmed) {
            break;
        }
        if is_list_item(trimmed) && (!saw_text || saw_blank_after_text) {
            break;
        }
        if trimmed.is_empty() {
            if saw_text {
                saw_blank_after_text = true;
                summary_lines.push("");
                accumulated_bytes = accumulated_bytes.saturating_add(1);
            }
            continue;
        }
        saw_text = true;
        saw_blank_after_text = false;
        let line_clean = line.trim_end();
        summary_lines.push(line_clean);
        accumulated_bytes = accumulated_bytes.saturating_add(line_clean.len().saturating_add(1));
        if accumulated_bytes >= PR_SUMMARY_BYTES_MAX {
            break;
        }
    }
    while summary_lines.last().is_some_and(|line| line.is_empty()) {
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
        .or_else(|| {
            report
                .summary
                .as_deref()
                .map(str::trim)
                .filter(|text| !text.is_empty())
        });
    if let Some(summary) = summary {
        markdown.push_str(summary);
        markdown.push_str("\n\n");
    }

    for tag in FindingTag::ALL {
        writeln!(markdown, "## {}\n", tag.section_heading())
            .expect("writing to String is infallible");
        let mut wrote_any = false;
        for finding in report.findings.iter().filter(|finding| finding.tag == tag) {
            wrote_any = true;
            let mut flags = String::new();
            if finding.edited {
                flags.push_str(" [edited]");
            }
            if finding.skipped {
                flags.push_str(" [skipped]");
            }
            if finding.posted_url.is_some() {
                flags.push_str(" [posted]");
            }
            writeln!(
                markdown,
                "- **`{}`** (`{}`, {}, `{}`){} — {}",
                finding.id,
                finding.location_label(),
                finding.side,
                finding.skill,
                flags,
                finding.summary.trim(),
            )
            .expect("writing to String is infallible");
            if let Some(body) = finding.body.as_deref()
                && !body.trim().is_empty()
            {
                assert!(body.len() <= FINDING_BODY_BYTES_MAX);
                for line in body.lines() {
                    if line.is_empty() {
                        markdown.push_str("  >\n");
                    } else {
                        writeln!(markdown, "  > {line}").expect("writing to String is infallible");
                    }
                }
            }
            if let Some(url) = finding.posted_url.as_deref() {
                writeln!(markdown, "  - Posted: {url}").expect("writing to String is infallible");
            }
        }
        if !wrote_any {
            markdown.push_str("_None._\n");
        }
        markdown.push('\n');
    }
    markdown
}

pub fn preserve_edited_findings(previous: &ReviewReport, incoming: &mut ReviewReport) -> bool {
    assert!(previous.findings.len() <= FINDINGS_MAX);
    assert!(incoming.findings.len() <= FINDINGS_MAX);

    let mut changed = false;
    let mut matched_incoming = BTreeSet::new();
    let mut matched_previous = BTreeSet::new();
    let mut append = Vec::new();

    for (previous_index, previous_finding) in previous.findings.iter().enumerate() {
        if !previous_finding.edited
            && !previous_finding.skipped
            && previous_finding.posted_url.is_none()
        {
            continue;
        }
        if let Some(target_index) =
            incoming
                .findings
                .iter()
                .enumerate()
                .find_map(|(idx, candidate)| {
                    (!matched_incoming.contains(&idx) && candidate.id == previous_finding.id)
                        .then_some(idx)
                })
        {
            assert!(matched_incoming.insert(target_index));
            assert!(matched_previous.insert(previous_index));
            if merge_preserved_finding(previous_finding, &mut incoming.findings[target_index]) {
                changed = true;
            }
        }
    }

    for (previous_index, previous_finding) in previous.findings.iter().enumerate() {
        if matched_previous.contains(&previous_index) {
            continue;
        }
        if !previous_finding.edited
            && !previous_finding.skipped
            && previous_finding.posted_url.is_none()
        {
            continue;
        }
        let target_index = incoming
            .findings
            .iter()
            .enumerate()
            .find_map(|(idx, candidate)| {
                (!matched_incoming.contains(&idx)
                    && candidate.path == previous_finding.path
                    && candidate.line == previous_finding.line
                    && candidate.side == previous_finding.side)
                    .then_some(idx)
            });

        if let Some(idx) = target_index {
            assert!(matched_incoming.insert(idx));
            if merge_preserved_finding(previous_finding, &mut incoming.findings[idx]) {
                changed = true;
            }
        } else if previous_finding.edited {
            append.push(previous_finding.clone());
        }
    }

    let mut existing_ids: BTreeSet<String> = incoming
        .findings
        .iter()
        .map(|finding| finding.id.as_str().to_owned())
        .collect();

    for mut kept in append {
        if incoming.findings.len() >= FINDINGS_MAX {
            break;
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
            if let Some(id) = reassigned {
                kept.id = id;
            }
        }
        if existing_ids.insert(kept.id.as_str().to_owned()) {
            incoming.findings.push(kept);
            changed = true;
        }
    }
    assert!(incoming.findings.len() <= FINDINGS_MAX);
    changed
}

fn merge_preserved_finding(previous: &ReviewFinding, target: &mut ReviewFinding) -> bool {
    let mut changed = false;
    if previous.edited {
        if target.tag != previous.tag
            || target.body != previous.body
            || !target.edited
            || target.skipped != previous.skipped
        {
            target.tag = previous.tag;
            target.body.clone_from(&previous.body);
            target.edited = true;
            target.skipped = previous.skipped;
            changed = true;
        }
    } else if previous.skipped && !target.skipped {
        target.skipped = true;
        changed = true;
    }
    if target.posted_url.is_none() && previous.posted_url.is_some() {
        target.posted_url.clone_from(&previous.posted_url);
        changed = true;
    }
    changed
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
    fn parses_valid_review_report_and_canonicalizes_skills() {
        let report = ReviewReport::parse(&valid_json()).unwrap();
        assert_eq!(report.head_sha().as_str(), SHA_A);
        assert_eq!(report.findings().len(), 3);
        assert_eq!(report.findings()[0].tag(), FindingTag::Comment);
        assert_eq!(report.findings()[0].skill(), FindingSkill::ThermoNuclear);
        assert_eq!(report.findings()[1].tag(), FindingTag::FollowUp);
        assert_eq!(report.findings()[1].skill(), FindingSkill::IllegalStates);
        assert_eq!(report.findings()[2].tag(), FindingTag::Drop);
        assert_eq!(report.findings()[2].skill(), FindingSkill::Both);
        assert_eq!(report.findings()[2].side(), DiffSide::Left);

        let expected = GitOid::parse(SHA_A).unwrap();
        assert_eq!(report.validate_for_head(&expected), Ok(()));
        let other = GitOid::parse(SHA_B).unwrap();
        assert!(report.validate_for_head(&other).is_err());

        let encoded = report.to_json_pretty().unwrap();
        let round_tripped = ReviewReport::parse(&encoded).unwrap();
        assert_eq!(round_tripped, report);
    }

    #[test]
    fn rejects_invalid_review_reports_including_via_direct_serde() {
        let missing_body = format!(
            r#"{{"head_sha":"{SHA_A}","findings":[{{"id":"f1","tag":"comment","skill":"thermo-nuclear","path":"a.rs","line":1,"side":"RIGHT","summary":"bug"}}]}}"#
        );
        assert!(ReviewReport::parse(&missing_body).is_err());
        assert!(serde_json::from_str::<ReviewReport>(&missing_body).is_err());

        let blank_follow_up_body = format!(
            r#"{{"head_sha":"{SHA_A}","findings":[{{"id":"f1","tag":"follow-up","skill":"illegal-states","path":"a.rs","line":1,"side":"RIGHT","summary":"bug","body":"   "}}]}}"#
        );
        assert!(ReviewReport::parse(&blank_follow_up_body).is_err());

        let bare_https_posted = format!(
            r#"{{"head_sha":"{SHA_A}","findings":[{{"id":"f1","tag":"comment","skill":"thermo-nuclear","path":"a.rs","line":1,"side":"RIGHT","summary":"bug","body":"fix?","posted_url":"https://"}}]}}"#
        );
        assert!(ReviewReport::parse(&bare_https_posted).is_err());

        let dropped_with_posted = format!(
            r#"{{"head_sha":"{SHA_A}","findings":[{{"id":"f1","tag":"drop","skill":"thermo-nuclear","path":"a.rs","line":1,"side":"RIGHT","summary":"dup","posted_url":"https://github.com/a/b/pull/1#discussion_r1"}}]}}"#
        );
        assert!(ReviewReport::parse(&dropped_with_posted).is_err());

        let dropped_skipped = format!(
            r#"{{"head_sha":"{SHA_A}","findings":[{{"id":"f1","tag":"drop","skill":"thermo-nuclear","path":"a.rs","line":1,"side":"RIGHT","summary":"dup","skipped":true}}]}}"#
        );
        assert!(ReviewReport::parse(&dropped_skipped).is_err());

        let dropped_edited = format!(
            r#"{{"head_sha":"{SHA_A}","findings":[{{"id":"f1","tag":"drop","skill":"thermo-nuclear","path":"a.rs","line":1,"side":"RIGHT","summary":"dup","edited":true}}]}}"#
        );
        assert!(ReviewReport::parse(&dropped_edited).is_err());

        let skipped_with_posted = format!(
            r#"{{"head_sha":"{SHA_A}","findings":[{{"id":"f1","tag":"comment","skill":"thermo-nuclear","path":"a.rs","line":1,"side":"RIGHT","summary":"bug","body":"fix?","skipped":true,"posted_url":"https://github.com/a/b/pull/1#discussion_r1"}}]}}"#
        );
        assert!(ReviewReport::parse(&skipped_with_posted).is_err());

        let dup_id = format!(
            r#"{{"head_sha":"{SHA_A}","findings":[
                {{"id":"f1","tag":"drop","skill":"thermo-nuclear","path":"a.rs","line":1,"side":"RIGHT","summary":"a"}},
                {{"id":"f1","tag":"drop","skill":"illegal-states","path":"b.rs","line":2,"side":"RIGHT","summary":"b"}}
            ]}}"#
        );
        assert!(ReviewReport::parse(&dup_id).is_err());
        assert!(serde_json::from_str::<ReviewReport>(&dup_id).is_err());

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
    }

    #[test]
    fn builds_review_dir_under_state_folder() {
        let pr = GitHubPullPage::parse("https://github.com/lorenzolfm/lune/pull/1085").unwrap();
        let mixed = GitHubPullPage::parse("https://github.com/LorenzoLFM/Lune/pull/1085").unwrap();
        let sha = GitOid::parse(SHA_A).unwrap();
        let dir = review_dir(Path::new("/state/lune"), &pr, &sha).unwrap();
        assert_eq!(
            dir,
            PathBuf::from(format!("/state/lune/reviews/lorenzolfm/lune/1085/{SHA_A}"))
        );
        assert_eq!(
            review_dir(Path::new("/state/lune"), &mixed, &sha).unwrap(),
            dir,
            "mixed-case GitHub owner/repo must map to the same lowercase review directory"
        );
    }

    #[test]
    fn editing_and_retagging_mark_finding_edited_and_enforce_comment_draft() {
        let mut report = ReviewReport::parse(&valid_json()).unwrap();
        assert!(!report.findings[0].edited);
        assert!(report.findings[0].set_draft("   \n ".to_owned()).is_err());
        report.findings[0]
            .set_draft("line 1\nline 2".to_owned())
            .unwrap();
        assert!(report.findings[0].edited);
        assert_eq!(report.findings[0].body.as_deref(), Some("line 1\nline 2"));

        assert_eq!(report.findings[2].tag, FindingTag::Drop);
        assert!(report.findings[2].body.is_none());
        assert!(
            report.findings[2]
                .set_tag(FindingTag::Comment, None)
                .is_err()
        );
        report.findings[2]
            .set_tag(
                FindingTag::Comment,
                Some("actually worth mentioning?".to_owned()),
            )
            .unwrap();
        assert_eq!(report.findings[2].tag, FindingTag::Comment);
        assert!(report.findings[2].edited);
        assert_eq!(
            report.findings[2].body.as_deref(),
            Some("actually worth mentioning?")
        );

        report.findings[0]
            .set_tag(FindingTag::FollowUp, None)
            .unwrap();
        assert_eq!(report.findings[0].tag, FindingTag::FollowUp);
        assert!(report.findings[0].toggle_skipped());
        assert!(report.findings[0].skipped);
        assert!(report.validate().is_ok());
    }

    #[test]
    fn renders_findings_markdown_and_round_trips_pr_summary() {
        let mut report = ReviewReport::parse(&valid_json()).unwrap();
        report.findings[0]
            .set_draft("first line\nsecond line".to_owned())
            .unwrap();
        report.findings[0].toggle_skipped();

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
    fn preserves_hand_edited_findings_across_later_triage_run() {
        let mut previous = ReviewReport::parse(&valid_json()).unwrap();
        previous.findings[0]
            .set_draft("my hand-written draft".to_owned())
            .unwrap();
        previous.findings[1]
            .set_tag(FindingTag::Comment, Some("promoted to comment".to_owned()))
            .unwrap();
        previous.findings[2].toggle_skipped();

        let mut incoming = ReviewReport::parse(&valid_json()).unwrap();
        incoming.findings[0].body = Some("agent rewrote this".to_owned());
        incoming.findings.remove(1);

        assert!(preserve_edited_findings(&previous, &mut incoming));
        assert_eq!(
            incoming.findings[0].body.as_deref(),
            Some("my hand-written draft")
        );
        assert!(incoming.findings[0].edited);
        assert!(incoming.findings[1].skipped);
        let kept_f2 = incoming
            .findings
            .iter()
            .find(|f| f.id.as_str() == "f2")
            .expect("hand-edited finding omitted by triage is kept");
        assert_eq!(kept_f2.tag, FindingTag::Comment);
        assert_eq!(kept_f2.body.as_deref(), Some("promoted to comment"));
        assert!(kept_f2.edited);
        assert!(incoming.validate().is_ok());
    }

    #[test]
    fn preserve_edited_findings_prioritizes_id_matches_and_handles_max_len_id_collisions() {
        let mut previous = ReviewReport::parse(&valid_json()).unwrap();
        previous.findings.truncate(2);
        previous.findings[0].id = FindingId::parse("old-id").unwrap();
        previous.findings[0].path = ReviewPath::parse("src/client.rs").unwrap();
        previous.findings[0].line = NonZeroU32::new(42).unwrap();
        previous.findings[0].side = DiffSide::Right;
        previous.findings[0]
            .set_draft("edited via old-id".to_owned())
            .unwrap();
        previous.findings[1].id = FindingId::parse("f1").unwrap();
        previous.findings[1]
            .set_draft("edited via exact f1".to_owned())
            .unwrap();

        let mut incoming = ReviewReport::parse(&valid_json()).unwrap();
        incoming.findings.truncate(1);
        assert!(preserve_edited_findings(&previous, &mut incoming));
        assert_eq!(incoming.findings[0].id.as_str(), "f1");
        assert_eq!(
            incoming.findings[0].body.as_deref(),
            Some("edited via exact f1")
        );
        assert!(
            incoming.findings.iter().any(
                |f| f.id.as_str() == "old-id" && f.body.as_deref() == Some("edited via old-id")
            )
        );

        let max_id = "x".repeat(FINDING_ID_BYTES_MAX);
        let mut prev_collide = ReviewReport::parse(&valid_json()).unwrap();
        prev_collide.findings.truncate(1);
        prev_collide.findings[0].id = FindingId::parse(&max_id).unwrap();
        prev_collide.findings[0]
            .set_draft("kept edited".to_owned())
            .unwrap();
        let mut inc_collide = ReviewReport::parse(&valid_json()).unwrap();
        inc_collide.findings.truncate(1);
        inc_collide.findings[0].id = FindingId::parse(&max_id).unwrap();
        assert!(preserve_edited_findings(&prev_collide, &mut inc_collide));
        assert!(inc_collide.validate().is_ok());

        let mut prev_dup = prev_collide.clone();
        let mut second = prev_collide.findings[0].clone();
        second.line = NonZeroU32::new(99).unwrap();
        second.set_draft("second edited".to_owned()).unwrap();
        prev_dup.findings.push(second);
        let mut inc_dup = ReviewReport::parse(&valid_json()).unwrap();
        inc_dup.findings.truncate(1);
        inc_dup.findings[0].id = FindingId::parse(&max_id).unwrap();
        assert!(preserve_edited_findings(&prev_dup, &mut inc_dup));
        assert_eq!(inc_dup.findings.len(), 2);
        assert!(inc_dup.findings[1].id.as_str().ends_with("-2"));
        assert!(inc_dup.findings[1].id.as_str().len() <= FINDING_ID_BYTES_MAX);
        assert!(inc_dup.validate().is_ok());
    }

    #[test]
    fn rejects_invalid_skill_summary_posted_url_and_total_payload() {
        assert!(FindingSkill::parse("//////both").is_err());
        assert!(FindingSkill::parse(&"a".repeat(FINDING_ID_BYTES_MAX + 1)).is_err());
        assert_eq!(FindingSkill::parse("/both").unwrap(), FindingSkill::Both);

        let mut report = ReviewReport::parse(&valid_json()).unwrap();
        report.findings[0].summary = "line1\nline2".to_owned();
        assert!(report.validate().is_err());

        let mut report = ReviewReport::parse(&valid_json()).unwrap();
        report.findings[0].posted_url = Some("https://".to_owned());
        assert!(report.validate().is_err());

        let mut report = ReviewReport::parse(&valid_json()).unwrap();
        report.findings[0].posted_url = Some("https:///path".to_owned());
        assert!(report.validate().is_err());

        let mut report = ReviewReport::parse(&valid_json()).unwrap();
        report.findings[0].posted_url = Some("https://github.com/o/r/pull/1#r1".to_owned());
        assert!(report.validate().is_ok());

        let mut huge = ReviewReport::parse(&valid_json()).unwrap();
        let template = huge.findings[0].clone();
        huge.findings.clear();
        let chunk = "a".repeat(FINDING_BODY_BYTES_MAX);
        let needed = REPORT_TEXT_BYTES_TOTAL_MAX / FINDING_BODY_BYTES_MAX + 2;
        for index in 0..needed {
            let mut finding = template.clone();
            finding.id = FindingId::parse(&format!("f{index}")).unwrap();
            finding.body = Some(chunk.clone());
            huge.findings.push(finding);
        }
        assert!(huge.validate().is_err());
    }

    #[test]
    fn extract_findings_summary_caps_output_at_utf8_boundary() {
        let mut huge = String::from("# Review Findings\n\n");
        let line = "é".repeat(500);
        for _ in 0..40 {
            huge.push_str(&line);
            huge.push('\n');
        }
        let summary = extract_findings_summary(&huge).unwrap();
        assert!(summary.len() <= PR_SUMMARY_BYTES_MAX);
    }
}

use std::collections::BTreeSet;
use std::fmt::{self, Write as _};
use std::num::NonZeroU32;
use std::path::{Component, Path, PathBuf};

use lune_protocol::git::GitOid;
use lune_protocol::github::GitHubPullPage;
use serde::{Deserialize, Serialize};

pub const REVIEWS_DIR: &str = "reviews";

pub const ILLEGAL_STATES_FILE: &str = "illegal-states.md";

pub const THERMO_NUCLEAR_FILE: &str = "thermo-nuclear.md";

pub const FINDINGS_FILE: &str = "findings.md";

pub const CONTEXT_FILE: &str = "context.md";

pub const REVIEW_JSON_FILE: &str = "review.json";

pub const FINDINGS_INCOMING_FILE: &str = "findings.incoming.md";

pub const REVIEW_INCOMING_JSON_FILE: &str = "review.incoming.json";

pub const REVIEW_LOCK_FILE: &str = ".review.lock";

pub const REVIEW_JSON_BYTES_MAX: usize = 4 * 1024 * 1024;

pub const MARKDOWN_BYTES_MAX: usize = 4 * 1024 * 1024;

pub const FINDINGS_MAX: usize = 512;

pub const FINDING_ID_BYTES_MAX: usize = 64;

pub const FINDING_PATH_BYTES_MAX: usize = 1024;

pub const FINDING_SUMMARY_BYTES_MAX: usize = 1024;

pub const FINDING_BODY_BYTES_MAX: usize = 32 * 1024;

pub const PR_SUMMARY_BYTES_MAX: usize = 8 * 1024;

pub const POSTED_URL_BYTES_MAX: usize = 2048;

pub const REPORT_TEXT_BYTES_TOTAL_MAX: usize = 768 * 1024;

const SUMMARY_LINES_MAX: usize = 2048;

const FINDING_ID_DEDUPE_ATTEMPTS_MAX: u32 = 1000;

const _: () = assert!(REVIEW_JSON_BYTES_MAX > 0);
const _: () = assert!(MARKDOWN_BYTES_MAX > 0);
const _: () = assert!(FINDINGS_MAX > 0);
const _: () = assert!(FINDINGS_MAX <= u32::MAX as usize);
const _: () = assert!(FINDING_ID_BYTES_MAX > 0);
const _: () = assert!(FINDING_PATH_BYTES_MAX > 0);
const _: () = assert!(FINDING_SUMMARY_BYTES_MAX > 0);
const _: () = assert!(FINDING_BODY_BYTES_MAX > 0);
const _: () = assert!(PR_SUMMARY_BYTES_MAX > 0);
const _: () = assert!(POSTED_URL_BYTES_MAX > 0);
const _: () = assert!(REPORT_TEXT_BYTES_TOTAL_MAX > 0);
const _: () = assert!(REPORT_TEXT_BYTES_TOTAL_MAX * 4 <= REVIEW_JSON_BYTES_MAX);
const _: () = assert!(REPORT_TEXT_BYTES_TOTAL_MAX * 4 <= MARKDOWN_BYTES_MAX);
const _: () = assert!(SUMMARY_LINES_MAX > 0);
const _: () = assert!(FINDING_ID_DEDUPE_ATTEMPTS_MAX > 1);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NonCommentTag {
    FollowUp,
    Drop,
}

impl NonCommentTag {
    #[must_use]
    pub const fn of(tag: FindingTag) -> Option<NonCommentTag> {
        match tag {
            FindingTag::Comment => None,
            FindingTag::FollowUp => Some(NonCommentTag::FollowUp),
            FindingTag::Drop => Some(NonCommentTag::Drop),
        }
    }

    #[must_use]
    pub const fn into_tag(self) -> FindingTag {
        match self {
            NonCommentTag::FollowUp => FindingTag::FollowUp,
            NonCommentTag::Drop => FindingTag::Drop,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        self.into_tag().as_str()
    }
}

impl fmt::Display for NonCommentTag {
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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

#[derive(Clone, Debug, PartialEq, Eq)]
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

impl fmt::Display for FindingSummary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

fn has_disallowed_multiline_control(raw: &str) -> bool {
    raw.chars()
        .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\t' | '\r'))
}

#[derive(Clone, Debug, PartialEq, Eq)]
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

impl fmt::Display for FindingBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpsUrl(String);

impl HttpsUrl {
    pub fn parse(raw: &str) -> Result<HttpsUrl, String> {
        if raw.len() > POSTED_URL_BYTES_MAX {
            return Err(format!("posted_url exceeds {POSTED_URL_BYTES_MAX} bytes"));
        }
        let Some(after_scheme) = raw.strip_prefix("https://") else {
            return Err(format!("posted_url {raw:?} is not a valid https URL"));
        };
        if raw
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '(' | ')' | '[' | ']'))
        {
            return Err(format!("posted_url {raw:?} is not a valid https URL"));
        }
        let authority = after_scheme
            .split(['/', '?', '#'])
            .next()
            .unwrap_or_default();
        if authority.is_empty() || authority.contains('@') {
            return Err(format!("posted_url {raw:?} is missing a valid host"));
        }
        let host = authority.split(':').next().unwrap_or_default();
        if host.is_empty()
            || !host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
            || host.starts_with('.')
            || host.ends_with('.')
            || host.starts_with('-')
            || host.ends_with('-')
        {
            return Err(format!("posted_url {raw:?} is missing a valid host"));
        }
        Ok(HttpsUrl(raw.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for HttpsUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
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

impl fmt::Display for ReportSummary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommentState {
    Pending { edited: bool, skipped: bool },
    Posted { url: HttpsUrl, edited: bool },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FindingDisposition {
    Comment {
        draft: FindingBody,
        state: CommentState,
    },
    FollowUp {
        note: Option<FindingBody>,
        edited: bool,
        skipped: bool,
    },
    Drop {
        reason: Option<FindingBody>,
        edited: bool,
        skipped: bool,
    },
}

impl FindingDisposition {
    #[must_use]
    pub const fn tag(&self) -> FindingTag {
        match self {
            FindingDisposition::Comment { .. } => FindingTag::Comment,
            FindingDisposition::FollowUp { .. } => FindingTag::FollowUp,
            FindingDisposition::Drop { .. } => FindingTag::Drop,
        }
    }

    #[must_use]
    pub fn body(&self) -> Option<&FindingBody> {
        match self {
            FindingDisposition::Comment { draft, .. } => Some(draft),
            FindingDisposition::FollowUp { note, .. } => note.as_ref(),
            FindingDisposition::Drop { reason, .. } => reason.as_ref(),
        }
    }

    #[must_use]
    pub const fn is_edited(&self) -> bool {
        match self {
            FindingDisposition::Comment {
                state: CommentState::Pending { edited, .. } | CommentState::Posted { edited, .. },
                ..
            }
            | FindingDisposition::FollowUp { edited, .. }
            | FindingDisposition::Drop { edited, .. } => *edited,
        }
    }

    #[must_use]
    pub const fn is_skipped(&self) -> bool {
        match self {
            FindingDisposition::Comment {
                state: CommentState::Pending { skipped, .. },
                ..
            }
            | FindingDisposition::FollowUp { skipped, .. }
            | FindingDisposition::Drop { skipped, .. } => *skipped,
            FindingDisposition::Comment {
                state: CommentState::Posted { .. },
                ..
            } => false,
        }
    }

    #[must_use]
    pub fn posted_url(&self) -> Option<&HttpsUrl> {
        match self {
            FindingDisposition::Comment {
                state: CommentState::Posted { url, .. },
                ..
            } => Some(url),
            FindingDisposition::Comment {
                state: CommentState::Pending { .. },
                ..
            }
            | FindingDisposition::FollowUp { .. }
            | FindingDisposition::Drop { .. } => None,
        }
    }

    #[must_use]
    pub const fn is_posted(&self) -> bool {
        matches!(
            self,
            FindingDisposition::Comment {
                state: CommentState::Posted { .. },
                ..
            }
        )
    }

    #[must_use]
    pub const fn is_user_curated(&self) -> bool {
        self.is_edited() || self.is_skipped() || self.is_posted()
    }

    #[must_use]
    pub fn is_postable(&self) -> bool {
        self.tag() == FindingTag::Comment && !self.is_skipped() && self.posted_url().is_none()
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "ReviewFindingOnDisk", into = "ReviewFindingOnDisk")]
pub struct ReviewFinding {
    id: FindingId,
    skill: FindingSkill,
    path: ReviewPath,
    lines: LineRange,
    side: DiffSide,
    summary: FindingSummary,
    disposition: FindingDisposition,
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
            Some(url) => Some(HttpsUrl::parse(&url).map_err(|why| format!("finding {id}: {why}"))?),
            None => None,
        };
        let disposition = match raw.tag {
            FindingTag::Comment => {
                let Some(draft) = body else {
                    return Err(format!(
                        "finding {id}: comment finding must include a non-empty draft body"
                    ));
                };
                let state = match posted_url {
                    Some(url) => {
                        if raw.skipped {
                            return Err(format!(
                                "finding {id}: posted comment cannot also be marked skipped"
                            ));
                        }
                        CommentState::Posted {
                            url,
                            edited: raw.edited,
                        }
                    }
                    None => CommentState::Pending {
                        edited: raw.edited,
                        skipped: raw.skipped,
                    },
                };
                FindingDisposition::Comment { draft, state }
            }
            FindingTag::FollowUp => {
                if posted_url.is_some() {
                    return Err(format!(
                        "finding {id}: only comment findings may carry posted_url"
                    ));
                }
                FindingDisposition::FollowUp {
                    note: body,
                    edited: raw.edited,
                    skipped: raw.skipped,
                }
            }
            FindingTag::Drop => {
                if posted_url.is_some() {
                    return Err(format!(
                        "finding {id}: only comment findings may carry posted_url"
                    ));
                }
                FindingDisposition::Drop {
                    reason: body,
                    edited: raw.edited,
                    skipped: raw.skipped,
                }
            }
        };
        Ok(ReviewFinding {
            id,
            skill: raw.skill,
            path: raw.path,
            lines,
            side: raw.side,
            summary,
            disposition,
        })
    }
}

impl From<ReviewFinding> for ReviewFindingOnDisk {
    fn from(finding: ReviewFinding) -> ReviewFindingOnDisk {
        let tag = finding.disposition.tag();
        let (body, edited, skipped, posted_url) = match finding.disposition {
            FindingDisposition::Comment { draft, state } => match state {
                CommentState::Pending { edited, skipped } => (Some(draft.0), edited, skipped, None),
                CommentState::Posted { url, edited } => (Some(draft.0), edited, false, Some(url.0)),
            },
            FindingDisposition::FollowUp {
                note,
                edited,
                skipped,
            } => (note.map(|b| b.0), edited, skipped, None),
            FindingDisposition::Drop {
                reason,
                edited,
                skipped,
            } => (reason.map(|b| b.0), edited, skipped, None),
        };
        ReviewFindingOnDisk {
            id: finding.id,
            tag,
            skill: finding.skill,
            path: finding.path,
            line: finding.lines.line(),
            start_line: finding.lines.start_line(),
            side: finding.side,
            summary: finding.summary.0,
            body,
            skipped,
            edited,
            posted_url,
        }
    }
}

impl ReviewFinding {
    #[must_use]
    pub fn new(
        id: FindingId,
        skill: FindingSkill,
        path: ReviewPath,
        lines: LineRange,
        side: DiffSide,
        summary: FindingSummary,
        disposition: FindingDisposition,
    ) -> ReviewFinding {
        ReviewFinding {
            id,
            skill,
            path,
            lines,
            side,
            summary,
            disposition,
        }
    }

    #[must_use]
    pub fn id(&self) -> &FindingId {
        &self.id
    }

    #[must_use]
    pub const fn tag(&self) -> FindingTag {
        self.disposition.tag()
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
    pub const fn lines(&self) -> LineRange {
        self.lines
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
    pub fn disposition(&self) -> &FindingDisposition {
        &self.disposition
    }

    #[must_use]
    pub fn body(&self) -> Option<&FindingBody> {
        self.disposition.body()
    }

    #[must_use]
    pub fn body_str(&self) -> Option<&str> {
        self.disposition.body().map(FindingBody::as_str)
    }

    #[must_use]
    pub const fn is_edited(&self) -> bool {
        self.disposition.is_edited()
    }

    #[must_use]
    pub const fn is_skipped(&self) -> bool {
        self.disposition.is_skipped()
    }

    #[must_use]
    pub fn posted_url(&self) -> Option<&HttpsUrl> {
        self.disposition.posted_url()
    }

    #[must_use]
    pub const fn is_posted(&self) -> bool {
        self.disposition.is_posted()
    }

    #[must_use]
    pub const fn is_user_curated(&self) -> bool {
        self.disposition.is_user_curated()
    }

    #[must_use]
    pub fn is_postable(&self) -> bool {
        self.disposition.is_postable()
    }

    #[must_use]
    pub fn location_label(&self) -> String {
        match self.lines.start_line() {
            Some(start) => format!("{}:{start}-{}", self.path, self.lines.line()),
            None => format!("{}:{}", self.path, self.lines.line()),
        }
    }

    pub fn set_draft(&mut self, draft: &str) -> Result<(), String> {
        if self.is_posted() {
            return Err(format!(
                "finding {}: already posted to GitHub and cannot be edited",
                self.id
            ));
        }
        match &mut self.disposition {
            FindingDisposition::Comment {
                draft: current,
                state: CommentState::Pending { edited, .. },
            } => {
                *current = FindingBody::parse(draft).map_err(|why| {
                    if draft.trim().is_empty() {
                        format!(
                            "finding {}: comment finding must include a non-empty draft body",
                            self.id
                        )
                    } else {
                        format!("finding {}: {why}", self.id)
                    }
                })?;
                *edited = true;
            }
            FindingDisposition::Comment {
                state: CommentState::Posted { .. },
                ..
            } => {
                unreachable!("posted findings returned early above");
            }
            FindingDisposition::FollowUp { note, edited, .. } => {
                *note = parse_optional_draft(&self.id, draft)?;
                *edited = true;
            }
            FindingDisposition::Drop { reason, edited, .. } => {
                *reason = parse_optional_draft(&self.id, draft)?;
                *edited = true;
            }
        }
        assert!(self.is_edited());
        Ok(())
    }

    pub fn set_tag(&mut self, tag: FindingTag, draft: Option<&str>) -> Result<(), String> {
        if self.is_posted() {
            return Err(format!(
                "finding {}: already posted to GitHub and cannot be re-tagged",
                self.id
            ));
        }
        let skipped = self.is_skipped();
        let next_body = match draft {
            Some(text) => parse_optional_draft(&self.id, text)?,
            None => self.body().cloned(),
        };
        let next_disposition = match tag {
            FindingTag::Comment => {
                let Some(draft) = next_body else {
                    return Err(format!(
                        "finding {}: comment finding must include a non-empty draft body",
                        self.id
                    ));
                };
                FindingDisposition::Comment {
                    draft,
                    state: CommentState::Pending {
                        edited: true,
                        skipped,
                    },
                }
            }
            FindingTag::FollowUp => FindingDisposition::FollowUp {
                note: next_body,
                edited: true,
                skipped,
            },
            FindingTag::Drop => FindingDisposition::Drop {
                reason: next_body,
                edited: true,
                skipped,
            },
        };
        self.disposition = next_disposition;
        assert!(self.is_edited());
        Ok(())
    }

    pub fn toggle_skipped(&mut self) -> Result<bool, String> {
        match &mut self.disposition {
            FindingDisposition::Comment {
                state: CommentState::Posted { .. },
                ..
            } => Err(format!(
                "finding {}: already posted to GitHub and cannot be skipped",
                self.id
            )),
            FindingDisposition::Comment {
                state: CommentState::Pending { skipped, .. },
                ..
            }
            | FindingDisposition::FollowUp { skipped, .. }
            | FindingDisposition::Drop { skipped, .. } => {
                *skipped = !*skipped;
                Ok(*skipped)
            }
        }
    }

    fn text_bytes(&self) -> usize {
        self.id
            .as_str()
            .len()
            .saturating_add(self.path.as_str().len())
            .saturating_add(self.summary.as_str().len())
            .saturating_add(self.body_str().map_or(0, str::len))
            .saturating_add(self.posted_url().map_or(0, |url| url.as_str().len()))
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

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviewReportOnDisk {
    #[serde(with = "crate::flows::git_oid")]
    head_sha: GitOid,
    #[serde(default, skip_serializing_if = "is_zero")]
    revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    summary: Option<String>,
    findings: Vec<ReviewFinding>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "ReviewReportOnDisk", into = "ReviewReportOnDisk")]
pub struct ReviewReport {
    head_sha: GitOid,
    revision: u64,
    summary: Option<ReportSummary>,
    findings: Vec<ReviewFinding>,
}

impl TryFrom<ReviewReportOnDisk> for ReviewReport {
    type Error = String;

    fn try_from(raw: ReviewReportOnDisk) -> Result<ReviewReport, String> {
        let summary = raw
            .summary
            .as_deref()
            .map(ReportSummary::parse)
            .transpose()?;
        ReviewReport::build(raw.head_sha, raw.revision, summary, raw.findings)
    }
}

impl From<ReviewReport> for ReviewReportOnDisk {
    fn from(report: ReviewReport) -> ReviewReportOnDisk {
        ReviewReportOnDisk {
            head_sha: report.head_sha,
            revision: report.revision,
            summary: report.summary.map(|summary| summary.0),
            findings: report.findings,
        }
    }
}

impl ReviewReport {
    pub fn new(
        head_sha: GitOid,
        summary: Option<ReportSummary>,
        findings: Vec<ReviewFinding>,
    ) -> Result<ReviewReport, String> {
        ReviewReport::build(head_sha, 0, summary, findings)
    }

    fn build(
        head_sha: GitOid,
        revision: u64,
        summary: Option<ReportSummary>,
        findings: Vec<ReviewFinding>,
    ) -> Result<ReviewReport, String> {
        validate_report_parts(summary.as_ref(), &findings)?;
        Ok(ReviewReport {
            head_sha,
            revision,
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

    pub fn validate(&self) -> Result<(), String> {
        validate_report_parts(self.summary.as_ref(), &self.findings)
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
        Ok(())
    }

    pub fn edit_finding_draft(&mut self, id: &FindingId, draft: &str) -> Result<(), String> {
        let index = self
            .findings
            .iter()
            .position(|finding| finding.id == *id)
            .ok_or_else(|| format!("finding {id}: not found"))?;
        let mut candidate = self.findings[index].clone();
        candidate.set_draft(draft)?;
        self.check_replacement_budget(index, &candidate)?;
        self.findings[index] = candidate;
        Ok(())
    }

    pub fn set_finding_tag(
        &mut self,
        id: &FindingId,
        tag: FindingTag,
        draft: Option<&str>,
    ) -> Result<(), String> {
        let index = self
            .findings
            .iter()
            .position(|finding| finding.id == *id)
            .ok_or_else(|| format!("finding {id}: not found"))?;
        let mut candidate = self.findings[index].clone();
        candidate.set_tag(tag, draft)?;
        self.check_replacement_budget(index, &candidate)?;
        self.findings[index] = candidate;
        Ok(())
    }

    pub fn toggle_finding_skipped(&mut self, id: &FindingId) -> Result<bool, String> {
        let index = self
            .findings
            .iter()
            .position(|finding| finding.id == *id)
            .ok_or_else(|| format!("finding {id}: not found"))?;
        self.findings[index].toggle_skipped()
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
            if total_text_bytes > REPORT_TEXT_BYTES_TOTAL_MAX {
                return Err(format!(
                    "review findings exceed total payload limit of {REPORT_TEXT_BYTES_TOTAL_MAX} bytes"
                ));
            }
        }
        Ok(())
    }

    pub fn postable_comments(&self) -> impl Iterator<Item = &ReviewFinding> {
        self.findings.iter().filter(|finding| finding.is_postable())
    }

    #[must_use]
    pub fn comment_counts(&self) -> (u32, u32) {
        let mut already_posted = 0u32;
        let mut skipped = 0u32;
        for finding in &self.findings {
            if finding.tag() != FindingTag::Comment {
                continue;
            }
            if finding.posted_url().is_some() {
                already_posted = already_posted.saturating_add(1);
            } else if finding.is_skipped() {
                skipped = skipped.saturating_add(1);
            }
        }
        (already_posted, skipped)
    }
}

fn validate_report_parts(
    summary: Option<&ReportSummary>,
    findings: &[ReviewFinding],
) -> Result<(), String> {
    let mut total_text_bytes = summary.map_or(0, |text| text.as_str().len());
    if findings.len() > FINDINGS_MAX {
        return Err(format!(
            "review lists {} findings, exceeding limit of {FINDINGS_MAX}",
            findings.len()
        ));
    }
    let mut seen = BTreeSet::new();
    for finding in findings {
        if !seen.insert(finding.id.as_str()) {
            return Err(format!("duplicate finding id {:?}", finding.id.as_str()));
        }
        total_text_bytes = total_text_bytes.saturating_add(finding.text_bytes());
        if total_text_bytes > REPORT_TEXT_BYTES_TOTAL_MAX {
            return Err(format!(
                "review findings exceed total payload limit of {REPORT_TEXT_BYTES_TOTAL_MAX} bytes"
            ));
        }
    }
    assert!(findings.len() <= FINDINGS_MAX);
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

    for tag in FindingTag::ALL {
        writeln!(markdown, "## {}\n", tag.section_heading())
            .expect("writing to String is infallible");
        let mut wrote_any = false;
        for finding in report
            .findings
            .iter()
            .filter(|finding| finding.tag() == tag)
        {
            wrote_any = true;
            let mut flags = String::new();
            if finding.is_edited() {
                flags.push_str(" [edited]");
            }
            if finding.is_skipped() {
                flags.push_str(" [skipped]");
            }
            if finding.is_posted() {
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
        }
        if !wrote_any {
            markdown.push_str("_None._\n");
        }
        markdown.push('\n');
    }
    markdown
}

pub fn preserve_edited_findings(
    previous: &ReviewReport,
    incoming: &mut ReviewReport,
) -> Result<bool, String> {
    assert!(previous.findings.len() <= FINDINGS_MAX);
    assert!(incoming.findings.len() <= FINDINGS_MAX);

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
            if merge_preserved_finding(previous_finding, &mut merged[target_index]) {
                changed = true;
            }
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
            if merge_preserved_finding(previous_finding, &mut merged[idx]) {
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
    validate_report_parts(incoming.summary.as_ref(), &merged)?;
    incoming.findings = merged;
    assert!(incoming.findings.len() <= FINDINGS_MAX);
    Ok(changed)
}

fn same_finding_location(left: &ReviewFinding, right: &ReviewFinding) -> bool {
    left.path == right.path && left.lines.line() == right.lines.line() && left.side == right.side
}

fn merge_preserved_finding(previous: &ReviewFinding, target: &mut ReviewFinding) -> bool {
    if previous.is_posted() {
        let mut changed = false;
        if target.lines != previous.lines {
            target.lines = previous.lines;
            changed = true;
        }
        if target.disposition != previous.disposition {
            target.disposition = previous.disposition.clone();
            changed = true;
        }
        return changed;
    }
    if previous.is_edited() {
        if target.disposition != previous.disposition {
            target.disposition = previous.disposition.clone();
            return true;
        }
        return false;
    }
    if previous.is_skipped() && !target.is_skipped() {
        match &mut target.disposition {
            FindingDisposition::Comment {
                state: CommentState::Pending { skipped, .. },
                ..
            }
            | FindingDisposition::FollowUp { skipped, .. }
            | FindingDisposition::Drop { skipped, .. } => {
                *skipped = true;
                return true;
            }
            FindingDisposition::Comment {
                state: CommentState::Posted { .. },
                ..
            } => {}
        }
    }
    false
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
        assert_eq!(report.revision(), 0);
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
    fn editing_and_retagging_mark_finding_edited_and_protect_posted_comments() {
        let mut report = ReviewReport::parse(&valid_json()).unwrap();
        let f1 = FindingId::parse("f1").unwrap();
        let f3 = FindingId::parse("f3").unwrap();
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
        assert!(
            report
                .set_finding_tag(&f3, FindingTag::Comment, None)
                .is_err()
        );
        report
            .set_finding_tag(&f3, FindingTag::Comment, Some("actually worth mentioning?"))
            .unwrap();
        assert_eq!(report.finding(&f3).unwrap().tag(), FindingTag::Comment);
        assert!(report.finding(&f3).unwrap().is_edited());
        assert_eq!(
            report.finding(&f3).unwrap().body_str(),
            Some("actually worth mentioning?")
        );

        report
            .set_finding_tag(&f1, FindingTag::FollowUp, None)
            .unwrap();
        assert_eq!(report.finding(&f1).unwrap().tag(), FindingTag::FollowUp);
        assert!(report.toggle_finding_skipped(&f1).unwrap());
        assert!(report.finding(&f1).unwrap().is_skipped());
        assert!(report.validate().is_ok());

        let posted_json = format!(
            r#"{{"head_sha":"{SHA_A}","findings":[{{"id":"p1","tag":"comment","skill":"thermo-nuclear","path":"a.rs","line":1,"side":"RIGHT","summary":"bug","body":"fix?","posted_url":"https://github.com/o/r/pull/1#r1"}}]}}"#
        );
        let mut posted = ReviewReport::parse(&posted_json).unwrap();
        let p1 = FindingId::parse("p1").unwrap();
        assert!(posted.edit_finding_draft(&p1, "new text").is_err());
        assert!(posted.set_finding_tag(&p1, FindingTag::Drop, None).is_err());
        assert!(posted.toggle_finding_skipped(&p1).is_err());
    }

    #[test]
    fn renders_findings_markdown_and_round_trips_pr_summary() {
        let mut report = ReviewReport::parse(&valid_json()).unwrap();
        let f1 = FindingId::parse("f1").unwrap();
        report
            .edit_finding_draft(&f1, "first line\nsecond line")
            .unwrap();
        report.toggle_finding_skipped(&f1).unwrap();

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
      "tag": "drop",
      "skill": "both",
      "path": "src/old.rs",
      "line": 9,
      "side": "LEFT",
      "summary": "skipped by user",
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
                .map(HttpsUrl::as_str),
            Some("https://github.com/o/r/pull/1#r1")
        );
        assert!(incoming.finding(&f3).unwrap().is_skipped());
        assert!(incoming.validate().is_ok());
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
        assert!(FindingSkill::parse(&"a".repeat(FINDING_ID_BYTES_MAX + 1)).is_err());
        assert_eq!(FindingSkill::parse("/both").unwrap(), FindingSkill::Both);

        assert!(FindingSummary::parse("line1\nline2").is_err());
        assert!(FindingBody::parse("bad\x1b[31mred").is_err());
        assert!(ReportSummary::parse("bad\x07bell").is_err());
        assert!(HttpsUrl::parse("https://").is_err());
        assert!(HttpsUrl::parse("https:///path").is_err());
        assert!(HttpsUrl::parse("https://?foo").is_err());
        assert!(HttpsUrl::parse("https://@evil.com").is_err());
        assert!(HttpsUrl::parse("https://github.com/o/r/pull/1(x)").is_err());
        assert!(HttpsUrl::parse("https://github.com/o/r/pull/1#r1").is_ok());

        let head = GitOid::parse(SHA_A).unwrap();
        let chunk = FindingBody::parse(&"a".repeat(FINDING_BODY_BYTES_MAX)).unwrap();
        let needed = REPORT_TEXT_BYTES_TOTAL_MAX / FINDING_BODY_BYTES_MAX + 2;
        let mut findings = Vec::new();
        for index in 0..needed {
            findings.push(ReviewFinding::new(
                FindingId::parse(&format!("f{index}")).unwrap(),
                FindingSkill::ThermoNuclear,
                ReviewPath::parse("src/lib.rs").unwrap(),
                LineRange::single(NonZeroU32::new(1).unwrap()),
                DiffSide::Right,
                FindingSummary::parse("summary").unwrap(),
                FindingDisposition::Comment {
                    draft: chunk.clone(),
                    state: CommentState::Pending {
                        edited: false,
                        skipped: false,
                    },
                },
            ));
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
}

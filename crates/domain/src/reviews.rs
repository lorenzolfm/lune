use std::collections::BTreeSet;
use std::fmt;
use std::num::NonZeroU32;
use std::path::{Component, Path, PathBuf};

use lune_protocol::github::PullPage;
use serde::{Deserialize, Serialize};

use crate::flows::GitOid;

pub const REVIEWS_DIR: &str = "reviews";

pub const ILLEGAL_STATES_FILE: &str = "illegal-states.md";

pub const THERMO_NUCLEAR_FILE: &str = "thermo-nuclear.md";

pub const FINDINGS_FILE: &str = "findings.md";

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

const _: () = assert!(REVIEW_JSON_BYTES_MAX > 0);
const _: () = assert!(MARKDOWN_BYTES_MAX > 0);
const _: () = assert!(FINDINGS_MAX > 0);
const _: () = assert!(FINDING_ID_BYTES_MAX > 0);
const _: () = assert!(FINDING_PATH_BYTES_MAX > 0);
const _: () = assert!(FINDING_SUMMARY_BYTES_MAX > 0);
const _: () = assert!(FINDING_BODY_BYTES_MAX > 0);
const _: () = assert!(REVIEW_SUMMARY_BYTES_MAX > 0);
const _: () = assert!(POSTED_URL_BYTES_MAX > 0);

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
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            FindingTag::Comment => "comment",
            FindingTag::FollowUp => "follow-up",
            FindingTag::Drop => "drop",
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
        match raw.trim().trim_start_matches('/') {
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
        if raw.trim().is_empty() {
            return Err("finding id must not be empty".to_owned());
        }
        if raw.trim() != raw {
            return Err("finding id must not start or end with whitespace".to_owned());
        }
        if raw.len() > FINDING_ID_BYTES_MAX {
            return Err(format!("finding id exceeds {FINDING_ID_BYTES_MAX} bytes"));
        }
        if raw.chars().any(char::is_control) {
            return Err("finding id must not contain control characters".to_owned());
        }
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
        if raw.trim().is_empty() {
            return Err("finding path must not be empty".to_owned());
        }
        if raw.trim() != raw {
            return Err("finding path must not start or end with whitespace".to_owned());
        }
        if raw.len() > FINDING_PATH_BYTES_MAX {
            return Err(format!(
                "finding path exceeds {FINDING_PATH_BYTES_MAX} bytes"
            ));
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewFinding {
    pub id: FindingId,
    pub tag: FindingTag,
    pub skill: FindingSkill,
    pub path: ReviewPath,
    pub line: NonZeroU32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_line: Option<NonZeroU32>,
    pub side: DiffSide,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub skipped: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub edited: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub posted_url: Option<String>,
}

impl ReviewFinding {
    pub fn validate(&self) -> Result<(), String> {
        if let Some(start) = self.start_line
            && start >= self.line
        {
            return Err(format!(
                "finding {}: start_line ({start}) must be less than line ({})",
                self.id, self.line
            ));
        }
        if self.summary.trim().is_empty() {
            return Err(format!("finding {}: summary must not be empty", self.id));
        }
        if self.summary.len() > FINDING_SUMMARY_BYTES_MAX {
            return Err(format!(
                "finding {}: summary exceeds {FINDING_SUMMARY_BYTES_MAX} bytes",
                self.id
            ));
        }
        if self.summary.as_bytes().contains(&0) {
            return Err(format!(
                "finding {}: summary must not contain NUL bytes",
                self.id
            ));
        }
        match (&self.tag, &self.body) {
            (FindingTag::Comment, None) => {
                return Err(format!(
                    "finding {}: comment finding must include a non-empty draft body",
                    self.id
                ));
            }
            (FindingTag::Comment, Some(body)) if body.trim().is_empty() => {
                return Err(format!(
                    "finding {}: comment finding must include a non-empty draft body",
                    self.id
                ));
            }
            (FindingTag::FollowUp | FindingTag::Drop, Some(body)) if body.trim().is_empty() => {
                return Err(format!(
                    "finding {}: body must not be empty when present",
                    self.id
                ));
            }
            (_, Some(body)) => {
                if body.len() > FINDING_BODY_BYTES_MAX {
                    return Err(format!(
                        "finding {}: body exceeds {FINDING_BODY_BYTES_MAX} bytes",
                        self.id
                    ));
                }
                if body.as_bytes().contains(&0) {
                    return Err(format!(
                        "finding {}: body must not contain NUL bytes",
                        self.id
                    ));
                }
            }
            (FindingTag::FollowUp | FindingTag::Drop, None) => {}
        }
        if let Some(url) = &self.posted_url {
            if self.tag == FindingTag::Drop {
                return Err(format!(
                    "finding {}: dropped finding cannot carry a posted_url",
                    self.id
                ));
            }
            if self.skipped {
                return Err(format!(
                    "finding {}: skipped finding cannot carry a posted_url",
                    self.id
                ));
            }
            let Some(rest) = url.strip_prefix("https://") else {
                return Err(format!(
                    "finding {}: posted_url {url:?} is not a valid https URL",
                    self.id
                ));
            };
            if rest.is_empty() || rest.starts_with('/') {
                return Err(format!(
                    "finding {}: posted_url {url:?} must include a host",
                    self.id
                ));
            }
            if url.len() > POSTED_URL_BYTES_MAX {
                return Err(format!(
                    "finding {}: posted_url exceeds {POSTED_URL_BYTES_MAX} bytes",
                    self.id
                ));
            }
            if url.chars().any(|c| c.is_control() || c.is_whitespace()) {
                return Err(format!(
                    "finding {}: posted_url {url:?} must not contain control or whitespace characters",
                    self.id
                ));
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewReport {
    pub head_sha: GitOid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    pub findings: Vec<ReviewFinding>,
}

impl ReviewReport {
    pub fn parse(raw: &str) -> Result<ReviewReport, String> {
        if raw.len() > REVIEW_JSON_BYTES_MAX {
            return Err(format!("review.json exceeds {REVIEW_JSON_BYTES_MAX} bytes"));
        }
        let report: ReviewReport =
            serde_json::from_str(raw).map_err(|error| format!("review.json: {error}"))?;
        report.validate()?;
        Ok(report)
    }

    pub fn validate(&self) -> Result<(), String> {
        if let Some(summary) = &self.summary {
            if summary.trim().is_empty() {
                return Err("review summary must not be empty when present".to_owned());
            }
            if summary.len() > REVIEW_SUMMARY_BYTES_MAX {
                return Err(format!(
                    "review summary exceeds {REVIEW_SUMMARY_BYTES_MAX} bytes"
                ));
            }
            if summary.as_bytes().contains(&0) {
                return Err("review summary must not contain NUL bytes".to_owned());
            }
        }
        if self.findings.len() > FINDINGS_MAX {
            return Err(format!(
                "review lists {} findings, exceeding limit of {FINDINGS_MAX}",
                self.findings.len()
            ));
        }
        let mut seen = BTreeSet::new();
        for finding in &self.findings {
            if !seen.insert(finding.id.as_str()) {
                return Err(format!("duplicate finding id {:?}", finding.id.as_str()));
            }
            finding.validate()?;
        }
        assert!(self.findings.len() <= FINDINGS_MAX);
        assert_eq!(seen.len(), self.findings.len());
        Ok(())
    }

    pub fn validate_for_head(&self, expected_head: &GitOid) -> Result<(), String> {
        self.validate()?;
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
        assert_eq!(
            self.validate(),
            Ok(()),
            "review report invariants hold before encoding"
        );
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

pub fn review_dir(state_dir: &Path, pr: &PullPage, head_sha: &GitOid) -> Result<PathBuf, String> {
    if !pr.is_on_github() {
        return Err(format!(
            "only pull requests on github.com are reviewed, not {}",
            pr.url()
        ));
    }
    let owner = pr.repository().owner();
    let repo = pr.repository().name();
    let number = pr.number().get().to_string();
    let sha = head_sha.as_str();
    for (field, component) in [
        ("owner", owner),
        ("repo", repo),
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
        assert_eq!(report.head_sha.as_str(), SHA_A);
        assert_eq!(report.findings.len(), 3);
        assert_eq!(report.findings[0].tag, FindingTag::Comment);
        assert_eq!(report.findings[0].skill, FindingSkill::ThermoNuclear);
        assert_eq!(report.findings[1].tag, FindingTag::FollowUp);
        assert_eq!(report.findings[1].skill, FindingSkill::IllegalStates);
        assert_eq!(report.findings[2].tag, FindingTag::Drop);
        assert_eq!(report.findings[2].skill, FindingSkill::Both);
        assert_eq!(report.findings[2].side, DiffSide::Left);

        let expected = GitOid::parse(SHA_A).unwrap();
        assert_eq!(report.validate_for_head(&expected), Ok(()));
        let other = GitOid::parse(SHA_B).unwrap();
        assert!(report.validate_for_head(&other).is_err());

        let encoded = report.to_json_pretty().unwrap();
        let round_tripped = ReviewReport::parse(&encoded).unwrap();
        assert_eq!(round_tripped, report);
    }

    #[test]
    fn rejects_invalid_review_reports() {
        let missing_body = format!(
            r#"{{"head_sha":"{SHA_A}","findings":[{{"id":"f1","tag":"comment","skill":"thermo-nuclear","path":"a.rs","line":1,"side":"RIGHT","summary":"bug"}}]}}"#
        );
        assert!(ReviewReport::parse(&missing_body).is_err());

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
        let pr = PullPage::parse("https://github.com/lorenzolfm/lune/pull/1085").unwrap();
        let sha = GitOid::parse(SHA_A).unwrap();
        let dir = review_dir(Path::new("/state/lune"), &pr, &sha).unwrap();
        assert_eq!(
            dir,
            PathBuf::from(format!("/state/lune/reviews/lorenzolfm/lune/1085/{SHA_A}"))
        );
    }
}

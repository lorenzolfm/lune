use std::path::Path;
use std::time::SystemTime;

use lune_domain::flows::GitOid;
use lune_domain::reviews::{
    DraftAckKind, FINDING_BODY_BYTES_MAX, FINDINGS_MAX, FindingId, IssueLink, PR_SUMMARY_BYTES_MAX,
    REVIEW_JSON_BYTES_MAX, ReviewMode, ReviewReport, ReviewStage, clamp_utf8, review_dir,
};
use lune_protocol::RPC_MESSAGE_BYTES_MAX;
use lune_protocol::github::GitHubPullPage;
use prost_types::Timestamp;

use crate::api::{
    AckKind, ListSavedReviewsRequest, ListSavedReviewsResponse, LoadedReviewFindings, On,
    ReadReviewFindingsRequest, ReadReviewFindingsResponse, RecordReviewFindingIssueRequest,
    RecordReviewFindingIssueResponse, ReviewReportMode, SavedReviewEntry, SavedReviewStage,
    UpdateReviewFindingsRequest, UpdateReviewFindingsResponse, read_review_findings_request,
    read_review_findings_response, update_review_findings_request, update_review_findings_response,
};
use crate::flows::review_store::{
    self, LoadReviewOutcome, SAVED_REVIEWS_MAX, SavedReview, SavedReviewCounts, UpdateOutcome,
};

pub const REVIEW_ERROR_BYTES_MAX: usize = 2048;

const _: () = assert!(REVIEW_ERROR_BYTES_MAX > 0);
const _: () = assert!(REVIEW_ERROR_BYTES_MAX < RPC_MESSAGE_BYTES_MAX);
const _: () = assert!(REVIEW_JSON_BYTES_MAX + PR_SUMMARY_BYTES_MAX + 1024 < RPC_MESSAGE_BYTES_MAX);
const _: () = assert!(SAVED_REVIEWS_MAX * (PR_SUMMARY_BYTES_MAX + 512) < RPC_MESSAGE_BYTES_MAX);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReviewMutationOp {
    EditFindingDraft { id: FindingId, draft: String },
    PickFindingWithDraft { id: FindingId, draft: String },
    ToggleFindingPicked { id: FindingId },
    EditReplyDraft { id: FindingId, draft: String },
    PickReplyWithDraft { id: FindingId, draft: String },
    ToggleReplyPicked { id: FindingId },
    EditDraftAck { kind: DraftAckKind, note: String },
    ToggleDraftAckKind,
}

impl ReviewMutationOp {
    pub fn apply(&self, report: &mut ReviewReport) -> Result<(), String> {
        match self {
            ReviewMutationOp::EditFindingDraft { id, draft } => {
                report.edit_finding_draft(id, draft)
            }
            ReviewMutationOp::PickFindingWithDraft { id, draft } => {
                report.pick_finding_with_draft(id, draft)
            }
            ReviewMutationOp::ToggleFindingPicked { id } => {
                report.toggle_finding_picked(id).map(|_| ())
            }
            ReviewMutationOp::EditReplyDraft { id, draft } => report.edit_reply_draft(id, draft),
            ReviewMutationOp::PickReplyWithDraft { id, draft } => {
                report.pick_reply_with_draft(id, draft)
            }
            ReviewMutationOp::ToggleReplyPicked { id } => {
                report.toggle_reply_picked(id).map(|_| ())
            }
            ReviewMutationOp::EditDraftAck { kind, note } => report.edit_draft_ack(*kind, note),
            ReviewMutationOp::ToggleDraftAckKind => {
                let ack = report
                    .draft_ack()
                    .cloned()
                    .ok_or_else(|| "no drafted ACK to update".to_owned())?;
                let next_kind = ack.kind().toggle();
                let note = ack.note_str().unwrap_or("").to_owned();
                report.edit_draft_ack(next_kind, &note)
            }
        }
    }

    #[must_use]
    pub fn to_api(&self) -> update_review_findings_request::Mutation {
        match self {
            ReviewMutationOp::EditFindingDraft { id, draft } => {
                update_review_findings_request::Mutation::EditFindingDraft(
                    update_review_findings_request::EditFindingDraft {
                        id: id.as_str().to_owned(),
                        draft: draft.clone(),
                    },
                )
            }
            ReviewMutationOp::PickFindingWithDraft { id, draft } => {
                update_review_findings_request::Mutation::PickFindingWithDraft(
                    update_review_findings_request::PickFindingWithDraft {
                        id: id.as_str().to_owned(),
                        draft: draft.clone(),
                    },
                )
            }
            ReviewMutationOp::ToggleFindingPicked { id } => {
                update_review_findings_request::Mutation::ToggleFindingPicked(
                    update_review_findings_request::ToggleFindingPicked {
                        id: id.as_str().to_owned(),
                    },
                )
            }
            ReviewMutationOp::EditReplyDraft { id, draft } => {
                update_review_findings_request::Mutation::EditReplyDraft(
                    update_review_findings_request::EditReplyDraft {
                        id: id.as_str().to_owned(),
                        draft: draft.clone(),
                    },
                )
            }
            ReviewMutationOp::PickReplyWithDraft { id, draft } => {
                update_review_findings_request::Mutation::PickReplyWithDraft(
                    update_review_findings_request::PickReplyWithDraft {
                        id: id.as_str().to_owned(),
                        draft: draft.clone(),
                    },
                )
            }
            ReviewMutationOp::ToggleReplyPicked { id } => {
                update_review_findings_request::Mutation::ToggleReplyPicked(
                    update_review_findings_request::ToggleReplyPicked {
                        id: id.as_str().to_owned(),
                    },
                )
            }
            ReviewMutationOp::EditDraftAck { kind, note } => {
                update_review_findings_request::Mutation::EditDraftAck(
                    update_review_findings_request::EditDraftAck {
                        kind: draft_ack_kind_to_api(*kind).into(),
                        note: note.clone(),
                    },
                )
            }
            ReviewMutationOp::ToggleDraftAckKind => {
                update_review_findings_request::Mutation::ToggleDraftAckKind(())
            }
        }
    }

    pub fn of_api(
        raw: update_review_findings_request::Mutation,
    ) -> Result<ReviewMutationOp, String> {
        match raw {
            update_review_findings_request::Mutation::EditFindingDraft(edit) => {
                let id = FindingId::parse(&edit.id).map_err(|why| format!("id: {why}"))?;
                check_draft_len("draft", &edit.draft)?;
                Ok(ReviewMutationOp::EditFindingDraft {
                    id,
                    draft: edit.draft,
                })
            }
            update_review_findings_request::Mutation::PickFindingWithDraft(pick) => {
                let id = FindingId::parse(&pick.id).map_err(|why| format!("id: {why}"))?;
                check_draft_len("draft", &pick.draft)?;
                Ok(ReviewMutationOp::PickFindingWithDraft {
                    id,
                    draft: pick.draft,
                })
            }
            update_review_findings_request::Mutation::ToggleFindingPicked(toggle) => {
                let id = FindingId::parse(&toggle.id).map_err(|why| format!("id: {why}"))?;
                Ok(ReviewMutationOp::ToggleFindingPicked { id })
            }
            update_review_findings_request::Mutation::EditReplyDraft(edit) => {
                let id = FindingId::parse(&edit.id).map_err(|why| format!("id: {why}"))?;
                check_draft_len("draft", &edit.draft)?;
                Ok(ReviewMutationOp::EditReplyDraft {
                    id,
                    draft: edit.draft,
                })
            }
            update_review_findings_request::Mutation::PickReplyWithDraft(pick) => {
                let id = FindingId::parse(&pick.id).map_err(|why| format!("id: {why}"))?;
                check_draft_len("draft", &pick.draft)?;
                Ok(ReviewMutationOp::PickReplyWithDraft {
                    id,
                    draft: pick.draft,
                })
            }
            update_review_findings_request::Mutation::ToggleReplyPicked(toggle) => {
                let id = FindingId::parse(&toggle.id).map_err(|why| format!("id: {why}"))?;
                Ok(ReviewMutationOp::ToggleReplyPicked { id })
            }
            update_review_findings_request::Mutation::EditDraftAck(edit) => {
                let kind = draft_ack_kind_of_api(edit.kind)?;
                check_draft_len("note", &edit.note)?;
                Ok(ReviewMutationOp::EditDraftAck {
                    kind,
                    note: edit.note,
                })
            }
            update_review_findings_request::Mutation::ToggleDraftAckKind(()) => {
                Ok(ReviewMutationOp::ToggleDraftAckKind)
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadedReview {
    pub head_sha: GitOid,
    pub report: ReviewReport,
    pub pr_summary: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadReviewOutcome {
    Absent,
    Loaded(Box<LoadedReview>),
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedReviewSummary {
    pub pr: GitHubPullPage,
    pub head_sha: GitOid,
    pub mode: ReviewMode,
    pub summary: Option<String>,
    pub modified: SystemTime,
    pub counts: SavedReviewCounts,
    pub stage: ReviewStage,
}

impl From<SavedReview> for SavedReviewSummary {
    fn from(saved: SavedReview) -> SavedReviewSummary {
        SavedReviewSummary {
            pr: saved.pr,
            head_sha: saved.head_sha,
            mode: saved.mode,
            summary: saved.summary,
            modified: saved.modified,
            counts: saved.counts,
            stage: saved.stage,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadReviewTarget {
    Exact(GitOid),
    HeadOrLatest(GitOid),
    Latest,
}

impl ReadReviewTarget {
    #[must_use]
    pub fn to_api(&self) -> read_review_findings_request::Target {
        match self {
            ReadReviewTarget::Exact(head_sha) => {
                read_review_findings_request::Target::ExactHeadSha(head_sha.as_str().to_owned())
            }
            ReadReviewTarget::HeadOrLatest(head_sha) => {
                read_review_findings_request::Target::HeadShaOrLatest(head_sha.as_str().to_owned())
            }
            ReadReviewTarget::Latest => read_review_findings_request::Target::Latest(()),
        }
    }

    pub fn of_api(raw: read_review_findings_request::Target) -> Result<ReadReviewTarget, String> {
        match raw {
            read_review_findings_request::Target::ExactHeadSha(sha) => {
                let head_sha =
                    GitOid::parse(&sha).map_err(|why| format!("exact_head_sha: {why}"))?;
                Ok(ReadReviewTarget::Exact(head_sha))
            }
            read_review_findings_request::Target::HeadShaOrLatest(sha) => {
                let head_sha =
                    GitOid::parse(&sha).map_err(|why| format!("head_sha_or_latest: {why}"))?;
                Ok(ReadReviewTarget::HeadOrLatest(head_sha))
            }
            read_review_findings_request::Target::Latest(()) => Ok(ReadReviewTarget::Latest),
        }
    }
}

pub struct ParsedReadRequest {
    pub on: Option<On>,
    pub pr: GitHubPullPage,
    pub target: ReadReviewTarget,
}

pub struct ParsedUpdateRequest {
    pub on: Option<On>,
    pub pr: GitHubPullPage,
    pub head_sha: GitOid,
    pub expected_revision: u64,
    pub op: ReviewMutationOp,
}

pub struct ParsedRecordIssueRequest {
    pub on: Option<On>,
    pub pr: GitHubPullPage,
    pub head_sha: GitOid,
    pub finding_id: FindingId,
    pub issue_url: IssueLink,
}

#[must_use]
pub fn read_request(
    on: Option<On>,
    pr: &GitHubPullPage,
    target: &ReadReviewTarget,
) -> ReadReviewFindingsRequest {
    ReadReviewFindingsRequest {
        on,
        pr_url: pr.url().to_owned(),
        target: Some(target.to_api()),
    }
}

pub fn open_handoff_findings(
    state_dir: &Path,
    pr: &GitHubPullPage,
) -> Vec<crate::transcripts::HandoffFinding> {
    let report = match review_store::latest_loaded_review_for_pull(state_dir, pr) {
        Ok(Some((_, report, _))) => report,
        Ok(None) => return Vec::new(),
        Err(why) => {
            crate::log::say(&format!(
                "handoff review findings for {} could not be read: {why}",
                pr.url()
            ));
            return Vec::new();
        }
    };
    report
        .findings()
        .iter()
        .filter_map(crate::transcripts::HandoffFinding::from_review_finding)
        .collect()
}

pub fn parse_read_request(raw: ReadReviewFindingsRequest) -> Result<ParsedReadRequest, String> {
    let pr = GitHubPullPage::parse(&raw.pr_url).map_err(|why| format!("pr_url: {why}"))?;
    let target = raw
        .target
        .ok_or_else(|| "target is required".to_owned())
        .and_then(ReadReviewTarget::of_api)?;
    Ok(ParsedReadRequest {
        on: raw.on,
        pr,
        target,
    })
}

#[must_use]
pub fn execute_read(
    state_dir: &Path,
    pr: &GitHubPullPage,
    target: &ReadReviewTarget,
) -> ReadReviewFindingsResponse {
    match target {
        ReadReviewTarget::Exact(expected_head) => {
            let dir = match review_dir(state_dir, pr, expected_head) {
                Ok(dir) => dir,
                Err(why) => return failed_read_response(&why),
            };
            match review_store::load_review_dir(&dir, expected_head) {
                LoadReviewOutcome::Loaded { report, pr_summary } => {
                    encode_loaded_read(&report, pr_summary.as_deref())
                }
                LoadReviewOutcome::Failed(why) => failed_read_response(&why),
                LoadReviewOutcome::Absent => ReadReviewFindingsResponse {
                    outcome: Some(read_review_findings_response::Outcome::Absent(())),
                },
            }
        }
        ReadReviewTarget::HeadOrLatest(expected_head) => {
            let dir = match review_dir(state_dir, pr, expected_head) {
                Ok(dir) => dir,
                Err(why) => return failed_read_response(&why),
            };
            match review_store::load_review_dir(&dir, expected_head) {
                LoadReviewOutcome::Loaded { report, pr_summary } => {
                    encode_loaded_read(&report, pr_summary.as_deref())
                }
                LoadReviewOutcome::Failed(why) => failed_read_response(&why),
                LoadReviewOutcome::Absent => execute_read_latest(state_dir, pr),
            }
        }
        ReadReviewTarget::Latest => execute_read_latest(state_dir, pr),
    }
}

fn execute_read_latest(state_dir: &Path, pr: &GitHubPullPage) -> ReadReviewFindingsResponse {
    match review_store::latest_loaded_review_for_pull(state_dir, pr) {
        Ok(Some((_, report, pr_summary))) => encode_loaded_read(&report, pr_summary.as_deref()),
        Ok(None) => ReadReviewFindingsResponse {
            outcome: Some(read_review_findings_response::Outcome::Absent(())),
        },
        Err(why) => failed_read_response(&why),
    }
}

pub fn decode_read_response(
    raw: ReadReviewFindingsResponse,
    target: &ReadReviewTarget,
) -> Result<ReadReviewOutcome, String> {
    let outcome = raw
        .outcome
        .ok_or_else(|| "review findings response had no outcome".to_owned())?;
    match outcome {
        read_review_findings_response::Outcome::Absent(()) => Ok(ReadReviewOutcome::Absent),
        read_review_findings_response::Outcome::Failed(error) => {
            if error.len() > REVIEW_ERROR_BYTES_MAX {
                return Err(format!(
                    "review findings error exceeds {REVIEW_ERROR_BYTES_MAX} bytes"
                ));
            }
            Ok(ReadReviewOutcome::Failed(error))
        }
        read_review_findings_response::Outcome::Loaded(loaded) => {
            let decoded = decode_loaded_findings(loaded)?;
            if let ReadReviewTarget::Exact(expected) = target
                && decoded.head_sha != *expected
            {
                return Err(format!(
                    "review findings head ({}) did not match requested head ({expected})",
                    decoded.head_sha
                ));
            }
            Ok(ReadReviewOutcome::Loaded(Box::new(decoded)))
        }
    }
}

#[must_use]
pub fn update_request(
    on: Option<On>,
    pr: &GitHubPullPage,
    head_sha: &GitOid,
    expected_revision: u64,
    op: &ReviewMutationOp,
) -> UpdateReviewFindingsRequest {
    UpdateReviewFindingsRequest {
        on,
        pr_url: pr.url().to_owned(),
        head_sha: head_sha.as_str().to_owned(),
        expected_revision,
        mutation: Some(op.to_api()),
    }
}

pub fn parse_update_request(
    raw: UpdateReviewFindingsRequest,
) -> Result<ParsedUpdateRequest, String> {
    let pr = GitHubPullPage::parse(&raw.pr_url).map_err(|why| format!("pr_url: {why}"))?;
    let head_sha = GitOid::parse(&raw.head_sha).map_err(|why| format!("head_sha: {why}"))?;
    let mutation = raw
        .mutation
        .ok_or_else(|| "mutation is required".to_owned())?;
    let op = ReviewMutationOp::of_api(mutation)?;
    Ok(ParsedUpdateRequest {
        on: raw.on,
        pr,
        head_sha,
        expected_revision: raw.expected_revision,
        op,
    })
}

pub fn execute_update(
    state_dir: &Path,
    pr: &GitHubPullPage,
    head_sha: &GitOid,
    expected_revision: u64,
    op: &ReviewMutationOp,
) -> Result<UpdateReviewFindingsResponse, String> {
    let dir = review_dir(state_dir, pr, head_sha)?;
    let outcome = review_store::update_review_dir(&dir, head_sha, expected_revision, |report| {
        op.apply(report)
    })?;
    match outcome {
        UpdateOutcome::Saved { report, pr_summary } => Ok(UpdateReviewFindingsResponse {
            outcome: Some(update_review_findings_response::Outcome::Saved(
                encode_loaded_findings(&report, pr_summary.as_deref())?,
            )),
        }),
        UpdateOutcome::Conflict {
            latest_report,
            latest_summary,
        } => Ok(UpdateReviewFindingsResponse {
            outcome: Some(update_review_findings_response::Outcome::Conflict(
                encode_loaded_findings(&latest_report, latest_summary.as_deref())?,
            )),
        }),
    }
}

pub fn decode_update_response(
    raw: UpdateReviewFindingsResponse,
    expected_head: &GitOid,
) -> Result<UpdateOutcome, String> {
    let outcome = raw
        .outcome
        .ok_or_else(|| "review update response had no outcome".to_owned())?;
    match outcome {
        update_review_findings_response::Outcome::Saved(loaded) => {
            let decoded = decode_loaded_findings(loaded)?;
            if decoded.head_sha != *expected_head {
                return Err(format!(
                    "saved review head ({}) did not match expected head ({expected_head})",
                    decoded.head_sha
                ));
            }
            Ok(UpdateOutcome::Saved {
                report: decoded.report,
                pr_summary: decoded.pr_summary,
            })
        }
        update_review_findings_response::Outcome::Conflict(loaded) => {
            let decoded = decode_loaded_findings(loaded)?;
            if decoded.head_sha != *expected_head {
                return Err(format!(
                    "conflicting review head ({}) did not match expected head ({expected_head})",
                    decoded.head_sha
                ));
            }
            Ok(UpdateOutcome::Conflict {
                latest_report: decoded.report,
                latest_summary: decoded.pr_summary,
            })
        }
    }
}

#[must_use]
pub fn record_issue_request(
    on: Option<On>,
    pr: &GitHubPullPage,
    head_sha: &GitOid,
    finding_id: &FindingId,
    issue_url: &IssueLink,
) -> RecordReviewFindingIssueRequest {
    RecordReviewFindingIssueRequest {
        on,
        pr_url: pr.url().to_owned(),
        head_sha: head_sha.as_str().to_owned(),
        finding_id: finding_id.as_str().to_owned(),
        issue_url: issue_url.url().to_owned(),
    }
}

pub fn parse_record_issue_request(
    raw: RecordReviewFindingIssueRequest,
) -> Result<ParsedRecordIssueRequest, String> {
    let pr = GitHubPullPage::parse(&raw.pr_url).map_err(|why| format!("pr_url: {why}"))?;
    let head_sha = GitOid::parse(&raw.head_sha).map_err(|why| format!("head_sha: {why}"))?;
    let finding_id =
        FindingId::parse(&raw.finding_id).map_err(|why| format!("finding_id: {why}"))?;
    let issue_url = IssueLink::parse(&raw.issue_url).map_err(|why| format!("issue_url: {why}"))?;
    Ok(ParsedRecordIssueRequest {
        on: raw.on,
        pr,
        head_sha,
        finding_id,
        issue_url,
    })
}

pub fn execute_record_issue(
    state_dir: &Path,
    pr: &GitHubPullPage,
    head_sha: &GitOid,
    finding_id: &FindingId,
    issue_url: IssueLink,
) -> Result<RecordReviewFindingIssueResponse, String> {
    let dir = review_dir(state_dir, pr, head_sha)?;
    let (report, pr_summary) =
        review_store::record_finding_issue_loaded(&dir, head_sha, finding_id, issue_url)?;
    let saved = encode_loaded_findings(&report, pr_summary.as_deref())?;
    Ok(RecordReviewFindingIssueResponse { saved: Some(saved) })
}

pub fn decode_record_issue_response(
    raw: RecordReviewFindingIssueResponse,
    expected_head: &GitOid,
) -> Result<LoadedReview, String> {
    let saved = raw
        .saved
        .ok_or_else(|| "record issue response had no saved review".to_owned())?;
    let decoded = decode_loaded_findings(saved)?;
    if decoded.head_sha != *expected_head {
        return Err(format!(
            "recorded review head ({}) did not match expected head ({expected_head})",
            decoded.head_sha
        ));
    }
    Ok(decoded)
}

#[must_use]
pub fn list_request(on: Option<On>) -> ListSavedReviewsRequest {
    ListSavedReviewsRequest { on }
}

pub fn execute_list(state_dir: &Path) -> Result<ListSavedReviewsResponse, String> {
    let reviews = review_store::list_reviews(state_dir)?;
    assert!(reviews.len() <= SAVED_REVIEWS_MAX);
    let entries = reviews
        .iter()
        .take(SAVED_REVIEWS_MAX)
        .map(encode_saved_review_entry)
        .collect::<Result<Vec<_>, String>>()?;
    Ok(ListSavedReviewsResponse { reviews: entries })
}

pub fn decode_list_response(
    raw: ListSavedReviewsResponse,
) -> Result<Vec<SavedReviewSummary>, String> {
    if raw.reviews.len() > SAVED_REVIEWS_MAX {
        return Err(format!(
            "saved reviews response returned {} entries, over limit {SAVED_REVIEWS_MAX}",
            raw.reviews.len()
        ));
    }
    raw.reviews
        .into_iter()
        .map(decode_saved_review_entry)
        .collect()
}

fn check_draft_len(field: &str, text: &str) -> Result<(), String> {
    if text.len() > FINDING_BODY_BYTES_MAX {
        return Err(format!("{field} exceeds {FINDING_BODY_BYTES_MAX} bytes"));
    }
    Ok(())
}

fn draft_ack_kind_to_api(kind: DraftAckKind) -> AckKind {
    match kind {
        DraftAckKind::Ack => AckKind::Ack,
        DraftAckKind::UtAck => AckKind::UtAck,
    }
}

fn draft_ack_kind_of_api(raw: i32) -> Result<DraftAckKind, String> {
    match AckKind::try_from(raw) {
        Ok(AckKind::Ack) => Ok(DraftAckKind::Ack),
        Ok(AckKind::UtAck) => Ok(DraftAckKind::UtAck),
        Ok(AckKind::Unspecified) | Err(_) => {
            Err("kind: unspecified or unknown ACK kind".to_owned())
        }
    }
}

fn review_mode_to_api(mode: ReviewMode) -> ReviewReportMode {
    match mode {
        ReviewMode::OthersPr => ReviewReportMode::OthersPr,
        ReviewMode::OwnPr => ReviewReportMode::OwnPr,
    }
}

fn review_mode_of_api(raw: i32) -> Result<ReviewMode, String> {
    match ReviewReportMode::try_from(raw) {
        Ok(ReviewReportMode::OthersPr) => Ok(ReviewMode::OthersPr),
        Ok(ReviewReportMode::OwnPr) => Ok(ReviewMode::OwnPr),
        Ok(ReviewReportMode::Unspecified) | Err(_) => {
            Err("mode: unspecified or unknown review mode".to_owned())
        }
    }
}

fn review_stage_to_api(stage: ReviewStage) -> SavedReviewStage {
    match stage {
        ReviewStage::Findings => SavedReviewStage::Findings,
        ReviewStage::ReadyToPost => SavedReviewStage::ReadyToPost,
        ReviewStage::Posted => SavedReviewStage::Posted,
        ReviewStage::Acked => SavedReviewStage::Acked,
    }
}

fn review_stage_of_api(raw: i32) -> Result<ReviewStage, String> {
    match SavedReviewStage::try_from(raw) {
        Ok(SavedReviewStage::Findings) => Ok(ReviewStage::Findings),
        Ok(SavedReviewStage::ReadyToPost) => Ok(ReviewStage::ReadyToPost),
        Ok(SavedReviewStage::Posted) => Ok(ReviewStage::Posted),
        Ok(SavedReviewStage::Acked) => Ok(ReviewStage::Acked),
        Ok(SavedReviewStage::Unspecified) | Err(_) => {
            Err("stage: unspecified or unknown review stage".to_owned())
        }
    }
}

fn clamp_summary(summary: Option<&str>) -> Option<String> {
    summary.map(|text| {
        let (bounded, _) = clamp_utf8(text, PR_SUMMARY_BYTES_MAX);
        bounded.to_owned()
    })
}

fn failed_read_response(why: &str) -> ReadReviewFindingsResponse {
    let (bounded, _) = clamp_utf8(why, REVIEW_ERROR_BYTES_MAX);
    ReadReviewFindingsResponse {
        outcome: Some(read_review_findings_response::Outcome::Failed(
            bounded.to_owned(),
        )),
    }
}

fn encode_loaded_read(
    report: &ReviewReport,
    pr_summary: Option<&str>,
) -> ReadReviewFindingsResponse {
    match encode_loaded_findings(report, pr_summary) {
        Ok(loaded) => ReadReviewFindingsResponse {
            outcome: Some(read_review_findings_response::Outcome::Loaded(loaded)),
        },
        Err(why) => failed_read_response(&why),
    }
}

fn encode_loaded_findings(
    report: &ReviewReport,
    pr_summary: Option<&str>,
) -> Result<LoadedReviewFindings, String> {
    report.validate()?;
    let report_json =
        serde_json::to_string(report).map_err(|error| format!("review report: {error}"))?;
    if report_json.len() > REVIEW_JSON_BYTES_MAX {
        return Err(format!(
            "encoded review report ({} bytes) exceeds {REVIEW_JSON_BYTES_MAX} bytes",
            report_json.len()
        ));
    }
    let summary = clamp_summary(pr_summary);
    assert!(report_json.len() <= REVIEW_JSON_BYTES_MAX);
    assert!(
        summary
            .as_ref()
            .is_none_or(|text| text.len() <= PR_SUMMARY_BYTES_MAX)
    );
    Ok(LoadedReviewFindings {
        head_sha: report.head_sha().as_str().to_owned(),
        report_json,
        pr_summary: summary,
    })
}

fn decode_loaded_findings(raw: LoadedReviewFindings) -> Result<LoadedReview, String> {
    let head_sha = GitOid::parse(&raw.head_sha).map_err(|why| format!("head_sha: {why}"))?;
    if raw.report_json.len() > REVIEW_JSON_BYTES_MAX {
        return Err(format!(
            "review report exceeds {REVIEW_JSON_BYTES_MAX} bytes"
        ));
    }
    if let Some(summary) = &raw.pr_summary
        && summary.len() > PR_SUMMARY_BYTES_MAX
    {
        return Err(format!(
            "review summary exceeds {PR_SUMMARY_BYTES_MAX} bytes"
        ));
    }
    let report = ReviewReport::parse(&raw.report_json)?;
    report.validate_for_head(&head_sha)?;
    Ok(LoadedReview {
        head_sha,
        report,
        pr_summary: raw.pr_summary,
    })
}

fn encode_saved_review_entry(saved: &SavedReview) -> Result<SavedReviewEntry, String> {
    assert!(saved.counts.total <= FINDINGS_MAX);
    assert!(saved.counts.picked <= saved.counts.total);
    assert!(saved.counts.fixed <= saved.counts.total);
    assert!(saved.counts.posted <= saved.counts.total);
    assert!(saved.counts.filed <= saved.counts.total);
    let to_u32 = |value: usize, label: &str| {
        u32::try_from(value).map_err(|_| format!("saved review {label} count overflowed u32"))
    };
    Ok(SavedReviewEntry {
        pr_url: saved.pr.url().to_owned(),
        head_sha: saved.head_sha.as_str().to_owned(),
        mode: review_mode_to_api(saved.mode).into(),
        summary: clamp_summary(saved.summary.as_deref()),
        modified: Some(Timestamp::from(saved.modified)),
        total: to_u32(saved.counts.total, "total")?,
        picked: to_u32(saved.counts.picked, "picked")?,
        fixed: to_u32(saved.counts.fixed, "fixed")?,
        posted: to_u32(saved.counts.posted, "posted")?,
        filed: to_u32(saved.counts.filed, "filed")?,
        stage: review_stage_to_api(saved.stage).into(),
    })
}

fn decode_saved_review_entry(raw: SavedReviewEntry) -> Result<SavedReviewSummary, String> {
    let pr = GitHubPullPage::parse(&raw.pr_url).map_err(|why| format!("pr_url: {why}"))?;
    let head_sha = GitOid::parse(&raw.head_sha).map_err(|why| format!("head_sha: {why}"))?;
    let mode = review_mode_of_api(raw.mode)?;
    let stage = review_stage_of_api(raw.stage)?;
    if let Some(summary) = &raw.summary
        && summary.len() > PR_SUMMARY_BYTES_MAX
    {
        return Err(format!(
            "saved review summary exceeds {PR_SUMMARY_BYTES_MAX} bytes"
        ));
    }
    let modified = match raw.modified {
        Some(ts) => {
            if !(0..1_000_000_000).contains(&ts.nanos) {
                return Err(format!("modified: invalid timestamp nanos ({})", ts.nanos));
            }
            SystemTime::try_from(ts).map_err(|err| format!("modified: invalid timestamp: {err}"))?
        }
        None => return Err("modified: timestamp is required".to_owned()),
    };
    let total = usize::try_from(raw.total).map_err(|_| "total count overflow".to_owned())?;
    if total > FINDINGS_MAX {
        return Err(format!(
            "saved review total ({total}) exceeds {FINDINGS_MAX}"
        ));
    }
    let bounded_count = |value: u32, label: &str| -> Result<usize, String> {
        let count = usize::try_from(value).map_err(|_| format!("{label} count overflow"))?;
        if count > total {
            return Err(format!(
                "saved review {label} count ({count}) exceeded total findings ({total})"
            ));
        }
        Ok(count)
    };
    Ok(SavedReviewSummary {
        pr,
        head_sha,
        mode,
        summary: raw.summary,
        modified,
        counts: SavedReviewCounts {
            total,
            picked: bounded_count(raw.picked, "picked")?,
            fixed: bounded_count(raw.fixed, "fixed")?,
            posted: bounded_count(raw.posted, "posted")?,
            filed: bounded_count(raw.filed, "filed")?,
        },
        stage,
    })
}

#[cfg(test)]
mod tests {
    use lune_domain::reviews::{FindingId, IssueLink, ReviewReport};

    use super::*;

    fn sample_pr() -> GitHubPullPage {
        GitHubPullPage::parse("https://github.com/acme/widget/pull/42").unwrap()
    }

    fn sample_head(ch: char) -> GitOid {
        GitOid::parse(&ch.to_string().repeat(40)).unwrap()
    }

    fn sample_report(head: &GitOid, body: &str) -> ReviewReport {
        let json = format!(
            r#"{{"head_sha":"{head}","mode":"own-pr","summary":"Adds backoff","findings":[
                {{"id":"f1","tag":"fix","skill":"thermo-nuclear","path":"src/lib.rs","line":7,"side":"RIGHT","summary":"overflow","body":{body:?}}},
                {{"id":"f2","tag":"follow-up","skill":"illegal-states","path":"src/client.rs","line":14,"side":"RIGHT","summary":"jitter","body":"add jitter"}}
            ]}}"#
        );
        ReviewReport::parse(&json).unwrap()
    }

    #[test]
    fn read_update_record_and_list_roundtrip_and_detect_conflicts() {
        let state = tempfile::tempdir().unwrap();
        let pr = sample_pr();
        let head = sample_head('a');
        let dir = review_dir(state.path(), &pr, &head).unwrap();
        let report = sample_report(&head, "initial draft");
        review_store::save_review_dir(&dir, &report, Some("Adds backoff")).unwrap();

        let exact = ReadReviewTarget::Exact(head.clone());
        let read_raw = execute_read(state.path(), &pr, &exact);
        let ReadReviewOutcome::Loaded(loaded) = decode_read_response(read_raw, &exact).unwrap()
        else {
            panic!("expected loaded review");
        };
        assert_eq!(loaded.head_sha, head);
        assert_eq!(loaded.pr_summary.as_deref(), Some("Adds backoff"));
        assert_eq!(loaded.report.revision(), 0);

        let f1 = FindingId::parse("f1").unwrap();
        let op1 = ReviewMutationOp::EditFindingDraft {
            id: f1.clone(),
            draft: "updated draft".to_owned(),
        };
        let updated_raw = execute_update(state.path(), &pr, &head, 0, &op1).unwrap();
        let UpdateOutcome::Saved {
            report: saved,
            pr_summary,
        } = decode_update_response(updated_raw, &head).unwrap()
        else {
            panic!("expected saved update");
        };
        assert_eq!(saved.revision(), 1);
        assert_eq!(pr_summary.as_deref(), Some("Adds backoff"));
        assert_eq!(
            saved.finding(&f1).unwrap().body_str(),
            Some("updated draft")
        );

        let op2 = ReviewMutationOp::EditFindingDraft {
            id: f1.clone(),
            draft: "stale writer".to_owned(),
        };
        let conflict_raw = execute_update(state.path(), &pr, &head, 0, &op2).unwrap();
        let UpdateOutcome::Conflict { latest_report, .. } =
            decode_update_response(conflict_raw, &head).unwrap()
        else {
            panic!("expected conflict for stale revision");
        };
        assert_eq!(latest_report.revision(), 1);
        assert_eq!(
            latest_report.finding(&f1).unwrap().body_str(),
            Some("updated draft")
        );

        let f2 = FindingId::parse("f2").unwrap();
        let link = IssueLink::parse("https://github.com/acme/widget/issues/99").unwrap();
        let recorded_raw =
            execute_record_issue(state.path(), &pr, &head, &f2, link.clone()).unwrap();
        let recorded = decode_record_issue_response(recorded_raw, &head).unwrap();
        assert_eq!(
            recorded.report.finding(&f2).unwrap().issue_url(),
            Some(&link)
        );

        let listed_raw = execute_list(state.path()).unwrap();
        let listed = decode_list_response(listed_raw).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].pr, pr);
        assert_eq!(listed[0].head_sha, head);
        assert_eq!(listed[0].counts.total, 2);
        assert_eq!(listed[0].counts.filed, 1);
    }

    #[test]
    fn decoders_reject_oversized_and_mismatched_responses() {
        let head = sample_head('a');
        let other = sample_head('b');
        let report = sample_report(&other, "draft");
        let loaded = encode_loaded_findings(&report, None).unwrap();
        let exact_head = ReadReviewTarget::Exact(head.clone());
        let head_or_latest = ReadReviewTarget::HeadOrLatest(head.clone());
        let mismatch = ReadReviewFindingsResponse {
            outcome: Some(read_review_findings_response::Outcome::Loaded(loaded)),
        };
        assert!(decode_read_response(mismatch, &exact_head).is_err());

        let too_large_error = ReadReviewFindingsResponse {
            outcome: Some(read_review_findings_response::Outcome::Failed(
                "x".repeat(REVIEW_ERROR_BYTES_MAX + 1),
            )),
        };
        assert!(decode_read_response(too_large_error, &head_or_latest).is_err());

        let too_many_reviews = ListSavedReviewsResponse {
            reviews: vec![SavedReviewEntry::default(); SAVED_REVIEWS_MAX + 1],
        };
        assert!(decode_list_response(too_many_reviews).is_err());

        let bad_read = ReadReviewFindingsRequest {
            on: None,
            pr_url: sample_pr().url().to_owned(),
            target: None,
        };
        assert!(parse_read_request(bad_read).is_err());

        let missing_modified = ListSavedReviewsResponse {
            reviews: vec![SavedReviewEntry {
                pr_url: sample_pr().url().to_owned(),
                head_sha: head.as_str().to_owned(),
                mode: ReviewReportMode::OwnPr.into(),
                summary: None,
                modified: None,
                total: 1,
                picked: 0,
                fixed: 0,
                posted: 0,
                filed: 0,
                stage: SavedReviewStage::Findings.into(),
            }],
        };
        assert!(
            decode_list_response(missing_modified)
                .unwrap_err()
                .contains("modified")
        );

        let invalid_modified = ListSavedReviewsResponse {
            reviews: vec![SavedReviewEntry {
                pr_url: sample_pr().url().to_owned(),
                head_sha: head.as_str().to_owned(),
                mode: ReviewReportMode::OwnPr.into(),
                summary: None,
                modified: Some(Timestamp {
                    seconds: 1,
                    nanos: -1,
                }),
                total: 1,
                picked: 0,
                fixed: 0,
                posted: 0,
                filed: 0,
                stage: SavedReviewStage::Findings.into(),
            }],
        };
        assert!(
            decode_list_response(invalid_modified)
                .unwrap_err()
                .contains("modified")
        );

        let excess_picked = ListSavedReviewsResponse {
            reviews: vec![SavedReviewEntry {
                pr_url: sample_pr().url().to_owned(),
                head_sha: head.as_str().to_owned(),
                mode: ReviewReportMode::OwnPr.into(),
                summary: None,
                modified: Some(Timestamp::from(SystemTime::UNIX_EPOCH)),
                total: 1,
                picked: 2,
                fixed: 0,
                posted: 0,
                filed: 0,
                stage: SavedReviewStage::Findings.into(),
            }],
        };
        assert!(
            decode_list_response(excess_picked)
                .unwrap_err()
                .contains("picked")
        );
    }
}

use std::fmt;
use std::io;
use std::process::{Command, ExitStatus};
use std::time::Duration;

use lune_domain::agent::Harness;
use lune_domain::git::ShortBranch;
use lune_domain::projects::Dir;
use lune_protocol::git::GitOid;
use lune_protocol::github::PullPage;
use lune_protocol::status::RefusalScope;
use serde::Deserialize;
use tonic::Code;

use crate::api::draft_source_control_request::DraftKind as ApiDraftKind;
use crate::api::git_push_response::{self, NeedsForceWithLease, Pushed};
use crate::api::git_stage_request::{Change, Paths, Target};
use crate::api::git_status_response::Upstream;
use crate::api::{
    CreatePullRequestRequest, CreatePullRequestResponse, DraftSourceControlRequest,
    DraftSourceControlResponse, GitCommitRequest, GitCommitResponse, GitFile, GitFileState,
    GitOperation, GitPushRequest, GitPushResponse, GitStageRequest, GitStageResponse,
    GitStatusRequest, GitStatusResponse, On, git_push_request,
};
use crate::git;
pub use crate::git::{
    Committed, Divergence, FileState, ManualPush, Operation, PushOutcome, StageChange, StagePaths,
    StageTarget, Uncommitted, WorktreeFile, WorktreeStatus,
};
use crate::github::{self, RepositoryName};
use crate::headless::{self, AnswerWith, NonEmpty, OneAnswer};
use crate::program::{self, Ran, Wanted};

pub const COMMITTING: Duration = Duration::from_mins(5);
pub const PUSHING: Duration = Duration::from_mins(5);
pub const CREATING_PR: Duration = Duration::from_mins(2);
pub const DRAFTING: Duration = Duration::from_mins(3);

const GH_LIMIT: Duration = Duration::from_secs(90);
const DRAFT_DIFF_BYTES_MAX: u64 = 48 * 1024;
const CLAUDE_MODEL: NonEmpty<'static> = match NonEmpty::try_new("sonnet") {
    Some(model) => model,
    None => unreachable!(),
};
const COMMIT_SYSTEM: NonEmpty<'static> = match NonEmpty::try_new(
    "Write a concise git commit message from the diff. Return only JSON with string fields \
     \"title\" (imperative subject line, <= 70 chars) and \"body\" (optional short explanation, \
     empty string if unnecessary).",
) {
    Some(s) => s,
    None => unreachable!(),
};
const PR_SYSTEM: NonEmpty<'static> = match NonEmpty::try_new(
    "Write a concise GitHub pull request title and markdown body from the commits and diff. \
     Return only JSON with string fields \"title\" (<= 70 chars) and \"body\" (brief summary \
     and verification notes).",
) {
    Some(s) => s,
    None => unreachable!(),
};

impl FileState {
    pub(crate) const fn to_api(self) -> GitFileState {
        match self {
            FileState::Untracked => GitFileState::Untracked,
            FileState::Unstaged => GitFileState::Unstaged,
            FileState::Staged => GitFileState::Staged,
            FileState::PartlyStaged => GitFileState::PartlyStaged,
        }
    }

    pub(crate) fn of_api(raw: i32) -> Result<Self, String> {
        match GitFileState::try_from(raw) {
            Ok(GitFileState::Untracked) => Ok(FileState::Untracked),
            Ok(GitFileState::Unstaged) => Ok(FileState::Unstaged),
            Ok(GitFileState::Staged) => Ok(FileState::Staged),
            Ok(GitFileState::PartlyStaged) => Ok(FileState::PartlyStaged),
            Ok(GitFileState::Unspecified) | Err(_) => {
                Err(format!("luned sent {raw}, no state of a file"))
            }
        }
    }
}

impl WorktreeFile {
    fn into_api(self) -> GitFile {
        GitFile {
            path: self.path,
            state: self.state.to_api().into(),
        }
    }

    fn of_api(api: GitFile) -> Result<Self, String> {
        Ok(Self {
            path: api.path,
            state: FileState::of_api(api.state)?,
        })
    }
}

fn files_of_api(files: Vec<GitFile>) -> Result<Vec<WorktreeFile>, String> {
    files.into_iter().map(WorktreeFile::of_api).collect()
}

impl Operation {
    const fn to_api(self) -> GitOperation {
        match self {
            Operation::Rebase => GitOperation::Rebase,
            Operation::Merge => GitOperation::Merge,
            Operation::CherryPick => GitOperation::CherryPick,
            Operation::Revert => GitOperation::Revert,
        }
    }

    fn of_api(raw: i32) -> Result<Self, String> {
        match GitOperation::try_from(raw) {
            Ok(GitOperation::Rebase) => Ok(Operation::Rebase),
            Ok(GitOperation::Merge) => Ok(Operation::Merge),
            Ok(GitOperation::CherryPick) => Ok(Operation::CherryPick),
            Ok(GitOperation::Revert) => Ok(Operation::Revert),
            Ok(GitOperation::Unspecified) | Err(_) => {
                Err(format!("luned sent {raw}, no git operation"))
            }
        }
    }
}

impl WorktreeStatus {
    #[must_use]
    pub fn into_api(self) -> GitStatusResponse {
        GitStatusResponse {
            branch: self.branch,
            base_branch: self.base_branch,
            upstream: self
                .upstream
                .map(|Divergence { ahead, behind }| Upstream { ahead, behind }),
            files: self.files.into_iter().map(WorktreeFile::into_api).collect(),
            in_progress: self.in_progress.map(|operation| operation.to_api().into()),
            head_message: self.head_message,
        }
    }

    pub fn of_api(api: GitStatusResponse) -> Result<Self, String> {
        Ok(Self {
            branch: api.branch,
            base_branch: api.base_branch,
            upstream: api
                .upstream
                .map(|Upstream { ahead, behind }| Divergence { ahead, behind }),
            files: files_of_api(api.files)?,
            in_progress: api.in_progress.map(Operation::of_api).transpose()?,
            head_message: api.head_message,
        })
    }
}

#[must_use]
pub fn staged_response(files: Vec<WorktreeFile>) -> GitStageResponse {
    GitStageResponse {
        files: files.into_iter().map(WorktreeFile::into_api).collect(),
    }
}

pub fn staged_of_api(api: GitStageResponse) -> Result<Vec<WorktreeFile>, String> {
    files_of_api(api.files)
}

impl StageTarget {
    pub fn of_api(target: Option<Target>) -> Result<Self, String> {
        match target {
            Some(Target::All(())) => Ok(StageTarget::All),
            Some(Target::Paths(Paths { paths })) => {
                StagePaths::parse(paths).map(StageTarget::Paths)
            }
            None => Err("target: must be all or paths".to_owned()),
        }
    }

    fn into_api(self) -> Target {
        match self {
            StageTarget::All => Target::All(()),
            StageTarget::Paths(paths) => Target::Paths(Paths {
                paths: paths.into_vec(),
            }),
        }
    }
}

impl StageChange {
    pub fn of_api(raw: i32) -> Result<Self, String> {
        match Change::try_from(raw) {
            Ok(Change::Stage) => Ok(StageChange::Stage),
            Ok(Change::Unstage) => Ok(StageChange::Unstage),
            Ok(Change::Unspecified) | Err(_) => Err("change: must be stage or unstage".to_owned()),
        }
    }

    const fn to_api(self) -> Change {
        match self {
            StageChange::Stage => Change::Stage,
            StageChange::Unstage => Change::Unstage,
        }
    }
}

impl ManualPush {
    pub fn of_api(push: Option<git_push_request::Push>) -> Result<Self, String> {
        match push {
            Some(git_push_request::Push::FastForward(())) => Ok(ManualPush::FastForward),
            Some(git_push_request::Push::ForceWithLease(git_push_request::ForceWithLease {
                confirmed_head,
            })) => Ok(ManualPush::ForceWithLease {
                confirmed_head: confirmed_head
                    .as_deref()
                    .map(GitOid::parse)
                    .transpose()
                    .map_err(|why| format!("confirmed_head: {why}"))?,
            }),
            None => Err("push: must be fast_forward or force_with_lease".to_owned()),
        }
    }

    fn into_api(self) -> git_push_request::Push {
        match self {
            ManualPush::FastForward => git_push_request::Push::FastForward(()),
            ManualPush::ForceWithLease { confirmed_head } => {
                git_push_request::Push::ForceWithLease(git_push_request::ForceWithLease {
                    confirmed_head: confirmed_head.map(String::from),
                })
            }
        }
    }
}

impl Committed {
    #[must_use]
    pub fn into_api(self) -> GitCommitResponse {
        GitCommitResponse {
            oid: self.oid.into(),
            summary: self.summary,
        }
    }

    pub fn of_api(api: GitCommitResponse) -> Result<Self, String> {
        Ok(Self {
            oid: GitOid::parse(&api.oid)?,
            summary: api.summary,
        })
    }
}

impl Uncommitted {
    #[must_use]
    pub fn of(why: String, code: Code) -> Self {
        if code == Code::Aborted {
            Uncommitted::Rejected(why)
        } else {
            Uncommitted::Other(why)
        }
    }
}

impl PushOutcome {
    #[must_use]
    pub fn into_api(self) -> GitPushResponse {
        let outcome = match self {
            PushOutcome::Pushed {
                branch,
                oid,
                forced_with_lease,
            } => git_push_response::Outcome::Pushed(Pushed {
                branch: branch.to_string(),
                oid: oid.into(),
                forced_with_lease,
            }),
            PushOutcome::NeedsForceWithLease {
                branch,
                local_head,
                reason,
            } => git_push_response::Outcome::NeedsForceWithLease(NeedsForceWithLease {
                branch: branch.to_string(),
                local_head: local_head.into(),
                reason,
            }),
        };
        GitPushResponse {
            outcome: Some(outcome),
        }
    }

    pub fn of_api(api: GitPushResponse) -> Result<Self, String> {
        match api.outcome {
            Some(git_push_response::Outcome::Pushed(pushed)) => Ok(PushOutcome::Pushed {
                branch: ShortBranch::parse(&pushed.branch)?,
                oid: GitOid::parse(&pushed.oid)?,
                forced_with_lease: pushed.forced_with_lease,
            }),
            Some(git_push_response::Outcome::NeedsForceWithLease(needs)) => {
                Ok(PushOutcome::NeedsForceWithLease {
                    branch: ShortBranch::parse(&needs.branch)?,
                    local_head: GitOid::parse(&needs.local_head)?,
                    reason: needs.reason,
                })
            }
            None => Err("luned sent a push response without an outcome".to_owned()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreatedPullRequest {
    pub url: String,
    pub title: String,
    pub draft: bool,
}

impl CreatedPullRequest {
    #[must_use]
    pub fn to_api(&self) -> CreatePullRequestResponse {
        CreatePullRequestResponse {
            url: self.url.clone(),
            title: self.title.clone(),
            draft: self.draft,
        }
    }

    pub fn of_api(api: CreatePullRequestResponse) -> Result<Self, String> {
        if api.url.trim().is_empty() {
            return Err("luned returned an empty pull request url".to_owned());
        }
        Ok(Self {
            url: api.url,
            title: api.title,
            draft: api.draft,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DraftKind {
    Commit,
    Amend,
    PullRequest,
}

impl DraftKind {
    #[must_use]
    pub const fn to_api(self) -> i32 {
        match self {
            DraftKind::Commit => ApiDraftKind::Commit as i32,
            DraftKind::Amend => ApiDraftKind::Amend as i32,
            DraftKind::PullRequest => ApiDraftKind::PullRequest as i32,
        }
    }

    pub fn of_api(raw: i32) -> Result<Self, String> {
        match ApiDraftKind::try_from(raw) {
            Ok(ApiDraftKind::Commit) => Ok(DraftKind::Commit),
            Ok(ApiDraftKind::Amend) => Ok(DraftKind::Amend),
            Ok(ApiDraftKind::PullRequest) => Ok(DraftKind::PullRequest),
            Ok(ApiDraftKind::Unspecified) | Err(_) => {
                Err("kind: must be commit, amend or pull_request".to_owned())
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DraftedText {
    pub title: String,
    pub body: String,
}

impl DraftedText {
    #[must_use]
    pub fn to_api(&self) -> DraftSourceControlResponse {
        DraftSourceControlResponse {
            title: self.title.clone(),
            body: self.body.clone(),
        }
    }

    #[must_use]
    pub fn of_api(api: DraftSourceControlResponse) -> Self {
        Self {
            title: api.title,
            body: api.body,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Uncreated {
    Refused(String),
    InDoubt(String),
}

impl Uncreated {
    #[must_use]
    pub fn of(why: String, code: Code) -> Self {
        if RefusalScope::Filings.is_refusal_i32(code as i32) {
            Uncreated::Refused(why)
        } else {
            Uncreated::InDoubt(why)
        }
    }

    #[must_use]
    pub fn reason(&self) -> &str {
        match self {
            Uncreated::Refused(why) | Uncreated::InDoubt(why) => why,
        }
    }
}

impl fmt::Display for Uncreated {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.reason())
    }
}

#[must_use]
pub fn status_request(on: Option<On>, dir: &Dir) -> GitStatusRequest {
    GitStatusRequest {
        on,
        dir: dir.to_string(),
    }
}

#[must_use]
pub fn stage_request(
    on: Option<On>,
    dir: &Dir,
    target: StageTarget,
    change: StageChange,
) -> GitStageRequest {
    GitStageRequest {
        on,
        dir: dir.to_string(),
        target: Some(target.into_api()),
        change: change.to_api().into(),
    }
}

#[must_use]
pub fn commit_request(on: Option<On>, dir: &Dir, message: String, amend: bool) -> GitCommitRequest {
    GitCommitRequest {
        on,
        dir: dir.to_string(),
        message,
        amend,
    }
}

#[must_use]
pub fn push_request(on: Option<On>, dir: &Dir, push: ManualPush) -> GitPushRequest {
    GitPushRequest {
        on,
        dir: dir.to_string(),
        push: Some(push.into_api()),
    }
}

#[must_use]
pub fn create_pr_request(
    on: Option<On>,
    dir: &Dir,
    title: String,
    body: String,
    base: Option<String>,
    draft: bool,
) -> CreatePullRequestRequest {
    CreatePullRequestRequest {
        on,
        dir: dir.to_string(),
        title,
        body,
        base,
        draft,
    }
}

#[must_use]
pub fn draft_request(
    on: Option<On>,
    dir: &Dir,
    kind: DraftKind,
    harness: Harness,
) -> DraftSourceControlRequest {
    DraftSourceControlRequest {
        on,
        dir: dir.to_string(),
        kind: kind.to_api(),
        harness: Some(harness.to_api().into()),
    }
}

pub fn stage_at(
    dir: &Dir,
    target: &StageTarget,
    change: StageChange,
) -> Result<Vec<WorktreeFile>, String> {
    git::change_stage(dir, target, change)?;
    git::worktree_files(dir)
}

pub(crate) fn forget_pulls(dir: &Dir) {
    if let Some(repo) = github::local_repository(dir) {
        github::client().invalidate_repo(&repo);
    }
}

fn gh_pr_refused(stderr: &str, status: ExitStatus) -> String {
    let text = stderr.trim();
    if text.is_empty() {
        format!("exited with {status}")
    } else {
        text.to_owned()
    }
}

fn pr_error_is_refusal(why: &str) -> bool {
    let lower = why.to_ascii_lowercase();
    lower.contains("not logged into")
        || lower.contains("gh auth login")
        || lower.contains("authentication")
        || lower.contains("must first push")
        || lower.contains("no commits between")
        || lower.contains("already exists")
        || lower.contains("not a git repository")
}

fn gh_pr_create(dir: &Dir, title: &str, base: Option<&str>, draft: bool) -> Command {
    let mut gh = Command::new("gh");
    gh.args(["pr", "create", "--title", title, "--body-file", "-"]);
    if let Some(base) = base {
        gh.args(["--base", base]);
    }
    if draft {
        gh.arg("--draft");
    }
    git::local(&mut gh).current_dir(dir.as_str());
    gh
}

pub fn create_pull_request_at(
    dir: &Dir,
    title: &str,
    body: &str,
    base: Option<&str>,
    draft: bool,
) -> Result<CreatedPullRequest, Uncreated> {
    if let Some(operation) = git::in_progress_operation(dir).map_err(Uncreated::Refused)? {
        return Err(Uncreated::Refused(format!(
            "cannot create pull request while a git {operation} is in progress in {dir}"
        )));
    }
    let title = title.trim();
    if title.is_empty() {
        return Err(Uncreated::Refused(
            "pull request title must not be empty".to_owned(),
        ));
    }
    let base = base.map(str::trim).filter(|base| !base.is_empty());
    if title.contains('\0') || base.is_some_and(|base| base.contains('\0')) {
        return Err(Uncreated::Refused(
            "pull request title and base must not contain NUL bytes".to_owned(),
        ));
    }
    let mut gh = gh_pr_create(dir, title, base, draft);
    let stdin = program::saying(body)
        .map_err(|error| Uncreated::Refused(format!("gh could not be told: {error}")))?;
    let ran = program::run_reading(&mut gh, GH_LIMIT, stdin).map_err(|error| {
        let why = format!("gh could not be run: {error}");
        match error.kind() {
            io::ErrorKind::NotFound => Uncreated::Refused(why),
            _ => Uncreated::InDoubt(why),
        }
    })?;
    let said = match ran {
        Ran::Stuck => {
            return Err(Uncreated::InDoubt(
                "gh: it did not answer in time".to_owned(),
            ));
        }
        Ran::Ended { status, stdout, .. } if status.success() => stdout,
        Ran::Ended { status, stderr, .. } => {
            let err_text = String::from_utf8_lossy(&stderr);
            let why = gh_pr_refused(&err_text, status);
            let formatted = format!("gh: {why}");
            return Err(if pr_error_is_refusal(&why) {
                Uncreated::Refused(formatted)
            } else {
                Uncreated::InDoubt(formatted)
            });
        }
    };
    let text = String::from_utf8_lossy(&said);
    let url = text
        .lines()
        .map(str::trim)
        .rfind(|line| !line.is_empty())
        .unwrap_or_default();
    let page = PullPage::parse(url)
        .map_err(|_| Uncreated::InDoubt(format!("gh said {url:?}, no pull request page")))?;
    let repo = RepositoryName::of_page(&page);
    github::client().invalidate_repo(&repo);
    Ok(CreatedPullRequest {
        url: page.url().to_owned(),
        title: title.to_owned(),
        draft,
    })
}

#[derive(Deserialize)]
struct DraftJson {
    title: String,
    #[serde(default)]
    body: String,
}

fn json_draft(text: &str) -> Option<DraftedText> {
    let parsed: DraftJson = serde_json::from_str(text).ok()?;
    let title = parsed
        .title
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    (!title.is_empty()).then(|| DraftedText {
        title,
        body: parsed.body.trim().to_owned(),
    })
}

fn parse_draft_output(raw: &str) -> Result<DraftedText, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("AI draft returned empty output".to_owned());
    }
    let candidate = trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```"))
        .and_then(|fenced| fenced.strip_suffix("```"))
        .map_or(trimmed, str::trim);
    let embedded = candidate
        .find('{')
        .zip(candidate.rfind('}'))
        .filter(|(start, end)| start < end)
        .map(|(start, end)| &candidate[start..=end]);
    if let Some(drafted) = json_draft(candidate).or_else(|| embedded.and_then(json_draft)) {
        return Ok(drafted);
    }
    let (title, body) = candidate.split_once('\n').unwrap_or((candidate, ""));
    let title = title.trim().trim_start_matches('#').trim().to_owned();
    if title.is_empty() {
        return Err("AI draft returned no title".to_owned());
    }
    Ok(DraftedText {
        title,
        body: body.trim().to_owned(),
    })
}

#[must_use]
pub fn draft_while(
    dir: &Dir,
    kind: DraftKind,
    harness: Harness,
    wanted: &Wanted,
) -> Option<Result<DraftedText, String>> {
    let (read, nothing) = match kind {
        DraftKind::Commit => (
            git::diff_for_commit_draft(dir, DRAFT_DIFF_BYTES_MAX),
            "no staged or modified diff found to draft a commit message",
        ),
        DraftKind::Amend => (
            git::diff_for_amend_draft(dir, DRAFT_DIFF_BYTES_MAX),
            "no diff found to draft the message of the amended commit",
        ),
        DraftKind::PullRequest => (
            git::diff_for_pr_draft(dir, DRAFT_DIFF_BYTES_MAX),
            "no branch commits or diff found to draft a pull request",
        ),
    };
    let content = match read {
        Ok(content) if !content.trim().is_empty() => content,
        Ok(_) => return Some(Err(nothing.to_owned())),
        Err(why) => return Some(Err(why)),
    };
    let (system, prompt) = match kind {
        DraftKind::Commit | DraftKind::Amend => (COMMIT_SYSTEM, format!("Diff:\n{content}")),
        DraftKind::PullRequest => (PR_SYSTEM, content),
    };
    let ask = OneAnswer {
        target: AnswerWith::of(harness, CLAUDE_MODEL),
        system,
        prompt: &prompt,
    };
    let (mut cmd, stdin) = match headless::one_answer(ask) {
        Ok(pair) => pair,
        Err(error) => {
            return Some(Err(format!(
                "{} could not be prepared: {error}",
                harness.program()
            )));
        }
    };
    let ran = match program::run_while_reading(&mut cmd, DRAFTING, wanted, stdin) {
        Ok(Some(ran)) => ran,
        Ok(None) => return None,
        Err(error) => {
            return Some(Err(format!(
                "{} could not be run: {error}",
                harness.program()
            )));
        }
    };
    match ran {
        Ran::Stuck => Some(Err(format!(
            "{} did not finish drafting in time",
            harness.program()
        ))),
        Ran::Ended {
            status,
            stdout,
            stderr,
        } => {
            if !status.success() {
                let err = String::from_utf8_lossy(&stderr).trim().to_owned();
                let why = if err.is_empty() {
                    format!("exited with {status}")
                } else {
                    err
                };
                return Some(Err(format!("{} draft failed: {why}", harness.program())));
            }
            let raw = match harness {
                Harness::Antigravity => match headless::agy_stream_answer(&stdout) {
                    Ok(headless::AgyAnswer::Said(text)) => text,
                    Ok(headless::AgyAnswer::StoppedAtTool) => {
                        return Some(Err("antigravity tried to invoke a tool".to_owned()));
                    }
                    Ok(headless::AgyAnswer::Failed(why)) => return Some(Err(why)),
                    Err(why) => return Some(Err(format!("antigravity output invalid: {why:?}"))),
                },
                Harness::ClaudeCode | Harness::Pi | Harness::Codex => {
                    String::from_utf8_lossy(&stdout).into_owned()
                }
            };
            Some(parse_draft_output(&raw))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_json_draft_output() {
        let parsed = parse_draft_output(r#"{"title":"Add RPCs","body":"Adds git RPCs."}"#).unwrap();
        assert_eq!(parsed.title, "Add RPCs");
        assert_eq!(parsed.body, "Adds git RPCs.");
    }

    #[test]
    fn parses_fenced_json_draft_output() {
        let raw = "```json\n{\"title\":\"Fix push\",\"body\":\"\"}\n```";
        let parsed = parse_draft_output(raw).unwrap();
        assert_eq!(parsed.title, "Fix push");
        assert_eq!(parsed.body, "");
    }

    #[test]
    fn parses_plain_text_fallback() {
        let parsed = parse_draft_output("# Add source control\n\nDetailed body").unwrap();
        assert_eq!(parsed.title, "Add source control");
        assert_eq!(parsed.body, "Detailed body");
    }

    #[test]
    fn drafted_titles_hold_one_line() {
        let parsed = parse_draft_output("Here:\n{\"title\":\"Fix\\npush\"}\nDone").unwrap();
        assert_eq!(parsed.title, "Fix push");
        assert_eq!(parsed.body, "");
    }

    #[test]
    fn gh_picks_the_repository_a_pull_request_goes_to() {
        let dir = Dir::parse("/w/lune").unwrap();
        let args_of = |base, draft| {
            gh_pr_create(&dir, "Title", base, draft)
                .get_args()
                .map(|arg| arg.to_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        };
        let plain = ["pr", "create", "--title", "Title", "--body-file", "-"];
        assert_eq!(args_of(None, false), plain);
        assert_eq!(
            args_of(Some("main"), true),
            [&plain[..], &["--base", "main", "--draft"]].concat()
        );
    }

    #[test]
    fn an_unreached_machine_refuses_a_pull_request_and_a_lost_answer_leaves_it_in_doubt() {
        let refused = |code| Uncreated::of("why".to_owned(), code);
        for code in [
            Code::InvalidArgument,
            Code::FailedPrecondition,
            Code::PermissionDenied,
            Code::Unimplemented,
        ] {
            assert_eq!(refused(code), Uncreated::Refused("why".to_owned()));
        }
        for code in [Code::Aborted, Code::Unavailable, Code::Unknown] {
            assert_eq!(refused(code), Uncreated::InDoubt("why".to_owned()));
        }
    }

    #[test]
    fn requests_survive_the_wire_and_unset_choices_are_refused() {
        let dir = Dir::parse("/w/lune").unwrap();
        let oid = GitOid::parse(&"a".repeat(40)).unwrap();
        let paths = StagePaths::parse(vec!["a b.txt".to_owned()]).unwrap();
        for target in [StageTarget::All, StageTarget::Paths(paths)] {
            for change in [StageChange::Stage, StageChange::Unstage] {
                let sent = stage_request(None, &dir, target.clone(), change);
                assert_eq!(StageTarget::of_api(sent.target), Ok(target.clone()));
                assert_eq!(StageChange::of_api(sent.change), Ok(change));
            }
        }
        for push in [
            ManualPush::FastForward,
            ManualPush::ForceWithLease {
                confirmed_head: None,
            },
            ManualPush::ForceWithLease {
                confirmed_head: Some(oid),
            },
        ] {
            let sent = push_request(None, &dir, push.clone());
            assert_eq!(ManualPush::of_api(sent.push), Ok(push));
        }
        assert!(StageTarget::of_api(None).is_err());
        assert!(StageTarget::of_api(Some(Target::Paths(Paths { paths: vec![] }))).is_err());
        assert!(StageChange::of_api(0).is_err());
        assert!(ManualPush::of_api(None).is_err());

        let status = WorktreeStatus {
            branch: Some("feat".to_owned()),
            base_branch: None,
            upstream: Some(Divergence {
                ahead: 2,
                behind: 1,
            }),
            files: vec![WorktreeFile {
                path: "a".to_owned(),
                state: FileState::PartlyStaged,
            }],
            in_progress: Some(Operation::CherryPick),
            head_message: Some("Subject\n\nBody".to_owned()),
        };
        assert_eq!(
            WorktreeStatus::of_api(status.clone().into_api()),
            Ok(status)
        );
        let stateless = GitFile {
            path: "a".to_owned(),
            state: 0,
        };
        assert!(WorktreeFile::of_api(stateless).is_err());
    }

    fn run_git(
        dir: &std::path::Path,
        command: &'static str,
        flags: &[&'static str],
        names: &[&str],
    ) {
        let mut cmd = git::Git::at(dir, command);
        cmd.args(flags.iter().copied());
        let ran = if names.is_empty() {
            cmd.run(Duration::from_secs(10))
        } else {
            cmd.named(names.iter().copied())
                .run(Duration::from_secs(10))
        }
        .expect("git runs");
        ran.answer()
            .unwrap_or_else(|why| panic!("git {command} {flags:?} {names:?} failed: {why}"));
    }

    fn push(dir: &Dir) -> Result<PushOutcome, String> {
        git::push_manually(dir, &ManualPush::FastForward).map_err(|why| why.to_string())
    }

    fn force(dir: &Dir, confirmed: &GitOid) -> Result<PushOutcome, String> {
        let push = ManualPush::ForceWithLease {
            confirmed_head: Some(confirmed.clone()),
        };
        git::push_manually(dir, &push).map_err(|why| why.to_string())
    }

    fn stage_all(dir: &Dir) -> Vec<WorktreeFile> {
        stage_at(dir, &StageTarget::All, StageChange::Stage).expect("stage all")
    }

    fn staging(dir: &Dir, path: &str, change: StageChange) -> Vec<WorktreeFile> {
        let paths = StagePaths::parse(vec![path.to_owned()]).expect("a path");
        stage_at(dir, &StageTarget::Paths(paths), change).expect("change the stage")
    }

    fn state_of(files: &[WorktreeFile], path: &str) -> Option<FileState> {
        files
            .iter()
            .find(|file| file.path == path)
            .map(|file| file.state)
    }

    fn init_repo_with_remote() -> (tempfile::TempDir, Dir, std::path::PathBuf) {
        let root = tempfile::tempdir().expect("tempdir");
        let bare = root.path().join("origin.git");
        let work = root.path().join("work");
        std::fs::create_dir_all(&bare).expect("bare dir");
        run_git(&bare, "init", &["--bare", "-q", "-b", "main"], &[]);
        run_git(
            root.path(),
            "clone",
            &["-q"],
            &[bare.to_str().expect("utf8"), work.to_str().expect("utf8")],
        );
        for (k, v) in [
            ("user.name", "Test"),
            ("user.email", "test@example.com"),
            ("commit.gpgsign", "false"),
        ] {
            run_git(&work, "config", &[k, v], &[]);
        }
        std::fs::write(work.join("README.md"), "init\n").expect("write");
        run_git(&work, "add", &["README.md"], &[]);
        run_git(&work, "commit", &["-q", "-m", "initial"], &[]);
        run_git(&work, "push", &["-q", "-u", "origin", "main"], &[]);
        run_git(&work, "switch", &["-q", "-c", "feat"], &[]);
        let canonical = std::fs::canonicalize(&work).expect("canonicalize");
        let dir = Dir::parse(canonical.to_str().expect("utf8")).expect("dir");
        (root, dir, bare)
    }

    #[test]
    fn stages_unstages_commits_and_amends_files() {
        let (_root, dir, _bare) = init_repo_with_remote();
        let work = dir.as_path();
        std::fs::write(work.join("a.txt"), "one\n").expect("write a");
        std::fs::write(work.join("b.txt"), "two\n").expect("write b");

        let status = git::worktree_status(&dir).expect("status");
        assert_eq!(status.branch.as_deref(), Some("feat"));
        assert_eq!(status.files.len(), 2);
        assert_eq!(state_of(&status.files, "a.txt"), Some(FileState::Untracked));

        let staged = staging(&dir, "a.txt", StageChange::Stage);
        assert_eq!(state_of(&staged, "a.txt"), Some(FileState::Staged));
        assert_eq!(state_of(&staged, "b.txt"), Some(FileState::Untracked));
        std::fs::write(work.join("a.txt"), "one\nmore\n").expect("write a again");
        let status = git::worktree_status(&dir).expect("status");
        assert_eq!(
            state_of(&status.files, "a.txt"),
            Some(FileState::PartlyStaged)
        );

        let unstaged = staging(&dir, "a.txt", StageChange::Unstage);
        assert_eq!(state_of(&unstaged, "a.txt"), Some(FileState::Untracked));

        staging(&dir, "a.txt", StageChange::Stage);
        let committed =
            git::commit_changes(&dir, "Add a.txt\n\nBody details", false).expect("commit");
        assert_eq!(committed.summary, "Add a.txt");

        stage_all(&dir);
        let amended = git::commit_changes(&dir, "Add a.txt and b.txt", true).expect("amend");
        assert_eq!(amended.summary, "Add a.txt and b.txt");
        assert_ne!(amended.oid, committed.oid);

        let clean = git::worktree_status(&dir).expect("clean status");
        assert_eq!(clean.files, Vec::new());
    }

    #[test]
    fn commit_runs_pre_commit_hook_and_returns_stderr_on_failure() {
        let (_root, dir, _bare) = init_repo_with_remote();
        let work = dir.as_path();
        let hooks = work.join(".git/hooks");
        std::fs::create_dir_all(&hooks).expect("hooks dir");
        run_git(work, "config", &["core.hooksPath", ".git/hooks"], &[]);
        let hook = hooks.join("pre-commit");
        std::fs::write(&hook, "#!/bin/sh\necho 'hook lint failure' >&2\nexit 1\n")
            .expect("write hook");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        }
        std::fs::write(work.join("c.txt"), "three\n").expect("write c");
        staging(&dir, "c.txt", StageChange::Stage);
        let err = git::commit_changes(&dir, "Should fail hook", false).expect_err("hook must fail");
        assert!(
            matches!(&err, Uncommitted::Rejected(why) if why.contains("hook lint failure")),
            "unexpected error: {err:?}"
        );
    }

    #[test]
    fn a_commit_is_rejected_by_its_hook_alone_whatever_the_hook_says() {
        let (_root, dir, _bare) = init_repo_with_remote();
        let work = dir.as_path();
        run_git(work, "config", &["core.hooksPath", ".git/hooks"], &[]);
        let hook = work.join(".git/hooks/pre-commit");
        std::fs::create_dir_all(hook.parent().expect("a parent")).expect("hooks dir");
        std::fs::write(
            &hook,
            "#!/bin/sh\necho ran >>.git/hook-ran\necho 'nothing to commit'\nexit 1\n",
        )
        .expect("write hook");
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        }
        std::fs::write(work.join("c.txt"), "three\n").expect("write c");
        let tried = |amend| git::commit_changes(&dir, "Try", amend).expect_err("no commit is made");

        let unstaged = tried(false);
        assert!(
            matches!(&unstaged, Uncommitted::Other(why) if why.contains("nothing is staged")),
            "{unstaged:?}"
        );
        assert!(
            !work.join(".git/hook-ran").exists(),
            "no hook runs with nothing staged"
        );
        let amended = tried(true);
        assert!(matches!(amended, Uncommitted::Rejected(_)), "{amended:?}");
        staging(&dir, "c.txt", StageChange::Stage);
        let staged = tried(false);
        assert!(matches!(staged, Uncommitted::Rejected(_)), "{staged:?}");
    }

    #[test]
    fn refuses_commit_and_push_during_in_progress_operations() {
        let (_root, dir, _bare) = init_repo_with_remote();
        let work = dir.as_path();
        for (marker, expected) in [
            ("MERGE_HEAD", Operation::Merge),
            ("CHERRY_PICK_HEAD", Operation::CherryPick),
            ("REVERT_HEAD", Operation::Revert),
            ("rebase-merge", Operation::Rebase),
        ] {
            let path = work.join(".git").join(marker);
            std::fs::write(&path, "deadbeef\n").expect("write marker");
            let status = git::worktree_status(&dir).expect("status");
            assert_eq!(status.in_progress, Some(expected));
            let commit_err =
                git::commit_changes(&dir, "blocked", false).expect_err("commit blocked");
            assert!(
                matches!(&commit_err, Uncommitted::Other(why) if why.contains(&expected.to_string())),
                "{commit_err:?}"
            );
            let push_err = push(&dir).expect_err("push blocked");
            assert!(push_err.contains(&expected.to_string()), "{push_err}");
            std::fs::remove_file(&path).expect("remove marker");
        }
    }

    #[test]
    fn push_prompts_for_force_with_lease_on_amend_and_blocks_unseen_remote() {
        let (root, dir, bare) = init_repo_with_remote();
        let work = dir.as_path();
        std::fs::write(work.join("f.txt"), "v1\n").expect("write");
        stage_all(&dir);
        let _ = git::commit_changes(&dir, "v1", false).expect("commit");
        let first_push = push(&dir).expect("initial push");
        assert!(matches!(
            first_push,
            PushOutcome::Pushed {
                forced_with_lease: false,
                ..
            }
        ));

        std::fs::write(work.join("f.txt"), "v2\n").expect("write v2");
        stage_all(&dir);
        let amended = git::commit_changes(&dir, "v2 amended", true).expect("amend");

        let diverged = push(&dir).expect("needs confirmation");
        match diverged {
            PushOutcome::NeedsForceWithLease {
                branch, local_head, ..
            } => {
                assert_eq!(branch.to_string(), "feat");
                assert_eq!(local_head, amended.oid);
            }
            PushOutcome::Pushed { .. } => panic!("expected force-with-lease prompt"),
        }

        let forced = force(&dir, &amended.oid).expect("force-with-lease push");
        assert!(matches!(
            forced,
            PushOutcome::Pushed {
                forced_with_lease: true,
                ..
            }
        ));

        let peer = root.path().join("peer");
        run_git(
            root.path(),
            "clone",
            &["-q", "-b", "feat"],
            &[bare.to_str().expect("utf8"), peer.to_str().expect("utf8")],
        );
        for (k, v) in [
            ("user.name", "Peer"),
            ("user.email", "peer@example.com"),
            ("commit.gpgsign", "false"),
        ] {
            run_git(&peer, "config", &[k, v], &[]);
        }
        std::fs::write(peer.join("peer.txt"), "peer\n").expect("peer write");
        run_git(&peer, "add", &["peer.txt"], &[]);
        run_git(&peer, "commit", &["-q", "-m", "peer commit"], &[]);
        run_git(&peer, "push", &["-q", "origin", "feat"], &[]);

        run_git(work, "fetch", &["-q", "origin"], &[]);
        std::fs::write(work.join("local.txt"), "local\n").expect("local write");
        stage_all(&dir);
        let _ = git::commit_changes(&dir, "local commit", false).expect("commit local");

        let blocked = push(&dir).expect_err("unseen remote must be blocked");
        assert!(
            blocked.contains("never integrated"),
            "unexpected error: {blocked}"
        );
    }

    #[test]
    fn draft_diffs_return_unstaged_staged_and_pr_patches() {
        let (_root, dir, _bare) = init_repo_with_remote();
        let work = dir.as_path();

        std::fs::write(work.join("README.md"), "init\nunstaged line\n").expect("write unstaged");
        let unstaged_diff = git::diff_for_commit_draft(&dir, 64 * 1024).expect("unstaged diff");
        assert!(
            unstaged_diff.contains("+unstaged line"),
            "expected unstaged diff, got: {unstaged_diff}"
        );

        staging(&dir, "README.md", StageChange::Stage);
        let staged_diff = git::diff_for_commit_draft(&dir, 64 * 1024).expect("staged diff");
        assert!(
            staged_diff.contains("+unstaged line"),
            "expected staged diff, got: {staged_diff}"
        );

        let _ = git::commit_changes(&dir, "Update README for PR", false).expect("commit");
        run_git(work, "switch", &["-q", "main"], &[]);
        run_git(
            work,
            "commit",
            &["-q", "--allow-empty", "-m", "Only on main"],
            &[],
        );
        run_git(work, "push", &["-q", "origin", "main"], &[]);
        run_git(work, "switch", &["-q", "feat"], &[]);
        let pr_diff = git::diff_for_pr_draft(&dir, 64 * 1024).expect("pr diff");
        assert!(
            !pr_diff.contains("Only on main"),
            "a commit of the base branch is in the PR diff: {pr_diff}"
        );
        assert!(
            pr_diff.contains("Update README for PR"),
            "expected commit summary in PR diff, got: {pr_diff}"
        );
        assert!(
            pr_diff.contains("+unstaged line"),
            "expected patch hunk in PR diff, got: {pr_diff}"
        );
    }

    #[test]
    fn stages_the_path_named_and_none_it_would_match_as_a_pattern() {
        let (_root, dir, _bare) = init_repo_with_remote();
        for name in ["[id].tsx", "i.tsx", ":colon"] {
            std::fs::write(dir.as_path().join(name), "x\n").expect("write");
        }
        let staged = staging(&dir, "[id].tsx", StageChange::Stage);
        assert_eq!(state_of(&staged, "[id].tsx"), Some(FileState::Staged));
        assert_eq!(state_of(&staged, "i.tsx"), Some(FileState::Untracked));
        let staged = staging(&dir, ":colon", StageChange::Stage);
        assert_eq!(state_of(&staged, ":colon"), Some(FileState::Staged));
        let unstaged = staging(&dir, "[id].tsx", StageChange::Unstage);
        assert_eq!(state_of(&unstaged, "[id].tsx"), Some(FileState::Untracked));
        assert_eq!(state_of(&unstaged, ":colon"), Some(FileState::Staged));
    }

    #[test]
    fn stages_and_unstages_before_a_first_commit() {
        let root = tempfile::tempdir().expect("tempdir");
        run_git(root.path(), "init", &["-q", "-b", "main"], &[]);
        let canonical = std::fs::canonicalize(root.path()).expect("canonicalize");
        let dir = Dir::parse(canonical.to_str().expect("utf8")).expect("dir");
        for name in ["a", "b"] {
            std::fs::write(root.path().join(name), "x\n").expect("write");
        }
        assert_eq!(state_of(&stage_all(&dir), "b"), Some(FileState::Staged));
        let files = staging(&dir, "a", StageChange::Unstage);
        assert_eq!(state_of(&files, "a"), Some(FileState::Untracked));
        assert_eq!(state_of(&files, "b"), Some(FileState::Staged));
        let files = stage_at(&dir, &StageTarget::All, StageChange::Unstage).expect("unstage all");
        assert_eq!(state_of(&files, "b"), Some(FileState::Untracked));
    }

    #[test]
    fn a_push_refuses_a_moved_head_and_a_branch_behind_its_remote() {
        let (_root, dir, _bare) = init_repo_with_remote();
        let work = dir.as_path();
        std::fs::write(work.join("f.txt"), "v1\n").expect("write");
        stage_all(&dir);
        let pushed = git::commit_changes(&dir, "v1", false).expect("commit");
        push(&dir).expect("push");
        let amended = git::commit_changes(&dir, "v1 amended", true).expect("amend");
        let moved = force(&dir, &pushed.oid).expect_err("the head moved");
        assert!(moved.contains("was confirmed"), "{moved}");
        force(&dir, &amended.oid).expect("force");

        run_git(work, "reset", &["-q", "--hard", "HEAD~1"], &[]);
        let behind = push(&dir).expect_err("nothing to push");
        assert!(behind.contains("nothing was pushed"), "{behind}");
    }

    #[test]
    fn a_long_hook_failure_keeps_its_end() {
        let (_root, dir, _bare) = init_repo_with_remote();
        let work = dir.as_path();
        run_git(work, "config", &["core.hooksPath", ".git/hooks"], &[]);
        let hook = work.join(".git/hooks/pre-commit");
        std::fs::create_dir_all(hook.parent().expect("a parent")).expect("hooks dir");
        std::fs::write(
            &hook,
            "#!/bin/sh\ni=0\nwhile [ $i -lt 4000 ]; do echo \"line é $i\"; i=$((i + 1)); done >&2\n\
             echo 'the cause' >&2\nexit 1\n",
        )
        .expect("write hook");
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        }
        std::fs::write(work.join("c.txt"), "three\n").expect("write");
        stage_all(&dir);
        let why = git::commit_changes(&dir, "fails", false)
            .expect_err("the hook fails")
            .to_string();
        assert!(why.ends_with("the cause"), "{why}");
        assert!(why.len() < 5 * 1024, "{} bytes", why.len());
    }

    #[test]
    fn each_draft_kind_is_read_back_from_its_wire_value() {
        for kind in [DraftKind::Commit, DraftKind::Amend, DraftKind::PullRequest] {
            assert_eq!(DraftKind::of_api(kind.to_api()), Ok(kind));
        }
        assert!(DraftKind::of_api(0).is_err());
        assert!(DraftKind::of_api(4).is_err());
    }

    fn init_repo() -> (tempfile::TempDir, Dir) {
        let root = tempfile::tempdir().expect("tempdir");
        run_git(root.path(), "init", &["-q", "-b", "main"], &[]);
        for (k, v) in [
            ("user.name", "Test"),
            ("user.email", "test@example.com"),
            ("commit.gpgsign", "false"),
        ] {
            run_git(root.path(), "config", &[k, v], &[]);
        }
        let canonical = std::fs::canonicalize(root.path()).expect("canonicalize");
        let dir = Dir::parse(canonical.to_str().expect("utf8")).expect("dir");
        (root, dir)
    }

    fn head_message(dir: &Dir) -> Option<String> {
        git::worktree_status(dir).expect("status").head_message
    }

    #[test]
    fn an_amend_draft_reads_the_diff_from_the_parent_of_head() {
        const MOST: u64 = 64 * 1024;
        let (root, dir) = init_repo();
        let unborn = git::diff_for_amend_draft(&dir, MOST).expect_err("nothing to amend");
        assert!(unborn.contains("no commit to amend"), "{unborn}");

        std::fs::write(root.path().join("root.txt"), "root content\n").expect("write root");
        stage_all(&dir);
        let _ = git::commit_changes(&dir, "Add root", false).expect("root commit");
        let of_root = git::diff_for_amend_draft(&dir, MOST).expect("diff of the root commit");
        assert!(of_root.contains("+root content"), "{of_root}");

        std::fs::write(root.path().join("second.txt"), "second v1\n").expect("write second");
        stage_all(&dir);
        let _ = git::commit_changes(&dir, "Add second", false).expect("second commit");
        let of_head = git::diff_for_amend_draft(&dir, MOST).expect("diff of HEAD");
        assert!(of_head.contains("+second v1"), "{of_head}");
        assert!(!of_head.contains("+root content"), "{of_head}");

        std::fs::write(root.path().join("second.txt"), "second v2\n").expect("write second v2");
        stage_all(&dir);
        let with_staged = git::diff_for_amend_draft(&dir, MOST).expect("diff with the index");
        assert!(with_staged.contains("+second v2"), "{with_staged}");
        assert!(!with_staged.contains("+root content"), "{with_staged}");
    }

    #[test]
    fn a_status_holds_the_message_of_head_whole_or_not_at_all() {
        let (root, dir) = init_repo();
        assert_eq!(head_message(&dir), None);

        std::fs::write(root.path().join("a.txt"), "a\n").expect("write a");
        stage_all(&dir);
        let written = "Subject\n\nBody caf\u{e9}\n# kept";
        let _ = git::commit_changes(&dir, written, false).expect("commit");
        assert_eq!(head_message(&dir).as_deref(), Some(written));

        run_git(
            root.path(),
            "config",
            &["i18n.logOutputEncoding", "latin1"],
            &[],
        );
        assert_eq!(head_message(&dir).as_deref(), Some(written));

        let long = format!("Subject\n\n{}", "x".repeat(64 * 1024));
        let _ = git::commit_changes(&dir, &long, true).expect("amend with a long message");
        assert_eq!(head_message(&dir), None);
    }

    #[test]
    fn a_status_holds_the_message_of_a_signed_head_without_its_signature() {
        let (root, dir) = init_repo();
        let key = root.path().join("key");
        let made = std::process::Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-f"])
            .arg(&key)
            .status()
            .expect("ssh-keygen runs");
        assert!(made.success(), "ssh-keygen made a key");
        let public = key.with_extension("pub");
        for (k, v) in [
            ("gpg.format", "ssh"),
            ("user.signingkey", public.to_str().expect("utf8")),
            ("log.showSignature", "true"),
        ] {
            run_git(root.path(), "config", &[], &[k, v]);
        }
        run_git(
            root.path(),
            "commit",
            &["-q", "-S", "--allow-empty", "-m", "Signed"],
            &[],
        );
        assert_eq!(head_message(&dir).as_deref(), Some("Signed"));
    }
}

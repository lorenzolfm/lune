use std::fmt;
use std::io;
use std::process::{Command, ExitStatus};
use std::time::Duration;

use lune_domain::agent::Harness;
use lune_domain::projects::Dir;
use lune_protocol::git::GitOid;
use lune_protocol::github::PullPage;
use serde::Deserialize;
use tonic::Code;

use crate::api::draft_source_control_request::DraftKind as ApiDraftKind;
use crate::api::git_push_response::{self, NeedsForceWithLease, Pushed};
use crate::api::{
    CreatePullRequestRequest, CreatePullRequestResponse, DraftSourceControlRequest,
    DraftSourceControlResponse, GitCommitRequest, GitCommitResponse, GitFileStatus, GitPushRequest,
    GitPushResponse, GitStageRequest, GitStatusRequest, GitStatusResponse, On,
};
use crate::git::{
    self, ManualPushOutcome, PushRejection, WorktreeFileStatus, WorktreeStatusSnapshot,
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileStatus {
    pub path: String,
    pub staged: bool,
    pub unstaged: bool,
    pub untracked: bool,
    pub status: String,
}

impl FileStatus {
    #[must_use]
    pub fn to_api(&self) -> GitFileStatus {
        GitFileStatus {
            path: self.path.clone(),
            staged: self.staged,
            unstaged: self.unstaged,
            untracked: self.untracked,
            status: self.status.clone(),
        }
    }

    #[must_use]
    pub fn of_api(api: GitFileStatus) -> Self {
        Self {
            path: api.path,
            staged: api.staged,
            unstaged: api.unstaged,
            untracked: api.untracked,
            status: api.status,
        }
    }
}

impl From<WorktreeFileStatus> for FileStatus {
    fn from(item: WorktreeFileStatus) -> Self {
        Self {
            path: item.path,
            staged: item.staged,
            unstaged: item.unstaged,
            untracked: item.untracked,
            status: item.status,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorktreeStatus {
    pub branch: Option<String>,
    pub base_branch: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    pub files: Vec<FileStatus>,
    pub in_progress: Option<String>,
    pub has_upstream: bool,
}

impl WorktreeStatus {
    #[must_use]
    pub fn to_api(&self) -> GitStatusResponse {
        GitStatusResponse {
            branch: self.branch.clone(),
            base_branch: self.base_branch.clone(),
            ahead: self.ahead,
            behind: self.behind,
            files: self.files.iter().map(FileStatus::to_api).collect(),
            in_progress: self.in_progress.clone(),
            has_upstream: self.has_upstream,
        }
    }

    #[must_use]
    pub fn of_api(api: GitStatusResponse) -> Self {
        Self {
            branch: api.branch,
            base_branch: api.base_branch,
            ahead: api.ahead,
            behind: api.behind,
            files: api.files.into_iter().map(FileStatus::of_api).collect(),
            in_progress: api.in_progress,
            has_upstream: api.has_upstream,
        }
    }
}

impl From<WorktreeStatusSnapshot> for WorktreeStatus {
    fn from(snapshot: WorktreeStatusSnapshot) -> Self {
        Self {
            branch: snapshot.branch,
            base_branch: snapshot.base_branch,
            ahead: snapshot.ahead,
            behind: snapshot.behind,
            files: snapshot.files.into_iter().map(FileStatus::from).collect(),
            in_progress: snapshot.in_progress.map(str::to_owned),
            has_upstream: snapshot.has_upstream,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Committed {
    pub oid: String,
    pub summary: String,
}

impl Committed {
    #[must_use]
    pub fn to_api(&self) -> GitCommitResponse {
        GitCommitResponse {
            oid: self.oid.clone(),
            summary: self.summary.clone(),
        }
    }

    pub fn of_api(api: GitCommitResponse) -> Result<Self, String> {
        if api.oid.trim().is_empty() {
            return Err("luned returned an empty commit oid".to_owned());
        }
        Ok(Self {
            oid: api.oid,
            summary: api.summary,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PushOutcome {
    Pushed {
        branch: String,
        oid: String,
        forced_with_lease: bool,
    },
    NeedsForceWithLease {
        branch: String,
        local_head: String,
        reason: String,
    },
}

impl PushOutcome {
    #[must_use]
    pub fn to_api(&self) -> GitPushResponse {
        let outcome = match self {
            PushOutcome::Pushed {
                branch,
                oid,
                forced_with_lease,
            } => git_push_response::Outcome::Pushed(Pushed {
                branch: branch.clone(),
                oid: oid.clone(),
                forced_with_lease: *forced_with_lease,
            }),
            PushOutcome::NeedsForceWithLease {
                branch,
                local_head,
                reason,
            } => git_push_response::Outcome::NeedsForceWithLease(NeedsForceWithLease {
                branch: branch.clone(),
                local_head: local_head.clone(),
                reason: reason.clone(),
            }),
        };
        GitPushResponse {
            outcome: Some(outcome),
        }
    }

    pub fn of_api(api: GitPushResponse) -> Result<Self, String> {
        match api.outcome {
            Some(git_push_response::Outcome::Pushed(pushed)) => Ok(PushOutcome::Pushed {
                branch: pushed.branch,
                oid: pushed.oid,
                forced_with_lease: pushed.forced_with_lease,
            }),
            Some(git_push_response::Outcome::NeedsForceWithLease(needs)) => {
                Ok(PushOutcome::NeedsForceWithLease {
                    branch: needs.branch,
                    local_head: needs.local_head,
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
    PullRequest,
}

impl DraftKind {
    #[must_use]
    pub const fn to_api(self) -> i32 {
        match self {
            DraftKind::Commit => ApiDraftKind::Commit as i32,
            DraftKind::PullRequest => ApiDraftKind::PullRequest as i32,
        }
    }

    pub fn of_api(raw: i32) -> Result<Self, String> {
        match ApiDraftKind::try_from(raw) {
            Ok(ApiDraftKind::Commit) => Ok(DraftKind::Commit),
            Ok(ApiDraftKind::PullRequest) => Ok(DraftKind::PullRequest),
            Ok(ApiDraftKind::Unspecified) | Err(_) => {
                Err("kind: must be commit or pull_request".to_owned())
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
    pub fn of(why: String, code: Option<Code>) -> Self {
        let is_refusal = matches!(
            code,
            Some(
                Code::InvalidArgument
                    | Code::FailedPrecondition
                    | Code::PermissionDenied
                    | Code::Unimplemented
            )
        );
        if is_refusal {
            Uncreated::Refused(why)
        } else {
            Uncreated::InDoubt(why)
        }
    }

    #[must_use]
    pub fn code(&self) -> Code {
        match self {
            Uncreated::Refused(_) => Code::FailedPrecondition,
            Uncreated::InDoubt(_) => Code::Unknown,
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
    paths: Vec<String>,
    all: bool,
    unstage: bool,
) -> GitStageRequest {
    GitStageRequest {
        on,
        dir: dir.to_string(),
        paths,
        all,
        unstage,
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
pub fn push_request(
    on: Option<On>,
    dir: &Dir,
    force_with_lease: bool,
    expected_head: Option<String>,
) -> GitPushRequest {
    GitPushRequest {
        on,
        dir: dir.to_string(),
        force_with_lease,
        expected_head,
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
    harness: Option<Harness>,
) -> DraftSourceControlRequest {
    DraftSourceControlRequest {
        on,
        dir: dir.to_string(),
        kind: kind.to_api(),
        harness: harness.map(|h| h.to_api().into()),
    }
}

pub fn status_at(dir: &Dir) -> Result<WorktreeStatus, String> {
    git::worktree_status_snapshot(dir).map(WorktreeStatus::from)
}

pub fn stage_at(
    dir: &Dir,
    paths: &[String],
    all: bool,
    unstage: bool,
) -> Result<Vec<FileStatus>, String> {
    git::stage_paths(dir, paths, all, unstage)?;
    let files = git::worktree_file_statuses(dir)?;
    Ok(files.into_iter().map(FileStatus::from).collect())
}

pub fn commit_at(dir: &Dir, message: &str, amend: bool) -> Result<Committed, String> {
    let committed = git::commit_changes(dir, message, amend)?;
    Ok(Committed {
        oid: committed.oid.as_str().to_owned(),
        summary: committed.summary,
    })
}

pub fn push_at(
    dir: &Dir,
    force_with_lease: bool,
    expected_head: Option<&str>,
) -> Result<PushOutcome, String> {
    let expected = expected_head
        .map(GitOid::parse)
        .transpose()
        .map_err(|why| format!("expected_head: {why}"))?;
    match git::push_checked(dir, force_with_lease, expected.as_ref()) {
        Ok(ManualPushOutcome::Pushed {
            branch,
            oid,
            forced_with_lease,
        }) => Ok(PushOutcome::Pushed {
            branch: branch.to_string(),
            oid: oid.as_str().to_owned(),
            forced_with_lease,
        }),
        Ok(ManualPushOutcome::NeedsForceWithLease {
            branch,
            local_head,
            reason,
        }) => Ok(PushOutcome::NeedsForceWithLease {
            branch: branch.to_string(),
            local_head: local_head.as_str().to_owned(),
            reason,
        }),
        Err(PushRejection::Stale { why, .. } | PushRejection::Other(why)) => Err(why),
    }
}

fn github_repo_of_remote_url(url: &str) -> Option<RepositoryName> {
    let trimmed = url.trim().trim_end_matches(".git").trim_end_matches('/');
    if let Some(rest) = trimmed.strip_prefix("git@") {
        let (host, path) = rest.split_once(':')?;
        let (owner, name) = path.split_once('/')?;
        if name.contains('/') {
            return None;
        }
        return RepositoryName::parse(host, owner, name).ok();
    }
    let (_, rest) = trimmed.split_once("://")?;
    let rest = rest.rsplit_once('@').map_or(rest, |(_, after)| after);
    let mut parts = rest.split('/');
    let host = parts.next()?;
    let owner = parts.next()?;
    let name = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    RepositoryName::parse(host, owner, name).ok()
}

#[must_use]
pub fn resolve_github_repo(dir: &Dir) -> Option<RepositoryName> {
    let mut git_cmd = git::Git::at(dir, "remote");
    git_cmd.args(["get-url", "origin"]);
    if let Ok(Ran::Ended { status, stdout, .. }) = git_cmd.run(Duration::from_secs(10))
        && status.success()
    {
        let text = String::from_utf8_lossy(&stdout);
        if let Some(repo) = github_repo_of_remote_url(&text) {
            return Some(repo);
        }
    }
    let mut list_cmd = git::Git::at(dir, "remote");
    list_cmd.args(["-v"]);
    if let Ok(Ran::Ended { status, stdout, .. }) = list_cmd.run(Duration::from_secs(10))
        && status.success()
    {
        let text = String::from_utf8_lossy(&stdout);
        for line in text.lines() {
            let mut parts = line.split_whitespace();
            let _name = parts.next();
            if let Some(url) = parts.next()
                && let Some(repo) = github_repo_of_remote_url(url)
            {
                return Some(repo);
            }
        }
    }
    None
}

pub fn invalidate_github_repo(dir: &Dir) {
    if let Some(repo) = resolve_github_repo(dir) {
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

pub fn create_pull_request_at(
    dir: &Dir,
    title: &str,
    body: &str,
    base: Option<&str>,
    draft: bool,
) -> Result<CreatedPullRequest, Uncreated> {
    if let Some(op) = git::in_progress_operation(dir).map_err(Uncreated::Refused)? {
        return Err(Uncreated::Refused(format!(
            "cannot create pull request while a git {op} is in progress in {dir}"
        )));
    }
    let title = title.trim();
    if title.is_empty() {
        return Err(Uncreated::Refused(
            "pull request title must not be empty".to_owned(),
        ));
    }
    let mut gh = Command::new("gh");
    gh.args(["pr", "create", "--title", title, "--body-file", "-"]);
    if let Some(base) = base.map(str::trim).filter(|b| !b.is_empty()) {
        gh.args(["--base", base]);
    }
    if draft {
        gh.arg("--draft");
    }
    if let Some(repo) = resolve_github_repo(dir) {
        gh.args(["--repo", repo.to_string().as_str()]);
    }
    git::local(&mut gh);
    gh.current_dir(dir.as_str());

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

fn parse_draft_output(raw: &str) -> Result<DraftedText, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("AI draft returned empty output".to_owned());
    }
    let candidate = trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```"))
        .and_then(|s| s.strip_suffix("```"))
        .map_or(trimmed, str::trim);
    if let Ok(parsed) = serde_json::from_str::<DraftJson>(candidate) {
        let title = parsed.title.trim().to_owned();
        if !title.is_empty() {
            return Ok(DraftedText {
                title,
                body: parsed.body.trim().to_owned(),
            });
        }
    }
    if let (Some(start), Some(end)) = (candidate.find('{'), candidate.rfind('}'))
        && start < end
        && let Ok(parsed) = serde_json::from_str::<DraftJson>(&candidate[start..=end])
    {
        let title = parsed.title.trim().to_owned();
        if !title.is_empty() {
            return Ok(DraftedText {
                title,
                body: parsed.body.trim().to_owned(),
            });
        }
    }
    let mut lines = candidate.lines();
    let title = lines
        .next()
        .map(str::trim)
        .unwrap_or_default()
        .trim_start_matches('#')
        .trim()
        .to_owned();
    let body = lines.collect::<Vec<_>>().join("\n").trim().to_owned();
    if title.is_empty() {
        return Err("AI draft returned no title".to_owned());
    }
    Ok(DraftedText { title, body })
}

#[must_use]
pub fn draft_while(
    dir: &Dir,
    kind: DraftKind,
    harness: Harness,
    wanted: &Wanted,
) -> Option<Result<DraftedText, String>> {
    let (system, prompt) = match kind {
        DraftKind::Commit => {
            let diff = match git::diff_for_commit_draft(dir, DRAFT_DIFF_BYTES_MAX) {
                Ok(diff) if !diff.trim().is_empty() => diff,
                Ok(_) => {
                    return Some(Err(
                        "no staged or modified diff found to draft a commit message".to_owned(),
                    ));
                }
                Err(why) => return Some(Err(why)),
            };
            (COMMIT_SYSTEM, format!("Diff:\n{diff}"))
        }
        DraftKind::PullRequest => {
            let content = match git::diff_for_pr_draft(dir, DRAFT_DIFF_BYTES_MAX) {
                Ok((_, content)) if !content.trim().is_empty() => content,
                Ok(_) => {
                    return Some(Err(
                        "no branch commits or diff found to draft a pull request".to_owned(),
                    ));
                }
                Err(why) => return Some(Err(why)),
            };
            (PR_SYSTEM, content)
        }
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
    fn parses_github_remote_urls() {
        let ssh = github_repo_of_remote_url("git@github.com:lorenzolfm/lune.git").unwrap();
        assert_eq!(ssh.to_string(), "github.com/lorenzolfm/lune");
        let https = github_repo_of_remote_url("https://github.com/lorenzolfm/lune.git").unwrap();
        assert_eq!(https.to_string(), "github.com/lorenzolfm/lune");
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

        let status = status_at(&dir).expect("status");
        assert_eq!(status.branch.as_deref(), Some("feat"));
        assert_eq!(status.files.len(), 2);
        assert!(status.files.iter().all(|f| f.untracked && !f.staged));

        let after_stage = stage_at(&dir, &["a.txt".to_owned()], false, false).expect("stage a");
        let a = after_stage.iter().find(|f| f.path == "a.txt").expect("a");
        let b = after_stage.iter().find(|f| f.path == "b.txt").expect("b");
        assert!(a.staged && !a.untracked);
        assert!(b.untracked && !b.staged);

        let after_unstage = stage_at(&dir, &["a.txt".to_owned()], false, true).expect("unstage a");
        let a = after_unstage.iter().find(|f| f.path == "a.txt").expect("a");
        assert!(!a.staged);

        let _ = stage_at(&dir, &["a.txt".to_owned()], false, false).expect("restage a");
        let committed = commit_at(&dir, "Add a.txt\n\nBody details", false).expect("commit");
        assert_eq!(committed.summary, "Add a.txt");
        assert_eq!(committed.oid.len(), 40);

        let _ = stage_at(&dir, &[], true, false).expect("stage all");
        let amended = commit_at(&dir, "Add a.txt and b.txt", true).expect("amend");
        assert_eq!(amended.summary, "Add a.txt and b.txt");
        assert_ne!(amended.oid, committed.oid);

        let clean = status_at(&dir).expect("clean status");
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
        let _ = stage_at(&dir, &["c.txt".to_owned()], false, false).expect("stage");
        let err = commit_at(&dir, "Should fail hook", false).expect_err("hook must fail");
        assert!(err.contains("hook lint failure"), "unexpected error: {err}");
    }

    #[test]
    fn refuses_commit_and_push_during_in_progress_operations() {
        let (_root, dir, _bare) = init_repo_with_remote();
        let work = dir.as_path();
        for (marker, expected) in [
            ("MERGE_HEAD", "merge"),
            ("CHERRY_PICK_HEAD", "cherry-pick"),
            ("REVERT_HEAD", "revert"),
            ("rebase-merge", "rebase"),
        ] {
            let path = work.join(".git").join(marker);
            std::fs::write(&path, "deadbeef\n").expect("write marker");
            let status = status_at(&dir).expect("status");
            assert_eq!(status.in_progress.as_deref(), Some(expected));
            let commit_err = commit_at(&dir, "blocked", false).expect_err("commit blocked");
            assert!(commit_err.contains(expected), "{commit_err}");
            let push_err = push_at(&dir, false, None).expect_err("push blocked");
            assert!(push_err.contains(expected), "{push_err}");
            std::fs::remove_file(&path).expect("remove marker");
        }
    }

    #[test]
    fn push_prompts_for_force_with_lease_on_amend_and_blocks_unseen_remote() {
        let (root, dir, bare) = init_repo_with_remote();
        let work = dir.as_path();
        std::fs::write(work.join("f.txt"), "v1\n").expect("write");
        let _ = stage_at(&dir, &[], true, false).expect("stage");
        let _ = commit_at(&dir, "v1", false).expect("commit");
        let first_push = push_at(&dir, false, None).expect("initial push");
        assert!(matches!(
            first_push,
            PushOutcome::Pushed {
                forced_with_lease: false,
                ..
            }
        ));

        std::fs::write(work.join("f.txt"), "v2\n").expect("write v2");
        let _ = stage_at(&dir, &[], true, false).expect("stage v2");
        let amended = commit_at(&dir, "v2 amended", true).expect("amend");

        let diverged = push_at(&dir, false, None).expect("needs confirmation");
        match diverged {
            PushOutcome::NeedsForceWithLease {
                branch, local_head, ..
            } => {
                assert_eq!(branch, "feat");
                assert_eq!(local_head, amended.oid);
            }
            PushOutcome::Pushed { .. } => panic!("expected force-with-lease prompt"),
        }

        let forced = push_at(&dir, true, Some(&amended.oid)).expect("force-with-lease push");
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
        let _ = stage_at(&dir, &[], true, false).expect("stage local");
        let _ = commit_at(&dir, "local commit", false).expect("commit local");

        let blocked = push_at(&dir, false, None).expect_err("unseen remote must be blocked");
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

        let _ = stage_at(&dir, &["README.md".to_owned()], false, false).expect("stage");
        let staged_diff = git::diff_for_commit_draft(&dir, 64 * 1024).expect("staged diff");
        assert!(
            staged_diff.contains("+unstaged line"),
            "expected staged diff, got: {staged_diff}"
        );

        let _ = commit_at(&dir, "Update README for PR", false).expect("commit");
        let (base, pr_diff) = git::diff_for_pr_draft(&dir, 64 * 1024).expect("pr diff");
        assert_eq!(base.as_deref(), Some("main"));
        assert!(
            pr_diff.contains("Update README for PR"),
            "expected commit summary in PR diff, got: {pr_diff}"
        );
        assert!(
            pr_diff.contains("+unstaged line"),
            "expected patch hunk in PR diff, got: {pr_diff}"
        );
    }
}

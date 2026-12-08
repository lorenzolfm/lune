use std::env;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use lune_domain::agent::FlowHarness;
use lune_domain::flows::{
    AgentStage, FetchedChecks, FixChecksGateFailure, FixedChecks, FlowEntry, GitOid, MergeMethod,
    MergeOutcome, PrSnapshot, PrState, RebaseOutcome, SessionId, StageGateFailure, StepLimits,
};
use lune_domain::projects::{Argv, Dir};
use lune_protocol::github::{PullPage, State};
use lune_protocol::said::Said;

use crate::checks::{self, Failing, Log};
use crate::git::{self, Common, ShortBranch};
use crate::github::{self, PullLookup, Pulled};
use crate::log;
use crate::program;
use crate::rebases::{self, Came};

const MERGE_LIMIT: Duration = Duration::from_mins(2);

pub const STEP_FILES_TRANSIENT_MAX: usize = 5;

const DEFAULT_BRANCH_TIMEOUT: Duration = Duration::from_secs(10);

const FIXED_ON_GITHUB_PAUSE: Duration = Duration::from_secs(5);

const FIXED_ON_GITHUB_WAIT: Duration = Duration::from_secs(90);

const FIXED_ON_GITHUB_LOOKS_MAX: u64 = (FIXED_ON_GITHUB_WAIT.as_secs() - github::LIMIT.as_secs())
    .div_euclid(FIXED_ON_GITHUB_PAUSE.as_secs())
    + 1;

const FIXED_ON_GITHUB_FAILURES_MAX: u32 = 3;

const ALSO_FAILED_NAMED_MAX: usize = 4;

const _: () = assert!(MERGE_LIMIT.as_secs() > 0);
const _: () = assert!(FIXED_ON_GITHUB_PAUSE.as_secs() > 0);
const _: () = assert!(
    FIXED_ON_GITHUB_WAIT.as_secs() >= github::LIMIT.as_secs() + FIXED_ON_GITHUB_PAUSE.as_secs()
);
const _: () = assert!(FIXED_ON_GITHUB_LOOKS_MAX > 1);
const _: () = assert!(FIXED_ON_GITHUB_FAILURES_MAX > 0);
const _: () = assert!(ALSO_FAILED_NAMED_MAX > 0);
const _: () = assert!(DEFAULT_BRANCH_TIMEOUT.as_secs() > 0);

const REVIEW_FOLLOWUP: &str = "Act on the recommended findings from your audit above. Make the \
    fixes cleanly, run local checks and tests to verify everything passes, commit all changes, \
    and push to the branch. If there were no actionable findings, make no changes and report that \
    the review is clean.";

const IMPLEMENT_SUFFIX: &str = "Implement this end-to-end in this worktree. Run local checks and \
    tests to verify everything passes, commit your changes cleanly, push the branch, and open a \
    pull request with `gh pr create`.";

const CONTINUE_IMPLEMENT_PROMPT: &str = "Your previous run stopped because it hit a step time \
    limit. Continue from where you left off in this worktree, finish implementing the task, run \
    local checks and tests to verify everything passes, commit your changes cleanly, push the \
    branch, and ensure the pull request is open with `gh pr create`.";

const CONTINUE_REVIEW_PROMPT: &str = "Your previous run stopped because it hit a step time limit. \
    Continue from where you left off: finish the review if you have not yet, act on the \
    recommended findings cleanly, run local checks and tests to verify everything passes, commit \
    all changes, and push to the branch. If there were no actionable findings, make no changes \
    and report that the review is clean.";

const MERGE_RACE_MARKERS: [&str; 6] = [
    "base branch was modified",
    "head branch is out of date",
    "not up to date",
    "out-of-date",
    "out of date",
    "merge conflict",
];

#[must_use]
pub fn lune_binary() -> String {
    if let Ok(exe) = env::current_exe() {
        let sibling = exe.with_file_name("lune");
        if sibling.is_file() {
            return sibling.to_string_lossy().into_owned();
        }
    }
    "lune".to_owned()
}

#[must_use]
pub fn spelled_skill(harness: FlowHarness, skill: &str) -> String {
    match harness {
        FlowHarness::ClaudeCode | FlowHarness::Antigravity => format!("/{skill}"),
        FlowHarness::Pi => format!("/skill:{skill}"),
    }
}

pub fn check_stage_post_conditions(
    dir: &Dir,
    require_open_pr: bool,
) -> Result<(), StageGateFailure> {
    let clean = git::is_clean(dir).map_err(StageGateFailure::Failed)?;
    if !clean {
        return Err(StageGateFailure::DirtyTree);
    }
    if git::rebase_in_progress(dir).map_err(StageGateFailure::Failed)? {
        return Err(StageGateFailure::Failed(
            "rebase state (.git/rebase-merge or rebase-apply) still remains".to_owned(),
        ));
    }
    if require_open_pr {
        let open = match poll_pr(dir).map_err(StageGateFailure::Failed)? {
            PrPoll::Found(pr) => matches!(pr.state, PrState::Open | PrState::Draft),
            PrPoll::NoPullRequest | PrPoll::Detached => false,
            PrPoll::Moved => {
                return Err(StageGateFailure::Failed(format!(
                    "{dir} moved branches while checking its pull request"
                )));
            }
            PrPoll::UnreadableSelector { branch } => {
                return Err(StageGateFailure::Failed(format!(
                    "gh pr view would not read rebasing branch {:?} as a branch",
                    branch.as_str()
                )));
            }
        };
        if !open {
            return Err(StageGateFailure::NoOpenPr);
        }
    }
    Ok(())
}

pub fn check_start(dir: &Dir, entry: &FlowEntry) -> Result<(), String> {
    let branch = refuse_default_branch(dir)?;
    if *entry == FlowEntry::PullRequest {
        let open = match poll_pr(dir)? {
            PrPoll::Found(pr) => matches!(pr.state, PrState::Open | PrState::Draft),
            PrPoll::NoPullRequest | PrPoll::Detached => false,
            PrPoll::Moved => {
                return Err(format!(
                    "{dir} moved off {branch} while checking its pull request"
                ));
            }
            PrPoll::UnreadableSelector { branch } => {
                return Err(format!(
                    "gh pr view would not read rebasing branch {:?} as a branch",
                    branch.as_str()
                ));
            }
        };
        if !open {
            return Err(format!(
                "{branch} has no open pull request; give the flow a prompt to implement and \
                 open one"
            ));
        }
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NonDefaultBranch(ShortBranch);

impl NonDefaultBranch {
    #[must_use]
    pub fn as_branch(&self) -> &ShortBranch {
        &self.0
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl fmt::Display for NonDefaultBranch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

pub fn refuse_default_branch(dir: &Dir) -> Result<NonDefaultBranch, String> {
    let Some(raw) = git::branch(dir)? else {
        return Err(format!("{dir} is on no branch, and a flow lands a branch"));
    };
    let branch =
        ShortBranch::parse(&raw).map_err(|why| format!("checked out branch in {dir}: {why}"))?;
    let default = git::default_branch(dir, DEFAULT_BRANCH_TIMEOUT)
        .map_err(|why| format!("no telling whether {branch} is the default branch: {why}"))?;
    if default.branch() == branch.as_str() {
        return Err(format!(
            "{dir} is on {branch}, the default branch; a flow runs on a branch of its own"
        ));
    }
    assert_ne!(
        default.branch(),
        branch.as_str(),
        "refuse_default_branch never returns the default branch"
    );
    Ok(NonDefaultBranch(branch))
}

pub fn push_if_ahead(dir: &Dir) -> Result<GitOid, String> {
    let branch = refuse_default_branch(dir)?;
    git::push_if_ahead(dir, branch.as_branch())
}

pub fn push_force_with_lease(dir: &Dir, expected_head: &GitOid) -> Result<(), String> {
    let branch = refuse_default_branch(dir)?;
    git::push_force_with_lease(dir, branch.as_branch(), expected_head)
}

pub fn check_rebase_post_conditions(dir: &Dir, onto_ref: &str) -> Result<GitOid, String> {
    assert!(!onto_ref.is_empty(), "rebase target ref is non-empty");
    if git::rebase_in_progress(dir)? {
        return Err("rebase state (.git/rebase-merge or rebase-apply) still remains".to_owned());
    }
    if !git::is_ancestor(dir, onto_ref, "HEAD")? {
        return Err(format!(
            "HEAD is not a descendant of {onto_ref} (rebase may have been aborted)"
        ));
    }
    if !git::is_clean(dir)? {
        return Err("working tree is not clean after conflict resolution".to_owned());
    }
    git::head_oid(dir)
}

pub fn check_fix_checks_post_conditions(
    dir: &Dir,
    previous_head: &GitOid,
) -> Result<FixedChecks, FixChecksGateFailure> {
    let clean = git::is_clean(dir).map_err(FixChecksGateFailure::Failed)?;
    if !clean {
        return Err(FixChecksGateFailure::DirtyTree);
    }
    let head = git::head_oid(dir).map_err(FixChecksGateFailure::Failed)?;
    if head != *previous_head {
        return Ok(FixedChecks::Committed { new_head: head });
    }
    if fixed_on_github(dir, previous_head) {
        return Ok(FixedChecks::OnGitHub);
    }
    Err(FixChecksGateFailure::HeadUnchanged)
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum FixSeen {
    Fixed,
    Failing,
    Unread(String),
    Ended(String),
}

fn fix_seen(pulled: Option<(&State, &GitOid)>, head: &GitOid) -> FixSeen {
    let Some((state, head_now)) = pulled else {
        return FixSeen::Ended("the branch has no pull request now".to_owned());
    };
    let checks = match state {
        State::Open {
            draft: false,
            checks,
            ..
        } => checks,
        State::Open { draft: true, .. } => {
            return FixSeen::Ended("the pull request is a draft now".to_owned());
        }
        State::Merged => return FixSeen::Ended("the pull request is merged".to_owned()),
        State::Closed => return FixSeen::Ended("the pull request is closed".to_owned()),
    };
    if head_now != head {
        return FixSeen::Ended(format!("the pull request moved to {head_now}"));
    }
    match checks {
        Some(checks) if checks.failed == 0 => FixSeen::Fixed,
        Some(_) => FixSeen::Failing,
        None => FixSeen::Unread("GitHub said checks that do not read".to_owned()),
    }
}

fn fixed_on_github(dir: &Dir, head: &GitOid) -> bool {
    let until = Instant::now() + FIXED_ON_GITHUB_WAIT;
    let mut asker = github::Asker::default();
    let mut slowest = github::LIMIT;
    let mut failures: u32 = 0;
    for look in 0..FIXED_ON_GITHUB_LOOKS_MAX {
        assert!(failures < FIXED_ON_GITHUB_FAILURES_MAX);
        if look > 0 {
            if Instant::now() + FIXED_ON_GITHUB_PAUSE + slowest > until {
                return false;
            }
            thread::sleep(FIXED_ON_GITHUB_PAUSE);
        }
        let looked_at = Instant::now();
        let seen = match pulled(dir, &mut asker) {
            Ok(PulledBranch::Found(p)) => fix_seen(Some((&p.pull_request.state, &p.head)), head),
            Ok(PulledBranch::NoPullRequest) => fix_seen(None, head),
            Ok(PulledBranch::Detached) => {
                FixSeen::Ended("the worktree is on no branch now".to_owned())
            }
            Ok(PulledBranch::Moved) => {
                FixSeen::Unread(format!("{dir} moved branches while checking GitHub"))
            }
            Ok(PulledBranch::UnreadableSelector { branch }) => FixSeen::Ended(format!(
                "gh pr view would not read rebasing branch {:?} as a branch",
                branch.as_str()
            )),
            Err(why) => FixSeen::Unread(why),
        };
        slowest = slowest.max(looked_at.elapsed());
        match seen {
            FixSeen::Fixed => return true,
            FixSeen::Failing => {}
            FixSeen::Ended(why) => {
                log::say(&format!(
                    "flows {dir}: no CI fix made on GitHub is awaited any more: {why}"
                ));
                return false;
            }
            FixSeen::Unread(why) => {
                failures += 1;
                log::say(&format!(
                    "flows {dir}: no telling whether a CI fix made on GitHub took: {why}"
                ));
                if failures == FIXED_ON_GITHUB_FAILURES_MAX {
                    return false;
                }
            }
        }
    }
    false
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PrPoll {
    Found(PrSnapshot),
    NoPullRequest,
    Detached,
    Moved,
    UnreadableSelector { branch: Said },
}

enum PulledBranch {
    Found(Box<Pulled>),
    NoPullRequest,
    Detached,
    Moved,
    UnreadableSelector { branch: Said },
}

pub fn poll_pr(dir: &Dir) -> Result<PrPoll, String> {
    Ok(match pulled(dir, &mut github::Asker::default())? {
        PulledBranch::Found(pulled) => PrPoll::Found(snapshot_of_pulled(*pulled)),
        PulledBranch::NoPullRequest => PrPoll::NoPullRequest,
        PulledBranch::Detached => PrPoll::Detached,
        PulledBranch::Moved => PrPoll::Moved,
        PulledBranch::UnreadableSelector { branch } => PrPoll::UnreadableSelector { branch },
    })
}

fn pulled(dir: &Dir, asker: &mut github::Asker) -> Result<PulledBranch, String> {
    let Some(branch) = git::branch_or_rebasing(dir)? else {
        return Ok(PulledBranch::Detached);
    };
    let repository = match git::common(dir) {
        Common::Of(common) => common,
        Common::NoRepository => return Err(format!("{dir} is in no repository")),
        Common::Gone => return Err(format!("{dir} is gone")),
        Common::BareUnread(bare) => return Err(Common::bare_unread(&bare)),
        Common::Unsaid(why) => return Err(why),
    };
    Ok(match asker.pull_of_worktree(dir, &repository, &branch)? {
        PullLookup::Found(found) => PulledBranch::Found(found),
        PullLookup::None => PulledBranch::NoPullRequest,
        PullLookup::Moved => PulledBranch::Moved,
        PullLookup::UnreadableSelector => PulledBranch::UnreadableSelector {
            branch: branch.name().clone(),
        },
    })
}

#[must_use]
pub fn snapshot_of_pulled(pulled: Pulled) -> PrSnapshot {
    let (state, checks) = match pulled.pull_request.state {
        State::Open {
            draft: false,
            checks,
            ..
        } => (PrState::Open, checks),
        State::Open {
            draft: true,
            checks,
            ..
        } => (PrState::Draft, checks),
        State::Merged => (PrState::Merged, None),
        State::Closed => (PrState::Closed, None),
    };
    PrSnapshot {
        url: pulled.pull_request.page,
        state,
        head_oid: pulled.head,
        base_name: pulled.base_name,
        mergeable: pulled.mergeable,
        merge_state: pulled.merge_state,
        checks,
    }
}

#[must_use]
pub fn run_rebase(dir: &Dir) -> RebaseOutcome {
    match rebases::rebase_naming_onto(dir, None) {
        Ok(rebases::RebasedOnto { rebased, onto_ref }) => match &rebased.came {
            Came::Already => RebaseOutcome::Already,
            Came::Clean { .. } => match git::head_oid(dir) {
                Ok(new_head) => RebaseOutcome::Clean { new_head },
                Err(why) => RebaseOutcome::Failed(why),
            },
            Came::Stopped(stopped) => {
                let base_prompt =
                    rebases::prompt(rebased.branch.as_str(), rebased.onto.as_str(), stopped);
                let prompt = format!(
                    "{base_prompt}\n\nResolve every conflict, run the local tests and checks to \
                     verify, and complete the rebase with `git rebase --continue`. Leave the \
                     working tree clean and do not push."
                );
                RebaseOutcome::Stopped {
                    onto: onto_ref,
                    prompt,
                }
            }
        },
        Err(why) => RebaseOutcome::Failed(why.to_string()),
    }
}

pub fn fetch_checks(page: &PullPage) -> Result<FetchedChecks, String> {
    let failing = checks::kept_failing(page)?;
    if failing.failed.is_empty() {
        return Err("no failing checks were found when fetching logs".to_owned());
    }
    Ok(fetched_checks(&failing, page.url()))
}

fn fetched_checks(failing: &Failing, pr_url: &str) -> FetchedChecks {
    assert!(
        !failing.failed.is_empty(),
        "only failing checks are fetched"
    );
    let mut never_started: Vec<(&str, Vec<&str>)> = Vec::new();
    let mut ran: Vec<&str> = Vec::new();
    for check in &failing.failed {
        match &check.log {
            Log::NeverStarted(why) => {
                let why = why.as_str();
                let same = never_started.iter_mut().find(|(said, _)| *said == why);
                match same {
                    Some((_, names)) => names.push(&check.name),
                    None => never_started.push((why, vec![&check.name])),
                }
            }
            Log::Kept(_) | Log::Unkept(_) => ran.push(&check.name),
        }
    }
    let never_started_count: usize = never_started.iter().map(|(_, names)| names.len()).sum();
    assert_eq!(never_started_count + ran.len(), failing.failed.len());
    assert!(
        never_started_count <= checks::LOGS_MAX,
        "only a fetched log tells of a job that never started"
    );
    if never_started.is_empty() {
        return FetchedChecks::Fixable {
            prompt: format_checks_prompt(failing, pr_url),
        };
    }
    let mut parts: Vec<String> = never_started
        .iter()
        .map(|(why, names)| format!("{} never started: {why}", names.join(", ")))
        .collect();
    let (named, unnamed) = ran.split_at(ran.len().min(ALSO_FAILED_NAMED_MAX));
    if !named.is_empty() {
        let more = match unnamed.len() {
            0 => String::new(),
            more => format!(" and {more} more"),
        };
        parts.push(format!("also failed: {}{more}", named.join(", ")));
    }
    let detail =
        Said::new(parts.join("; ")).expect("a pause for a check that never started says why");
    FetchedChecks::NeverStarted { detail }
}

fn format_checks_prompt(failing: &Failing, pr_url: &str) -> Said {
    assert!(
        !failing.failed.is_empty(),
        "failing checks list is non-empty"
    );
    assert!(!pr_url.is_empty(), "PR URL is non-empty");
    let mut lines = vec![format!(
        "Fix the failing CI checks on {pr_url} (commit {}).",
        failing.head
    )];
    lines.push(String::new());
    lines.push("Failing checks:".to_owned());
    for check in &failing.failed {
        let log_note = match &check.log {
            Log::Kept(kept) => format!("log saved at {}", kept.file),
            Log::Unkept(why) => format!("log unavailable: {why}"),
            Log::NeverStarted(why) => format!("it never started: {why}"),
        };
        match check.link.as_deref() {
            Some(link) if !link.is_empty() => {
                lines.push(format!("- {} ({link}): {log_note}", check.name));
            }
            _ => {
                lines.push(format!("- {}: {log_note}", check.name));
            }
        }
    }
    lines.push(String::new());
    lines.push(
        "Inspect the failing check logs, fix the root causes, verify locally with tests and \
         linters, commit your changes cleanly, and push to the branch."
            .to_owned(),
    );
    lines.push(
        "A check about the pull request itself rather than its code, such as its title or \
         description, is fixed with `gh pr edit`, not a commit; GitHub runs such a check again \
         once the pull request is edited."
            .to_owned(),
    );
    Said::new(lines.join("\n")).expect("a CI fix is asked for in words")
}

#[must_use]
pub fn merge_pr(
    dir: &Dir,
    page: &PullPage,
    merge_method: MergeMethod,
    expected_head: &GitOid,
) -> MergeOutcome {
    let mut gh = Command::new("gh");
    let args = [
        "pr",
        "merge",
        merge_method.gh_flag(),
        "--match-head-commit",
        expected_head.as_str(),
        page.url(),
    ];
    git::local(gh.args(args).current_dir(dir));
    let ran = match program::run(&mut gh, MERGE_LIMIT) {
        Ok(ran) => ran,
        Err(error) => {
            return MergeOutcome::Failed(format!("gh pr merge could not be run: {error}"));
        }
    };
    match ran.answer() {
        Ok(_) => MergeOutcome::Merged,
        Err(why) => {
            if is_merge_race(&why) {
                MergeOutcome::BaseUpdatedRace
            } else {
                MergeOutcome::Failed(format!("gh pr merge: {why}"))
            }
        }
    }
}

#[must_use]
pub fn is_merge_race(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    MERGE_RACE_MARKERS
        .iter()
        .any(|marker| lower.contains(marker))
}

#[must_use]
pub fn pr_scope(dir: &Dir, pr_url: Option<&str>) -> String {
    let base = match git::default_branch(dir, DEFAULT_BRANCH_TIMEOUT) {
        Ok(branch) => branch.to_string(),
        Err(why) => {
            log::say(&format!(
                "flows pr_scope {dir}: default branch unreadable ({why}); falling back to main"
            ));
            "main".to_owned()
        }
    };
    match pr_url {
        Some(url) if !url.is_empty() => format!("{base}..HEAD ({url})"),
        _ => format!("{base}..HEAD"),
    }
}

#[must_use]
pub fn stage_prompts(
    dir: &Dir,
    harness: FlowHarness,
    stage: &AgentStage,
    pr_url: Option<&PullPage>,
) -> (String, Option<String>) {
    match stage {
        AgentStage::Implement { prompt } => {
            assert_ne!(prompt.trim(), "");
            (format!("{prompt}\n\n{IMPLEMENT_SUFFIX}"), None)
        }
        AgentStage::ReviewSkill { skill } => {
            let spelled = spelled_skill(harness, skill.as_str());
            let scope = pr_scope(dir, pr_url.map(PullPage::url));
            let turn1 = format!(
                "{spelled} Review the full PR diff for {scope}. Report your findings and stop \
                 without changing code yet."
            );
            (turn1, Some(REVIEW_FOLLOWUP.to_owned()))
        }
    }
}

#[must_use]
pub fn continue_stage_prompt(stage: &AgentStage) -> String {
    match stage {
        AgentStage::Implement { .. } => CONTINUE_IMPLEMENT_PROMPT.to_owned(),
        AgentStage::ReviewSkill { .. } => CONTINUE_REVIEW_PROMPT.to_owned(),
    }
}

pub fn interactive_stage_argv(
    dir: &Dir,
    harness: FlowHarness,
    stage: &AgentStage,
    pr_url: Option<&PullPage>,
) -> Result<Argv, String> {
    match stage {
        AgentStage::Implement { prompt } => {
            assert_ne!(prompt.trim(), "");
            Argv::on_words(harness.harness(), prompt.clone(), &[])
        }
        AgentStage::ReviewSkill { skill } => {
            let spelled = spelled_skill(harness, skill.as_str());
            let scope = pr_scope(dir, pr_url.map(PullPage::url));
            let prompt = format!("{spelled} {scope}");
            let words = match harness {
                FlowHarness::ClaudeCode | FlowHarness::Pi => {
                    vec![harness.program().to_owned(), prompt]
                }
                FlowHarness::Antigravity => {
                    vec![harness.program().to_owned(), "-i".to_owned(), prompt]
                }
            };
            Argv::parse(words)
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StepFiles {
    pub prompt: PathBuf,
    pub followup: Option<PathBuf>,
    pub session_out: PathBuf,
    pub failure_out: PathBuf,
    pub stop: PathBuf,
    pub output: PathBuf,
}

impl StepFiles {
    #[must_use]
    pub fn transient(&self) -> Vec<PathBuf> {
        let mut files = vec![
            self.prompt.clone(),
            self.session_out.clone(),
            self.failure_out.clone(),
            self.output.clone(),
        ];
        files.extend(self.followup.clone());
        assert!(files.len() <= STEP_FILES_TRANSIENT_MAX);
        files
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PiStep<'a> {
    Fresh(&'a Path),
    Resume(&'a SessionId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepRunner<'a> {
    ClaudeCode(Option<&'a SessionId>),
    Antigravity(Option<&'a SessionId>),
    Pi(PiStep<'a>),
}

impl StepRunner<'_> {
    #[must_use]
    pub const fn harness(self) -> FlowHarness {
        match self {
            StepRunner::ClaudeCode(_) => FlowHarness::ClaudeCode,
            StepRunner::Antigravity(_) => FlowHarness::Antigravity,
            StepRunner::Pi(_) => FlowHarness::Pi,
        }
    }
}

pub fn unattended_step_argv(
    lune_bin: &str,
    runner: StepRunner<'_>,
    stage_label: &str,
    files: &StepFiles,
    limits: StepLimits,
) -> Result<Argv, String> {
    assert!(!lune_bin.is_empty(), "lune binary path is non-empty");
    assert!(!stage_label.trim().is_empty(), "stage label is non-empty");
    let path = |path: &Path| -> Result<String, String> {
        path.to_str()
            .map(str::to_owned)
            .ok_or_else(|| format!("{} is not UTF-8", path.display()))
    };
    let mut words = vec![
        lune_bin.to_owned(),
        "_step".to_owned(),
        "--harness".to_owned(),
        runner.harness().program().to_owned(),
        "--stage".to_owned(),
        stage_label.to_owned(),
        "--prompt-file".to_owned(),
        path(&files.prompt)?,
        "--session-out".to_owned(),
        path(&files.session_out)?,
        "--failure-out".to_owned(),
        path(&files.failure_out)?,
        "--stop-file".to_owned(),
        path(&files.stop)?,
        "--output-file".to_owned(),
        path(&files.output)?,
        "--timeout-secs".to_owned(),
        limits.timeout.secs().to_string(),
        "--idle-secs".to_owned(),
        limits.idle.secs().to_string(),
    ];
    if let Some(followup) = &files.followup {
        words.push("--followup-file".to_owned());
        words.push(path(followup)?);
    }
    match runner {
        StepRunner::ClaudeCode(Some(session_id))
        | StepRunner::Antigravity(Some(session_id))
        | StepRunner::Pi(PiStep::Resume(session_id)) => {
            words.push("--resume".to_owned());
            words.push(session_id.as_str().to_owned());
        }
        StepRunner::Pi(PiStep::Fresh(pi_session)) => {
            words.push("--pi-session".to_owned());
            words.push(path(pi_session)?);
        }
        StepRunner::ClaudeCode(None) | StepRunner::Antigravity(None) => {}
    }
    Argv::parse(words)
}

pub fn takeover_argv(harness: FlowHarness, session_id: Option<&SessionId>) -> Result<Argv, String> {
    let Some(id) = session_id else {
        return Ok(Argv::bare(harness.harness()));
    };
    Argv::parse(vec![
        harness.program().to_owned(),
        harness.harness().resumes().to_owned(),
        id.as_str().to_owned(),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unattended_step_argv_encodes_session_flags_by_runner_variant() {
        let files = StepFiles {
            prompt: PathBuf::from("/tmp/prompt.txt"),
            followup: None,
            session_out: PathBuf::from("/tmp/session.id"),
            failure_out: PathBuf::from("/tmp/failure.json"),
            stop: PathBuf::from("/tmp/stop"),
            output: PathBuf::from("/tmp/output.txt"),
        };
        let limits = StepLimits::of(
            lune_domain::flows::StepTimeout::of(1800).unwrap(),
            lune_domain::flows::StepIdle::of(300).unwrap(),
        );
        let session = SessionId::parse("sess-1").unwrap();

        let fresh_claude = unattended_step_argv(
            "/usr/bin/lune",
            StepRunner::ClaudeCode(None),
            "review",
            &files,
            limits,
        )
        .unwrap();
        assert!(!fresh_claude.words().iter().any(|w| w == "--resume"));
        assert!(!fresh_claude.words().iter().any(|w| w == "--pi-session"));

        let resumed_claude = unattended_step_argv(
            "/usr/bin/lune",
            StepRunner::ClaudeCode(Some(&session)),
            "review",
            &files,
            limits,
        )
        .unwrap();
        assert!(
            resumed_claude
                .words()
                .windows(2)
                .any(|w| w == ["--resume", "sess-1"])
        );
        assert!(!resumed_claude.words().iter().any(|w| w == "--pi-session"));

        let fresh_pi = unattended_step_argv(
            "/usr/bin/lune",
            StepRunner::Pi(PiStep::Fresh(Path::new("/tmp/pi.jsonl"))),
            "review",
            &files,
            limits,
        )
        .unwrap();
        assert!(
            fresh_pi
                .words()
                .windows(2)
                .any(|w| w == ["--pi-session", "/tmp/pi.jsonl"])
        );
        assert!(!fresh_pi.words().iter().any(|w| w == "--resume"));

        let resumed_pi = unattended_step_argv(
            "/usr/bin/lune",
            StepRunner::Pi(PiStep::Resume(&session)),
            "review",
            &files,
            limits,
        )
        .unwrap();
        assert!(
            resumed_pi
                .words()
                .windows(2)
                .any(|w| w == ["--resume", "sess-1"])
        );
        assert!(!resumed_pi.words().iter().any(|w| w == "--pi-session"));
    }

    #[test]
    fn takeover_argv_uses_each_harness_resume_flag() {
        assert_eq!(
            takeover_argv(
                FlowHarness::ClaudeCode,
                Some(&SessionId::parse("s1").unwrap())
            )
            .unwrap()
            .words(),
            ["claude", "--resume", "s1"]
        );
        assert_eq!(
            takeover_argv(
                FlowHarness::Antigravity,
                Some(&SessionId::parse("c1").unwrap())
            )
            .unwrap()
            .words(),
            ["agy", "--resume", "c1"]
        );
        assert_eq!(
            takeover_argv(
                FlowHarness::Pi,
                Some(&SessionId::parse("/tmp/s.jsonl").unwrap())
            )
            .unwrap()
            .words(),
            ["pi", "--session", "/tmp/s.jsonl"]
        );
    }

    fn said(text: &str) -> Said {
        Said::new(text.to_owned()).unwrap()
    }

    #[test]
    fn only_a_readable_open_pull_request_at_the_same_head_with_none_failing_is_fixed() {
        use lune_protocol::github::Checks;
        let head = GitOid::parse(&"a".repeat(40)).unwrap();
        let moved = GitOid::parse(&"b".repeat(40)).unwrap();
        let open = |draft: bool, failed: Option<u32>| State::Open {
            draft,
            checks: failed.map(|failed| Checks {
                pending: 1,
                failed,
                passed: 2,
            }),
            mergeability: None,
        };
        let seen = |state: &State, now: &GitOid| fix_seen(Some((state, now)), &head);
        assert_eq!(seen(&open(false, Some(0)), &head), FixSeen::Fixed);
        assert_eq!(seen(&open(false, Some(1)), &head), FixSeen::Failing);
        assert!(matches!(
            seen(&open(false, None), &head),
            FixSeen::Unread(_)
        ));
        for ended in [
            seen(&open(false, Some(0)), &moved),
            seen(&open(true, Some(0)), &head),
            seen(&State::Merged, &head),
            seen(&State::Closed, &head),
            fix_seen(None, &head),
        ] {
            assert!(matches!(ended, FixSeen::Ended(_)), "{ended:?}");
        }
    }

    #[test]
    fn checks_that_never_started_go_to_no_agent_and_the_rest_do() {
        let failed = |name: &str, log: Log| checks::Failed {
            name: name.to_owned(),
            link: None,
            log,
        };
        let failing = |failed: Vec<checks::Failed>| Failing {
            head: "abc".to_owned(),
            failed,
            pending: 0,
            passed: 1,
        };
        let url = "https://github.com/owner/repo/pull/42";
        let mixed = failing(vec![
            failed("ci / clippy", Log::NeverStarted(said("payments failed"))),
            failed("pr-title", Log::Unkept("gh: HTTP 500".to_owned())),
            failed("ci / test", Log::NeverStarted(said("payments failed"))),
        ]);
        assert_eq!(
            fetched_checks(&mixed, url),
            FetchedChecks::NeverStarted {
                detail: said(
                    "ci / clippy, ci / test never started: payments failed; also failed: \
                         pr-title"
                )
            }
        );
        let mut many = vec![
            failed("lint", Log::NeverStarted(said("payments failed"))),
            failed("deploy", Log::NeverStarted(said("no runner"))),
        ];
        let ran = (1..=ALSO_FAILED_NAMED_MAX + 2)
            .map(|n| failed(&format!("t{n}"), Log::Unkept(String::new())));
        many.extend(ran);
        assert_eq!(
            fetched_checks(&failing(many), url),
            FetchedChecks::NeverStarted {
                detail: said(
                    "lint never started: payments failed; deploy never started: no runner; \
                         also failed: t1, t2, t3, t4 and 2 more"
                )
            }
        );
        let titled = failing(vec![failed(
            "pr-title",
            Log::Unkept("gh: HTTP 500".to_owned()),
        )]);
        let FetchedChecks::Fixable { prompt } = fetched_checks(&titled, url) else {
            panic!("a check that ran goes to an agent");
        };
        assert!(
            prompt.contains("- pr-title: log unavailable: gh: HTTP 500"),
            "{prompt}"
        );
        assert!(prompt.contains("`gh pr edit`"), "{prompt}");
    }

    #[test]
    fn detects_merge_race_errors_distinct_from_normal_failures() {
        assert!(is_merge_race(
            "GraphQL: Base branch was modified. Review and try the merge again."
        ));
        assert!(is_merge_race("Pull request head branch is out of date"));
        assert!(!is_merge_race("Pull request is not approved"));
    }

    #[test]
    fn a_flow_refuses_the_default_branch_and_takes_a_branch_of_its_own() {
        let scratch_dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(scratch_dir.path()).unwrap();
        let (bare, work) = (root.join("origin.git"), root.join("work"));
        std::fs::create_dir(&bare).unwrap();
        git::scratch(&bare, &["init", "--bare", "-q", "-b", "main"]).unwrap();
        let (bare_str, work_str) = (bare.to_str().unwrap(), work.to_str().unwrap());
        let work_dir = Dir::parse(work_str).unwrap();
        git::scratch(&root, &["clone", "-q", bare_str, work_str]).unwrap();
        git::scratch(&work, &["commit", "-q", "--allow-empty", "-m", "initial"]).unwrap();
        git::scratch(&work, &["push", "-q", "-u", "origin", "main"]).unwrap();

        let refused = refuse_default_branch(&work_dir).unwrap_err();
        assert!(refused.contains("default branch"), "{refused}");
        assert!(push_if_ahead(&work_dir).is_err(), "Land never pushes main");

        git::scratch(&work, &["switch", "-q", "-c", "feat"]).unwrap();
        assert_eq!(refuse_default_branch(&work_dir).unwrap().as_str(), "feat");
        let implement = FlowEntry::Implement {
            prompt: "add a feature".to_owned(),
        };
        check_start(&work_dir, &implement).unwrap();
    }

    #[test]
    fn poll_pr_mid_rebase_returns_the_pr_of_the_branch_being_rebased() {
        use std::os::unix::fs::PermissionsExt as _;

        const INNER: &str = "LUNE_TEST_POLL_PR_MID_REBASE";
        if let Some(work_and_log) = env::var_os(INNER) {
            let work_and_log = work_and_log.to_str().unwrap();
            let (work_str, log_str) = work_and_log.split_once('\n').unwrap();
            let work = Path::new(work_str);
            let work_dir = Dir::parse(work_str).unwrap();
            let log = Path::new(log_str);
            let expected_url = PullPage::parse("https://github.com/owner/repo/pull/42").unwrap();
            let expected_head = GitOid::parse(&"a".repeat(40)).unwrap();

            let PrPoll::Found(before) = poll_pr(&work_dir).unwrap() else {
                panic!("expected PR snapshot while checked out");
            };
            assert_eq!(before.url, expected_url);
            assert_eq!(before.state, PrState::Open);
            assert_eq!(before.head_oid, expected_head);

            assert!(git::scratch(work, &["rebase", "main"]).is_err());
            assert_eq!(git::branch(&work_dir).unwrap(), None);
            assert!(git::rebase_in_progress(&work_dir).unwrap());

            let PrPoll::Found(during_merge) = poll_pr(&work_dir).unwrap() else {
                panic!("expected PR snapshot during rebase-merge");
            };
            assert_eq!(during_merge.url, expected_url);
            assert_eq!(during_merge.state, PrState::Open);
            assert_eq!(during_merge.head_oid, expected_head);

            git::scratch(work, &["rebase", "--abort"]).unwrap();
            assert!(git::scratch(work, &["rebase", "--apply", "main"]).is_err());
            assert_eq!(git::branch(&work_dir).unwrap(), None);
            assert!(git::rebase_in_progress(&work_dir).unwrap());

            let PrPoll::Found(during_apply) = poll_pr(&work_dir).unwrap() else {
                panic!("expected PR snapshot during rebase-apply");
            };
            assert_eq!(during_apply.url, expected_url);
            assert_eq!(during_apply.state, PrState::Open);
            assert_eq!(during_apply.head_oid, expected_head);

            git::scratch(work, &["rebase", "--abort"]).unwrap();
            git::scratch(work, &["checkout", "-q", "--detach", "HEAD"]).unwrap();
            assert_eq!(poll_pr(&work_dir).unwrap(), PrPoll::Detached);

            assert!(git::scratch(work, &["rebase", "main"]).is_err());
            assert!(git::rebase_in_progress(&work_dir).unwrap());
            assert_eq!(poll_pr(&work_dir).unwrap(), PrPoll::Detached);

            git::scratch(work, &["rebase", "--abort"]).unwrap();
            git::scratch(work, &["switch", "-q", "-c", "123", "feat"]).unwrap();
            assert!(git::scratch(work, &["rebase", "main"]).is_err());
            assert!(git::rebase_in_progress(&work_dir).unwrap());
            assert_eq!(
                poll_pr(&work_dir).unwrap(),
                PrPoll::UnreadableSelector {
                    branch: Said::new("123".to_owned()).unwrap(),
                }
            );

            let recorded = std::fs::read_to_string(log).unwrap();
            assert_eq!(
                recorded.lines().collect::<Vec<_>>(),
                ["checked-out feat", "by-branch feat", "by-branch feat"]
            );
            return;
        }

        let scratch_dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(scratch_dir.path()).unwrap();
        let work = root.join("work");
        let bin = root.join("bin");
        let log = root.join("gh.log");
        std::fs::create_dir(&work).unwrap();
        std::fs::create_dir(&bin).unwrap();

        git::scratch(&work, &["init", "-q", "-b", "main"]).unwrap();
        std::fs::write(work.join("file.txt"), "base\n").unwrap();
        git::scratch(&work, &["add", "file.txt"]).unwrap();
        git::scratch(&work, &["commit", "-q", "-m", "base"]).unwrap();

        git::scratch(&work, &["switch", "-q", "-c", "feat"]).unwrap();
        std::fs::write(work.join("file.txt"), "feat\n").unwrap();
        git::scratch(&work, &["add", "file.txt"]).unwrap();
        git::scratch(&work, &["commit", "-q", "-m", "feat"]).unwrap();

        git::scratch(&work, &["switch", "-q", "main"]).unwrap();
        std::fs::write(work.join("file.txt"), "main\n").unwrap();
        git::scratch(&work, &["add", "file.txt"]).unwrap();
        git::scratch(&work, &["commit", "-q", "-m", "main"]).unwrap();

        git::scratch(&work, &["switch", "-q", "feat"]).unwrap();

        let head = "a".repeat(40);
        let gh_script = format!(
            "#!/bin/sh\n\
             log='{log}'\n\
             if [ \"$#\" = 4 ] && [ \"$1 $2 $3\" = 'pr view --json' ]; then\n\
                 IFS= read -r head < .git/HEAD || exit 1\n\
                 case \"$head\" in\n\
                     'ref: refs/heads/'*) branch=${{head#'ref: refs/heads/'}} ;;\n\
                     *) exit 1 ;;\n\
                 esac\n\
                 printf 'checked-out %s\\n' \"$branch\" >> \"$log\"\n\
             elif [ \"$#\" = 6 ] && [ \"$1 $2 $3\" = 'pr view --json' ] && [ \"$5\" = -- ]; then\n\
                 branch=$6\n\
                 printf 'by-branch %s\\n' \"$branch\" >> \"$log\"\n\
             else\n\
                 printf 'unexpected gh args: %s\\n' \"$*\" >&2\n\
                 exit 2\n\
             fi\n\
             if [ \"$branch\" = feat ]; then\n\
                 printf '%s\\n' '{{\"state\":\"OPEN\",\"isDraft\":false,\"url\":\"https://github.com/owner/repo/pull/42\",\"baseRefName\":\"main\",\"headRefName\":\"feat\",\"headRefOid\":\"{head}\"}}'\n\
                 exit 0\n\
             fi\n\
             printf 'no pull requests found for branch \"%s\"\\n' \"$branch\" >&2\n\
             exit 1\n",
            log = log.display()
        );
        let gh = bin.join("gh");
        std::fs::write(&gh, gh_script).unwrap();
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();

        let current_path = env::var_os("PATH").unwrap_or_default();
        let path =
            env::join_paths(std::iter::once(bin).chain(env::split_paths(&current_path))).unwrap();
        let name =
            "flows::ops::tests::poll_pr_mid_rebase_returns_the_pr_of_the_branch_being_rebased";
        let ran = Command::new(env::current_exe().unwrap())
            .args(["--exact", name])
            .env("PATH", path)
            .env(INNER, format!("{}\n{}", work.display(), log.display()))
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&ran.stdout);
        let stderr = String::from_utf8_lossy(&ran.stderr);
        assert!(ran.status.success(), "stdout:\n{stdout}\nstderr:\n{stderr}");
        assert!(
            stdout.contains("1 passed"),
            "stdout:\n{stdout}\nstderr:\n{stderr}"
        );
    }

    #[test]
    fn poll_pr_mid_rebase_qualifies_forks_pull_refs_and_renamed_branches() {
        use std::os::unix::fs::PermissionsExt as _;

        const INNER: &str = "LUNE_TEST_POLL_PR_MID_REBASE_FORKS";
        if let Some(work_and_state) = env::var_os(INNER) {
            let work_and_state = work_and_state.to_str().unwrap();
            let (work_str, state_str) = work_and_state.split_once('\n').unwrap();
            let work = Path::new(work_str);
            let work_dir = Dir::parse(work_str).unwrap();
            let state_dir = Path::new(state_str);
            let mode_file = state_dir.join("mode");
            let log = state_dir.join("gh.log");
            let head = GitOid::parse(&"b".repeat(40)).unwrap();

            std::fs::write(&mode_file, "fork-parent").unwrap();
            assert!(git::scratch(work, &["rebase", "main"]).is_err());
            assert!(git::rebase_in_progress(&work_dir).unwrap());
            let PrPoll::Found(fork_parent) = poll_pr(&work_dir).unwrap() else {
                panic!("expected fork PR in parent while mid-rebase");
            };
            assert_eq!(
                fork_parent.url,
                PullPage::parse("https://github.com/upstream/repo/pull/77").unwrap()
            );
            assert_eq!(fork_parent.head_oid, head);

            git::scratch(
                work,
                &[
                    "remote",
                    "add",
                    "upstream",
                    "git@github.com:upstream/repo.git",
                ],
            )
            .unwrap();
            git::scratch(work, &["config", "remote.upstream.gh-resolved", "base"]).unwrap();
            std::fs::write(&mode_file, "upstream-default").unwrap();
            let PrPoll::Found(upstream_default) = poll_pr(&work_dir).unwrap() else {
                panic!("expected fork PR when gh default repo is upstream");
            };
            assert_eq!(
                upstream_default.url,
                PullPage::parse("https://github.com/upstream/repo/pull/88").unwrap()
            );

            git::scratch(work, &["rebase", "--abort"]).unwrap();
            git::scratch(work, &["switch", "-q", "-c", "pr-branch", "feat"]).unwrap();
            git::scratch(work, &["config", "branch.pr-branch.remote", "upstream"]).unwrap();
            git::scratch(
                work,
                &["config", "branch.pr-branch.merge", "refs/pull/55/head"],
            )
            .unwrap();
            assert!(git::scratch(work, &["rebase", "main"]).is_err());
            let PrPoll::Found(pull_ref) = poll_pr(&work_dir).unwrap() else {
                panic!("expected PR looked up by pull ref number mid-rebase");
            };
            assert_eq!(
                pull_ref.url,
                PullPage::parse("https://github.com/upstream/repo/pull/55").unwrap()
            );

            git::scratch(work, &["rebase", "--abort"]).unwrap();
            git::scratch(work, &["remote", "remove", "upstream"]).unwrap();
            git::scratch(work, &["switch", "-q", "-c", "local-fix", "feat"]).unwrap();
            git::scratch(work, &["config", "push.default", "upstream"]).unwrap();
            git::scratch(work, &["config", "branch.local-fix.remote", "origin"]).unwrap();
            git::scratch(
                work,
                &["config", "branch.local-fix.merge", "refs/heads/remote-fix"],
            )
            .unwrap();
            std::fs::write(&mode_file, "renamed").unwrap();
            assert!(git::scratch(work, &["rebase", "main"]).is_err());
            let PrPoll::Found(renamed) = poll_pr(&work_dir).unwrap() else {
                panic!("expected PR looked up by remote branch name mid-rebase");
            };
            assert_eq!(
                renamed.url,
                PullPage::parse("https://github.com/me/repo/pull/66").unwrap()
            );

            git::scratch(work, &["checkout", "--theirs", "file.txt"]).unwrap();
            git::scratch(work, &["add", "file.txt"]).unwrap();
            git::scratch(work, &["commit", "-q", "-m", "resolved without continue"]).unwrap();
            assert!(git::is_clean(&work_dir).unwrap());
            assert!(git::rebase_in_progress(&work_dir).unwrap());
            let gate = check_stage_post_conditions(&work_dir, true).unwrap_err();
            assert!(
                matches!(gate, StageGateFailure::Failed(ref why) if why.contains("rebase state")),
                "{gate:?}"
            );

            let recorded = std::fs::read_to_string(log).unwrap();
            assert_eq!(
                recorded.lines().collect::<Vec<_>>(),
                [
                    "feat",
                    "github.com/upstream/repo me:feat",
                    "me:feat",
                    "55",
                    "remote-fix",
                ]
            );
            return;
        }

        let scratch_dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(scratch_dir.path()).unwrap();
        let work = root.join("work");
        let bin = root.join("bin");
        let state = root.join("state");
        std::fs::create_dir(&work).unwrap();
        std::fs::create_dir(&bin).unwrap();
        std::fs::create_dir(&state).unwrap();

        git::scratch(&work, &["init", "-q", "-b", "main"]).unwrap();
        git::scratch(
            &work,
            &["remote", "add", "origin", "git@github.com:me/repo.git"],
        )
        .unwrap();
        std::fs::write(work.join("file.txt"), "base\n").unwrap();
        git::scratch(&work, &["add", "file.txt"]).unwrap();
        git::scratch(&work, &["commit", "-q", "-m", "base"]).unwrap();

        git::scratch(&work, &["switch", "-q", "-c", "feat"]).unwrap();
        git::scratch(&work, &["config", "branch.feat.remote", "origin"]).unwrap();
        git::scratch(&work, &["config", "branch.feat.merge", "refs/heads/feat"]).unwrap();
        std::fs::write(work.join("file.txt"), "feat\n").unwrap();
        git::scratch(&work, &["add", "file.txt"]).unwrap();
        git::scratch(&work, &["commit", "-q", "-m", "feat"]).unwrap();

        git::scratch(&work, &["switch", "-q", "main"]).unwrap();
        std::fs::write(work.join("file.txt"), "main\n").unwrap();
        git::scratch(&work, &["add", "file.txt"]).unwrap();
        git::scratch(&work, &["commit", "-q", "-m", "main"]).unwrap();

        git::scratch(&work, &["switch", "-q", "feat"]).unwrap();

        let head = "b".repeat(40);
        let gh_script = format!(
            "#!/bin/sh\n\
             mode=$(cat '{mode}')\n\
             log='{log}'\n\
             if [ \"$1 $2\" = 'repo view' ]; then\n\
                 if [ \"$mode\" = 'fork-parent' ]; then\n\
                     printf '%s\\n' '{{\"defaultBranchRef\":{{\"name\":\"main\"}},\"parent\":{{\"name\":\"repo\",\"owner\":{{\"login\":\"upstream\"}}}},\"url\":\"https://github.com/me/repo\"}}'\n\
                 elif [ \"$mode\" = 'upstream-default' ]; then\n\
                     printf '%s\\n' '{{\"defaultBranchRef\":{{\"name\":\"main\"}},\"parent\":null,\"url\":\"https://github.com/upstream/repo\"}}'\n\
                 else\n\
                     printf '%s\\n' '{{\"defaultBranchRef\":{{\"name\":\"main\"}},\"parent\":null,\"url\":\"https://github.com/me/repo\"}}'\n\
                 fi\n\
                 exit 0\n\
             fi\n\
             if [ \"$#\" != 6 ] || [ \"$1 $2 $3\" != 'pr view --json' ] || [ \"$5\" != -- ]; then\n\
                 printf 'unexpected gh args: %s\\n' \"$*\" >&2\n\
                 exit 2\n\
             fi\n\
             sel=$6\n\
             printf '%s\\n' \"${{GH_REPO:+$GH_REPO }}$sel\" >> \"$log\"\n\
             if [ \"$mode\" = 'fork-parent' ] && [ \"$GH_REPO\" = 'github.com/upstream/repo' ] && [ \"$sel\" = 'me:feat' ]; then\n\
                 printf '%s\\n' '{{\"state\":\"OPEN\",\"isDraft\":false,\"url\":\"https://github.com/upstream/repo/pull/77\",\"baseRefName\":\"main\",\"headRefName\":\"feat\",\"headRefOid\":\"{head}\"}}'\n\
                 exit 0\n\
             fi\n\
             if [ \"$mode\" = 'fork-parent' ] && [ \"$GH_REPO\" = 'github.com/upstream/repo' ] && [ \"$sel\" = 'feat' ]; then\n\
                 printf '%s\\n' '{{\"state\":\"OPEN\",\"isDraft\":false,\"url\":\"https://github.com/upstream/repo/pull/999\",\"baseRefName\":\"main\",\"headRefName\":\"feat\",\"headRefOid\":\"{head}\"}}'\n\
                 exit 0\n\
             fi\n\
             if [ \"$mode\" = 'upstream-default' ] && [ -z \"$GH_REPO\" ] && [ \"$sel\" = 'me:feat' ]; then\n\
                 printf '%s\\n' '{{\"state\":\"OPEN\",\"isDraft\":false,\"url\":\"https://github.com/upstream/repo/pull/88\",\"baseRefName\":\"main\",\"headRefName\":\"feat\",\"headRefOid\":\"{head}\"}}'\n\
                 exit 0\n\
             fi\n\
             if [ \"$mode\" = 'upstream-default' ] && [ -z \"$GH_REPO\" ] && [ \"$sel\" = 'feat' ]; then\n\
                 printf '%s\\n' '{{\"state\":\"OPEN\",\"isDraft\":false,\"url\":\"https://github.com/upstream/repo/pull/999\",\"baseRefName\":\"main\",\"headRefName\":\"feat\",\"headRefOid\":\"{head}\"}}'\n\
                 exit 0\n\
             fi\n\
             if [ \"$mode\" = 'upstream-default' ] && [ -z \"$GH_REPO\" ] && [ \"$sel\" = '55' ]; then\n\
                 printf '%s\\n' '{{\"state\":\"OPEN\",\"isDraft\":false,\"url\":\"https://github.com/upstream/repo/pull/55\",\"baseRefName\":\"main\",\"headRefName\":\"pr-branch\",\"headRefOid\":\"{head}\"}}'\n\
                 exit 0\n\
             fi\n\
             if [ \"$mode\" = 'renamed' ] && [ -z \"$GH_REPO\" ] && [ \"$sel\" = 'remote-fix' ]; then\n\
                 printf '%s\\n' '{{\"state\":\"OPEN\",\"isDraft\":false,\"url\":\"https://github.com/me/repo/pull/66\",\"baseRefName\":\"main\",\"headRefName\":\"remote-fix\",\"headRefOid\":\"{head}\"}}'\n\
                 exit 0\n\
             fi\n\
             printf 'no pull requests found for branch \"%s\"\\n' \"$sel\" >&2\n\
             exit 1\n",
            mode = state.join("mode").display(),
            log = state.join("gh.log").display()
        );
        let gh = bin.join("gh");
        std::fs::write(&gh, gh_script).unwrap();
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();

        let current_path = env::var_os("PATH").unwrap_or_default();
        let path =
            env::join_paths(std::iter::once(bin).chain(env::split_paths(&current_path))).unwrap();
        let name =
            "flows::ops::tests::poll_pr_mid_rebase_qualifies_forks_pull_refs_and_renamed_branches";
        let ran = Command::new(env::current_exe().unwrap())
            .args(["--exact", name])
            .env("PATH", path)
            .env(INNER, format!("{}\n{}", work.display(), state.display()))
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&ran.stdout);
        let stderr = String::from_utf8_lossy(&ran.stderr);
        assert!(ran.status.success(), "stdout:\n{stdout}\nstderr:\n{stderr}");
        assert!(
            stdout.contains("1 passed"),
            "stdout:\n{stdout}\nstderr:\n{stderr}"
        );
    }
}

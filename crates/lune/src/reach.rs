use std::collections::{BTreeSet, HashMap, HashSet};
use std::future::Future;
use std::num::NonZeroU32;
use std::path::Path;
use std::pin::{Pin, pin};
use std::task::Poll;
use std::time::{Duration, Instant, SystemTime};

use lune_domain::agent::FlowHarness;
use lune_domain::flows::GitOid;
use lune_domain::mux::TerminalKey;
use lune_domain::projects::{self, Dir, OwnedFolder, WorktreeId};
use lune_domain::reviews::{FindingId, IssueLink};
use lune_domain::rows::FlowRow;
use lune_protocol::diff::RelativePath;
use lune_protocol::github::{GitHubIssuePage, GitHubPullPage, NameWithOwner};
use lune_protocol::said::Said;
use luned::ack::{
    self, InspectedAck, Inspection as AckInspection, ReviewLink, Submission as AckSubmission,
    Unposted,
};
use luned::api::keep_checks_response::{self, failed};
use luned::api::{
    AnswerRequest, AskResponse, AutomationJob, AutomationRun, BuildsRequest, BuildsResponse,
    ControlFlowRequest, FlowControl, FlowSummary, HardwareRequest, IssueRepositoriesRequest,
    KeepChecksRequest, ListContentsRequest, ListDevicesRequest, ListFlowsRequest,
    ListFlowsResponse, ListGithubRepositoriesRequest, ListGithubRepositoriesResponse,
    ListListeningPortsRequest, ListQuickCommandsRequest, ListRepositoriesRequest,
    ListRepositoriesResponse, ListScratchRequest, ListSessionsRequest, ListSkillsRequest,
    ListSkillsResponse, ListWorktreeFilesRequest, NeedDoneRequest, On, OpenTerminalRequest,
    OpenTerminalResponse, ReadWorktreeFileRequest, RevokeDeviceRequest, RunAutomationNowRequest,
    SearchSessionsRequest, SendInputRequest, SetReviewHiddenRequest, ShowAutomationRequest,
    ShowAutomationResponse, StartFlowRequest, StartOrchestratorRequest, StartOrchestratorResponse,
    StartReviewFixFlowRequest, StartReviewFlowRequest, TranscriptEndsResponse,
    UnwatchReviewRequest, UpdateAutomationRequest, UpdateMuxRequest, WaitingRequest,
    WatchReviewRequest, answer_request, waiting_response,
};
use luned::asks::{self, AskWire, Asked, Step};
use luned::checks::{self, Failed, Failing, Log, PullPage};
use luned::files::{ListedWorktreeFiles, ReadFileContent};
use luned::flows::review_store::UpdateOutcome;
use luned::forwards::{CloseTarget, OpenSpec, OpenedForward};
use luned::hardware::Use;
use luned::images::{self, Png};
use luned::issues::{self, Creation, DraftIssue, Filed, Filing, ListedRemotes, Unfiled};
use luned::links::{Pasted, Progress, Ready, Unready};
use luned::orchestrators::Target;
use luned::ports::ListeningPort;
use luned::printed::{self, Kept, Printed};
use luned::program::Wanted;
use luned::prunes::{self, Deleting, Plan, Pruned, Unpruned};
use luned::quick_commands::LoadedQuickCommands;
use luned::rebases::{self, Rebased, Unrebased};
use luned::repositories::scratch::ScratchFolder;
use luned::repositories::{
    CloneFolder, Found, FoundGitHub, GITHUB_LIST_PATIENCE, GITHUB_REPOSITORIES_MAX,
    GitHubRepository, REPOSITORIES_MAX, Repository,
};
use luned::review_findings::{
    self, LoadedReview, ReadReviewOutcome, ReadReviewTarget, ReviewMutationOp, SavedReviewSummary,
};
use luned::review_post::{
    self, InspectedReviewPost, Inspection as ReviewPostInspection, PostOutcome,
    Submission as ReviewPostSubmission, Unposted as ReviewUnposted,
};
use luned::sessions::{SessionScope, SessionsPage};
use luned::skills::{Name, Runs, Skill, clean_description};
use luned::source_control::{
    self, Committed, CreatedPullRequest, DraftKind, DraftedText, ManualPush, PushOutcome,
    StageChange, StageTarget, Uncommitted, Uncreated, WorktreeFile, WorktreeStatus,
};
use luned::transcripts::{
    Ends, IDS_MAX, Reading, SessionId, TAILS_BYTES, TailLines, TranscriptEnd, one_line,
};
use luned::{Answer, Destination, Held, Shared, Unasked, log, said_by, told_by};
use tokio::runtime::Handle;
use tokio::time::timeout;
use tokio_stream::Stream;
use tonic::{Code, Status, Streaming};

use crate::agents::Harness;
use crate::daemon;
use crate::machines::Machine;
use crate::pairing::{DeviceId, DeviceRevokeOutcome, ListedDevice, parse_listed_devices};

pub const ANSWER: Answer = Answer::of(Duration::from_secs(6));

const _: () = assert!(
    issues::GH_USER_LIMIT.as_secs() < ANSWER.waits().as_secs(),
    "gh_user lookup must finish well inside the IssueRepositories RPC deadline"
);

const _: () = assert!(
    luned::flows::ops::REVIEW_START_GH_LIMIT.as_secs() < ANSWER.waits().as_secs(),
    "review start head lookup must finish well inside the StartReviewFlow RPC deadline"
);

const SLOW: Duration = Duration::from_secs(1);

const TYPINGS_MAX: usize = 8;

const TYPING_PAUSE: Duration = Duration::from_millis(250);

enum AnswerError {
    Refused(String),
    Asked(String, Code),
    InDoubt(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteReviewError {
    Unreachable(String),
    DaemonTooOld,
    Failed(String),
}

impl RemoteReviewError {
    #[must_use]
    pub fn format_notice(&self, machine: &str) -> String {
        match self {
            RemoteReviewError::Unreachable(_) => format!("could not reach {machine}"),
            RemoteReviewError::DaemonTooOld => format!(
                "{machine} is running an older version of Lune that does not support review findings"
            ),
            RemoteReviewError::Failed(why) => why.clone(),
        }
    }
}

fn classify_review_unasked(on: Option<&Destination>, unasked: &Unasked) -> RemoteReviewError {
    match unasked {
        Unasked::Unsent(unsent) => RemoteReviewError::Unreachable(unsent.to_string()),
        Unasked::Asked(status) => match status.code() {
            Code::Unimplemented => RemoteReviewError::DaemonTooOld,
            Code::Unavailable | Code::DeadlineExceeded => {
                RemoteReviewError::Unreachable(unasked.said(on))
            }
            _ => RemoteReviewError::Failed(unasked.said(on)),
        },
    }
}

impl AnswerError {
    fn into_string(self) -> String {
        match self {
            AnswerError::Refused(why) | AnswerError::Asked(why, _) | AnswerError::InDoubt(why) => {
                why
            }
        }
    }
}

pub struct Luned {
    tasks: Handle,
    daemon: Shared,
    on: Machine,
    patience: Answer,
}

impl Luned {
    pub fn on(on: &Machine, patience: Answer) -> Result<Luned, String> {
        let folder = daemon::folder().map_err(String::from)?;
        Luned::at(&folder, on, patience)
    }

    pub fn at(folder: &Path, on: &Machine, patience: Answer) -> Result<Luned, String> {
        Luned::at_wanted(folder, on, patience, &Wanted::always())
            .expect("Wanted::always never cancels")
    }

    pub fn at_wanted(
        folder: &Path,
        on: &Machine,
        patience: Answer,
        wanted: &Wanted,
    ) -> Option<Result<Luned, String>> {
        let tasks = luned::tasks::shared();
        let wait = patience.waits();
        let reached = tasks.block_on(while_wanted(wanted, async {
            timeout(wait, daemon::running(folder)).await
        }))?;
        let daemon = match reached {
            Ok(Ok(daemon)) => daemon,
            Ok(Err(why)) => return Some(Err(why.into())),
            Err(_) => {
                let why = format!("luned did not answer in {}s", wait.as_secs_f32());
                return Some(Err(why));
            }
        };
        Some(Ok(Luned {
            tasks,
            daemon,
            on: on.clone(),
            patience,
        }))
    }

    pub fn at_remote_review(
        folder: &Path,
        on: &Machine,
        patience: Answer,
    ) -> Result<Luned, RemoteReviewError> {
        Luned::at(folder, on, patience).map_err(RemoteReviewError::Unreachable)
    }

    pub fn repositories(&mut self) -> Result<Found, String> {
        let request = ListRepositoriesRequest {
            on: self.asked_on(),
        };
        let listed = self.ask(|daemon, patience| async move {
            daemon.list_repositories(patience, request).await
        })?;
        let Found {
            repositories,
            owned,
            unread,
        } = repositories_of(listed);
        let on = self.on.destination();
        let unread = unread.into_iter().map(|note| told_by(on, &note)).collect();
        Ok(Found {
            repositories,
            owned,
            unread,
        })
    }

    pub fn github_repositories(&mut self) -> Result<FoundGitHub, String> {
        let request = ListGithubRepositoriesRequest {
            on: self.asked_on(),
        };
        let listed = self.answer_of(GITHUB_LIST_PATIENCE, |daemon, patience| async move {
            daemon.list_github_repositories(patience, request).await
        })?;
        let on = self.on.destination();
        Ok(github_repositories_of(listed).map_unread(|note| told_by(on, &note)))
    }

    pub fn scratch_folders(&mut self) -> Result<Vec<ScratchFolder>, String> {
        let request = ListScratchRequest {
            on: self.asked_on(),
        };
        let listed = self
            .ask(|daemon, patience| async move { daemon.list_scratch(patience, request).await })?;
        let mut folders = Vec::with_capacity(listed.folders.len());
        for folder in listed.folders {
            if let Ok(path) = Dir::parse(&folder.path) {
                let modified_at = folder
                    .modified_at
                    .and_then(|ts| SystemTime::try_from(ts).ok());
                let sanitized = luned::repositories::scratch::sanitize_display_name(&folder.name);
                let name = if sanitized.is_empty() {
                    luned::repositories::scratch::sanitize_display_name(path.last())
                } else {
                    sanitized
                };
                folders.push(ScratchFolder {
                    path,
                    name,
                    modified_at,
                });
            }
        }
        Ok(folders)
    }

    pub fn contents(&mut self, dir: &Dir) -> Result<String, String> {
        let request = ListContentsRequest {
            on: self.asked_on(),
            dir: dir.to_string(),
        };
        let listed = self
            .ask(|daemon, patience| async move { daemon.list_contents(patience, request).await })?;
        Ok(listed.listed)
    }

    pub fn list_worktree_files(
        &mut self,
        worktree: WorktreeId,
    ) -> Result<ListedWorktreeFiles, String> {
        let request = ListWorktreeFilesRequest {
            on: self.asked_on(),
            worktree: worktree.get(),
        };
        let listed = self.ask(|daemon, patience| async move {
            daemon.list_worktree_files(patience, request).await
        })?;
        ListedWorktreeFiles::of_api(listed)
    }

    pub fn read_worktree_file(
        &mut self,
        worktree: WorktreeId,
        path: &RelativePath,
        max_bytes: Option<u32>,
    ) -> Result<ReadFileContent, String> {
        let request = ReadWorktreeFileRequest {
            on: self.asked_on(),
            worktree: worktree.get(),
            path: path.to_string(),
            max_bytes,
        };
        let read = self.ask(|daemon, patience| async move {
            daemon.read_worktree_file(patience, request).await
        })?;
        ReadFileContent::of_api(read)
    }

    pub fn sessions(
        &mut self,
        query: String,
        scope: &SessionScope,
        harness: Option<Harness>,
        limit: u32,
        wanted: &Wanted,
    ) -> Option<Result<SessionsPage, String>> {
        let (on, scope, harness) = (
            self.asked_on(),
            Some(scope.to_api()),
            harness.map(|harness| harness.to_api().into()),
        );
        if query.trim().is_empty() {
            let request = ListSessionsRequest {
                on,
                scope,
                harness,
                limit,
            };
            let listed = self.ask_wanted(wanted, |daemon, patience| async move {
                daemon.list_sessions(patience, request).await
            })?;
            return Some(
                listed.map(|listed| SessionsPage::of_api(listed.sessions, listed.truncated)),
            );
        }
        let request = SearchSessionsRequest {
            on,
            query,
            scope,
            harness,
            limit,
        };
        let found = self.ask_wanted(wanted, |daemon, patience| async move {
            daemon.search_sessions(patience, request).await
        })?;
        Some(found.map(|found| SessionsPage::of_api(found.sessions, found.truncated)))
    }

    pub fn hardware(&mut self) -> Result<Use, String> {
        let request = HardwareRequest {
            on: self.asked_on(),
        };
        let said =
            self.ask(|daemon, patience| async move { daemon.hardware(patience, request).await })?;
        Use::parse_api(&said).map_err(|why| told_by(self.on.destination(), &why))
    }

    pub fn builds(&mut self) -> Result<BuildsResponse, String> {
        let request = BuildsRequest {
            on: self.asked_on(),
        };
        self.ask(|daemon, patience| async move { daemon.builds(patience, request).await })
    }

    pub fn update_mux(&mut self) -> Result<crate::update::MuxUpdated, String> {
        let request = UpdateMuxRequest {
            on: self.asked_on(),
        };
        let response =
            self.ask(|daemon, patience| async move { daemon.update_mux(patience, request).await })?;
        crate::update::MuxUpdated::parse(&response)
    }

    pub fn listening_ports(&mut self) -> Result<Vec<ListeningPort>, String> {
        let request = ListListeningPortsRequest {
            on: self.asked_on(),
        };
        let said = self.ask(|daemon, patience| async move {
            daemon.list_listening_ports(patience, request).await
        })?;
        ListeningPort::parse_list(&said.ports).map_err(|why| told_by(self.on.destination(), &why))
    }

    pub fn open_forward(&mut self, spec: &OpenSpec) -> Result<OpenedForward, String> {
        let request = spec.to_api();
        let said = self
            .ask(|daemon, patience| async move { daemon.open_forward(patience, request).await })?;
        OpenedForward::parse_api(&said).map_err(|why| told_by(self.on.destination(), &why))
    }

    pub fn close_forward(&mut self, target: &CloseTarget) -> Result<u32, String> {
        let request = target.to_api();
        let said = self
            .ask(|daemon, patience| async move { daemon.close_forward(patience, request).await })?;
        Ok(said.closed)
    }

    pub fn list_devices(&mut self) -> Result<Vec<ListedDevice>, String> {
        assert_eq!(
            self.on,
            Machine::Local,
            "paired devices belong to the local luned"
        );
        let said = self.ask(|daemon, patience| async move {
            daemon.list_devices(patience, ListDevicesRequest {}).await
        })?;
        Ok(parse_listed_devices(said.devices))
    }

    pub fn revoke_device(&mut self, id: &DeviceId) -> Result<DeviceRevokeOutcome, String> {
        assert_eq!(
            self.on,
            Machine::Local,
            "paired devices belong to the local luned"
        );
        let request = RevokeDeviceRequest {
            id: id.as_str().to_owned(),
        };
        let said = self
            .ask(|daemon, patience| async move { daemon.revoke_device(patience, request).await })?;
        Ok(if said.removed {
            DeviceRevokeOutcome::Removed
        } else {
            DeviceRevokeOutcome::NotPaired
        })
    }

    pub fn skills(&mut self, dir: &Dir, harness: Harness) -> Result<Vec<Skill>, String> {
        let harness = Some(harness.to_api().into());
        let dir = dir.as_str().to_owned();
        let request = ListSkillsRequest {
            on: self.asked_on(),
            dir,
            harness,
        };
        let listed = self
            .ask(|daemon, patience| async move { daemon.list_skills(patience, request).await })?;
        let (skills, unread) = skills_of(listed);
        if let Some(why) = unread {
            log::say(&told_by(self.on.destination(), &why));
        }
        Ok(skills)
    }

    pub fn quick_commands(&mut self, dir: Option<&Dir>) -> Result<LoadedQuickCommands, String> {
        let request = ListQuickCommandsRequest {
            on: self.asked_on(),
            dir: dir.map(|dir| dir.as_str().to_owned()),
        };
        let listed = self.ask(|daemon, patience| async move {
            daemon.list_quick_commands(patience, request).await
        })?;
        LoadedQuickCommands::of_api(listed).map_err(|why| told_by(self.on.destination(), &why))
    }

    pub fn open_terminal(
        &mut self,
        mut request: OpenTerminalRequest,
    ) -> Result<OpenTerminalResponse, String> {
        request.on = self.asked_on();
        self.ask(|daemon, patience| async move { daemon.open_terminal(patience, request).await })
    }

    pub fn send_input(&mut self, mut request: SendInputRequest) -> Result<(), String> {
        request.on = self.asked_on();
        self.ask(|daemon, patience| async move { daemon.send_input(patience, request).await })
    }

    pub fn checks(&mut self, page: &PullPage) -> Result<Failing, String> {
        let request = KeepChecksRequest {
            on: self.asked_on(),
            url: page.url().to_owned(),
        };
        let answer = self.answer_of(checks::FETCHING, |daemon, patience| async move {
            daemon.keep_checks(patience, request).await
        })?;
        let newer = || {
            let why = "its luned says the log of a check in words this lune cannot read, as a \
                       newer one does";
            told_by(self.on.destination(), why)
        };
        let read = |check: keep_checks_response::Failed| {
            let unread = |why: String| told_by(self.on.destination(), &why);
            let log = match check.log.ok_or_else(newer)? {
                failed::Log::Kept(kept) => Log::Kept(Kept::of_api(kept).map_err(unread)?),
                failed::Log::Unkept(why) => Log::Unkept(why),
                failed::Log::NeverStarted(why) => {
                    Log::NeverStarted(Said::new(why).ok_or_else(|| {
                        unread("its luned says a check never started, with no word why".to_owned())
                    })?)
                }
            };
            let link = Some(check.link).filter(|link| !link.is_empty());
            Ok(Failed {
                name: check.name,
                link,
                log,
            })
        };
        let failed = answer
            .failed
            .into_iter()
            .map(read)
            .collect::<Result<_, String>>()?;
        Ok(Failing {
            head: answer.head,
            failed,
            pending: answer.pending,
            passed: answer.passed,
        })
    }

    pub fn ends(&mut self, reading: &Reading) -> Result<Ends, String> {
        let request = reading.asked(self.asked_on());
        let answer =
            self.ask(
                |daemon, patience| async move { daemon.transcript_ends(patience, request).await },
            )?;
        let (read, unread) = ends_of(answer, reading);
        if let Some(why) = unread.summary() {
            log::say(&told_by(self.on.destination(), &why));
        }
        Ok(read)
    }

    pub fn printed(&mut self, terminal: TerminalKey, typed: &Said) -> Result<Printed, String> {
        let request = printed::asked(self.asked_on(), terminal, typed);
        let kept = self
            .ask(|daemon, patience| async move { daemon.keep_printed(patience, request).await })?;
        Printed::of_api(kept).map_err(|why| told_by(self.on.destination(), &why))
    }

    pub fn keep_handoff(
        &mut self,
        source_harness: Option<lune_domain::agent::Harness>,
        session_id: Option<&SessionId>,
        cwd: &Dir,
        pr_page: Option<&checks::PullPage>,
    ) -> Result<crate::switch_handoff::KeptHandoff, String> {
        let request = luned::api::KeepHandoffRequest {
            on: self.asked_on(),
            source_harness: source_harness.map(|harness| harness.to_api().into()),
            session_id: session_id.map(|id| id.as_str().to_owned()),
            cwd: cwd.as_str().to_owned(),
            budget_tokens: None,
            pr_url: pr_page.map(|page| page.url().to_owned()),
        };
        let kept = self
            .ask(|daemon, patience| async move { daemon.keep_handoff(patience, request).await })?;
        crate::switch_handoff::KeptHandoff::of_api(kept)
            .map_err(|why| told_by(self.on.destination(), &why))
    }

    pub fn talk(
        &mut self,
        asked: &Asked,
        wanted: &Wanted,
        hear: &dyn Fn(Step),
    ) -> Option<Result<(), String>> {
        if !wanted.still() {
            return None;
        }
        let wire = asked.to_wire(self.asked_on());
        let (patience, daemon) = (self.patience, self.daemon.clone());
        let on = self.on.destination();
        let deadline = Instant::now() + asks::TURN + patience.waits();
        self.tasks.block_on(async move {
            let steps = match wire {
                AskWire::General(request) => daemon.ask(patience, request).await,
                AskWire::Review(request) => daemon.ask_review(patience, request).await,
            };
            let steps = match steps {
                Ok(steps) => steps,
                Err(unasked) => return Some(Err(unasked.said(on))),
            };
            heard(on, steps, deadline, wanted, hear).await
        })
    }

    pub fn paste(
        &mut self,
        pasted: &Pasted,
        told: impl FnMut(Progress),
    ) -> Result<Ready<usize>, Unready> {
        let (patience, daemon, on) = (self.patience, self.daemon.clone(), self.on.destination());
        self.tasks
            .block_on(pasted.ready_through(&daemon, on, patience, told))
    }

    pub fn issue_remotes(&mut self, dir: &Dir) -> Result<ListedRemotes, String> {
        let request = IssueRepositoriesRequest {
            on: self.asked_on(),
            dir: dir.to_string(),
        };
        let listed = self.ask(|daemon, patience| async move {
            daemon.issue_repositories(patience, request).await
        })?;
        ListedRemotes::of(listed).map_err(|why| told_by(self.on.destination(), &why))
    }

    pub fn draft_issue(
        &mut self,
        filing: &Filing,
        wanted: &Wanted,
    ) -> Option<Result<DraftIssue, String>> {
        let request = filing.asked_draft(self.asked_on());
        let draft =
            self.answer_if_wanted(issues::DRAFTING, wanted, |daemon, patience| async move {
                daemon.draft_issue(patience, request).await
            })?;
        Some(draft.and_then(|draft| {
            DraftIssue::of(draft).map_err(|why| told_by(self.on.destination(), &why))
        }))
    }

    pub fn create_issue(&mut self, creation: &Creation) -> Result<Filed, Unfiled> {
        let request = creation.asked(self.asked_on());
        let answer = self.answer_or_code(issues::CREATING, |daemon, patience| async move {
            daemon.create_issue(patience, request).await
        });
        let answer = answer.map_err(|error| match error {
            AnswerError::Refused(why) => Unfiled::Refused(why),
            AnswerError::Asked(why, code) => Unfiled::of(why, Some(code)),
            AnswerError::InDoubt(why) => Unfiled::InDoubt(why),
        })?;
        Filed::of(answer).map_err(|why| Unfiled::InDoubt(told_by(self.on.destination(), &why)))
    }

    pub fn inspect_pull_ack(
        &mut self,
        inspection: &AckInspection,
        wanted: &Wanted,
    ) -> Option<Result<InspectedAck, String>> {
        let expects_local_head = inspection.dir().is_some();
        let request = inspection.asked(self.asked_on());
        let inspected =
            self.answer_if_wanted(ack::INSPECTING, wanted, |daemon, patience| async move {
                daemon.inspect_pull_ack(patience, request).await
            })?;
        Some(inspected.and_then(|inspected| {
            InspectedAck::of(expects_local_head, inspected)
                .map_err(|why| told_by(self.on.destination(), &why))
        }))
    }

    pub fn post_pull_ack(&mut self, submission: &AckSubmission) -> Result<ReviewLink, Unposted> {
        let request = submission.asked(self.asked_on());
        let answer = self.answer_or_code(ack::POSTING, |daemon, patience| async move {
            daemon.post_pull_ack(patience, request).await
        });
        let answer = answer.map_err(|error| match error {
            AnswerError::Refused(why) => Unposted::Refused(why),
            AnswerError::Asked(why, code) => Unposted::of(why, Some(code)),
            AnswerError::InDoubt(why) => Unposted::InDoubt(why),
        })?;
        ReviewLink::of_answer(submission.page(), &answer)
            .map_err(|why| Unposted::InDoubt(told_by(self.on.destination(), &why)))
    }

    pub fn inspect_review_post(
        &mut self,
        inspection: &ReviewPostInspection,
        wanted: &Wanted,
    ) -> Option<Result<InspectedReviewPost, String>> {
        let page = inspection.page().clone();
        let request = inspection.asked(self.asked_on());
        let inspected = self.answer_if_wanted(
            review_post::INSPECTING,
            wanted,
            |daemon, patience| async move { daemon.inspect_review_post(patience, request).await },
        )?;
        Some(inspected.and_then(|inspected| {
            InspectedReviewPost::of(page, &inspected)
                .map_err(|why| told_by(self.on.destination(), &why))
        }))
    }

    pub fn post_review_comments(
        &mut self,
        submission: &ReviewPostSubmission,
    ) -> Result<PostOutcome, ReviewUnposted> {
        let request = submission.asked(self.asked_on());
        let answer = self.answer_or_code(review_post::POSTING, |daemon, patience| async move {
            daemon.post_review_comments(patience, request).await
        });
        let answer = answer.map_err(|error| match error {
            AnswerError::Refused(why) => ReviewUnposted::Refused(why),
            AnswerError::Asked(why, code) => ReviewUnposted::of(why, Some(code)),
            AnswerError::InDoubt(why) => ReviewUnposted::InDoubt(why),
        })?;
        PostOutcome::of(
            submission.page().clone(),
            submission.reviewed_head().clone(),
            submission.head_policy(),
            answer,
        )
        .map_err(|why| ReviewUnposted::InDoubt(told_by(self.on.destination(), &why)))
    }

    pub fn watch_review(
        &mut self,
        page: &GitHubPullPage,
        reviewed_head: &GitOid,
        dir: Option<&Dir>,
    ) -> Result<(), String> {
        let request = WatchReviewRequest {
            on: self.asked_on(),
            url: page.url().to_owned(),
            reviewed_head: reviewed_head.as_str().to_owned(),
            dir: dir.map(|d| d.as_str().to_owned()),
        };
        self.ask(|daemon, patience| async move { daemon.watch_review(patience, request).await })
    }

    pub fn unwatch_review(&mut self, page: &GitHubPullPage) -> Result<bool, String> {
        let request = UnwatchReviewRequest {
            on: self.asked_on(),
            url: page.url().to_owned(),
        };
        let reply =
            self.ask(
                |daemon, patience| async move { daemon.unwatch_review(patience, request).await },
            )?;
        Ok(reply.removed)
    }

    pub fn set_review_hidden(
        &mut self,
        page: &GitHubPullPage,
        hidden: bool,
    ) -> Result<lune_domain::review_watch::SetHiddenOutcome, String> {
        let request = SetReviewHiddenRequest {
            on: self.asked_on(),
            url: page.url().to_owned(),
            hidden,
        };
        let reply = self.ask(|daemon, patience| async move {
            daemon.set_review_hidden(patience, request).await
        })?;
        lune_domain::review_watch::SetHiddenOutcome::of_api(reply.outcome)
    }

    pub fn read_review_findings(
        &mut self,
        pr: &GitHubPullPage,
        target: &ReadReviewTarget,
    ) -> Result<ReadReviewOutcome, RemoteReviewError> {
        let request = review_findings::read_request(self.asked_on(), pr, target);
        let raw = self.ask_review(|daemon, patience| async move {
            daemon.read_review_findings(patience, request).await
        })?;
        review_findings::decode_read_response(raw, target)
            .map_err(|why| RemoteReviewError::Failed(told_by(self.on.destination(), &why)))
    }

    pub fn update_review_findings(
        &mut self,
        pr: &GitHubPullPage,
        head_sha: &GitOid,
        expected_revision: u64,
        op: &ReviewMutationOp,
    ) -> Result<UpdateOutcome, RemoteReviewError> {
        let request =
            review_findings::update_request(self.asked_on(), pr, head_sha, expected_revision, op);
        let raw = self.ask_review(|daemon, patience| async move {
            daemon.update_review_findings(patience, request).await
        })?;
        review_findings::decode_update_response(raw, head_sha)
            .map_err(|why| RemoteReviewError::Failed(told_by(self.on.destination(), &why)))
    }

    pub fn record_review_finding_issue(
        &mut self,
        pr: &GitHubPullPage,
        head_sha: &GitOid,
        finding_id: &FindingId,
        issue_url: &IssueLink,
    ) -> Result<LoadedReview, RemoteReviewError> {
        let request = review_findings::record_issue_request(
            self.asked_on(),
            pr,
            head_sha,
            finding_id,
            issue_url,
        );
        let raw = self.ask_review(|daemon, patience| async move {
            daemon.record_review_finding_issue(patience, request).await
        })?;
        review_findings::decode_record_issue_response(raw, head_sha)
            .map_err(|why| RemoteReviewError::Failed(told_by(self.on.destination(), &why)))
    }

    pub fn list_saved_reviews(&mut self) -> Result<Vec<SavedReviewSummary>, RemoteReviewError> {
        let request = review_findings::list_request(self.asked_on());
        let raw = self.ask_review(|daemon, patience| async move {
            daemon.list_saved_reviews(patience, request).await
        })?;
        review_findings::decode_list_response(raw)
            .map_err(|why| RemoteReviewError::Failed(told_by(self.on.destination(), &why)))
    }

    pub fn need_done(&mut self, id: NonZeroU32) -> Result<(), String> {
        let request = NeedDoneRequest {
            id: id.get(),
            on: self.asked_on(),
        };
        let reply =
            self.ask(|daemon, patience| async move { daemon.need_done(patience, request).await })?;
        lune_protocol::needs::confirmed(&reply, id)
    }

    pub fn set_automation_paused(
        &mut self,
        target: &str,
        paused: bool,
    ) -> Result<AutomationJob, String> {
        let request = UpdateAutomationRequest {
            on: self.asked_on(),
            target: target.to_owned(),
            paused: Some(paused),
            ..UpdateAutomationRequest::default()
        };
        let response = self.ask(|daemon, patience| async move {
            daemon.update_automation(patience, request).await
        })?;
        response
            .job
            .ok_or_else(|| "daemon returned no automation job".to_owned())
    }

    pub fn run_automation_now(&mut self, target: &str) -> Result<AutomationRun, String> {
        let request = RunAutomationNowRequest {
            on: self.asked_on(),
            target: target.to_owned(),
        };
        let response = self.ask(|daemon, patience| async move {
            daemon.run_automation_now(patience, request).await
        })?;
        response
            .run
            .ok_or_else(|| "daemon returned no automation run".to_owned())
    }

    pub fn show_automation(&mut self, target: &str) -> Result<ShowAutomationResponse, String> {
        let request = ShowAutomationRequest {
            on: self.asked_on(),
            target: target.to_owned(),
        };
        self.ask(|daemon, patience| async move { daemon.show_automation(patience, request).await })
    }

    pub fn prunes(&mut self, dir: &Dir) -> Result<Plan, String> {
        let request = prunes::asked(self.asked_on(), dir);
        let answer = self.answer_of(prunes::PLANNING, |daemon, patience| async move {
            daemon.prunes(patience, request).await
        })?;
        Plan::try_from(answer)
    }

    pub fn prune(&mut self, dir: &Dir, agreed: &BTreeSet<Deleting>) -> Result<Pruned, Unpruned> {
        let request = prunes::told(self.asked_on(), dir, agreed);
        let answer = self.answer_or_code(
            prunes::PLANNING + prunes::DELETING,
            |daemon, patience| async move { daemon.prune(patience, request).await },
        );
        let answer = answer.map_err(|error| match error {
            AnswerError::Refused(why) => Unpruned::Refused(why),
            AnswerError::Asked(why, code) => Unpruned::of(why, Some(code)),
            AnswerError::InDoubt(why) => Unpruned::InDoubt(why),
        })?;
        prunes::pruned_of(answer).map_err(Unpruned::InDoubt)
    }

    pub fn rebase(&mut self, dir: &Dir, branch: Option<&Said>) -> Result<Rebased, Unrebased> {
        let request = rebases::asked(self.asked_on(), dir, branch);
        let answer = self.answer_or_code(rebases::REBASING, |daemon, patience| async move {
            daemon.rebase(patience, request).await
        });
        let answer = answer.map_err(|error| match error {
            AnswerError::Refused(why) => Unrebased::Refused(why),
            AnswerError::Asked(why, code) => Unrebased::of(why, Some(code)),
            AnswerError::InDoubt(why) => Unrebased::InDoubt(why),
        })?;
        let on = self.on.destination();
        Rebased::of_api(answer, branch).map_err(|why| Unrebased::InDoubt(told_by(on, &why)))
    }

    pub fn git_status(&mut self, dir: &Dir) -> Result<WorktreeStatus, String> {
        let request = source_control::status_request(self.asked_on(), dir);
        let reply =
            self.ask(|daemon, patience| async move { daemon.git_status(patience, request).await })?;
        WorktreeStatus::of_api(reply).map_err(|why| told_by(self.on.destination(), &why))
    }

    pub fn git_stage(
        &mut self,
        dir: &Dir,
        target: StageTarget,
        change: StageChange,
    ) -> Result<Vec<WorktreeFile>, String> {
        let request = source_control::stage_request(self.asked_on(), dir, target, change);
        let reply =
            self.ask(|daemon, patience| async move { daemon.git_stage(patience, request).await })?;
        source_control::staged_of_api(reply).map_err(|why| told_by(self.on.destination(), &why))
    }

    pub fn git_commit(
        &mut self,
        dir: &Dir,
        message: String,
        amend: bool,
    ) -> Result<Committed, Uncommitted> {
        let request = source_control::commit_request(self.asked_on(), dir, message, amend);
        let answer = self
            .answer_or_code(source_control::COMMITTING, |daemon, patience| async move {
                daemon.git_commit(patience, request).await
            });
        let answer = answer.map_err(|error| match error {
            AnswerError::Asked(why, code) => Uncommitted::of(why, code),
            AnswerError::Refused(why) | AnswerError::InDoubt(why) => Uncommitted::Other(why),
        })?;
        Committed::of_api(answer)
            .map_err(|why| Uncommitted::Other(told_by(self.on.destination(), &why)))
    }

    pub fn git_push(&mut self, dir: &Dir, push: ManualPush) -> Result<PushOutcome, String> {
        let request = source_control::push_request(self.asked_on(), dir, push);
        let answer = self.answer_of(source_control::PUSHING, |daemon, patience| async move {
            daemon.git_push(patience, request).await
        })?;
        PushOutcome::of_api(answer).map_err(|why| told_by(self.on.destination(), &why))
    }

    pub fn create_pull_request(
        &mut self,
        dir: &Dir,
        title: String,
        body: String,
        base: Option<String>,
        draft: bool,
    ) -> Result<CreatedPullRequest, Uncreated> {
        let request =
            source_control::create_pr_request(self.asked_on(), dir, title, body, base, draft);
        let answer = self
            .answer_or_code(source_control::CREATING_PR, |daemon, patience| async move {
                daemon.create_pull_request(patience, request).await
            });
        let answer = answer.map_err(|error| match error {
            AnswerError::Refused(why) => Uncreated::Refused(why),
            AnswerError::Asked(why, code) => Uncreated::of(why, code),
            AnswerError::InDoubt(why) => Uncreated::InDoubt(why),
        })?;
        CreatedPullRequest::of_api(answer)
            .map_err(|why| Uncreated::InDoubt(told_by(self.on.destination(), &why)))
    }

    pub fn draft_source_control(
        &mut self,
        dir: &Dir,
        kind: DraftKind,
        harness: Harness,
        wanted: &Wanted,
    ) -> Option<Result<DraftedText, String>> {
        let request = source_control::draft_request(self.asked_on(), dir, kind, harness);
        let drafted = self.answer_if_wanted(
            source_control::DRAFTING,
            wanted,
            |daemon, patience| async move { daemon.draft_source_control(patience, request).await },
        )?;
        Some(drafted.map(DraftedText::of_api))
    }

    pub fn start_flow(
        &mut self,
        mut request: StartFlowRequest,
    ) -> Result<Option<FlowSummary>, String> {
        request.on = self.asked_on();
        let reply =
            self.ask(|daemon, patience| async move { daemon.start_flow(patience, request).await })?;
        Ok(reply.flow)
    }

    pub fn start_review_flow(
        &mut self,
        mut request: StartReviewFlowRequest,
    ) -> Result<Option<FlowSummary>, String> {
        request.on = self.asked_on();
        let reply = self.ask(|daemon, patience| async move {
            daemon.start_review_flow(patience, request).await
        })?;
        Ok(reply.flow)
    }

    pub fn start_review_fix_flow(
        &mut self,
        mut request: StartReviewFixFlowRequest,
    ) -> Result<Option<FlowSummary>, String> {
        request.on = self.asked_on();
        let reply = self.ask(|daemon, patience| async move {
            daemon.start_review_fix_flow(patience, request).await
        })?;
        Ok(reply.flow)
    }

    pub fn control_flow(
        &mut self,
        worktree: WorktreeId,
        control: FlowControl,
        harness: Option<FlowHarness>,
    ) -> Result<Option<FlowSummary>, String> {
        let request = control_flow_request(self.asked_on(), worktree, control, harness);
        let reply = self
            .ask(|daemon, patience| async move { daemon.control_flow(patience, request).await })?;
        if let (Some(to), Some(flow)) = (harness, &reply.flow) {
            FlowRow::of_api(flow)?.took_switch(to)?;
        }
        Ok(reply.flow)
    }

    pub fn set_flow_hold(
        &mut self,
        mut request: luned::api::SetFlowHoldRequest,
    ) -> Result<Option<FlowSummary>, String> {
        request.on = self.asked_on();
        let reply = self
            .ask(|daemon, patience| async move { daemon.set_flow_hold(patience, request).await })?;
        Ok(reply.flow)
    }

    pub fn move_flow(
        &mut self,
        mut request: luned::api::MoveFlowRequest,
    ) -> Result<Option<FlowSummary>, String> {
        request.on = self.asked_on();
        let reply =
            self.ask(|daemon, patience| async move { daemon.move_flow(patience, request).await })?;
        Ok(reply.flow)
    }

    pub fn start_orchestrator(
        &mut self,
        target: &Target,
    ) -> Result<StartOrchestratorResponse, String> {
        let request = StartOrchestratorRequest {
            on: self.asked_on(),
            target: Some(target.to_api()),
            harness: None,
            launch_options: None,
        };
        self.ask(
            |daemon, patience| async move { daemon.start_orchestrator(patience, request).await },
        )
    }

    pub fn list_flows(&mut self) -> Result<ListFlowsResponse, String> {
        let request = ListFlowsRequest {
            on: self.asked_on(),
        };
        self.ask(|daemon, patience| async move { daemon.list_flows(patience, request).await })
    }

    pub fn list_overnight_queue(
        &mut self,
    ) -> Result<luned::api::ListOvernightQueueResponse, String> {
        let request = luned::api::ListOvernightQueueRequest {
            on: self.asked_on(),
        };
        self.ask(
            |daemon, patience| async move { daemon.list_overnight_queue(patience, request).await },
        )
    }

    pub fn journal(
        &mut self,
        since: SystemTime,
        kinds: Vec<String>,
    ) -> Result<luned::api::JournalResponse, String> {
        let request = luned::api::JournalRequest {
            on: self.asked_on(),
            since: Some(since.into()),
            kinds,
        };
        self.ask(|daemon, patience| async move { daemon.journal(patience, request).await })
    }

    pub fn remove_overnight_queue(
        &mut self,
        issue: &GitHubIssuePage,
    ) -> Result<luned::api::RemoveOvernightQueueResponse, String> {
        self.remove_overnight_orders(std::slice::from_ref(issue))
    }

    pub fn remove_overnight_orders(
        &mut self,
        issues: &[GitHubIssuePage],
    ) -> Result<luned::api::RemoveOvernightQueueResponse, String> {
        assert!(
            !issues.is_empty(),
            "removing overnight orders requires at least one issue"
        );
        let request = luned::api::RemoveOvernightQueueRequest {
            on: self.asked_on(),
            issue_urls: issues.iter().map(|issue| issue.url().to_owned()).collect(),
        };
        self.ask(|daemon, patience| async move {
            daemon.remove_overnight_queue(patience, request).await
        })
    }

    pub fn prune_overnight_queue(
        &mut self,
    ) -> Result<luned::api::PruneOvernightQueueResponse, String> {
        let request = luned::api::PruneOvernightQueueRequest {
            on: self.asked_on(),
        };
        self.ask(
            |daemon, patience| async move { daemon.prune_overnight_queue(patience, request).await },
        )
    }

    fn answer_if_wanted<T, F>(
        &mut self,
        late: Duration,
        wanted: &Wanted,
        asking: impl FnOnce(Shared, Answer) -> F,
    ) -> Option<Result<T, String>>
    where
        F: Future<Output = Result<Held<Streaming<T>>, Unasked>>,
    {
        if !wanted.still() {
            return None;
        }
        let (patience, daemon, on) = (self.patience, self.daemon.clone(), self.on.destination());
        self.tasks
            .block_on(answer_wanted(on, late, wanted, asking(daemon, patience)))
    }

    fn answer_of<T, F>(
        &mut self,
        late: Duration,
        asking: impl FnOnce(Shared, Answer) -> F,
    ) -> Result<T, String>
    where
        F: Future<Output = Result<Held<Streaming<T>>, Unasked>>,
    {
        self.answer_or_code(late, asking)
            .map_err(AnswerError::into_string)
    }

    fn answer_or_code<T, F>(
        &mut self,
        late: Duration,
        asking: impl FnOnce(Shared, Answer) -> F,
    ) -> Result<T, AnswerError>
    where
        F: Future<Output = Result<Held<Streaming<T>>, Unasked>>,
    {
        let (on, patience, daemon) = (self.on.destination(), self.patience, self.daemon.clone());
        self.tasks.block_on(async move {
            let said = |status: &Status| AnswerError::Asked(said_by(on, status), status.code());
            let told = |why: &str| AnswerError::InDoubt(told_by(on, why));
            let mut answer = match asking(daemon, patience).await {
                Ok(answer) => answer,
                Err(Unasked::Unsent(unsent)) => {
                    return Err(AnswerError::Refused(unsent.to_string()));
                }
                Err(Unasked::Asked(status)) => return Err(said(&status)),
            };
            match timeout(late, answer.message()).await {
                Ok(Ok(Some(answer))) => Ok(answer),
                Ok(Ok(None)) => Err(told("luned's answer ended with nothing in it")),
                Ok(Err(status)) => Err(said(&status)),
                Err(_) => Err(told(&format!("luned said nothing for {}s", late.as_secs()))),
            }
        })
    }

    pub fn keep_image(&mut self, png: Png, slow: impl FnOnce()) -> Result<String, String> {
        let request = png.asked(self.asked_on());
        let (patience, daemon) = (self.patience, self.daemon.clone());
        let on = self.on.destination();
        let told = |why: &str| Err(told_by(on, why));
        let minutes = images::PATIENCE.as_secs() / 60;
        self.tasks.block_on(async move {
            let kept = async {
                let mut answer = match daemon.keep_image(patience, request).await {
                    Ok(answer) => answer,
                    Err(unasked) => return Err(unasked.said(on)),
                };
                let deadline = images::PATIENCE + patience.waits();
                match tokio::time::timeout(deadline, answer.message()).await {
                    Ok(Ok(Some(kept))) if kept.path.starts_with('/') => Ok(kept.path),
                    Ok(Ok(Some(kept))) => {
                        told(&format!("luned kept the image at \"{}\"", kept.path))
                    }
                    Ok(Ok(None)) => told("luned's answer ended with nothing in it"),
                    Ok(Err(status)) => Err(said_by(on, &status)),
                    Err(_) => told(&format!("the image had not gone after {minutes} minutes")),
                }
            };
            let mut kept = pin!(kept);
            if let Ok(done) = tokio::time::timeout(SLOW, &mut kept).await {
                return done;
            }
            slow();
            kept.await
        })
    }

    pub fn typed(&mut self, key: TerminalKey, text: &str) -> Result<(), String> {
        assert!(!text.trim().is_empty(), "something is typed");
        if text.len() > luned::ANSWER_BYTES_MAX {
            return Err(format!(
                "what was said is over the {} bytes lune types",
                luned::ANSWER_BYTES_MAX
            ));
        }
        let (on, daemon) = (self.asked_on(), self.daemon.clone());
        let told = self.on.destination();
        let id = key.id;
        self.tasks.block_on(async move {
            for _ in 0..TYPINGS_MAX {
                let terminal = Some(luned::api::TerminalKey::from(key));
                let request = WaitingRequest {
                    on: on.clone(),
                    terminal,
                };
                let waiting = daemon.waiting(daemon::ASKING, request).await;
                let waiting = waiting.map_err(|unasked| unasked.said(told))?;
                match waiting.asks {
                    Some(waiting_response::Asks::Words(())) => {}
                    Some(waiting_response::Asks::Menu(menu)) => {
                        let choices = menu.choices.join(", ");
                        return Err(format!(
                            "terminal {id} shows a menu ({choices}), so nothing was typed"
                        ));
                    }
                    Some(waiting_response::Asks::Unread(why)) => {
                        return Err(format!("terminal {id} was not typed into: {why}"));
                    }
                    None => return Err("luned said nothing of the screen".to_owned()),
                }
                let request = AnswerRequest {
                    on: on.clone(),
                    terminal: Some(luned::api::TerminalKey::from(key)),
                    shown: Some(waiting.shown),
                    answer: Some(answer_request::Answer::Text(text.to_owned())),
                };
                match daemon.answer(daemon::ASKING, request).await {
                    Ok(()) => return Ok(()),
                    Err(Unasked::Asked(status)) if status.code() == Code::Aborted => {
                        tokio::time::sleep(TYPING_PAUSE).await;
                    }
                    Err(unasked) => return Err(unasked.said(told)),
                }
            }
            Err(format!(
                "terminal {id}'s screen changed each of {TYPINGS_MAX} times lune went to type"
            ))
        })
    }

    fn asked_on(&self) -> Option<On> {
        let on = self.on.destination()?;
        Some(On {
            destination: on.to_string(),
        })
    }

    fn ask<T, F>(&mut self, asked: impl FnOnce(Shared, Answer) -> F) -> Result<T, String>
    where
        F: Future<Output = Result<T, Unasked>>,
    {
        let (patience, daemon, on) = (self.patience, self.daemon.clone(), self.on.destination());
        self.tasks
            .block_on(asked(daemon, patience))
            .map_err(|unasked| unasked.said(on))
    }

    fn ask_wanted<T, F>(
        &mut self,
        wanted: &Wanted,
        asked: impl FnOnce(Shared, Answer) -> F,
    ) -> Option<Result<T, String>>
    where
        F: Future<Output = Result<T, Unasked>>,
    {
        let (patience, daemon, on) = (self.patience, self.daemon.clone(), self.on.destination());
        let answered = self
            .tasks
            .block_on(while_wanted(wanted, asked(daemon, patience)))?;
        Some(answered.map_err(|unasked| unasked.said(on)))
    }

    fn ask_review<T, F>(
        &mut self,
        asked: impl FnOnce(Shared, Answer) -> F,
    ) -> Result<T, RemoteReviewError>
    where
        F: Future<Output = Result<T, Unasked>>,
    {
        let (patience, daemon, on) = (self.patience, self.daemon.clone(), self.on.destination());
        self.tasks
            .block_on(asked(daemon, patience))
            .map_err(|unasked| classify_review_unasked(on, &unasked))
    }
}

async fn while_wanted<T>(wanted: &Wanted, work: impl Future<Output = T>) -> Option<T> {
    if !wanted.still() {
        return None;
    }
    let mut given_up = pin!(wanted.given_up());
    let mut work = pin!(work);
    std::future::poll_fn(|cx| {
        if given_up.as_mut().poll(cx).is_ready() {
            return Poll::Ready(None);
        }
        work.as_mut().poll(cx).map(Some)
    })
    .await
}

async fn answer_wanted<T, S, F>(
    on: Option<&Destination>,
    late: Duration,
    wanted: &Wanted,
    asking: F,
) -> Option<Result<T, String>>
where
    S: Stream<Item = Result<T, Status>> + Unpin,
    F: Future<Output = Result<S, Unasked>>,
{
    if !wanted.still() {
        return None;
    }
    let mut given_up = pin!(wanted.given_up());
    let mut answer = {
        let mut ask = pin!(asking);
        let opened = std::future::poll_fn(|cx| {
            if given_up.as_mut().poll(cx).is_ready() {
                return Poll::Ready(None);
            }
            if let Poll::Ready(done) = ask.as_mut().poll(cx) {
                return Poll::Ready(Some(done));
            }
            Poll::Pending
        })
        .await?;
        match opened {
            Ok(answer) => answer,
            Err(unasked) => return Some(Err(unasked.said(on))),
        }
    };
    let deadline = tokio::time::Instant::now() + late;
    let mut until = pin!(tokio::time::sleep_until(deadline));
    let said = std::future::poll_fn(|cx| {
        if given_up.as_mut().poll(cx).is_ready() {
            return Poll::Ready(None);
        }
        if until.as_mut().poll(cx).is_ready() {
            let why = format!("luned said nothing for {}s", late.as_secs());
            return Poll::Ready(Some(Err(told_by(on, &why))));
        }
        if let Poll::Ready(message) = Pin::new(&mut answer).poll_next(cx) {
            return Poll::Ready(Some(match message {
                Some(Ok(message)) => Ok(message),
                None => Err(told_by(on, "luned's answer ended with nothing in it")),
                Some(Err(status)) => Err(said_by(on, &status)),
            }));
        }
        Poll::Pending
    })
    .await?;
    Some(said)
}

const STEPS_PER_TURN_MAX: usize = 65_536;

const _: () = assert!(STEPS_PER_TURN_MAX > 0);
const _: () = assert!(asks::TURN.as_secs().is_multiple_of(60));

async fn heard(
    on: Option<&Destination>,
    mut steps: impl Stream<Item = Result<AskResponse, Status>> + Unpin,
    deadline: Instant,
    wanted: &Wanted,
    hear: &dyn Fn(Step),
) -> Option<Result<(), String>> {
    heard_up_to(on, &mut steps, deadline, wanted, STEPS_PER_TURN_MAX, hear).await
}

async fn heard_up_to(
    on: Option<&Destination>,
    mut steps: impl Stream<Item = Result<AskResponse, Status>> + Unpin,
    deadline: Instant,
    wanted: &Wanted,
    steps_max: usize,
    hear: &dyn Fn(Step),
) -> Option<Result<(), String>> {
    enum Next {
        GivenUp,
        Late,
        Step(Option<Result<AskResponse, Status>>),
    }

    assert!(steps_max > 0, "a turn allows at least one step");
    if !wanted.still() {
        return None;
    }
    let minutes = asks::TURN.as_secs() / 60;
    let mut given_up = pin!(wanted.given_up());
    let mut until = pin!(tokio::time::sleep_until(tokio::time::Instant::from_std(
        deadline
    )));
    for steps_read in 0..=steps_max {
        if !wanted.still() {
            return None;
        }
        if Instant::now() >= deadline {
            let why = format!("the turn had not ended after {minutes} minutes");
            return Some(Err(told_by(on, &why)));
        }
        let next = std::future::poll_fn(|cx| {
            if given_up.as_mut().poll(cx).is_ready() {
                return Poll::Ready(Next::GivenUp);
            }
            if until.as_mut().poll(cx).is_ready() {
                return Poll::Ready(Next::Late);
            }
            if let Poll::Ready(step) = Pin::new(&mut steps).poll_next(cx) {
                return Poll::Ready(Next::Step(step));
            }
            Poll::Pending
        })
        .await;
        match next {
            Next::GivenUp => return None,
            Next::Late => {
                let why = format!("the turn had not ended after {minutes} minutes");
                return Some(Err(told_by(on, &why)));
            }
            Next::Step(Some(Ok(_))) if steps_read == steps_max => break,
            Next::Step(Some(Ok(step))) => match Step::of(step) {
                Ok(step) => step.into_iter().for_each(hear),
                Err(why) => return Some(Err(told_by(on, &why))),
            },
            Next::Step(Some(Err(status))) => return Some(Err(said_by(on, &status))),
            Next::Step(None) => return Some(Ok(())),
        }
    }
    let why = format!("the turn sent more than {steps_max} steps");
    Some(Err(told_by(on, &why)))
}

#[derive(Debug, PartialEq, Eq)]
struct UnreadEnds {
    notes: Vec<String>,
    count: usize,
}

impl UnreadEnds {
    fn summary(&self) -> Option<String> {
        let first = self.notes.first()?;
        Some(format!(
            "{} transcript ends were not read, as {first}",
            self.count
        ))
    }
}

fn ends_of(answer: TranscriptEndsResponse, reading: &Reading) -> (Ends, UnreadEnds) {
    let TranscriptEndsResponse {
        ends,
        typed_ends,
        unread,
    } = answer;
    let asked = reading.ids();
    let share = reading.share();
    let asked_for = |id: &str| {
        let id = session(id)?;
        if asked.contains(&id) {
            Ok(id)
        } else {
            Err(format!("{}: was not asked for", id.as_str()))
        }
    };
    let read = |id: &str, end: Result<TranscriptEnd, String>| {
        let end = end.map_err(|why| format!("{id}: {why}"))?;
        let id = asked_for(id)?;
        if end.lines().len() > share {
            return Err(format!(
                "{}: transcript end: {} bytes, of {share} asked for at the most",
                id.as_str(),
                end.lines().len()
            ));
        }
        Ok((id, end))
    };
    let said: Vec<Result<(SessionId, TranscriptEnd), String>> = if typed_ends.is_empty() {
        ends.into_iter()
            .map(|(id, lines)| read(&id, TailLines::new(lines).map(TranscriptEnd::Claude)))
            .collect()
    } else {
        typed_ends
            .into_iter()
            .map(|(id, end)| read(&id, TranscriptEnd::of_api(end)))
            .collect()
    };
    let (mut read, mut notes): (Ends, Vec<String>) = (HashMap::new(), Vec::new());
    for said in said {
        match said {
            Ok((id, end)) => {
                read.insert(id, Ok(end));
            }
            Err(why) => notes.push(why),
        }
    }
    for (id, why) in unread {
        match asked_for(&id) {
            Ok(id) if read.contains_key(&id) => {
                notes.push(format!("{}: it was sent both read and unread", id.as_str()));
            }
            Ok(id) => {
                read.insert(id, Err(one_line(&why, UNREAD_WHY_CHARS)));
            }
            Err(why) => notes.push(why),
        }
    }
    let count = notes.len();
    notes.sort();
    notes.truncate(UNREAD_MAX);
    assert!(
        read.len() <= IDS_MAX,
        "read transcript ends stop at the most"
    );
    assert!(
        read.values()
            .filter_map(|end| end.as_ref().ok())
            .map(|end| end.lines().len())
            .sum::<usize>()
            <= TAILS_BYTES,
        "read transcript ends fit within the tail share"
    );
    assert!(
        notes.len() <= UNREAD_MAX,
        "unread transcript notes stop at the most"
    );
    assert!(
        notes.len() <= count,
        "kept unread notes do not outnumber unread ends"
    );
    (read, UnreadEnds { notes, count })
}

fn session(id: &str) -> Result<SessionId, String> {
    SessionId::parse(id).ok_or_else(|| format!("\"{id}\" names no session"))
}

const UNREAD_MAX: usize = 8;

const UNREAD_WHY_CHARS: usize = 300;

fn repositories_of(answer: ListRepositoriesResponse) -> Found {
    let ListRepositoriesResponse {
        repositories: said,
        unread: mut unread_there,
        owned,
    } = answer;
    let sent = said.len();
    let repository = |said: luned::api::list_repositories_response::Repository| {
        projects::Dir::parse(&said.path)
            .and_then(Repository::at)
            .ok()
    };
    let read: Vec<Repository> = said.into_iter().filter_map(repository).collect();
    let mut unread = Vec::new();
    let left_out = sent - read.len();
    if left_out > 0 {
        unread.push(format!(
            "left out {left_out} clones no project can be named for"
        ));
    }
    if read.len() > REPOSITORIES_MAX {
        unread.push(format!(
            "listed the first {REPOSITORIES_MAX} of {} clones",
            read.len()
        ));
    }
    let repositories: Vec<Repository> = read.into_iter().take(REPOSITORIES_MAX).collect();
    let owned_sent = owned.len();
    let mut read = owned.iter().filter_map(|it| projects::Dir::parse(it).ok());
    let owned = read.next().map(|named| OwnedFolder::of(named, read.next()));
    let owned_read = owned.iter().flat_map(OwnedFolder::folders).count();
    let owned_left_out = owned_sent - owned_read;
    if owned_left_out > 0 {
        unread.push(format!(
            "left out {owned_left_out} of the folders lune keeps clones in"
        ));
    }
    unread_there.truncate(UNREAD_MAX);
    unread.extend(unread_there);
    assert!(
        repositories.len() <= REPOSITORIES_MAX,
        "another machine's clones stop at the most"
    );
    assert!(
        unread.len() <= UNREAD_MAX + 3,
        "another machine's notes stop at the most"
    );
    Found {
        repositories,
        owned,
        unread,
    }
}

fn skills_of(listed: ListSkillsResponse) -> (Vec<Skill>, Option<String>) {
    let mut seen = HashSet::with_capacity(listed.skills.len());
    let mut skills = Vec::with_capacity(listed.skills.len());
    let mut invalid = 0usize;
    let mut duplicates = 0usize;
    for skill in listed.skills {
        let Some(name) = Name::new(skill.name) else {
            invalid += 1;
            continue;
        };
        if !seen.insert(name.clone()) {
            duplicates += 1;
            continue;
        }
        let runs = if skill.only_you {
            Runs::OnlyForYou
        } else {
            Runs::ForAnyone
        };
        skills.push(Skill {
            name,
            description: clean_description(&skill.description),
            runs,
        });
    }
    let unread = match (invalid, duplicates) {
        (0, 0) => None,
        (n, 0) => Some(format!("left out {n} invalid skills from its list")),
        (0, n) => Some(format!("left out {n} duplicate skills from its list")),
        (inv, dup) => Some(format!(
            "left out {inv} invalid and {dup} duplicate skills from its list"
        )),
    };
    (skills, unread)
}

fn github_repositories_of(answer: ListGithubRepositoriesResponse) -> FoundGitHub {
    let ListGithubRepositoriesResponse {
        repositories: said,
        unread: unread_there,
    } = answer;
    let sent = said.len();
    let mut parsed = Vec::with_capacity(sent.min(GITHUB_REPOSITORIES_MAX));
    let mut valid = 0_usize;
    for entry in said {
        let Ok(repository) = NameWithOwner::parse(&entry.owner, &entry.name) else {
            continue;
        };
        let Ok(folder) = CloneFolder::parse(&entry.folder) else {
            continue;
        };
        valid += 1;
        parsed.push(GitHubRepository::new(
            repository,
            folder,
            &entry.description,
        ));
    }
    let (found, unique_total) = FoundGitHub::collect(parsed, Vec::new());
    let mut unread = Vec::new();
    let left_out = sent - valid;
    if left_out > 0 {
        unread.push(format!(
            "left out {left_out} GitHub repositories lune can't read"
        ));
    }
    if unique_total > GITHUB_REPOSITORIES_MAX {
        unread.push(format!(
            "listed the first {GITHUB_REPOSITORIES_MAX} of {unique_total} GitHub repositories"
        ));
    }
    unread.extend(
        unread_there
            .into_iter()
            .take(UNREAD_MAX)
            .map(|why| one_line(&why, UNREAD_WHY_CHARS)),
    );
    assert!(
        found.repositories().len() <= GITHUB_REPOSITORIES_MAX,
        "another machine's GitHub repositories stop at the most"
    );
    assert!(
        unread.len() <= UNREAD_MAX + 2,
        "another machine's GitHub notes stop at the most"
    );
    found.with_unread(unread)
}

fn control_flow_request(
    on: Option<On>,
    worktree: WorktreeId,
    control: FlowControl,
    harness: Option<FlowHarness>,
) -> ControlFlowRequest {
    assert!(
        harness.is_none() || matches!(control, FlowControl::Resume | FlowControl::RetryStep),
        "a harness switch goes with a resume or a retry"
    );
    ControlFlowRequest {
        on,
        worktree: worktree.get(),
        control: control.into(),
        harness: harness.map(|harness| harness.harness().to_api().into()),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::pin::Pin;

    use lune_waits::{Began, OUTLASTING};
    use luned::api::ask_response;
    use tokio_stream::StreamExt as _;

    use super::*;

    const DEADLINE: Duration = Duration::from_millis(50);

    type Steps = Pin<Box<dyn Stream<Item = Result<AskResponse, Status>>>>;

    fn ending(steps: Vec<Result<AskResponse, Status>>) -> Steps {
        Box::pin(tokio_stream::iter(steps))
    }

    fn stuck(steps: Vec<Result<AskResponse, Status>>) -> Steps {
        Box::pin(tokio_stream::iter(steps).chain(tokio_stream::pending()))
    }

    fn heard_of(
        steps: Steps,
        within: Duration,
        wanted: bool,
    ) -> (Vec<Step>, Option<Result<(), String>>) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let on: Destination = "nixos".parse().unwrap();
        let told = RefCell::new(Vec::new());
        let hear = |step: Step| told.borrow_mut().push(step);
        let deadline = Instant::now() + within;
        let (cancel, still) = luned::program::cancel();
        if !wanted {
            cancel.give_up();
        }
        let ended = runtime.block_on(heard(Some(&on), steps, deadline, &still, &hear));
        (told.into_inner(), ended)
    }

    #[test]
    fn a_turn_there_ends_as_its_stream_does_or_by_its_deadline() {
        let said = Step::Said("Looking.".to_owned());
        let well = heard_of(ending(vec![Ok(said.clone().answer())]), OUTLASTING, true);
        assert_eq!(well, (vec![said.clone()], Some(Ok(()))));
        let failed = Err(Status::failed_precondition("Not logged in"));
        let steps = ending(vec![Ok(said.clone().answer()), failed]);
        let not_well = heard_of(steps, OUTLASTING, true);
        let why = "nixos: Not logged in".to_owned();
        assert_eq!(not_well, (vec![said.clone()], Some(Err(why))));

        let started = Began::now();
        let late = heard_of(stuck(Vec::new()), DEADLINE, true);
        let why = "nixos: the turn had not ended after 10 minutes".to_owned();
        assert_eq!(late, (Vec::new(), Some(Err(why))));
        started
            .lasted()
            .at_least(DEADLINE, "a turn there is waited for to its deadline");

        let unnamed = AskResponse {
            step: Some(ask_response::Step::Session("../x".to_owned())),
            runner: None,
        };
        let steps = stuck(vec![Ok(unnamed), Ok(said.answer())]);
        let none = heard_of(steps, OUTLASTING, true);
        let why = "nixos: session: \"../x\" names no session".to_owned();
        assert_eq!(none, (Vec::new(), Some(Err(why))));

        let unwanted = heard_of(stuck(Vec::new()), OUTLASTING, false);
        assert_eq!(unwanted, (Vec::new(), None));
    }

    #[test]
    fn a_turn_flooding_steps_respects_its_deadline_and_step_bound() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let on: Destination = "nixos".parse().unwrap();
        let said = Step::Said("Looking.".to_owned());
        let always = Wanted::always();

        let flood_for_deadline = {
            let said = said.clone();
            Box::pin(tokio_stream::iter(std::iter::repeat_with(move || {
                Ok(said.clone().answer())
            })))
        };
        let seen = RefCell::new(Vec::new());
        let late = runtime.block_on(heard(
            Some(&on),
            flood_for_deadline,
            Instant::now(),
            &always,
            &|step| seen.borrow_mut().push(step),
        ));
        assert_eq!(seen.into_inner(), Vec::new());
        let why = "nixos: the turn had not ended after 10 minutes".to_owned();
        assert_eq!(late, Some(Err(why)));

        let flood_for_cap = {
            let said = said.clone();
            Box::pin(tokio_stream::iter(std::iter::repeat_with(move || {
                Ok(said.clone().answer())
            })))
        };
        let capped = runtime.block_on(heard(
            Some(&on),
            flood_for_cap,
            Instant::now() + lune_waits::OUTLASTING,
            &always,
            &|_| {},
        ));
        let why = format!("nixos: the turn sent more than {STEPS_PER_TURN_MAX} steps");
        assert_eq!(capped, Some(Err(why)));

        let exact = ending(vec![Ok(said.clone().answer()); 3]);
        let seen = RefCell::new(Vec::new());
        let accepted = runtime.block_on(heard_up_to(
            Some(&on),
            exact,
            Instant::now() + lune_waits::OUTLASTING,
            &always,
            3,
            &|step| seen.borrow_mut().push(step),
        ));
        assert_eq!(accepted, Some(Ok(())));
        assert_eq!(seen.into_inner().len(), 3);

        let over = ending(vec![Ok(said.answer()); 4]);
        let refused = runtime.block_on(heard_up_to(
            Some(&on),
            over,
            Instant::now() + lune_waits::OUTLASTING,
            &always,
            3,
            &|_| {},
        ));
        assert_eq!(
            refused,
            Some(Err("nixos: the turn sent more than 3 steps".to_owned()))
        );
    }

    #[test]
    fn cancellable_answer_delivers_messages_maps_errors_and_honors_deadlines() {
        type Replies = Pin<Box<dyn Stream<Item = Result<String, Status>>>>;

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let on: Destination = "nixos".parse().unwrap();
        let always = Wanted::always();

        let delivered = runtime.block_on(answer_wanted(
            Some(&on),
            lune_waits::OUTLASTING,
            &always,
            async {
                let stream: Replies = Box::pin(tokio_stream::iter([Ok("ready".to_owned())]));
                Ok(stream)
            },
        ));
        assert_eq!(delivered, Some(Ok("ready".to_owned())));

        let empty = runtime.block_on(answer_wanted(
            Some(&on),
            lune_waits::OUTLASTING,
            &always,
            async {
                let stream: Replies = Box::pin(tokio_stream::empty());
                Ok(stream)
            },
        ));
        assert_eq!(
            empty,
            Some(Err(
                "nixos: luned's answer ended with nothing in it".to_owned()
            ))
        );

        let failed = runtime.block_on(answer_wanted(
            Some(&on),
            lune_waits::OUTLASTING,
            &always,
            async {
                let stream: Replies = Box::pin(tokio_stream::iter([Err(
                    Status::failed_precondition("Not logged in"),
                )]));
                Ok(stream)
            },
        ));
        assert_eq!(failed, Some(Err("nixos: Not logged in".to_owned())));

        let open_failed = runtime.block_on(answer_wanted::<String, Replies, _>(
            Some(&on),
            lune_waits::OUTLASTING,
            &always,
            async { Err(Unasked::Asked(Status::unavailable("daemon gone"))) },
        ));
        assert_eq!(open_failed, Some(Err("nixos: daemon gone".to_owned())));

        let started = Began::now();
        let late = runtime.block_on(answer_wanted(Some(&on), DEADLINE, &always, async {
            let stream: Replies = Box::pin(tokio_stream::pending());
            Ok(stream)
        }));
        assert_eq!(
            late,
            Some(Err("nixos: luned said nothing for 0s".to_owned()))
        );
        started
            .lasted()
            .at_least(DEADLINE, "a cancellable answer waits until its deadline");

        let expired_over_ready = runtime.block_on(async {
            use std::task::Context;

            struct ReadyOnSecondPoll {
                polled: bool,
            }

            impl Stream for ReadyOnSecondPoll {
                type Item = Result<String, Status>;

                fn poll_next(
                    mut self: Pin<&mut Self>,
                    _cx: &mut Context<'_>,
                ) -> Poll<Option<Self::Item>> {
                    if !self.polled {
                        self.polled = true;
                        return Poll::Pending;
                    }
                    Poll::Ready(Some(Ok("late".to_owned())))
                }
            }

            answer_wanted(None, DEADLINE, &always, async {
                Ok(ReadyOnSecondPoll { polled: false })
            })
            .await
        });
        assert_eq!(
            expired_over_ready,
            Some(Err("luned said nothing for 0s".to_owned()))
        );
    }

    #[test]
    fn cancellable_answer_stops_before_open_during_open_and_during_read() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::task::Context;

        struct SignalPending {
            polled: Option<tokio::sync::oneshot::Sender<()>>,
        }

        impl Stream for SignalPending {
            type Item = Result<String, Status>;

            fn poll_next(
                mut self: Pin<&mut Self>,
                _cx: &mut Context<'_>,
            ) -> Poll<Option<Self::Item>> {
                if let Some(tx) = self.polled.take() {
                    let _ = tx.send(());
                }
                Poll::Pending
            }
        }

        type Replies = Pin<Box<dyn Stream<Item = Result<String, Status>>>>;

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let on: Destination = "nixos".parse().unwrap();

        let (cancel, wanted) = luned::program::cancel();
        cancel.give_up();
        let polled = Arc::new(AtomicBool::new(false));
        let seen = Arc::clone(&polled);
        let pre_cancelled = runtime.block_on(answer_wanted(
            Some(&on),
            lune_waits::OUTLASTING,
            &wanted,
            async move {
                seen.store(true, Ordering::SeqCst);
                let stream: Replies = Box::pin(tokio_stream::iter([Ok("unused".to_owned())]));
                Ok(stream)
            },
        ));
        assert_eq!(pre_cancelled, None);
        assert!(!polled.load(Ordering::SeqCst));

        let (cancel, wanted) = luned::program::cancel();
        let during_open = runtime.block_on(async {
            let (tx, rx) = tokio::sync::oneshot::channel();
            let ask = answer_wanted::<String, Replies, _>(
                Some(&on),
                lune_waits::OUTLASTING,
                &wanted,
                async move {
                    let _ = tx.send(());
                    std::future::pending().await
                },
            );
            let give_up = async move {
                let _ = rx.await;
                cancel.give_up();
            };
            let (result, ()) = tokio::join!(ask, give_up);
            result
        });
        assert_eq!(during_open, None);

        let (cancel, wanted) = luned::program::cancel();
        let during_read = runtime.block_on(async {
            let (tx, rx) = tokio::sync::oneshot::channel();
            let ask = answer_wanted(Some(&on), lune_waits::OUTLASTING, &wanted, async move {
                Ok(SignalPending { polled: Some(tx) })
            });
            let give_up = async move {
                let _ = rx.await;
                cancel.give_up();
            };
            let (result, ()) = tokio::join!(ask, give_up);
            result
        });
        assert_eq!(during_read, None);

        let (cancel, wanted) = luned::program::cancel();
        let cancel_beats_ready_and_deadline =
            runtime.block_on(answer_wanted(Some(&on), Duration::ZERO, &wanted, async {
                cancel.give_up();
                let stream: Replies = Box::pin(tokio_stream::iter([Ok("ready".to_owned())]));
                Ok(stream)
            }));
        assert_eq!(cancel_beats_ready_and_deadline, None);
    }

    #[test]
    fn work_given_up_is_never_begun_or_is_dropped_midway() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();

        let (cancel, wanted) = luned::program::cancel();
        cancel.give_up();
        let unbegun = runtime.block_on(while_wanted(&wanted, async {
            unreachable!("work given up before it begins is never polled")
        }));
        assert_eq!(unbegun, None::<()>);

        let (cancel, wanted) = luned::program::cancel();
        let (held, mut dropped) = tokio::sync::oneshot::channel::<()>();
        let midway = runtime.block_on(while_wanted(&wanted, async move {
            let _held = held;
            cancel.give_up();
            std::future::pending::<()>().await;
        }));
        assert_eq!(midway, None);
        assert_eq!(
            dropped.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Closed)
        );

        let done = runtime.block_on(while_wanted(&Wanted::always(), async { 7 }));
        assert_eq!(done, Some(7));
    }

    #[test]
    fn transcript_ends_this_lune_cannot_read_are_said_and_not_dropped_unsaid() {
        use luned::api::transcript_ends_response::TranscriptEnd as Typed;
        let claude = "0b7c5e1a-2f3d-4c6b-9a8e-1d2c3b4a5f60";
        let unknown = "5d4c3b2a-1f0e-4d9c-8b7a-6f5e4d3c2b1a";
        let codex = "01a223e1-1914-7891-893b-a1ce5b19251a";
        let unasked = "9e8d7c6b-5a4f-4e3d-2c1b-0a9f8e7d6c5b";
        let id = |id: &str| SessionId::parse(id).unwrap();
        let reading =
            Reading::new(vec![id(claude), id(unknown), id(codex)], TAILS_BYTES / 3).unwrap();
        let typed = |harness: luned::api::Harness| Typed {
            harness: harness.into(),
            lines: "l".to_owned(),
        };
        let typed_ends = HashMap::from([
            (claude.to_owned(), typed(luned::api::Harness::ClaudeCode)),
            (unknown.to_owned(), typed(luned::api::Harness::Unspecified)),
            (codex.to_owned(), typed(luned::api::Harness::Codex)),
            (unasked.to_owned(), typed(luned::api::Harness::ClaudeCode)),
            ("../x".to_owned(), typed(luned::api::Harness::ClaudeCode)),
            (
                claude.replace('0', "1"),
                Typed {
                    harness: 99,
                    lines: "l".to_owned(),
                },
            ),
        ]);
        let ends = HashMap::from([(claude.to_owned(), "l".to_owned())]);
        let why_unread = HashMap::from([
            (unknown.to_owned(), "x".repeat(UNREAD_WHY_CHARS * 2)),
            (claude.to_owned(), "it was not found".to_owned()),
            (unasked.to_owned(), "it was not found".to_owned()),
        ]);
        let (read, unread) = ends_of(
            TranscriptEndsResponse {
                ends,
                typed_ends,
                unread: why_unread,
            },
            &reading,
        );
        let one = TranscriptEnd::Claude(TailLines::new("l".to_owned()).unwrap());
        let one_codex = TranscriptEnd::Codex(TailLines::new("l".to_owned()).unwrap());
        assert_eq!(read.len(), 3);
        assert_eq!(read[&id(claude)], Ok(one.clone()));
        assert_eq!(read[&id(codex)], Ok(one_codex));
        let cut = read[&id(unknown)].as_ref().unwrap_err();
        assert_eq!(
            cut,
            &one_line(&"x".repeat(UNREAD_WHY_CHARS * 2), UNREAD_WHY_CHARS)
        );
        assert!(cut.chars().count() <= UNREAD_WHY_CHARS, "{cut}");
        let unread_said = vec![
            "\"../x\" names no session".to_owned(),
            format!("{claude}: it was sent both read and unread"),
            format!(
                "{}: harness 99 is one this lune does not know",
                claude.replace('0', "1")
            ),
            format!("{unknown}: it names no harness"),
            format!("{unasked}: was not asked for"),
            format!("{unasked}: was not asked for"),
        ];
        assert_eq!(unread.notes, unread_said);
        assert_eq!(unread.count, unread_said.len());

        let over_share = TAILS_BYTES / 3 + 1;
        let ends = [
            (claude.to_owned(), "l".to_owned()),
            ("x".to_owned(), "l".to_owned()),
            (unknown.to_owned(), "x".repeat(over_share)),
        ];
        let (ends, typed_ends) = (HashMap::from(ends), HashMap::new());
        let older = TranscriptEndsResponse {
            ends,
            typed_ends,
            unread: HashMap::new(),
        };
        let (read, unread) = ends_of(older, &reading);
        assert_eq!(read, HashMap::from([(id(claude), Ok(one.clone()))]));
        assert_eq!(
            unread.notes,
            vec![
                "\"x\" names no session".to_owned(),
                format!(
                    "{unknown}: transcript end: {over_share} bytes, of {} asked for at the most",
                    TAILS_BYTES / 3
                ),
            ]
        );
        assert_eq!(unread.count, 2);

        let over_tails = Reading::new(vec![id(claude), id(unknown)], TAILS_BYTES / 2).unwrap();
        let ends = HashMap::from([
            (claude.to_owned(), "l".to_owned()),
            (unknown.to_owned(), "x".repeat(TAILS_BYTES + 1)),
        ]);
        let (read, unread) = ends_of(
            TranscriptEndsResponse {
                ends,
                typed_ends: HashMap::new(),
                unread: HashMap::new(),
            },
            &over_tails,
        );
        assert_eq!(read, HashMap::from([(id(claude), Ok(one))]));
        assert_eq!(
            unread.notes,
            vec![format!(
                "{unknown}: transcript end: {} bytes, of {TAILS_BYTES} at the most",
                TAILS_BYTES + 1
            )]
        );
        assert_eq!(unread.count, 1);

        let many_bad: HashMap<String, String> = (0..UNREAD_MAX + 3)
            .map(|n| (format!("bad-{n}"), "l".to_owned()))
            .collect();
        let (read, unread) = ends_of(
            TranscriptEndsResponse {
                ends: many_bad,
                typed_ends: HashMap::new(),
                unread: HashMap::new(),
            },
            &reading,
        );
        assert!(read.is_empty());
        assert_eq!(unread.notes.len(), UNREAD_MAX);
        assert_eq!(unread.count, UNREAD_MAX + 3);
        assert_eq!(
            unread.summary(),
            Some(format!(
                "{} transcript ends were not read, as bad-0: was not asked for",
                UNREAD_MAX + 3
            ))
        );

        let (read, unread) = ends_of(
            TranscriptEndsResponse {
                ends: HashMap::from([(claude.to_owned(), "l".to_owned())]),
                typed_ends: HashMap::new(),
                unread: HashMap::new(),
            },
            &reading,
        );
        assert_eq!(read.len(), 1);
        assert_eq!(
            unread,
            UnreadEnds {
                notes: Vec::new(),
                count: 0
            }
        );
        assert_eq!(unread.summary(), None);
    }

    #[test]
    fn another_machine_s_repositories_are_those_a_project_can_be_named_for() {
        let dir = |path: &str| luned::api::list_repositories_response::Repository {
            path: path.to_owned(),
        };
        let long = format!(
            "/home/me/{}",
            "x".repeat(lune_domain::projects::NAME_CHARS_MAX + 1)
        );
        let answer = ListRepositoriesResponse {
            repositories: vec![
                dir("/home/me/api"),
                dir("home/me/relative"),
                dir("/home/me/../odd"),
                dir("/home/me/blog/"),
                dir(&long),
                dir("/home/me/-dash"),
            ],
            unread: vec!["zoxide is not on the PATH".to_owned()],
            owned: vec![
                "/home/me/lune".to_owned(),
                "lune".to_owned(),
                "/srv/lune".to_owned(),
            ],
        };
        let made = |path: &str| Repository::at(projects::Dir::parse(path).unwrap()).unwrap();
        let repositories = vec![made("/home/me/api"), made("/home/me/-dash")];
        assert_eq!(repositories[1].name().as_str(), "-dash");
        let folder = |at: &str| projects::Dir::parse(at).unwrap();
        let owned = Some(OwnedFolder::of(
            folder("/home/me/lune"),
            Some(folder("/srv/lune")),
        ));
        let unread = vec![
            "left out 4 clones no project can be named for".to_owned(),
            "left out 1 of the folders lune keeps clones in".to_owned(),
            "zoxide is not on the PATH".to_owned(),
        ];
        assert_eq!(
            repositories_of(answer),
            Found {
                repositories,
                owned,
                unread
            }
        );

        let many = (0..=REPOSITORIES_MAX).map(|at| dir(&format!("/w/c{at}")));
        let notes = (0..=UNREAD_MAX).map(|at| format!("note {at}"));
        let (repositories, unread) = (many.collect(), notes.collect());
        let owned = ["/w/lune", "/srv/lune", "/w/lune-too"]
            .map(str::to_owned)
            .to_vec();
        let answer = ListRepositoriesResponse {
            repositories,
            unread,
            owned,
        };
        let Found {
            repositories,
            owned,
            unread,
        } = repositories_of(answer);
        let folder = |at: &str| projects::Dir::parse(at).unwrap();
        assert_eq!(
            owned,
            Some(OwnedFolder::of(
                folder("/w/lune"),
                Some(folder("/srv/lune"))
            ))
        );
        assert_eq!(repositories.len(), REPOSITORIES_MAX);
        assert_eq!(
            unread.len(),
            2 + UNREAD_MAX,
            "the cuts are said, and the notes stop"
        );
        let cut = format!(
            "listed the first {REPOSITORIES_MAX} of {} clones",
            REPOSITORIES_MAX + 1
        );
        assert_eq!(unread[0], cut);
    }

    #[test]
    fn skills_from_luned_report_invalid_and_duplicate_names_and_clean_descriptions() {
        let raw = |name: &str, description: &str, only_you: bool| {
            luned::api::list_skills_response::Skill {
                name: name.to_owned(),
                description: description.to_owned(),
                only_you,
            }
        };
        let long_desc = format!(
            "a\nb\t{}",
            "x".repeat(luned::skills::DESCRIPTION_CHARS + 20)
        );
        let answer = ListSkillsResponse {
            skills: vec![
                raw("tigerstyle", &long_desc, true),
                raw("", "empty name", false),
                raw("bad name", "whitespace", false),
                raw("tigerstyle", "duplicate", false),
                raw("code-review", "clean", false),
            ],
        };
        let (skills, unread) = skills_of(answer);
        assert_eq!(skills.len(), 2);
        assert_eq!(skills[0].name.as_str(), "tigerstyle");
        assert_eq!(skills[0].runs, Runs::OnlyForYou);
        assert_eq!(
            skills[0].description.chars().count(),
            luned::skills::DESCRIPTION_CHARS
        );
        assert!(skills[0].description.starts_with("a b "));
        assert!(!skills[0].description.chars().any(char::is_control));
        assert_eq!(skills[1].name.as_str(), "code-review");
        assert_eq!(skills[1].description, "clean");
        assert_eq!(
            unread.as_deref(),
            Some("left out 2 invalid and 1 duplicate skills from its list")
        );
    }

    #[test]
    fn github_repositories_filter_invalid_entries_and_cap_counts() {
        let repo = |owner: &str, name: &str, folder: &str, description: &str| {
            luned::api::list_github_repositories_response::GithubRepository {
                owner: owner.to_owned(),
                name: name.to_owned(),
                folder: folder.to_owned(),
                description: description.to_owned(),
            }
        };
        let answer = ListGithubRepositoriesResponse {
            repositories: vec![
                repo("cashubtc", "cdk", "cdk", "Cashu Development Kit"),
                repo("CashuBTC", "CDK", "cdk", "duplicate case variant"),
                repo("-flag", "bad", "bad", ""),
                repo("bad/owner", "bad", "bad", ""),
                repo("cashubtc", "cdk", "../escape", ""),
                repo("alice", ".bare", ".bare", ""),
                repo("alice", ".git", ".git", ""),
                repo("lorenzolfm", "homelab", "homelab-lorenzolfm", "NixOS"),
            ],
            unread: vec![format!(
                "gh repo list work:\n{}\tSAML required",
                "x".repeat(UNREAD_WHY_CHARS * 2)
            )],
        };
        let (repositories, unread) = github_repositories_of(answer).into_parts();
        assert_eq!(
            repositories,
            [
                GitHubRepository::new(
                    NameWithOwner::parse("cashubtc", "cdk").unwrap(),
                    CloneFolder::parse("cdk").unwrap(),
                    "Cashu Development Kit",
                ),
                GitHubRepository::new(
                    NameWithOwner::parse("lorenzolfm", "homelab").unwrap(),
                    CloneFolder::parse("homelab-lorenzolfm").unwrap(),
                    "NixOS",
                ),
            ]
        );
        assert_eq!(unread.len(), 2);
        assert_eq!(unread[0], "left out 5 GitHub repositories lune can't read");
        assert!(unread[1].chars().count() <= UNREAD_WHY_CHARS);
        assert!(!unread[1].contains('\n'));

        let many = (0..=GITHUB_REPOSITORIES_MAX)
            .map(|i| repo("org", &format!("r{i}"), &format!("r{i}"), ""))
            .collect();
        let notes = (0..=UNREAD_MAX).map(|i| format!("note {i}")).collect();
        let (repositories, unread) = github_repositories_of(ListGithubRepositoriesResponse {
            repositories: many,
            unread: notes,
        })
        .into_parts();
        assert_eq!(repositories.len(), GITHUB_REPOSITORIES_MAX);
        assert_eq!(unread.len(), 1 + UNREAD_MAX);
        assert_eq!(
            unread[0],
            format!(
                "listed the first {GITHUB_REPOSITORIES_MAX} of {} GitHub repositories",
                GITHUB_REPOSITORIES_MAX + 1
            )
        );
    }

    #[test]
    fn control_flow_request_forwards_optional_harness() {
        let worktree = WorktreeId::of(7).unwrap();
        let switched = control_flow_request(
            None,
            worktree,
            FlowControl::RetryStep,
            Some(FlowHarness::Codex),
        );
        assert_eq!(switched.worktree, 7);
        assert_eq!(switched.control, i32::from(FlowControl::RetryStep));
        assert_eq!(
            switched.harness,
            Some(i32::from(luned::api::Harness::Codex))
        );

        let plain = control_flow_request(None, worktree, FlowControl::Resume, None);
        assert_eq!(plain.control, i32::from(FlowControl::Resume));
        assert_eq!(plain.harness, None);
    }
}

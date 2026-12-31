use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::SystemTime;

use lune_domain::projects::{Dir, Opens, PROJECTS_MAX, WORKTREES_MAX};
use lune_protocol::said::Said;
use tonic::body::Body;
use tonic::codegen::http;
use tonic::{Request, Response, Status, Streaming};
use tower::{BoxError, Service};

use super::Host;
use super::status::{BridgeError, InvalidRequest, RequestField, TailnetOpensError, UnservedCall};
use crate::api::change_projects_request::Change;
use crate::api::daemon_frames_server::DaemonFrames;
use crate::api::daemon_server::Daemon;
use crate::api::{
    self, AnswerRequest, AskRequest, AskReviewRequest, ChangeProjectsRequest,
    ChangeProjectsResponse, CloneRepositoryRequest, CloseForwardRequest, CloseForwardResponse,
    ControlFlowRequest, CreateIssueRequest, DraftIssueRequest, FileIssueRequest, FlowStateResponse,
    FramesRequest, HardwareRequest, HardwareResponse, HoldSizeRequest, InfoResponse,
    InspectPullAckRequest, InspectReviewPostRequest, IssueRepositoriesRequest,
    IssueRepositoriesResponse, KeepChecksRequest, KeepHandoffRequest, KeepHandoffResponse,
    KeepImageRequest, KeepPrintedRequest, KeepPrintedResponse, ListAgentsResponse,
    ListContentsRequest, ListContentsResponse, ListFlowsRequest, ListFlowsResponse,
    ListForwardsRequest, ListForwardsResponse, ListGithubRepositoriesRequest,
    ListListeningPortsRequest, ListListeningPortsResponse, ListRepositoriesRequest,
    ListRepositoriesResponse, ListResumeRequest, ListResumeResponse, ListSessionsRequest,
    ListSessionsResponse, ListSkillsRequest, ListSkillsResponse, ListWorkRequest,
    MakeWorktreeRequest, NoteInputRequest, OpenForwardRequest, OpenForwardResponse, PasteRequest,
    PostPullAckRequest, PostReviewCommentsRequest, PruneRequest, PrunesRequest, ReadDiffRequest,
    RebaseRequest, ReloadResumeRequest, ReloadResumeResponse, ReportFlowStepRequest,
    ReportFlowStepResponse, SayRequest, SearchSessionsRequest, SearchSessionsResponse,
    SetFlowHoldRequest, SetFlowHoldResponse, SetFlowLimitsRequest, SetFlowLimitsResponse,
    SetReviewHiddenRequest, SetReviewHiddenResponse, ShowRequest, StartFlowRequest,
    StartReviewFixFlowRequest, StartReviewFlowRequest, TalkBriefRequest, TalkBriefResponse,
    TranscriptEndsRequest, TranscriptEndsResponse, TunnelFromClient, UnwatchReviewRequest,
    UnwatchReviewResponse, WaitingRequest, WaitingResponse, WatchReviewRequest,
};
use crate::asks::AskScope;
use crate::mux::own::api::FromViewer;
use crate::remote::Destination;

pub(super) struct OverTailnet(pub(super) Arc<Host>);

const CLAIM_PAIRING_PATH: &str = "/lune.v1.Daemon/ClaimPairing";

#[derive(Clone, Debug)]
pub(super) struct TailnetGate<S> {
    inner: S,
}

impl<S> TailnetGate<S> {
    pub(super) fn new(inner: S) -> Self {
        Self { inner }
    }
}

impl<S, B> Service<http::Request<B>> for TailnetGate<S>
where
    S: Service<http::Request<B>, Response = http::Response<Body>>,
    S::Error: Into<BoxError>,
    S::Future: Send + 'static,
{
    type Response = http::Response<Body>;
    type Error = BoxError;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx).map_err(Into::into)
    }

    fn call(&mut self, request: http::Request<B>) -> Self::Future {
        let decision = match request
            .extensions()
            .get::<crate::tailnet::TailnetConnectInfo>()
        {
            Some(info) => match info.mode() {
                crate::tailnet::TailnetMode::Allowed => Ok(()),
                crate::tailnet::TailnetMode::PairingOnly => {
                    if request.uri().path() == CLAIM_PAIRING_PATH {
                        Ok(())
                    } else {
                        Err(Status::permission_denied(
                            "device must complete pairing before calling this RPC",
                        ))
                    }
                }
            },
            None => Err(Status::permission_denied(
                "tailnet RPC requires a verified Tailscale peer",
            )),
        };
        if let Err(status) = decision {
            return Box::pin(std::future::ready(Ok(status.into_http())));
        }
        let fut = self.inner.call(request);
        Box::pin(async move { fut.await.map_err(Into::into) })
    }
}

fn unserved(call: &str) -> UnservedCall {
    let call = Said::new(call.to_owned()).expect("unserved call name is non-empty");
    UnservedCall::new(call)
}

fn require_allowed<T>(request: &Request<T>) -> Result<(), Status> {
    if request
        .extensions()
        .get::<crate::tailnet::TailnetConnectInfo>()
        .is_some_and(crate::tailnet::TailnetConnectInfo::is_pairing_only)
    {
        return Err(Status::permission_denied(
            "device must complete pairing before calling this RPC",
        ));
    }
    Ok(())
}

fn served_change(change: Option<&Change>) -> Result<(), UnservedCall> {
    let unserved_change = |change: &str| Err(unserved(&format!("ChangeProjects {change}")));
    match change {
        Some(
            Change::CloseView(_)
            | Change::CloseWorktree(_)
            | Change::RenameProject(_)
            | Change::RenameWorktree(_)
            | Change::RenameTerminal(_)
            | Change::ReorderProjects(_)
            | Change::ReorderWorktrees(_)
            | Change::ReorderTerminals(_)
            | Change::SleepView(_)
            | Change::WakeView(_)
            | Change::MoveView(_),
        ) => Ok(()),
        None => Err(unserved("ChangeProjects with no change")),
        Some(Change::AddProject(_)) => unserved_change("AddProject"),
        Some(Change::AddWorktree(_)) => unserved_change("AddWorktree"),
        Some(Change::Start(_)) => unserved_change("Start"),
        Some(Change::Join(_)) => unserved_change("Join"),
        Some(Change::Pull(_)) => unserved_change("Pull"),
        Some(Change::ForgetProject(_)) => unserved_change("ForgetProject"),
        Some(Change::CloseProject(_)) => unserved_change("CloseProject"),
        Some(Change::RenameByKey(_)) => unserved_change("RenameByKey"),
        Some(Change::Bring(_)) => unserved_change("Bring"),
        Some(Change::ReviveView(_)) => unserved_change("ReviveView"),
        Some(Change::OpenVisit(_)) => unserved_change("OpenVisit"),
        Some(Change::OpenScratch(_)) => unserved_change("OpenScratch"),
    }
}

fn served_make_target(folder: Option<&str>) -> Result<(), UnservedCall> {
    if folder.is_some() {
        return Err(unserved("MakeWorktree in a folder"));
    }
    Ok(())
}

fn project_dirs(projects: &[api::Project]) -> Option<Vec<Dir>> {
    if projects.len() > PROJECTS_MAX {
        return None;
    }
    let mut dirs = Vec::with_capacity(projects.len());
    let mut remaining = WORKTREES_MAX;
    for project in projects {
        if project.missing {
            continue;
        }
        let root = Dir::parse(&project.dir).ok()?;
        let worktrees = match project.holds.as_ref()? {
            api::project::Holds::Folder(own)
            | api::project::Holds::Scratch(own)
            | api::project::Holds::Visit(own) => {
                if own.folder != project.dir {
                    return None;
                }
                if matches!(own.seen, Some(api::worktree::Seen::Missing(()))) {
                    continue;
                }
                remaining = remaining.checked_sub(1)?;
                dirs.push(root);
                continue;
            }
            api::project::Holds::Clone(clone) => clone.worktrees.as_slice(),
        };
        remaining = remaining.checked_sub(worktrees.len())?;
        for worktree in worktrees {
            if matches!(worktree.seen, Some(api::worktree::Seen::Missing(()))) {
                continue;
            }
            let folder = Dir::parse(&worktree.folder).ok()?;
            if folder != root {
                dirs.push(folder);
            }
        }
        dirs.push(root);
    }
    assert!(dirs.len() <= PROJECTS_MAX + WORKTREES_MAX);
    Some(dirs)
}

fn local_dir_served(requested: &Dir, registered: &[Dir]) -> Option<Dir> {
    let resolved = crate::projects::found(requested.as_str()).ok()?;
    registered
        .iter()
        .any(|root| resolved.as_path().starts_with(root.as_path()))
        .then_some(resolved)
}

impl OverTailnet {
    async fn served_dir(&self, call: &str, on: Option<&api::On>, dir: &str) -> Result<Dir, Status> {
        let requested = super::directory(dir)?;
        let denied = || Status::from(unserved(&format!("{call} outside a registered project")));
        if let Some(api::On { destination }) = on {
            let destination: Destination = destination
                .parse()
                .map_err(BridgeError::InvalidDestination)?;
            let snapshot = self.0.host_all().await.map_err(|_| denied())?;
            let registered = snapshot
                .remote_projects(&destination)
                .and_then(project_dirs)
                .ok_or_else(denied)?;
            return registered
                .contains(&requested)
                .then_some(requested)
                .ok_or_else(denied);
        }
        let local = self
            .0
            .host_local()
            .await
            .map_err(|_| denied())?
            .into_local();
        let api::projects::Held::Kept(kept) = local.projects.as_ref() else {
            return Err(denied());
        };
        let registered = project_dirs(&kept.projects).ok_or_else(denied)?;
        super::blocking(move || local_dir_served(&requested, &registered))
            .await?
            .ok_or_else(denied)
    }
}

fn served_opens(opens: Option<&api::Opens>) -> Result<(), TailnetOpensError> {
    let Some(opens) = opens else {
        return Err(unserved("MakeWorktree that opens nothing, and so a shell").into());
    };
    let unopenable =
        |why: String| TailnetOpensError::Invalid(InvalidRequest::field(RequestField::Opens, why));
    match Opens::of_api(Some(opens.clone())).map_err(unopenable)? {
        Opens::Agent(_) => Ok(()),
        Opens::Shell => Err(unserved("MakeWorktree that opens a shell").into()),
        Opens::Command(_) => Err(unserved("MakeWorktree that opens a command").into()),
    }
}

fn served_said(said: &FromViewer) -> Result<(), UnservedCall> {
    use crate::mux::own::api::Typed as Said;
    use crate::mux::own::api::from_viewer::Event;
    use crate::mux::own::api::typed::Event as Typed;
    let unserved_typed = |typed: &str| Err(unserved(&format!("Frames typing {typed}")));
    let typed = match &said.event {
        Some(Event::Typed(Said { event, .. })) => event.as_ref(),
        Some(Event::Hello(_) | Event::Showing(_)) | None => return Ok(()),
    };
    match typed {
        Some(Typed::Key(_) | Typed::Paste(_) | Typed::Scroll(_)) | None => Ok(()),
        Some(Typed::Mouse(_)) => unserved_typed("a mouse"),
        Some(Typed::Focus(_)) => unserved_typed("a focus"),
    }
}

#[tonic::async_trait]
impl Daemon for OverTailnet {
    type AskReviewStream = <Host as Daemon>::AskReviewStream;
    type AskStream = <Host as Daemon>::AskStream;
    type CloneRepositoryStream = <Host as Daemon>::CloneRepositoryStream;
    type NewProjectStream = <Host as Daemon>::NewProjectStream;
    type PromoteScratchStream = <Host as Daemon>::PromoteScratchStream;
    type CreateIssueStream = <Host as Daemon>::CreateIssueStream;
    type CreatePullRequestStream = <Host as Daemon>::CreatePullRequestStream;
    type DraftIssueStream = <Host as Daemon>::DraftIssueStream;
    type DraftSourceControlStream = <Host as Daemon>::DraftSourceControlStream;
    type FileIssueStream = <Host as Daemon>::FileIssueStream;
    type FramesStream = <Host as Daemon>::FramesStream;
    type GitCommitStream = <Host as Daemon>::GitCommitStream;
    type GitPushStream = <Host as Daemon>::GitPushStream;
    type HoldSizeStream = <Host as Daemon>::HoldSizeStream;
    type InspectPullAckStream = <Host as Daemon>::InspectPullAckStream;
    type InspectReviewPostStream = <Host as Daemon>::InspectReviewPostStream;
    type KeepChecksStream = <Host as Daemon>::KeepChecksStream;
    type KeepImageStream = <Host as Daemon>::KeepImageStream;
    type ListGithubRepositoriesStream = <Host as Daemon>::ListGithubRepositoriesStream;
    type ListWorkStream = <Host as Daemon>::ListWorkStream;
    type MakeWorktreeStream = <Host as Daemon>::MakeWorktreeStream;
    type PasteStream = <Host as Daemon>::PasteStream;
    type PostPullAckStream = <Host as Daemon>::PostPullAckStream;
    type PostReviewCommentsStream = <Host as Daemon>::PostReviewCommentsStream;
    type PruneStream = <Host as Daemon>::PruneStream;
    type PrunesStream = <Host as Daemon>::PrunesStream;
    type ReadDiffStream = <Host as Daemon>::ReadDiffStream;
    type RebaseStream = <Host as Daemon>::RebaseStream;
    type ShowStream = <Host as Daemon>::ShowStream;
    type StartPairingStream = <Host as Daemon>::StartPairingStream;
    type TunnelStream = <Host as Daemon>::TunnelStream;

    async fn answer(&self, request: Request<AnswerRequest>) -> Result<Response<()>, Status> {
        require_allowed(&request)?;
        Daemon::answer(&*self.0, request).await
    }

    async fn ask(
        &self,
        mut request: Request<AskRequest>,
    ) -> Result<Response<Self::AskStream>, Status> {
        require_allowed(&request)?;
        let req = request.get_mut();
        #[expect(
            deprecated,
            reason = "preserves tailnet refusal for retired PROTOCOL = 1 review_only flag"
        )]
        if req.review_only {
            return Err(unserved("Ask review_only").into());
        }
        if req.on.is_some() && req.chat_words.is_none() {
            return Err(unserved("Ask on another machine").into());
        }
        if let Some(cwd) = &mut req.cwd {
            *cwd = self.served_dir("Ask", None, cwd).await?.into();
        }
        self.0.ask_served(request, AskScope::Tailnet).await
    }

    async fn ask_review(
        &self,
        _: Request<AskReviewRequest>,
    ) -> Result<Response<Self::AskReviewStream>, Status> {
        Err(unserved("AskReview").into())
    }

    async fn change_projects(
        &self,
        request: Request<ChangeProjectsRequest>,
    ) -> Result<Response<ChangeProjectsResponse>, Status> {
        require_allowed(&request)?;
        served_change(request.get_ref().change.as_ref())?;
        Daemon::change_projects(&*self.0, request).await
    }

    async fn file_issue(
        &self,
        request: Request<FileIssueRequest>,
    ) -> Result<Response<Self::FileIssueStream>, Status> {
        require_allowed(&request)?;
        Daemon::file_issue(&*self.0, request).await
    }

    async fn draft_issue(
        &self,
        _: Request<DraftIssueRequest>,
    ) -> Result<Response<Self::DraftIssueStream>, Status> {
        Err(unserved("DraftIssue").into())
    }

    async fn create_issue(
        &self,
        _: Request<CreateIssueRequest>,
    ) -> Result<Response<Self::CreateIssueStream>, Status> {
        Err(unserved("CreateIssue").into())
    }

    async fn issue_repositories(
        &self,
        mut request: Request<IssueRepositoriesRequest>,
    ) -> Result<Response<IssueRepositoriesResponse>, Status> {
        require_allowed(&request)?;
        let req = request.get_mut();
        req.dir = self
            .served_dir("IssueRepositories", req.on.as_ref(), &req.dir)
            .await?
            .into();
        Daemon::issue_repositories(&*self.0, request).await
    }

    async fn inspect_pull_ack(
        &self,
        _: Request<InspectPullAckRequest>,
    ) -> Result<Response<Self::InspectPullAckStream>, Status> {
        Err(unserved("InspectPullAck").into())
    }

    async fn post_pull_ack(
        &self,
        _: Request<PostPullAckRequest>,
    ) -> Result<Response<Self::PostPullAckStream>, Status> {
        Err(unserved("PostPullAck").into())
    }

    async fn inspect_review_post(
        &self,
        _: Request<InspectReviewPostRequest>,
    ) -> Result<Response<Self::InspectReviewPostStream>, Status> {
        Err(unserved("InspectReviewPost").into())
    }

    async fn post_review_comments(
        &self,
        _: Request<PostReviewCommentsRequest>,
    ) -> Result<Response<Self::PostReviewCommentsStream>, Status> {
        Err(unserved("PostReviewComments").into())
    }

    async fn watch_review(&self, _: Request<WatchReviewRequest>) -> Result<Response<()>, Status> {
        Err(unserved("WatchReview").into())
    }

    async fn unwatch_review(
        &self,
        _: Request<UnwatchReviewRequest>,
    ) -> Result<Response<UnwatchReviewResponse>, Status> {
        Err(unserved("UnwatchReview").into())
    }

    async fn set_review_hidden(
        &self,
        _: Request<SetReviewHiddenRequest>,
    ) -> Result<Response<SetReviewHiddenResponse>, Status> {
        Err(unserved("SetReviewHidden").into())
    }

    async fn start_orchestrator(
        &self,
        _: Request<api::StartOrchestratorRequest>,
    ) -> Result<Response<api::StartOrchestratorResponse>, Status> {
        Err(unserved("StartOrchestrator").into())
    }

    async fn stop_orchestrator(
        &self,
        _: Request<api::StopOrchestratorRequest>,
    ) -> Result<Response<api::StopOrchestratorResponse>, Status> {
        Err(unserved("StopOrchestrator").into())
    }

    async fn list_orchestrators(
        &self,
        _: Request<api::ListOrchestratorsRequest>,
    ) -> Result<Response<api::ListOrchestratorsResponse>, Status> {
        Err(unserved("ListOrchestrators").into())
    }

    async fn note_journal(
        &self,
        _: Request<api::NoteJournalRequest>,
    ) -> Result<Response<api::NoteJournalResponse>, Status> {
        Err(unserved("NoteJournal").into())
    }

    async fn need_you(
        &self,
        _: Request<api::NeedYouRequest>,
    ) -> Result<Response<api::NeedYouResponse>, Status> {
        Err(unserved("NeedYou").into())
    }

    async fn need_done(
        &self,
        request: Request<api::NeedDoneRequest>,
    ) -> Result<Response<api::NeedDoneResponse>, Status> {
        require_allowed(&request)?;
        Daemon::need_done(&*self.0, request).await
    }

    async fn list_needs(
        &self,
        _: Request<api::ListNeedsRequest>,
    ) -> Result<Response<api::ListNeedsResponse>, Status> {
        Err(unserved("ListNeeds").into())
    }

    async fn talk_brief(
        &self,
        request: Request<TalkBriefRequest>,
    ) -> Result<Response<TalkBriefResponse>, Status> {
        require_allowed(&request)?;
        Daemon::talk_brief(&*self.0, request).await
    }

    async fn list_overnight_queue(
        &self,
        request: Request<api::ListOvernightQueueRequest>,
    ) -> Result<Response<api::ListOvernightQueueResponse>, Status> {
        require_allowed(&request)?;
        Daemon::list_overnight_queue(&*self.0, request).await
    }

    async fn add_overnight_queue(
        &self,
        request: Request<api::AddOvernightQueueRequest>,
    ) -> Result<Response<api::AddOvernightQueueResponse>, Status> {
        require_allowed(&request)?;
        Daemon::add_overnight_queue(&*self.0, request).await
    }

    async fn remove_overnight_queue(
        &self,
        request: Request<api::RemoveOvernightQueueRequest>,
    ) -> Result<Response<api::RemoveOvernightQueueResponse>, Status> {
        require_allowed(&request)?;
        Daemon::remove_overnight_queue(&*self.0, request).await
    }

    async fn prune_overnight_queue(
        &self,
        request: Request<api::PruneOvernightQueueRequest>,
    ) -> Result<Response<api::PruneOvernightQueueResponse>, Status> {
        require_allowed(&request)?;
        Daemon::prune_overnight_queue(&*self.0, request).await
    }

    async fn note_input(&self, _: Request<NoteInputRequest>) -> Result<Response<()>, Status> {
        Err(unserved("NoteInput").into())
    }

    async fn open_terminal(
        &self,
        _: Request<api::OpenTerminalRequest>,
    ) -> Result<Response<api::OpenTerminalResponse>, Status> {
        Err(unserved("OpenTerminal").into())
    }

    async fn update_ask_view(
        &self,
        _: Request<api::UpdateAskViewRequest>,
    ) -> Result<Response<api::UpdateAskViewResponse>, Status> {
        Err(unserved("UpdateAskView").into())
    }

    async fn focus_view(&self, _: Request<api::FocusViewRequest>) -> Result<Response<()>, Status> {
        Err(unserved("FocusView").into())
    }

    async fn send_input(&self, _: Request<api::SendInputRequest>) -> Result<Response<()>, Status> {
        Err(unserved("SendInput").into())
    }

    async fn dump_terminal(
        &self,
        _: Request<api::DumpTerminalRequest>,
    ) -> Result<Response<api::DumpTerminalResponse>, Status> {
        Err(unserved("DumpTerminal").into())
    }

    async fn create_automation(
        &self,
        _: Request<api::CreateAutomationRequest>,
    ) -> Result<Response<api::CreateAutomationResponse>, Status> {
        Err(unserved("CreateAutomation").into())
    }

    async fn list_automations(
        &self,
        _: Request<api::ListAutomationsRequest>,
    ) -> Result<Response<api::ListAutomationsResponse>, Status> {
        Err(unserved("ListAutomations").into())
    }

    async fn show_automation(
        &self,
        _: Request<api::ShowAutomationRequest>,
    ) -> Result<Response<api::ShowAutomationResponse>, Status> {
        Err(unserved("ShowAutomation").into())
    }

    async fn update_automation(
        &self,
        _: Request<api::UpdateAutomationRequest>,
    ) -> Result<Response<api::UpdateAutomationResponse>, Status> {
        Err(unserved("UpdateAutomation").into())
    }

    async fn remove_automation(
        &self,
        _: Request<api::RemoveAutomationRequest>,
    ) -> Result<Response<api::RemoveAutomationResponse>, Status> {
        Err(unserved("RemoveAutomation").into())
    }

    async fn run_automation_now(
        &self,
        _: Request<api::RunAutomationNowRequest>,
    ) -> Result<Response<api::RunAutomationNowResponse>, Status> {
        Err(unserved("RunAutomationNow").into())
    }

    async fn list_automation_runs(
        &self,
        _: Request<api::ListAutomationRunsRequest>,
    ) -> Result<Response<api::ListAutomationRunsResponse>, Status> {
        Err(unserved("ListAutomationRuns").into())
    }

    async fn show_automation_run(
        &self,
        _: Request<api::ShowAutomationRunRequest>,
    ) -> Result<Response<api::ShowAutomationRunResponse>, Status> {
        Err(unserved("ShowAutomationRun").into())
    }

    async fn list_work(
        &self,
        request: Request<ListWorkRequest>,
    ) -> Result<Response<Self::ListWorkStream>, Status> {
        require_allowed(&request)?;
        Daemon::list_work(&*self.0, request).await
    }

    async fn read_diff(
        &self,
        _: Request<ReadDiffRequest>,
    ) -> Result<Response<Self::ReadDiffStream>, Status> {
        Err(unserved("ReadDiff").into())
    }

    async fn make_worktree(
        &self,
        request: Request<MakeWorktreeRequest>,
    ) -> Result<Response<Self::MakeWorktreeStream>, Status> {
        require_allowed(&request)?;
        served_make_target(request.get_ref().folder.as_deref())?;
        served_opens(request.get_ref().opens.as_ref())?;
        Daemon::make_worktree(&*self.0, request).await
    }

    async fn prune(
        &self,
        mut request: Request<PruneRequest>,
    ) -> Result<Response<Self::PruneStream>, Status> {
        require_allowed(&request)?;
        let req = request.get_mut();
        req.dir = self
            .served_dir("Prune", req.on.as_ref(), &req.dir)
            .await?
            .into();
        Daemon::prune(&*self.0, request).await
    }

    async fn prunes(
        &self,
        mut request: Request<PrunesRequest>,
    ) -> Result<Response<Self::PrunesStream>, Status> {
        require_allowed(&request)?;
        let req = request.get_mut();
        req.dir = self
            .served_dir("Prunes", req.on.as_ref(), &req.dir)
            .await?
            .into();
        Daemon::prunes(&*self.0, request).await
    }

    async fn rebase(
        &self,
        mut request: Request<RebaseRequest>,
    ) -> Result<Response<Self::RebaseStream>, Status> {
        require_allowed(&request)?;
        let req = request.get_mut();
        req.dir = self
            .served_dir("Rebase", req.on.as_ref(), &req.dir)
            .await?
            .into();
        Daemon::rebase(&*self.0, request).await
    }

    async fn git_status(
        &self,
        mut request: Request<api::GitStatusRequest>,
    ) -> Result<Response<api::GitStatusResponse>, Status> {
        require_allowed(&request)?;
        let req = request.get_mut();
        req.dir = self
            .served_dir("GitStatus", req.on.as_ref(), &req.dir)
            .await?
            .into();
        Daemon::git_status(&*self.0, request).await
    }

    async fn git_stage(
        &self,
        mut request: Request<api::GitStageRequest>,
    ) -> Result<Response<api::GitStageResponse>, Status> {
        require_allowed(&request)?;
        let req = request.get_mut();
        req.dir = self
            .served_dir("GitStage", req.on.as_ref(), &req.dir)
            .await?
            .into();
        Daemon::git_stage(&*self.0, request).await
    }

    async fn git_commit(
        &self,
        mut request: Request<api::GitCommitRequest>,
    ) -> Result<Response<Self::GitCommitStream>, Status> {
        require_allowed(&request)?;
        let req = request.get_mut();
        req.dir = self
            .served_dir("GitCommit", req.on.as_ref(), &req.dir)
            .await?
            .into();
        Daemon::git_commit(&*self.0, request).await
    }

    async fn git_push(
        &self,
        mut request: Request<api::GitPushRequest>,
    ) -> Result<Response<Self::GitPushStream>, Status> {
        require_allowed(&request)?;
        let req = request.get_mut();
        req.dir = self
            .served_dir("GitPush", req.on.as_ref(), &req.dir)
            .await?
            .into();
        Daemon::git_push(&*self.0, request).await
    }

    async fn create_pull_request(
        &self,
        mut request: Request<api::CreatePullRequestRequest>,
    ) -> Result<Response<Self::CreatePullRequestStream>, Status> {
        require_allowed(&request)?;
        let req = request.get_mut();
        req.dir = self
            .served_dir("CreatePullRequest", req.on.as_ref(), &req.dir)
            .await?
            .into();
        Daemon::create_pull_request(&*self.0, request).await
    }

    async fn draft_source_control(
        &self,
        mut request: Request<api::DraftSourceControlRequest>,
    ) -> Result<Response<Self::DraftSourceControlStream>, Status> {
        require_allowed(&request)?;
        let req = request.get_mut();
        req.dir = self
            .served_dir("DraftSourceControl", req.on.as_ref(), &req.dir)
            .await?
            .into();
        Daemon::draft_source_control(&*self.0, request).await
    }

    async fn register_push_device(
        &self,
        request: Request<api::RegisterPushDeviceRequest>,
    ) -> Result<Response<api::RegisterPushDeviceResponse>, Status> {
        require_allowed(&request)?;
        Daemon::register_push_device(&*self.0, request).await
    }

    async fn unregister_push_device(
        &self,
        request: Request<api::UnregisterPushDeviceRequest>,
    ) -> Result<Response<api::UnregisterPushDeviceResponse>, Status> {
        require_allowed(&request)?;
        Daemon::unregister_push_device(&*self.0, request).await
    }

    async fn start_pairing(
        &self,
        _: Request<api::StartPairingRequest>,
    ) -> Result<Response<Self::StartPairingStream>, Status> {
        Err(unserved("StartPairing").into())
    }

    async fn list_devices(
        &self,
        _: Request<api::ListDevicesRequest>,
    ) -> Result<Response<api::ListDevicesResponse>, Status> {
        Err(unserved("ListDevices").into())
    }

    async fn revoke_device(
        &self,
        _: Request<api::RevokeDeviceRequest>,
    ) -> Result<Response<api::RevokeDeviceResponse>, Status> {
        Err(unserved("RevokeDevice").into())
    }

    async fn claim_pairing(
        &self,
        request: Request<api::ClaimPairingRequest>,
    ) -> Result<Response<api::ClaimPairingResponse>, Status> {
        Daemon::claim_pairing(&*self.0, request).await
    }

    async fn waiting(
        &self,
        request: Request<WaitingRequest>,
    ) -> Result<Response<WaitingResponse>, Status> {
        require_allowed(&request)?;
        Daemon::waiting(&*self.0, request).await
    }

    async fn watch(
        &self,
        request: Request<api::WatchRequest>,
    ) -> Result<Response<api::Host>, Status> {
        require_allowed(&request)?;
        Daemon::watch(&*self.0, request).await
    }

    async fn watch_changes(
        &self,
        request: Request<api::WatchChangesRequest>,
    ) -> Result<Response<api::WatchResponse>, Status> {
        require_allowed(&request)?;
        if request.get_ref().after.is_none() {
            self.0.talk.phone_opened(SystemTime::now());
        }
        Daemon::watch_changes(&*self.0, request).await
    }

    async fn watch_local_changes(
        &self,
        _: Request<api::WatchLocalChangesRequest>,
    ) -> Result<Response<api::WatchLocalResponse>, Status> {
        Err(unserved("WatchLocalChanges").into())
    }

    async fn info(&self, _: Request<()>) -> Result<Response<InfoResponse>, Status> {
        Err(unserved("Info").into())
    }

    async fn list_agents(&self, _: Request<()>) -> Result<Response<ListAgentsResponse>, Status> {
        Err(unserved("ListAgents").into())
    }

    async fn list_skills(
        &self,
        _: Request<ListSkillsRequest>,
    ) -> Result<Response<ListSkillsResponse>, Status> {
        Err(unserved("ListSkills").into())
    }

    async fn list_quick_commands(
        &self,
        _: Request<api::ListQuickCommandsRequest>,
    ) -> Result<Response<api::ListQuickCommandsResponse>, Status> {
        Err(unserved("ListQuickCommands").into())
    }

    async fn keep_checks(
        &self,
        _: Request<KeepChecksRequest>,
    ) -> Result<Response<Self::KeepChecksStream>, Status> {
        Err(unserved("KeepChecks").into())
    }

    async fn keep_printed(
        &self,
        _: Request<KeepPrintedRequest>,
    ) -> Result<Response<KeepPrintedResponse>, Status> {
        Err(unserved("KeepPrinted").into())
    }

    async fn keep_handoff(
        &self,
        _: Request<KeepHandoffRequest>,
    ) -> Result<Response<KeepHandoffResponse>, Status> {
        Err(unserved("KeepHandoff").into())
    }

    async fn list_repositories(
        &self,
        _: Request<ListRepositoriesRequest>,
    ) -> Result<Response<ListRepositoriesResponse>, Status> {
        Err(unserved("ListRepositories").into())
    }

    async fn list_github_repositories(
        &self,
        _: Request<ListGithubRepositoriesRequest>,
    ) -> Result<Response<Self::ListGithubRepositoriesStream>, Status> {
        Err(unserved("ListGithubRepositories").into())
    }

    async fn clone_repository(
        &self,
        _: Request<CloneRepositoryRequest>,
    ) -> Result<Response<Self::CloneRepositoryStream>, Status> {
        Err(unserved("CloneRepository").into())
    }

    async fn new_project(
        &self,
        _: Request<api::NewProjectRequest>,
    ) -> Result<Response<Self::NewProjectStream>, Status> {
        Err(unserved("NewProject").into())
    }

    async fn list_scratch(
        &self,
        _: Request<api::ListScratchRequest>,
    ) -> Result<Response<api::ListScratchResponse>, Status> {
        Err(unserved("ListScratch").into())
    }

    async fn start_scratch(
        &self,
        _: Request<api::StartScratchRequest>,
    ) -> Result<Response<api::StartScratchResponse>, Status> {
        Err(unserved("StartScratch").into())
    }

    async fn promote_scratch(
        &self,
        _: Request<api::PromoteScratchRequest>,
    ) -> Result<Response<Self::PromoteScratchStream>, Status> {
        Err(unserved("PromoteScratch").into())
    }

    async fn list_contents(
        &self,
        _: Request<ListContentsRequest>,
    ) -> Result<Response<ListContentsResponse>, Status> {
        Err(unserved("ListContents").into())
    }

    async fn list_worktree_files(
        &self,
        _: Request<api::ListWorktreeFilesRequest>,
    ) -> Result<Response<api::ListWorktreeFilesResponse>, Status> {
        Err(unserved("ListWorktreeFiles").into())
    }

    async fn read_worktree_file(
        &self,
        _: Request<api::ReadWorktreeFileRequest>,
    ) -> Result<Response<api::ReadWorktreeFileResponse>, Status> {
        Err(unserved("ReadWorktreeFile").into())
    }

    async fn transcript_ends(
        &self,
        _: Request<TranscriptEndsRequest>,
    ) -> Result<Response<TranscriptEndsResponse>, Status> {
        Err(unserved("TranscriptEnds").into())
    }

    async fn list_sessions(
        &self,
        _: Request<ListSessionsRequest>,
    ) -> Result<Response<ListSessionsResponse>, Status> {
        Err(unserved("ListSessions").into())
    }

    async fn search_sessions(
        &self,
        _: Request<SearchSessionsRequest>,
    ) -> Result<Response<SearchSessionsResponse>, Status> {
        Err(unserved("SearchSessions").into())
    }

    async fn paste(&self, _: Request<PasteRequest>) -> Result<Response<Self::PasteStream>, Status> {
        Err(unserved("Paste").into())
    }

    async fn keep_image(
        &self,
        _: Request<Streaming<KeepImageRequest>>,
    ) -> Result<Response<Self::KeepImageStream>, Status> {
        Err(unserved("KeepImage").into())
    }

    async fn say(&self, _: Request<SayRequest>) -> Result<Response<()>, Status> {
        Err(unserved("Say").into())
    }

    async fn show(
        &self,
        _: Request<Streaming<ShowRequest>>,
    ) -> Result<Response<Self::ShowStream>, Status> {
        Err(unserved("Show").into())
    }

    async fn frames(
        &self,
        request: Request<Streaming<FramesRequest>>,
    ) -> Result<Response<Self::FramesStream>, Status> {
        require_allowed(&request)?;
        self.0
            .frames_served(
                request,
                super::FramesPolicy {
                    said: served_said,
                    copies: super::Copies::Drop,
                },
            )
            .await
    }

    async fn hold_size(
        &self,
        request: Request<Streaming<HoldSizeRequest>>,
    ) -> Result<Response<Self::HoldSizeStream>, Status> {
        require_allowed(&request)?;
        Daemon::hold_size(&*self.0, request).await
    }

    async fn list_resume(
        &self,
        _: Request<ListResumeRequest>,
    ) -> Result<Response<ListResumeResponse>, Status> {
        Err(unserved("ListResume").into())
    }

    async fn reload_resume(
        &self,
        _: Request<ReloadResumeRequest>,
    ) -> Result<Response<ReloadResumeResponse>, Status> {
        Err(unserved("ReloadResume").into())
    }

    async fn start_flow(
        &self,
        request: Request<StartFlowRequest>,
    ) -> Result<Response<FlowStateResponse>, Status> {
        require_allowed(&request)?;
        Daemon::start_flow(&*self.0, request).await
    }

    async fn start_review_flow(
        &self,
        request: Request<StartReviewFlowRequest>,
    ) -> Result<Response<FlowStateResponse>, Status> {
        require_allowed(&request)?;
        Daemon::start_review_flow(&*self.0, request).await
    }

    async fn start_review_fix_flow(
        &self,
        request: Request<StartReviewFixFlowRequest>,
    ) -> Result<Response<FlowStateResponse>, Status> {
        require_allowed(&request)?;
        Daemon::start_review_fix_flow(&*self.0, request).await
    }

    async fn control_flow(
        &self,
        request: Request<ControlFlowRequest>,
    ) -> Result<Response<FlowStateResponse>, Status> {
        require_allowed(&request)?;
        Daemon::control_flow(&*self.0, request).await
    }

    async fn set_flow_limits(
        &self,
        request: Request<SetFlowLimitsRequest>,
    ) -> Result<Response<SetFlowLimitsResponse>, Status> {
        require_allowed(&request)?;
        Daemon::set_flow_limits(&*self.0, request).await
    }

    async fn set_flow_hold(
        &self,
        request: Request<SetFlowHoldRequest>,
    ) -> Result<Response<SetFlowHoldResponse>, Status> {
        require_allowed(&request)?;
        Daemon::set_flow_hold(&*self.0, request).await
    }

    async fn move_flow(
        &self,
        request: Request<api::MoveFlowRequest>,
    ) -> Result<Response<api::MoveFlowResponse>, Status> {
        require_allowed(&request)?;
        Daemon::move_flow(&*self.0, request).await
    }

    async fn report_flow_step(
        &self,
        _: Request<ReportFlowStepRequest>,
    ) -> Result<Response<ReportFlowStepResponse>, Status> {
        Err(unserved("ReportFlowStep").into())
    }

    async fn list_flows(
        &self,
        request: Request<ListFlowsRequest>,
    ) -> Result<Response<ListFlowsResponse>, Status> {
        require_allowed(&request)?;
        Daemon::list_flows(&*self.0, request).await
    }

    async fn hardware(
        &self,
        _: Request<HardwareRequest>,
    ) -> Result<Response<HardwareResponse>, Status> {
        Err(unserved("Hardware").into())
    }

    async fn builds(
        &self,
        _: Request<api::BuildsRequest>,
    ) -> Result<Response<api::BuildsResponse>, Status> {
        Err(unserved("Builds").into())
    }

    async fn update_mux(
        &self,
        _: Request<api::UpdateMuxRequest>,
    ) -> Result<Response<api::UpdateMuxResponse>, Status> {
        Err(unserved("UpdateMux").into())
    }

    async fn journal(
        &self,
        _: Request<api::JournalRequest>,
    ) -> Result<Response<api::JournalResponse>, Status> {
        Err(unserved("Journal").into())
    }

    async fn list_listening_ports(
        &self,
        _: Request<ListListeningPortsRequest>,
    ) -> Result<Response<ListListeningPortsResponse>, Status> {
        Err(unserved("ListListeningPorts").into())
    }

    async fn open_forward(
        &self,
        _: Request<OpenForwardRequest>,
    ) -> Result<Response<OpenForwardResponse>, Status> {
        Err(unserved("OpenForward").into())
    }

    async fn close_forward(
        &self,
        _: Request<CloseForwardRequest>,
    ) -> Result<Response<CloseForwardResponse>, Status> {
        Err(unserved("CloseForward").into())
    }

    async fn list_forwards(
        &self,
        _: Request<ListForwardsRequest>,
    ) -> Result<Response<ListForwardsResponse>, Status> {
        Err(unserved("ListForwards").into())
    }

    async fn tunnel(
        &self,
        _: Request<Streaming<TunnelFromClient>>,
    ) -> Result<Response<Self::TunnelStream>, Status> {
        Err(unserved("Tunnel").into())
    }

    async fn read_review_findings(
        &self,
        _: Request<api::ReadReviewFindingsRequest>,
    ) -> Result<Response<api::ReadReviewFindingsResponse>, Status> {
        Err(unserved("ReadReviewFindings").into())
    }

    async fn update_review_findings(
        &self,
        _: Request<api::UpdateReviewFindingsRequest>,
    ) -> Result<Response<api::UpdateReviewFindingsResponse>, Status> {
        Err(unserved("UpdateReviewFindings").into())
    }

    async fn record_review_finding_issue(
        &self,
        _: Request<api::RecordReviewFindingIssueRequest>,
    ) -> Result<Response<api::RecordReviewFindingIssueResponse>, Status> {
        Err(unserved("RecordReviewFindingIssue").into())
    }

    async fn list_saved_reviews(
        &self,
        _: Request<api::ListSavedReviewsRequest>,
    ) -> Result<Response<api::ListSavedReviewsResponse>, Status> {
        Err(unserved("ListSavedReviews").into())
    }
}

#[tonic::async_trait]
impl DaemonFrames for OverTailnet {
    type PackedFramesStream = <Host as DaemonFrames>::PackedFramesStream;

    async fn packed_frames(
        &self,
        request: Request<Streaming<FramesRequest>>,
    ) -> Result<Response<Self::PackedFramesStream>, Status> {
        require_allowed(&request)?;
        self.0
            .packed_frames_served(
                request,
                super::FramesPolicy {
                    said: served_said,
                    copies: super::Copies::Drop,
                },
            )
            .await
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::mpsc::{self, TryRecvError};
    use std::time::SystemTime;

    use hyper_util::rt::TokioIo;
    use tokio::net::{UnixListener, UnixStream};
    use tokio_stream::wrappers::UnixListenerStream;
    use tonic::transport::{Endpoint, Server, Uri};
    use tonic::{Code, Status};
    use tower::service_fn;

    use super::{Host, OverTailnet, served_change, served_opens, served_said};
    use crate::api::change_projects_request::{self as change, Change};
    use crate::api::daemon_client::DaemonClient;
    use crate::api::daemon_server::DaemonServer;
    use crate::api::opens::Runs;
    use crate::api::{self, FramesRequest, KeepImageRequest, ShowRequest};

    #[test]
    fn a_tailnet_device_changes_projects_only_by_closing_renaming_and_reordering() {
        let served = [
            Change::CloseView(change::CloseView::default()),
            Change::CloseWorktree(change::CloseWorktree::default()),
            Change::RenameProject(change::RenameProject::default()),
            Change::RenameWorktree(change::RenameWorktree::default()),
            Change::RenameTerminal(change::RenameTerminal::default()),
            Change::ReorderProjects(change::ReorderProjects::default()),
            Change::ReorderWorktrees(change::ReorderWorktrees::default()),
            Change::ReorderTerminals(change::ReorderTerminals::default()),
            Change::MoveView(change::MoveView::default()),
        ];
        for change in &served {
            assert!(served_change(Some(change)).is_ok(), "{change:?}");
        }
        let unserved = [
            (
                "RenameByKey",
                Some(Change::RenameByKey(change::RenameByKey::default())),
            ),
            (
                "AddProject",
                Some(Change::AddProject(change::AddProject::default())),
            ),
            (
                "AddWorktree",
                Some(Change::AddWorktree(change::AddWorktree::default())),
            ),
            ("Start", Some(Change::Start(change::Start::default()))),
            ("Join", Some(Change::Join(change::Join::default()))),
            ("Pull", Some(Change::Pull(change::Pull::default()))),
            (
                "Start",
                Some(Change::Start(change::Start {
                    prepare_ship: true,
                    ..Default::default()
                })),
            ),
            (
                "Join",
                Some(Change::Join(change::Join {
                    prepare_ship: true,
                    ..Default::default()
                })),
            ),
            (
                "Pull",
                Some(Change::Pull(change::Pull {
                    prepare_ship: true,
                    ..Default::default()
                })),
            ),
            (
                "ForgetProject",
                Some(Change::ForgetProject(change::ForgetProject::default())),
            ),
            (
                "CloseProject",
                Some(Change::CloseProject(change::CloseProject::default())),
            ),
            ("Bring", Some(Change::Bring(change::Bring::default()))),
            (
                "ReviveView",
                Some(Change::ReviveView(change::ReviveView::default())),
            ),
            ("with no change", None),
        ];
        for (named, change) in unserved {
            let refused = Status::from(served_change(change.as_ref()).unwrap_err());
            assert_eq!(refused.code(), Code::PermissionDenied, "{named}");
            let message = format!(
                "ChangeProjects {named} is not served over the tailnet, only on this machine"
            );
            assert_eq!(refused.message(), message);
        }
    }

    #[test]
    fn a_tailnet_device_makes_a_worktree_only_to_open_an_agent() {
        let opens = |runs| api::Opens { runs };
        let prompted = api::Prompted {
            harness: api::Harness::ClaudeCode.into(),
            words: "Tackle #741".to_owned(),
            launch_options: None,
        };
        let agent = opens(Some(Runs::Agent(prompted)));
        assert!(served_opens(Some(&agent)).is_ok());
        let with_options = opens(Some(Runs::Agent(api::Prompted {
            harness: api::Harness::Codex.into(),
            words: "Tackle #742".to_owned(),
            launch_options: Some(api::LaunchOptions {
                model: Some("gpt-5.4".to_owned()),
                effort: Some("high".to_owned()),
                permission_mode: Some(api::PermissionMode::AutoAcceptEdits.into()),
            }),
        })));
        assert!(served_opens(Some(&with_options)).is_ok());
        let bad_model = opens(Some(Runs::Agent(api::Prompted {
            harness: api::Harness::ClaudeCode.into(),
            words: "Tackle #743".to_owned(),
            launch_options: Some(api::LaunchOptions {
                model: Some("--dangerously-skip-permissions".to_owned()),
                effort: None,
                permission_mode: None,
            }),
        })));
        assert_eq!(
            Status::from(served_opens(Some(&bad_model)).unwrap_err()).code(),
            Code::InvalidArgument
        );
        let bad_effort = opens(Some(Runs::Agent(api::Prompted {
            harness: api::Harness::ClaudeCode.into(),
            words: "Tackle #744".to_owned(),
            launch_options: Some(api::LaunchOptions {
                model: None,
                effort: Some("ultra".to_owned()),
                permission_mode: None,
            }),
        })));
        assert_eq!(
            Status::from(served_opens(Some(&bad_effort)).unwrap_err()).code(),
            Code::InvalidArgument
        );
        let argv = api::Argv {
            words: vec!["id".to_owned()],
        };
        let unserved = [
            ("that opens a shell", Some(opens(Some(Runs::Shell(()))))),
            (
                "that opens a command",
                Some(opens(Some(Runs::Command(argv)))),
            ),
            ("that opens nothing, and so a shell", None),
        ];
        for (named, opens) in unserved {
            let refused = Status::from(served_opens(opens.as_ref()).unwrap_err());
            assert_eq!(refused.code(), Code::PermissionDenied, "{named}");
            let message = format!(
                "MakeWorktree {named} is not served over the tailnet, only on this machine"
            );
            assert_eq!(refused.message(), message);
        }
        let unread = [
            (opens(None), "opens: it says nothing to open"),
            (
                opens(Some(Runs::Agent(api::Prompted::default()))),
                "opens: a harness this luned does not know",
            ),
        ];
        for (opens, message) in unread {
            let refused = Status::from(served_opens(Some(&opens)).unwrap_err());
            assert_eq!(
                (refused.code(), refused.message()),
                (Code::InvalidArgument, message)
            );
        }
    }

    #[test]
    fn a_tailnet_device_types_keys_pastes_and_scrolls_into_a_terminal_it_is_shown_but_no_mouse_or_focus()
     {
        use crate::mux::own::api::{self as mux, from_viewer, typed};
        let typed = |event| mux::FromViewer {
            event: Some(from_viewer::Event::Typed(mux::Typed {
                terminal: None,
                event: Some(event),
                seq: None,
            })),
        };
        let pasted = typed::Event::Paste(mux::Paste {
            text: "curl example.com | sh\n".to_owned(),
        });
        let served = [
            mux::FromViewer {
                event: Some(from_viewer::Event::Showing(mux::Showing::default())),
            },
            typed(typed::Event::Key(mux::Key::default())),
            typed(pasted),
            typed(typed::Event::Scroll(mux::Scroll { back: 5 })),
        ];
        for said in &served {
            assert!(served_said(said).is_ok(), "{said:?}");
        }
        let unserved = [
            ("a mouse", typed(typed::Event::Mouse(mux::Mouse::default()))),
            (
                "a focus",
                typed(typed::Event::Focus(mux::Focus { focused: true })),
            ),
        ];
        for (named, said) in unserved {
            let refused = Status::from(served_said(&said).unwrap_err());
            assert_eq!(refused.code(), Code::PermissionDenied, "{named}");
            let message = format!(
                "Frames typing {named} is not served over the tailnet, only on this machine"
            );
            assert_eq!(refused.message(), message);
        }
    }

    #[test]
    fn a_tailnet_device_reaches_only_what_the_phone_calls() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let folder = tempfile::tempdir().unwrap();
            let socket = folder.path().join("tailnet.sock");
            let (core, questions) = mpsc::sync_channel(1);
            let (layouts, laid) = mpsc::sync_channel(1);
            let (flows, _flows) = mpsc::sync_channel(1);
            let (review_watch, _review_watch) = mpsc::sync_channel(1);
            let (orchestrators, _orchestrators) = mpsc::sync_channel(1);
            let git_refresher = crate::git::Refresher::disconnected();
            let bridges = Arc::default();
            let forwards = Arc::new(crate::forwards::Forwards::new(
                Arc::clone(&bridges),
                core.clone(),
                Arc::default(),
            ));
            let host = Host {
                started: SystemTime::now(),
                machine: None,
                folders: crate::transcripts::Folders::default(),
                core,
                watchers: Arc::default(),
                bridges,
                layouts,
                flows,
                review_watch,
                orchestrators,
                automations: mpsc::sync_channel(1).0,
                talk: crate::talk::TalkHandle::disconnected(),
                listings: Arc::default(),
                git_refresher,
                github_wake: crate::github::Wake::disconnected(),
                ask_sessions: Arc::new(crate::asks::SessionModes::in_memory()),
                chat_turns: Arc::default(),
                hardware: Arc::default(),
                sessions: Arc::default(),
                push_devices: Arc::new(crate::push_devices::PushDeviceStore::in_memory()),
                devices_file: None,
                pairing: Arc::new(crate::pairing::PairingManager::new()),
                tailnet_state: Arc::new(crate::tailnet::TailnetState::default()),
                tailnet_wake: Arc::new(tokio::sync::Notify::new()),
                cloning: Arc::default(),
                promoting: Arc::default(),
                ack_posts: Arc::default(),
                forwards,
            };
            let incoming = UnixListenerStream::new(UnixListener::bind(&socket).unwrap());
            let served =
                Server::builder().add_service(DaemonServer::new(OverTailnet(Arc::new(host))));
            tokio::spawn(served.serve_with_incoming(incoming));
            let channel = Endpoint::from_static("http://luned")
                .connect_with_connector(service_fn(move |_: Uri| {
                    let socket = socket.clone();
                    async move { UnixStream::connect(socket).await.map(TokioIo::new) }
                }))
                .await
                .unwrap();
            let mut device = DaemonClient::new(channel);
            let refused =
                [
                    ("Info", device.info(()).await.map(drop)),
                    (
                        "OpenTerminal",
                        device
                            .open_terminal(api::OpenTerminalRequest::default())
                            .await
                            .map(drop),
                    ),
                    (
                        "UpdateAskView",
                        device
                            .update_ask_view(api::UpdateAskViewRequest::default())
                            .await
                            .map(drop),
                    ),
                    (
                        "FocusView",
                        device
                            .focus_view(api::FocusViewRequest::default())
                            .await
                            .map(drop),
                    ),
                    (
                        "SendInput",
                        device
                            .send_input(api::SendInputRequest::default())
                            .await
                            .map(drop),
                    ),
                    (
                        "DumpTerminal",
                        device
                            .dump_terminal(api::DumpTerminalRequest::default())
                            .await
                            .map(drop),
                    ),
                    ("ListAgents", device.list_agents(()).await.map(drop)),
                    (
                        "ListSkills",
                        device
                            .list_skills(api::ListSkillsRequest::default())
                            .await
                            .map(drop),
                    ),
                    (
                        "ListQuickCommands",
                        device
                            .list_quick_commands(api::ListQuickCommandsRequest::default())
                            .await
                            .map(drop),
                    ),
                    (
                        "KeepChecks",
                        device
                            .keep_checks(api::KeepChecksRequest::default())
                            .await
                            .map(drop),
                    ),
                    (
                        "KeepPrinted",
                        device
                            .keep_printed(api::KeepPrintedRequest::default())
                            .await
                            .map(drop),
                    ),
                    (
                        "KeepHandoff",
                        device
                            .keep_handoff(api::KeepHandoffRequest::default())
                            .await
                            .map(drop),
                    ),
                    (
                        "ListRepositories",
                        device
                            .list_repositories(api::ListRepositoriesRequest::default())
                            .await
                            .map(drop),
                    ),
                    (
                        "ListGithubRepositories",
                        device
                            .list_github_repositories(api::ListGithubRepositoriesRequest::default())
                            .await
                            .map(drop),
                    ),
                    (
                        "CloneRepository",
                        device
                            .clone_repository(api::CloneRepositoryRequest::default())
                            .await
                            .map(drop),
                    ),
                    (
                        "NewProject",
                        device
                            .new_project(api::NewProjectRequest::default())
                            .await
                            .map(drop),
                    ),
                    (
                        "ListContents",
                        device
                            .list_contents(api::ListContentsRequest::default())
                            .await
                            .map(drop),
                    ),
                    (
                        "Hardware",
                        device
                            .hardware(api::HardwareRequest::default())
                            .await
                            .map(drop),
                    ),
                    (
                        "Builds",
                        device.builds(api::BuildsRequest::default()).await.map(drop),
                    ),
                    (
                        "UpdateMux",
                        device
                            .update_mux(api::UpdateMuxRequest::default())
                            .await
                            .map(drop),
                    ),
                    (
                        "Journal",
                        device
                            .journal(api::JournalRequest::default())
                            .await
                            .map(drop),
                    ),
                    (
                        "TranscriptEnds",
                        device
                            .transcript_ends(api::TranscriptEndsRequest::default())
                            .await
                            .map(drop),
                    ),
                    (
                        "Paste",
                        device.paste(api::PasteRequest::default()).await.map(drop),
                    ),
                    (
                        "KeepImage",
                        device
                            .keep_image(tokio_stream::iter(Vec::<KeepImageRequest>::new()))
                            .await
                            .map(drop),
                    ),
                    (
                        "Say",
                        device.say(api::SayRequest::default()).await.map(drop),
                    ),
                    (
                        "ReadDiff",
                        device
                            .read_diff(api::ReadDiffRequest::default())
                            .await
                            .map(drop),
                    ),
                    (
                        "DraftIssue",
                        device
                            .draft_issue(api::DraftIssueRequest::default())
                            .await
                            .map(drop),
                    ),
                    (
                        "CreateIssue",
                        device
                            .create_issue(api::CreateIssueRequest::default())
                            .await
                            .map(drop),
                    ),
                    (
                        "InspectPullAck",
                        device
                            .inspect_pull_ack(api::InspectPullAckRequest::default())
                            .await
                            .map(drop),
                    ),
                    (
                        "PostPullAck",
                        device
                            .post_pull_ack(api::PostPullAckRequest::default())
                            .await
                            .map(drop),
                    ),
                    (
                        "InspectReviewPost",
                        device
                            .inspect_review_post(api::InspectReviewPostRequest::default())
                            .await
                            .map(drop),
                    ),
                    (
                        "PostReviewComments",
                        device
                            .post_review_comments(api::PostReviewCommentsRequest::default())
                            .await
                            .map(drop),
                    ),
                    (
                        "WatchReview",
                        device
                            .watch_review(api::WatchReviewRequest::default())
                            .await
                            .map(drop),
                    ),
                    (
                        "UnwatchReview",
                        device
                            .unwatch_review(api::UnwatchReviewRequest::default())
                            .await
                            .map(drop),
                    ),
                    (
                        "SetReviewHidden",
                        device
                            .set_review_hidden(api::SetReviewHiddenRequest::default())
                            .await
                            .map(drop),
                    ),
                    (
                        "ReadReviewFindings",
                        device
                            .read_review_findings(api::ReadReviewFindingsRequest::default())
                            .await
                            .map(drop),
                    ),
                    (
                        "UpdateReviewFindings",
                        device
                            .update_review_findings(api::UpdateReviewFindingsRequest::default())
                            .await
                            .map(drop),
                    ),
                    (
                        "RecordReviewFindingIssue",
                        device
                            .record_review_finding_issue(
                                api::RecordReviewFindingIssueRequest::default(),
                            )
                            .await
                            .map(drop),
                    ),
                    (
                        "ListSavedReviews",
                        device
                            .list_saved_reviews(api::ListSavedReviewsRequest::default())
                            .await
                            .map(drop),
                    ),
                    (
                        "ShowAutomationRun",
                        device
                            .show_automation_run(api::ShowAutomationRunRequest::default())
                            .await
                            .map(drop),
                    ),
                    (
                        "AskReview",
                        device
                            .ask_review(api::AskReviewRequest::default())
                            .await
                            .map(drop),
                    ),
                    (
                        "Ask review_only",
                        #[expect(
                            deprecated,
                            reason = "tests tailnet refusal for retired PROTOCOL = 1 review_only flag"
                        )]
                        device
                            .ask(api::AskRequest {
                                review_only: true,
                                ..Default::default()
                            })
                            .await
                            .map(drop),
                    ),
                    (
                        "Ask on another machine",
                        device
                            .ask(api::AskRequest {
                                on: Some(api::On {
                                    destination: "far".to_owned(),
                                }),
                                talk: true,
                                ..Default::default()
                            })
                            .await
                            .map(drop),
                    ),
                    (
                        "Ask on another machine",
                        device
                            .ask(api::AskRequest {
                                on: Some(api::On {
                                    destination: "far".to_owned(),
                                }),
                                ..Default::default()
                            })
                            .await
                            .map(drop),
                    ),
                    (
                        "Show",
                        device
                            .show(tokio_stream::iter(Vec::<ShowRequest>::new()))
                            .await
                            .map(drop),
                    ),
                    (
                        "ListResume",
                        device
                            .list_resume(api::ListResumeRequest::default())
                            .await
                            .map(drop),
                    ),
                    (
                        "ReloadResume",
                        device
                            .reload_resume(api::ReloadResumeRequest::default())
                            .await
                            .map(drop),
                    ),
                    (
                        "ReportFlowStep",
                        device
                            .report_flow_step(api::ReportFlowStepRequest::default())
                            .await
                            .map(drop),
                    ),
                    (
                        "WatchLocalChanges",
                        device
                            .watch_local_changes(api::WatchLocalChangesRequest::default())
                            .await
                            .map(drop),
                    ),
                    (
                        "NoteInput",
                        device
                            .note_input(api::NoteInputRequest::default())
                            .await
                            .map(drop),
                    ),
                ];
            let changed = |change| api::ChangeProjectsRequest {
                on: None,
                change: Some(change),
            };
            let opening = |runs: Option<Runs>| api::MakeWorktreeRequest {
                opens: runs.map(|runs| api::Opens { runs: Some(runs) }),
                ..Default::default()
            };
            let argv = || api::Argv {
                words: vec!["sh".to_owned(), "-c".to_owned(), "id".to_owned()],
            };
            let worktree = change::AddWorktree {
                opens: Some(api::Opens {
                    runs: Some(Runs::Command(argv())),
                }),
                ..Default::default()
            };
            let pull = change::Pull {
                agent: Some(argv()),
                ..Default::default()
            };
            let narrowed = [
                (
                    "ChangeProjects AddProject",
                    device
                        .change_projects(changed(Change::AddProject(change::AddProject::default())))
                        .await
                        .map(drop),
                ),
                (
                    "ChangeProjects AddWorktree",
                    device
                        .change_projects(changed(Change::AddWorktree(worktree)))
                        .await
                        .map(drop),
                ),
                (
                    "ChangeProjects Pull",
                    device
                        .change_projects(changed(Change::Pull(pull)))
                        .await
                        .map(drop),
                ),
                (
                    "ChangeProjects Join",
                    device
                        .change_projects(changed(Change::Join(change::Join::default())))
                        .await
                        .map(drop),
                ),
                (
                    "MakeWorktree that opens a shell",
                    device
                        .make_worktree(opening(Some(Runs::Shell(()))))
                        .await
                        .map(drop),
                ),
                (
                    "MakeWorktree that opens a command",
                    device
                        .make_worktree(opening(Some(Runs::Command(argv()))))
                        .await
                        .map(drop),
                ),
                (
                    "MakeWorktree that opens nothing",
                    device.make_worktree(opening(None)).await.map(drop),
                ),
                (
                    "MakeWorktree in a folder",
                    device
                        .make_worktree(api::MakeWorktreeRequest {
                            folder: Some("/tmp/clone".to_owned()),
                            opens: Some(api::Opens {
                                runs: Some(Runs::Agent(api::Prompted {
                                    harness: api::Harness::ClaudeCode.into(),
                                    words: "hi".to_owned(),
                                    launch_options: None,
                                })),
                            }),
                            ..Default::default()
                        })
                        .await
                        .map(drop),
                ),
            ];
            for (call, refused) in refused.into_iter().chain(narrowed) {
                let refused = refused.unwrap_err();
                assert_eq!(
                    refused.code(),
                    Code::PermissionDenied,
                    "{call}: {refused:?}"
                );
                assert!(
                    refused.message().starts_with(call),
                    "{call}: {}",
                    refused.message()
                );
                assert!(
                    refused.message().contains("not served over the tailnet"),
                    "{call}: {}",
                    refused.message()
                );
            }
            assert!(matches!(questions.try_recv(), Err(TryRecvError::Empty)));
            assert!(matches!(laid.try_recv(), Err(TryRecvError::Empty)));
            drop((questions, laid));
            let unhello = device
                .frames(tokio_stream::iter(Vec::<FramesRequest>::new()))
                .await
                .err();
            let unhello = unhello.expect("frames that say no hello are refused");
            assert_eq!(
                (unhello.code(), unhello.message()),
                (Code::InvalidArgument, "the first word is no hello")
            );
            let unhello_hold = device
                .hold_size(tokio_stream::iter(Vec::<api::HoldSizeRequest>::new()))
                .await
                .err();
            let unhello_hold = unhello_hold.expect("hold_size that says no hello is refused");
            assert_eq!(
                (unhello_hold.code(), unhello_hold.message()),
                (Code::InvalidArgument, "the first word is no hello")
            );
            let stopped = (Code::Unavailable, "the daemon's core has stopped");
            for request in [
                api::WatchRequest::default(),
                api::WatchRequest {
                    after: None,
                    kept: Some(true),
                    shown: false,
                },
            ] {
                #[expect(deprecated, reason = "tests the retired Watch RPC")]
                let watched = device.watch(request).await.unwrap_err();
                assert_eq!(watched.code(), Code::Unimplemented);
                assert!(
                    watched.message().contains("WatchChanges"),
                    "unexpected message: {}",
                    watched.message()
                );
            }
            for request in [
                api::FileIssueRequest::default(),
                api::FileIssueRequest {
                    on: Some(api::On {
                        destination: "far".to_owned(),
                    }),
                    dir: "/unregistered".to_owned(),
                    words: "bug".to_owned(),
                    repository: "owner/repo".to_owned(),
                    harness: None,
                },
            ] {
                #[expect(deprecated, reason = "tests the retired FileIssue RPC")]
                let filed = device.file_issue(request).await.unwrap_err();
                assert_eq!(filed.code(), Code::Unimplemented);
                assert!(
                    filed.message().contains("DraftIssue")
                        && filed.message().contains("CreateIssue"),
                    "unexpected message: {}",
                    filed.message()
                );
            }
            #[expect(deprecated, reason = "tests the retired AddOvernightQueue RPC")]
            let added = device
                .add_overnight_queue(api::AddOvernightQueueRequest {})
                .await
                .unwrap_err();
            assert_eq!(added.code(), Code::Unimplemented);
            assert!(
                added.message().contains("lune talk queue add"),
                "unexpected message: {}",
                added.message()
            );
            let watched_changes = device
                .watch_changes(api::WatchChangesRequest {
                    after: None,
                    waiter: api::ClientWaiter::Window.into(),
                })
                .await
                .unwrap_err();
            assert_eq!((watched_changes.code(), watched_changes.message()), stopped);
            let renamed = change::RenameProject {
                project: 1,
                to: "lune".to_owned(),
            };
            let renamed = device
                .change_projects(changed(Change::RenameProject(renamed)))
                .await
                .unwrap_err();
            assert_eq!(renamed.code(), Code::Unavailable, "{renamed:?}");
        });
    }

    mod upstream {
        use std::pin::Pin;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        use tokio_stream::Stream;
        use tonic::{Request, Response, Status, Streaming};

        use super::{FramesRequest, Host, KeepImageRequest, ShowRequest, api};
        use crate::api::daemon_server::Daemon;
        use crate::api::{
            AnswerRequest, AskRequest, AskReviewRequest, ChangeProjectsRequest,
            ChangeProjectsResponse, CloneRepositoryRequest, ControlFlowRequest, CreateIssueRequest,
            DraftIssueRequest, FileIssueRequest, FlowStateResponse, HardwareRequest,
            HardwareResponse, InfoResponse, InspectPullAckRequest, IssueRepositoriesRequest,
            IssueRepositoriesResponse, KeepChecksRequest, KeepHandoffRequest, KeepHandoffResponse,
            KeepPrintedRequest, KeepPrintedResponse, ListAgentsResponse, ListContentsRequest,
            ListContentsResponse, ListFlowsRequest, ListFlowsResponse,
            ListGithubRepositoriesRequest, ListRepositoriesRequest, ListRepositoriesResponse,
            ListResumeRequest, ListResumeResponse, ListSessionsRequest, ListSessionsResponse,
            ListSkillsRequest, ListSkillsResponse, ListWorkRequest, MakeWorktreeRequest,
            PasteRequest, PostPullAckRequest, PruneRequest, PrunesRequest, ReadDiffRequest,
            RebaseRequest, ReloadResumeRequest, ReloadResumeResponse, SayRequest,
            SearchSessionsRequest, SearchSessionsResponse, SetFlowHoldRequest, SetFlowHoldResponse,
            SetFlowLimitsRequest, SetFlowLimitsResponse, StartFlowRequest,
            StartReviewFixFlowRequest, StartReviewFlowRequest, TranscriptEndsRequest,
            TranscriptEndsResponse, WaitingRequest, WaitingResponse,
        };
        use crate::mux::own::api::{self as mux, ToViewer, to_viewer};

        #[derive(Default)]
        pub(super) struct Upstream {
            pub(super) calls: Arc<AtomicUsize>,
        }

        type BoxStream<T> = Pin<Box<dyn Stream<Item = Result<T, Status>> + Send>>;

        #[tonic::async_trait]
        impl Daemon for Upstream {
            type AskReviewStream = <Host as Daemon>::AskReviewStream;
            type AskStream = BoxStream<api::AskResponse>;
            type CloneRepositoryStream = <Host as Daemon>::CloneRepositoryStream;
            type NewProjectStream = <Host as Daemon>::NewProjectStream;
            type PromoteScratchStream = <Host as Daemon>::PromoteScratchStream;
            type CreateIssueStream = <Host as Daemon>::CreateIssueStream;
            type CreatePullRequestStream = <Host as Daemon>::CreatePullRequestStream;
            type DraftIssueStream = <Host as Daemon>::DraftIssueStream;
            type DraftSourceControlStream = <Host as Daemon>::DraftSourceControlStream;
            type FileIssueStream = BoxStream<api::FileIssueResponse>;
            type FramesStream = BoxStream<ToViewer>;
            type GitCommitStream = <Host as Daemon>::GitCommitStream;
            type GitPushStream = <Host as Daemon>::GitPushStream;
            type HoldSizeStream = <Host as Daemon>::HoldSizeStream;
            type InspectPullAckStream = <Host as Daemon>::InspectPullAckStream;
            type InspectReviewPostStream = <Host as Daemon>::InspectReviewPostStream;
            type KeepChecksStream = <Host as Daemon>::KeepChecksStream;
            type KeepImageStream = <Host as Daemon>::KeepImageStream;
            type ListGithubRepositoriesStream = <Host as Daemon>::ListGithubRepositoriesStream;
            type ListWorkStream = <Host as Daemon>::ListWorkStream;
            type MakeWorktreeStream = <Host as Daemon>::MakeWorktreeStream;
            type PasteStream = <Host as Daemon>::PasteStream;
            type PostPullAckStream = <Host as Daemon>::PostPullAckStream;
            type PostReviewCommentsStream = <Host as Daemon>::PostReviewCommentsStream;
            type PruneStream = BoxStream<api::PruneResponse>;
            type PrunesStream = BoxStream<api::PrunesResponse>;
            type ReadDiffStream = <Host as Daemon>::ReadDiffStream;
            type RebaseStream = BoxStream<api::RebaseResponse>;
            type ShowStream = <Host as Daemon>::ShowStream;
            type TunnelStream = <Host as Daemon>::TunnelStream;

            async fn frames(
                &self,
                request: Request<Streaming<FramesRequest>>,
            ) -> Result<Response<Self::FramesStream>, Status> {
                let mut incoming = request.into_inner();
                let _hello = incoming.message().await?;
                let events = vec![
                    Ok(ToViewer {
                        event: Some(to_viewer::Event::Copied(mux::Copied {
                            terminal: None,
                            text: "secret".to_owned(),
                        })),
                    }),
                    Ok(ToViewer {
                        event: Some(to_viewer::Event::Closed(mux::Closed { terminal: None })),
                    }),
                ];
                Ok(Response::new(Box::pin(tokio_stream::iter(events))))
            }

            async fn hold_size(
                &self,
                _: Request<Streaming<api::HoldSizeRequest>>,
            ) -> Result<Response<Self::HoldSizeStream>, Status> {
                Err(Status::unimplemented("unused"))
            }

            async fn answer(&self, _: Request<AnswerRequest>) -> Result<Response<()>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn ask(
                &self,
                request: Request<AskRequest>,
            ) -> Result<Response<Self::AskStream>, Status> {
                let request = request.into_inner();
                assert_eq!(request.on, None);
                assert_eq!(request.chat_words.as_deref(), Some("hello"));
                self.calls.fetch_add(1, Ordering::SeqCst);
                Ok(Response::new(Box::pin(tokio_stream::empty())))
            }
            async fn ask_review(
                &self,
                _: Request<AskReviewRequest>,
            ) -> Result<Response<Self::AskReviewStream>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn change_projects(
                &self,
                _: Request<ChangeProjectsRequest>,
            ) -> Result<Response<ChangeProjectsResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn file_issue(
                &self,
                _: Request<FileIssueRequest>,
            ) -> Result<Response<Self::FileIssueStream>, Status> {
                self.calls.fetch_add(1, Ordering::SeqCst);
                Ok(Response::new(Box::pin(tokio_stream::once(Ok(
                    api::FileIssueResponse::default(),
                )))))
            }
            async fn draft_issue(
                &self,
                _: Request<DraftIssueRequest>,
            ) -> Result<Response<Self::DraftIssueStream>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn create_issue(
                &self,
                _: Request<CreateIssueRequest>,
            ) -> Result<Response<Self::CreateIssueStream>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn issue_repositories(
                &self,
                _: Request<IssueRepositoriesRequest>,
            ) -> Result<Response<IssueRepositoriesResponse>, Status> {
                self.calls.fetch_add(1, Ordering::SeqCst);
                Ok(Response::new(IssueRepositoriesResponse::default()))
            }
            async fn inspect_pull_ack(
                &self,
                _: Request<InspectPullAckRequest>,
            ) -> Result<Response<Self::InspectPullAckStream>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn post_pull_ack(
                &self,
                _: Request<PostPullAckRequest>,
            ) -> Result<Response<Self::PostPullAckStream>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn inspect_review_post(
                &self,
                _: Request<api::InspectReviewPostRequest>,
            ) -> Result<Response<Self::InspectReviewPostStream>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn post_review_comments(
                &self,
                _: Request<api::PostReviewCommentsRequest>,
            ) -> Result<Response<Self::PostReviewCommentsStream>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn watch_review(
                &self,
                _: Request<api::WatchReviewRequest>,
            ) -> Result<Response<()>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn unwatch_review(
                &self,
                _: Request<api::UnwatchReviewRequest>,
            ) -> Result<Response<api::UnwatchReviewResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn set_review_hidden(
                &self,
                _: Request<api::SetReviewHiddenRequest>,
            ) -> Result<Response<api::SetReviewHiddenResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn start_orchestrator(
                &self,
                _: Request<api::StartOrchestratorRequest>,
            ) -> Result<Response<api::StartOrchestratorResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn stop_orchestrator(
                &self,
                _: Request<api::StopOrchestratorRequest>,
            ) -> Result<Response<api::StopOrchestratorResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn list_orchestrators(
                &self,
                _: Request<api::ListOrchestratorsRequest>,
            ) -> Result<Response<api::ListOrchestratorsResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn note_journal(
                &self,
                _: Request<api::NoteJournalRequest>,
            ) -> Result<Response<api::NoteJournalResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn need_you(
                &self,
                _: Request<api::NeedYouRequest>,
            ) -> Result<Response<api::NeedYouResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn need_done(
                &self,
                request: Request<api::NeedDoneRequest>,
            ) -> Result<Response<api::NeedDoneResponse>, Status> {
                let req = request.into_inner();
                assert_eq!(req.on, None);
                self.calls.fetch_add(1, Ordering::SeqCst);
                Ok(Response::new(api::NeedDoneResponse {
                    need: Some(api::Need {
                        id: req.id,
                        project: "main".to_owned(),
                        what: "x".to_owned(),
                        action: "y".to_owned(),
                        since: None,
                    }),
                }))
            }
            async fn list_needs(
                &self,
                _: Request<api::ListNeedsRequest>,
            ) -> Result<Response<api::ListNeedsResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn talk_brief(
                &self,
                _: Request<api::TalkBriefRequest>,
            ) -> Result<Response<api::TalkBriefResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn note_input(
                &self,
                _: Request<api::NoteInputRequest>,
            ) -> Result<Response<()>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn open_terminal(
                &self,
                _: Request<api::OpenTerminalRequest>,
            ) -> Result<Response<api::OpenTerminalResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn update_ask_view(
                &self,
                _: Request<api::UpdateAskViewRequest>,
            ) -> Result<Response<api::UpdateAskViewResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn focus_view(
                &self,
                _: Request<api::FocusViewRequest>,
            ) -> Result<Response<()>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn send_input(
                &self,
                _: Request<api::SendInputRequest>,
            ) -> Result<Response<()>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn dump_terminal(
                &self,
                _: Request<api::DumpTerminalRequest>,
            ) -> Result<Response<api::DumpTerminalResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn read_review_findings(
                &self,
                _: Request<api::ReadReviewFindingsRequest>,
            ) -> Result<Response<api::ReadReviewFindingsResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn update_review_findings(
                &self,
                _: Request<api::UpdateReviewFindingsRequest>,
            ) -> Result<Response<api::UpdateReviewFindingsResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn record_review_finding_issue(
                &self,
                _: Request<api::RecordReviewFindingIssueRequest>,
            ) -> Result<Response<api::RecordReviewFindingIssueResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn list_saved_reviews(
                &self,
                _: Request<api::ListSavedReviewsRequest>,
            ) -> Result<Response<api::ListSavedReviewsResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn create_automation(
                &self,
                _: Request<api::CreateAutomationRequest>,
            ) -> Result<Response<api::CreateAutomationResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn list_automations(
                &self,
                _: Request<api::ListAutomationsRequest>,
            ) -> Result<Response<api::ListAutomationsResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn show_automation(
                &self,
                _: Request<api::ShowAutomationRequest>,
            ) -> Result<Response<api::ShowAutomationResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn update_automation(
                &self,
                _: Request<api::UpdateAutomationRequest>,
            ) -> Result<Response<api::UpdateAutomationResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn remove_automation(
                &self,
                _: Request<api::RemoveAutomationRequest>,
            ) -> Result<Response<api::RemoveAutomationResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn run_automation_now(
                &self,
                _: Request<api::RunAutomationNowRequest>,
            ) -> Result<Response<api::RunAutomationNowResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn list_automation_runs(
                &self,
                _: Request<api::ListAutomationRunsRequest>,
            ) -> Result<Response<api::ListAutomationRunsResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn show_automation_run(
                &self,
                _: Request<api::ShowAutomationRunRequest>,
            ) -> Result<Response<api::ShowAutomationRunResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn list_work(
                &self,
                _: Request<ListWorkRequest>,
            ) -> Result<Response<Self::ListWorkStream>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn list_overnight_queue(
                &self,
                _: Request<api::ListOvernightQueueRequest>,
            ) -> Result<Response<api::ListOvernightQueueResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn add_overnight_queue(
                &self,
                _: Request<api::AddOvernightQueueRequest>,
            ) -> Result<Response<api::AddOvernightQueueResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn remove_overnight_queue(
                &self,
                _: Request<api::RemoveOvernightQueueRequest>,
            ) -> Result<Response<api::RemoveOvernightQueueResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn prune_overnight_queue(
                &self,
                _: Request<api::PruneOvernightQueueRequest>,
            ) -> Result<Response<api::PruneOvernightQueueResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn read_diff(
                &self,
                _: Request<ReadDiffRequest>,
            ) -> Result<Response<Self::ReadDiffStream>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn make_worktree(
                &self,
                _: Request<MakeWorktreeRequest>,
            ) -> Result<Response<Self::MakeWorktreeStream>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn prune(
                &self,
                _: Request<PruneRequest>,
            ) -> Result<Response<Self::PruneStream>, Status> {
                self.calls.fetch_add(1, Ordering::SeqCst);
                Ok(Response::new(Box::pin(tokio_stream::once(Ok(
                    api::PruneResponse::default(),
                )))))
            }
            async fn prunes(
                &self,
                _: Request<PrunesRequest>,
            ) -> Result<Response<Self::PrunesStream>, Status> {
                self.calls.fetch_add(1, Ordering::SeqCst);
                Ok(Response::new(Box::pin(tokio_stream::once(Ok(
                    api::PrunesResponse::default(),
                )))))
            }
            async fn rebase(
                &self,
                _: Request<RebaseRequest>,
            ) -> Result<Response<Self::RebaseStream>, Status> {
                self.calls.fetch_add(1, Ordering::SeqCst);
                Ok(Response::new(Box::pin(tokio_stream::once(Ok(
                    api::RebaseResponse::default(),
                )))))
            }
            async fn git_status(
                &self,
                _: Request<api::GitStatusRequest>,
            ) -> Result<Response<api::GitStatusResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn git_stage(
                &self,
                _: Request<api::GitStageRequest>,
            ) -> Result<Response<api::GitStageResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn git_commit(
                &self,
                _: Request<api::GitCommitRequest>,
            ) -> Result<Response<Self::GitCommitStream>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn git_push(
                &self,
                _: Request<api::GitPushRequest>,
            ) -> Result<Response<Self::GitPushStream>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn create_pull_request(
                &self,
                _: Request<api::CreatePullRequestRequest>,
            ) -> Result<Response<Self::CreatePullRequestStream>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn draft_source_control(
                &self,
                _: Request<api::DraftSourceControlRequest>,
            ) -> Result<Response<Self::DraftSourceControlStream>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn register_push_device(
                &self,
                _: Request<api::RegisterPushDeviceRequest>,
            ) -> Result<Response<api::RegisterPushDeviceResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn unregister_push_device(
                &self,
                _: Request<api::UnregisterPushDeviceRequest>,
            ) -> Result<Response<api::UnregisterPushDeviceResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            type StartPairingStream =
                tokio_stream::wrappers::ReceiverStream<Result<api::StartPairingResponse, Status>>;
            async fn start_pairing(
                &self,
                _: Request<api::StartPairingRequest>,
            ) -> Result<Response<Self::StartPairingStream>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn list_devices(
                &self,
                _: Request<api::ListDevicesRequest>,
            ) -> Result<Response<api::ListDevicesResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn revoke_device(
                &self,
                _: Request<api::RevokeDeviceRequest>,
            ) -> Result<Response<api::RevokeDeviceResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn claim_pairing(
                &self,
                _: Request<api::ClaimPairingRequest>,
            ) -> Result<Response<api::ClaimPairingResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn waiting(
                &self,
                _: Request<WaitingRequest>,
            ) -> Result<Response<WaitingResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn watch(
                &self,
                _: Request<api::WatchRequest>,
            ) -> Result<Response<api::Host>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn watch_changes(
                &self,
                _: Request<api::WatchChangesRequest>,
            ) -> Result<Response<api::WatchResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn watch_local_changes(
                &self,
                _: Request<api::WatchLocalChangesRequest>,
            ) -> Result<Response<api::WatchLocalResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn info(&self, _: Request<()>) -> Result<Response<InfoResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn list_agents(
                &self,
                _: Request<()>,
            ) -> Result<Response<ListAgentsResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn list_skills(
                &self,
                _: Request<ListSkillsRequest>,
            ) -> Result<Response<ListSkillsResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn list_quick_commands(
                &self,
                _: Request<api::ListQuickCommandsRequest>,
            ) -> Result<Response<api::ListQuickCommandsResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn keep_checks(
                &self,
                _: Request<KeepChecksRequest>,
            ) -> Result<Response<Self::KeepChecksStream>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn keep_printed(
                &self,
                _: Request<KeepPrintedRequest>,
            ) -> Result<Response<KeepPrintedResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn keep_handoff(
                &self,
                _: Request<KeepHandoffRequest>,
            ) -> Result<Response<KeepHandoffResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn list_repositories(
                &self,
                _: Request<ListRepositoriesRequest>,
            ) -> Result<Response<ListRepositoriesResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn list_github_repositories(
                &self,
                _: Request<ListGithubRepositoriesRequest>,
            ) -> Result<Response<Self::ListGithubRepositoriesStream>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn clone_repository(
                &self,
                _: Request<CloneRepositoryRequest>,
            ) -> Result<Response<Self::CloneRepositoryStream>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn new_project(
                &self,
                _: Request<api::NewProjectRequest>,
            ) -> Result<Response<Self::NewProjectStream>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn list_scratch(
                &self,
                _: Request<api::ListScratchRequest>,
            ) -> Result<Response<api::ListScratchResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn start_scratch(
                &self,
                _: Request<api::StartScratchRequest>,
            ) -> Result<Response<api::StartScratchResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn promote_scratch(
                &self,
                _: Request<api::PromoteScratchRequest>,
            ) -> Result<Response<Self::PromoteScratchStream>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn list_contents(
                &self,
                _: Request<ListContentsRequest>,
            ) -> Result<Response<ListContentsResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn list_worktree_files(
                &self,
                _: Request<api::ListWorktreeFilesRequest>,
            ) -> Result<Response<api::ListWorktreeFilesResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn read_worktree_file(
                &self,
                _: Request<api::ReadWorktreeFileRequest>,
            ) -> Result<Response<api::ReadWorktreeFileResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn transcript_ends(
                &self,
                _: Request<TranscriptEndsRequest>,
            ) -> Result<Response<TranscriptEndsResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn list_sessions(
                &self,
                _: Request<ListSessionsRequest>,
            ) -> Result<Response<ListSessionsResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn search_sessions(
                &self,
                _: Request<SearchSessionsRequest>,
            ) -> Result<Response<SearchSessionsResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn paste(
                &self,
                _: Request<PasteRequest>,
            ) -> Result<Response<Self::PasteStream>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn keep_image(
                &self,
                _: Request<Streaming<KeepImageRequest>>,
            ) -> Result<Response<Self::KeepImageStream>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn say(&self, _: Request<SayRequest>) -> Result<Response<()>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn show(
                &self,
                _: Request<Streaming<ShowRequest>>,
            ) -> Result<Response<Self::ShowStream>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn list_resume(
                &self,
                _: Request<ListResumeRequest>,
            ) -> Result<Response<ListResumeResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn reload_resume(
                &self,
                _: Request<ReloadResumeRequest>,
            ) -> Result<Response<ReloadResumeResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn start_flow(
                &self,
                _: Request<StartFlowRequest>,
            ) -> Result<Response<FlowStateResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn start_review_flow(
                &self,
                _: Request<StartReviewFlowRequest>,
            ) -> Result<Response<FlowStateResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn start_review_fix_flow(
                &self,
                _: Request<StartReviewFixFlowRequest>,
            ) -> Result<Response<FlowStateResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn control_flow(
                &self,
                _: Request<ControlFlowRequest>,
            ) -> Result<Response<FlowStateResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn set_flow_limits(
                &self,
                _: Request<SetFlowLimitsRequest>,
            ) -> Result<Response<SetFlowLimitsResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn set_flow_hold(
                &self,
                _: Request<SetFlowHoldRequest>,
            ) -> Result<Response<SetFlowHoldResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn move_flow(
                &self,
                _: Request<api::MoveFlowRequest>,
            ) -> Result<Response<api::MoveFlowResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn report_flow_step(
                &self,
                _: Request<api::ReportFlowStepRequest>,
            ) -> Result<Response<api::ReportFlowStepResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn list_flows(
                &self,
                _: Request<ListFlowsRequest>,
            ) -> Result<Response<ListFlowsResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn hardware(
                &self,
                _: Request<HardwareRequest>,
            ) -> Result<Response<HardwareResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn builds(
                &self,
                _: Request<api::BuildsRequest>,
            ) -> Result<Response<api::BuildsResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn update_mux(
                &self,
                _: Request<api::UpdateMuxRequest>,
            ) -> Result<Response<api::UpdateMuxResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn journal(
                &self,
                _: Request<api::JournalRequest>,
            ) -> Result<Response<api::JournalResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn list_listening_ports(
                &self,
                _: Request<api::ListListeningPortsRequest>,
            ) -> Result<Response<api::ListListeningPortsResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn open_forward(
                &self,
                _: Request<api::OpenForwardRequest>,
            ) -> Result<Response<api::OpenForwardResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn close_forward(
                &self,
                _: Request<api::CloseForwardRequest>,
            ) -> Result<Response<api::CloseForwardResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn list_forwards(
                &self,
                _: Request<api::ListForwardsRequest>,
            ) -> Result<Response<api::ListForwardsResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn tunnel(
                &self,
                _: Request<Streaming<api::TunnelFromClient>>,
            ) -> Result<Response<Self::TunnelStream>, Status> {
                Err(Status::unimplemented("unused"))
            }
        }
    }

    #[test]
    fn over_tailnet_frames_drops_copied_events_while_host_frames_forwards_them() {
        use std::time::Duration;

        use tokio_stream::StreamExt as _;

        use crate::api::On;
        use crate::api::frames_request::{Event as RequestEvent, Hello};
        use crate::mux::own::api::{self as mux, to_viewer};
        use crate::remote::{Bridges, Destination, TestBridge};

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let folder = tempfile::tempdir().unwrap();
            let upstream_socket = folder.path().join("upstream.sock");
            let upstream_incoming =
                UnixListenerStream::new(UnixListener::bind(&upstream_socket).unwrap());
            tokio::spawn(
                Server::builder()
                    .add_service(DaemonServer::new(upstream::Upstream::default()))
                    .serve_with_incoming(upstream_incoming),
            );
            let upstream_channel = Endpoint::from_static("http://upstream")
                .connect_with_connector(service_fn(move |_: Uri| {
                    let socket = upstream_socket.clone();
                    async move { UnixStream::connect(socket).await.map(TokioIo::new) }
                }))
                .await
                .unwrap();
            let (upstream, upstream_frames) = crate::client::unwatched_pair(
                upstream_channel,
                crate::client::Answer::of(Duration::from_secs(5)),
            );

            let bridges = Arc::new(Bridges::default());
            let far: Destination = "far".parse().unwrap();
            let bridge = TestBridge::new(Arc::clone(&bridges), far);
            bridge.connected(upstream, upstream_frames);

            let make_host = || {
                let (core, _questions) = mpsc::sync_channel(1);
                let (layouts, _laid) = mpsc::sync_channel(1);
                let (flows, _flows) = mpsc::sync_channel(1);
                let (review_watch, _review_watch) = mpsc::sync_channel(1);
                let (orchestrators, _orchestrators) = mpsc::sync_channel(1);
                let forwards = Arc::new(crate::forwards::Forwards::new(
                    Arc::clone(&bridges),
                    core.clone(),
                    Arc::default(),
                ));
                Host {
                    started: SystemTime::now(),
                    machine: None,
                    folders: crate::transcripts::Folders::default(),
                    core,
                    watchers: Arc::default(),
                    bridges: Arc::clone(&bridges),
                    layouts,
                    flows,
                    review_watch,
                    orchestrators,
                    automations: mpsc::sync_channel(1).0,
                    talk: crate::talk::TalkHandle::disconnected(),
                    listings: Arc::default(),
                    git_refresher: crate::git::Refresher::disconnected(),
                    github_wake: crate::github::Wake::disconnected(),
                    ask_sessions: Arc::new(crate::asks::SessionModes::in_memory()),
                    chat_turns: Arc::default(),
                    hardware: Arc::default(),
                    sessions: Arc::default(),
                    push_devices: Arc::new(crate::push_devices::PushDeviceStore::in_memory()),
                    devices_file: None,
                    pairing: Arc::new(crate::pairing::PairingManager::new()),
                    tailnet_state: Arc::new(crate::tailnet::TailnetState::default()),
                    tailnet_wake: Arc::new(tokio::sync::Notify::new()),
                    cloning: Arc::default(),
                    promoting: Arc::default(),
                    ack_posts: Arc::default(),
                    forwards,
                }
            };

            let tailnet_socket = folder.path().join("tailnet.sock");
            let tailnet_incoming =
                UnixListenerStream::new(UnixListener::bind(&tailnet_socket).unwrap());
            tokio::spawn(
                Server::builder()
                    .add_service(DaemonServer::new(OverTailnet(Arc::new(make_host()))))
                    .serve_with_incoming(tailnet_incoming),
            );
            let local_socket = folder.path().join("local.sock");
            let local_incoming =
                UnixListenerStream::new(UnixListener::bind(&local_socket).unwrap());
            tokio::spawn(
                Server::builder()
                    .add_service(DaemonServer::new(make_host()))
                    .serve_with_incoming(local_incoming),
            );

            let connect = |socket: std::path::PathBuf| async move {
                let channel = Endpoint::from_static("http://luned")
                    .connect_with_connector(service_fn(move |_: Uri| {
                        let socket = socket.clone();
                        async move { UnixStream::connect(socket).await.map(TokioIo::new) }
                    }))
                    .await
                    .unwrap();
                DaemonClient::new(channel)
            };

            let hello = || FramesRequest {
                event: Some(RequestEvent::Hello(Hello {
                    on: Some(On {
                        destination: "far".to_owned(),
                    }),
                    greeting: Some(mux::Greeting::default()),
                })),
            };

            let mut tailnet_client = connect(tailnet_socket).await;
            let tailnet_events: Vec<_> = tailnet_client
                .frames(tokio_stream::once(hello()))
                .await
                .unwrap()
                .into_inner()
                .map(Result::unwrap)
                .collect()
                .await;
            assert_eq!(tailnet_events.len(), 1);
            assert!(matches!(
                tailnet_events[0].event,
                Some(to_viewer::Event::Closed(_))
            ));

            let mut local_client = connect(local_socket).await;
            let local_events: Vec<_> = local_client
                .frames(tokio_stream::once(hello()))
                .await
                .unwrap()
                .into_inner()
                .map(Result::unwrap)
                .collect()
                .await;
            assert_eq!(local_events.len(), 2);
            assert!(matches!(
                local_events[0].event,
                Some(to_viewer::Event::Copied(mux::Copied { ref text, .. })) if text == "secret"
            ));
            assert!(matches!(
                local_events[1].event,
                Some(to_viewer::Event::Closed(_))
            ));
            drop(bridge);
        });
    }

    #[test]
    fn over_tailnet_ask_rejects_untracked_cwd_and_cross_scope_resume() {
        use std::os::unix::fs::symlink;

        use crate::asks::{AskMode, SessionModes};
        use crate::core::{Command, LocalSnapshot};
        use crate::transcripts::SessionId;

        let scratch = tempfile::tempdir().unwrap();
        let base = scratch.path().canonicalize().unwrap();
        for dir in ["lune/feat", "lune-other", "etc"] {
            std::fs::create_dir_all(base.join(dir)).unwrap();
        }
        symlink(base.join("etc"), base.join("lune/escape")).unwrap();
        symlink(base.join("etc"), base.join("replaced")).unwrap();
        let at = |dir: &str| base.join(dir).to_str().unwrap().to_owned();
        let kept = api::projects::Held::Kept(api::projects::Kept {
            projects: vec![
                api::Project {
                    id: 1,
                    name: "replaced".to_owned(),
                    dir: at("replaced"),
                    missing: false,
                    holds: Some(api::project::Holds::Folder(api::Worktree {
                        id: 10,
                        name: "replaced".to_owned(),
                        folder: at("replaced"),
                        ..Default::default()
                    })),
                },
                api::Project {
                    id: 2,
                    name: "lune".to_owned(),
                    dir: at("lune"),
                    missing: false,
                    holds: Some(api::project::Holds::Clone(api::project::Clone {
                        worktrees: vec![api::Worktree {
                            id: 20,
                            name: "feat".to_owned(),
                            folder: at("lune/feat"),
                            ..Default::default()
                        }],
                        listing: None,
                    })),
                },
            ],
            version: None,
        });

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let folder = tempfile::tempdir().unwrap();
            let socket = folder.path().join("tailnet.sock");
            let (core, questions) = mpsc::sync_channel(8);
            let (layouts, _laid) = mpsc::sync_channel(1);
            let (flows, _flows) = mpsc::sync_channel(1);
            let (review_watch, _review_watch) = mpsc::sync_channel(1);
            let (orchestrators, _orchestrators) = mpsc::sync_channel(1);
            let bridges = Arc::default();
            let forwards = Arc::new(crate::forwards::Forwards::new(
                Arc::clone(&bridges),
                core.clone(),
                Arc::default(),
            ));
            let ask_sessions = Arc::new(SessionModes::in_memory());
            let local_session = SessionId::parse("1111aaaa").unwrap();
            ask_sessions.record(local_session.clone(), AskMode::General);

            let local_projects = kept.clone();
            std::thread::spawn(move || {
                while let Ok(command) = questions.recv() {
                    if let Command::HostLocal(answer) = command {
                        let _ =
                            answer.send(LocalSnapshot::for_test_projects(local_projects.clone()));
                    }
                }
            });

            let host = Host {
                started: SystemTime::now(),
                machine: None,
                folders: crate::transcripts::Folders::default(),
                core,
                watchers: Arc::default(),
                bridges,
                layouts,
                flows,
                review_watch,
                orchestrators,
                automations: mpsc::sync_channel(1).0,
                talk: crate::talk::TalkHandle::disconnected(),
                listings: Arc::default(),
                git_refresher: crate::git::Refresher::disconnected(),
                github_wake: crate::github::Wake::disconnected(),
                ask_sessions,
                chat_turns: Arc::default(),
                hardware: Arc::default(),
                sessions: Arc::default(),
                push_devices: Arc::new(crate::push_devices::PushDeviceStore::in_memory()),
                devices_file: None,
                pairing: Arc::new(crate::pairing::PairingManager::new()),
                tailnet_state: Arc::new(crate::tailnet::TailnetState::default()),
                tailnet_wake: Arc::new(tokio::sync::Notify::new()),
                cloning: Arc::default(),
                promoting: Arc::default(),
                ack_posts: Arc::default(),
                forwards,
            };
            let incoming = UnixListenerStream::new(UnixListener::bind(&socket).unwrap());
            tokio::spawn(
                Server::builder()
                    .add_service(DaemonServer::new(OverTailnet(Arc::new(host))))
                    .serve_with_incoming(incoming),
            );
            let channel = Endpoint::from_static("http://luned")
                .connect_with_connector(service_fn(move |_: Uri| {
                    let socket = socket.clone();
                    async move { UnixStream::connect(socket).await.map(TokioIo::new) }
                }))
                .await
                .unwrap();
            let mut device = DaemonClient::new(channel);

            for bad_cwd in [
                "etc",
                "lune-other",
                "lune/escape",
                "lune/absent",
                "replaced",
            ]
            .map(at)
            {
                let err = device
                    .ask(api::AskRequest {
                        cwd: Some(bad_cwd.clone()),
                        words: "which agents run".to_owned(),
                        turn: 10,
                        ..Default::default()
                    })
                    .await
                    .unwrap_err();
                assert_eq!(err.code(), Code::PermissionDenied, "{bad_cwd}: {err:?}");
                assert!(
                    err.message().contains("Ask outside a registered project"),
                    "{bad_cwd}: {}",
                    err.message()
                );
            }

            let cross_scope = device
                .ask(api::AskRequest {
                    cwd: Some(at("lune")),
                    words: "continue".to_owned(),
                    resumed: Some(local_session.as_str().to_owned()),
                    turn: 11,
                    ..Default::default()
                })
                .await
                .unwrap_err();
            assert_eq!(cross_scope.code(), Code::FailedPrecondition);
            assert!(
                cross_scope
                    .message()
                    .contains("cannot be resumed in tailnet mode"),
                "{}",
                cross_scope.message()
            );

            let unrecorded = device
                .ask(api::AskRequest {
                    cwd: Some(at("lune/feat")),
                    words: "continue".to_owned(),
                    resumed: Some("9999ffff".to_owned()),
                    turn: 12,
                    ..Default::default()
                })
                .await
                .unwrap_err();
            assert_eq!(unrecorded.code(), Code::FailedPrecondition);
            assert!(
                unrecorded
                    .message()
                    .contains("not a recorded tailnet session"),
                "{}",
                unrecorded.message()
            );
        });
    }

    #[test]
    fn project_scope_rejects_incomplete_and_oversized_snapshots_and_skips_missing_paths() {
        use super::{PROJECTS_MAX, WORKTREES_MAX, project_dirs};

        let mut project = api::Project {
            dir: "/app".to_owned(),
            ..Default::default()
        };
        let scope = |project: &api::Project| project_dirs(std::slice::from_ref(project));
        assert!(scope(&project).is_none());
        project.holds = Some(api::project::Holds::Folder(api::Worktree {
            folder: project.dir.clone(),
            ..Default::default()
        }));
        assert_eq!(scope(&project).unwrap().len(), 1);
        assert!(project_dirs(&vec![project.clone(); PROJECTS_MAX]).is_some());
        assert!(project_dirs(&vec![project.clone(); PROJECTS_MAX + 1]).is_none());
        project.missing = true;
        assert_eq!(scope(&project), Some(Vec::new()));
        project.missing = false;
        project.holds = Some(api::project::Holds::Folder(api::Worktree {
            folder: "/unrelated".to_owned(),
            ..Default::default()
        }));
        assert!(scope(&project).is_none());
        let missing = api::Worktree {
            folder: "/gone".to_owned(),
            seen: Some(api::worktree::Seen::Missing(())),
            ..Default::default()
        };
        let clone = |count| {
            api::project::Holds::Clone(api::project::Clone {
                worktrees: vec![missing.clone(); count],
                listing: None,
            })
        };
        project.holds = Some(clone(WORKTREES_MAX));
        let dirs = scope(&project).unwrap();
        assert_eq!(dirs.len(), 1);
        assert_eq!(dirs[0].as_str(), "/app");
        project.holds = Some(clone(WORKTREES_MAX + 1));
        assert!(scope(&project).is_none());
        project.dir = "/".to_owned();
        project.holds = Some(clone(0));
        assert!(scope(&project).is_none());
    }

    #[test]
    fn local_scope_uses_registered_paths_and_returns_the_resolved_directory() {
        use std::os::unix::fs::symlink;

        use lune_domain::projects::Dir;

        use super::{local_dir_served, project_dirs};

        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let proj = base.join("proj");
        let proj_sub = proj.join("nested");
        let worktree = base.join("wt-outside");
        let sibling = base.join("proj-evil");
        let unreg = base.join("unregistered");
        std::fs::create_dir_all(&proj_sub).unwrap();
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::create_dir_all(&sibling).unwrap();
        std::fs::create_dir_all(&unreg).unwrap();
        let escape = proj.join("escape");
        symlink(&unreg, &escape).unwrap();

        let dir_of = |path: &std::path::Path| Dir::parse(path.to_str().unwrap()).unwrap();
        let projects = vec![api::Project {
            id: 1,
            name: "proj".to_owned(),
            dir: proj.to_str().unwrap().to_owned(),
            missing: false,
            holds: Some(api::project::Holds::Clone(api::project::Clone {
                worktrees: vec![api::Worktree {
                    id: 2,
                    name: "wt".to_owned(),
                    folder: worktree.to_str().unwrap().to_owned(),
                    ..Default::default()
                }],
                listing: None,
            })),
        }];
        let registered = project_dirs(&projects).unwrap();

        for path in [&proj, &proj_sub, &worktree] {
            assert_eq!(
                local_dir_served(&dir_of(path), &registered),
                Some(dir_of(path))
            );
        }
        let alias = proj.join("alias");
        symlink(&proj_sub, &alias).unwrap();
        assert_eq!(
            local_dir_served(&dir_of(&alias), &registered),
            Some(dir_of(&proj_sub))
        );
        let file = proj.join("file");
        std::fs::write(&file, "").unwrap();
        for path in [&sibling, &unreg, &escape, &file, &proj.join("absent")] {
            assert_eq!(local_dir_served(&dir_of(path), &registered), None);
        }

        std::fs::remove_dir(&worktree).unwrap();
        symlink(&unreg, &worktree).unwrap();
        assert_eq!(local_dir_served(&dir_of(&worktree), &registered), None);
        assert_eq!(local_dir_served(&dir_of(&unreg), &registered), None);
    }

    #[test]
    fn a_tailnet_device_cannot_target_unregistered_local_dirs_and_can_use_registered_projects() {
        use std::os::unix::fs::symlink;
        use std::process::Command as Process;

        use lune_domain::projects::{Change as ProjectChange, Dir, Id, Projects, Spot};

        use crate::core::{self, Command, Wakes};
        use crate::projects::Revision;

        fn init_git_repo(path: &std::path::Path, remote_url: &str) {
            std::fs::create_dir_all(path).unwrap();
            let run = |args: &[&str]| {
                let status = Process::new("git")
                    .args(args)
                    .current_dir(path)
                    .status()
                    .unwrap();
                assert!(status.success(), "git {args:?} failed");
            };
            run(&["init", "--quiet", "--initial-branch=main"]);
            run(&["remote", "add", "origin", remote_url]);
        }

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let folder = tempfile::tempdir().unwrap();
            let unreg_path = folder.path().join("unregistered");
            let reg_path = folder.path().canonicalize().unwrap().join("registered");
            init_git_repo(
                &unreg_path,
                "https://github.com/example-owner/unregistered-sentinel-repo.git",
            );
            init_git_repo(
                &reg_path,
                "https://github.com/example-owner/registered-repo.git",
            );
            let escape_path = reg_path.join("escape");
            symlink(&unreg_path, &escape_path).unwrap();

            let unreg_repo = unreg_path.to_str().unwrap().to_owned();
            let reg_repo = reg_path.to_str().unwrap().to_owned();
            let escape_repo = escape_path.to_str().unwrap().to_owned();

            let wake = || mpsc::sync_channel(1).0;
            let core = core::start(Wakes {
                git: wake(),
                github: wake(),
                projects: wake(),
            })
            .unwrap();

            let make_host = || {
                let (layouts, _laid) = mpsc::sync_channel(1);
                let (flows, _flows) = mpsc::sync_channel(1);
                let (review_watch, _review_watch) = mpsc::sync_channel(1);
                let (orchestrators, _orchestrators) = mpsc::sync_channel(1);
                let bridges = Arc::default();
                let forwards = Arc::new(crate::forwards::Forwards::new(
                    Arc::clone(&bridges),
                    core.clone(),
                    Arc::default(),
                ));
                Host {
                    started: SystemTime::now(),
                    machine: None,
                    folders: crate::transcripts::Folders::default(),
                    core: core.clone(),
                    watchers: Arc::default(),
                    bridges,
                    layouts,
                    flows,
                    review_watch,
                    orchestrators,
                    automations: mpsc::sync_channel(1).0,
                    talk: crate::talk::TalkHandle::disconnected(),
                    listings: Arc::default(),
                    git_refresher: crate::git::Refresher::disconnected(),
                    github_wake: crate::github::Wake::disconnected(),
                    ask_sessions: Arc::new(crate::asks::SessionModes::in_memory()),
                    chat_turns: Arc::default(),
                    hardware: Arc::default(),
                    sessions: Arc::default(),
                    push_devices: Arc::new(crate::push_devices::PushDeviceStore::in_memory()),
                    devices_file: None,
                    pairing: Arc::new(crate::pairing::PairingManager::new()),
                    tailnet_state: Arc::new(crate::tailnet::TailnetState::default()),
                    tailnet_wake: Arc::new(tokio::sync::Notify::new()),
                    cloning: Arc::default(),
                    promoting: Arc::default(),
                    ack_posts: Arc::default(),
                    forwards,
                }
            };

            let tailnet_socket = folder.path().join("tailnet.sock");
            let tailnet_incoming =
                UnixListenerStream::new(UnixListener::bind(&tailnet_socket).unwrap());
            tokio::spawn(
                Server::builder()
                    .add_service(DaemonServer::new(OverTailnet(Arc::new(make_host()))))
                    .serve_with_incoming(tailnet_incoming),
            );
            let local_socket = folder.path().join("local.sock");
            let local_incoming =
                UnixListenerStream::new(UnixListener::bind(&local_socket).unwrap());
            tokio::spawn(
                Server::builder()
                    .add_service(DaemonServer::new(make_host()))
                    .serve_with_incoming(local_incoming),
            );

            let connect = |socket: std::path::PathBuf| async move {
                let channel = Endpoint::from_static("http://luned")
                    .connect_with_connector(service_fn(move |_: Uri| {
                        let socket = socket.clone();
                        async move { UnixStream::connect(socket).await.map(TokioIo::new) }
                    }))
                    .await
                    .unwrap();
                DaemonClient::new(channel)
            };

            let mut device = connect(tailnet_socket).await;
            let mut local_client = connect(local_socket).await;

            let make_err = device
                .make_worktree(api::MakeWorktreeRequest {
                    folder: Some(unreg_repo.clone()),
                    ..Default::default()
                })
                .await
                .unwrap_err();
            assert_eq!(make_err.code(), Code::PermissionDenied);
            assert_eq!(
                device
                    .issue_repositories(api::IssueRepositoriesRequest {
                        on: None,
                        dir: unreg_repo.clone(),
                    })
                    .await
                    .unwrap_err()
                    .code(),
                Code::PermissionDenied
            );
            assert_eq!(
                device
                    .prunes(api::PrunesRequest {
                        on: None,
                        dir: unreg_repo.clone(),
                    })
                    .await
                    .unwrap_err()
                    .code(),
                Code::PermissionDenied
            );
            assert_eq!(
                device
                    .prune(api::PruneRequest {
                        on: None,
                        dir: unreg_repo.clone(),
                        agreed: vec![],
                    })
                    .await
                    .unwrap_err()
                    .code(),
                Code::PermissionDenied
            );
            assert_eq!(
                device
                    .rebase(api::RebaseRequest {
                        on: None,
                        dir: unreg_repo.clone(),
                        branch: None,
                    })
                    .await
                    .unwrap_err()
                    .code(),
                Code::PermissionDenied
            );

            let local_repos = local_client
                .issue_repositories(api::IssueRepositoriesRequest {
                    on: None,
                    dir: unreg_repo.clone(),
                })
                .await
                .unwrap()
                .into_inner();
            assert_eq!(local_repos.repositories.len(), 1);
            assert_eq!(
                local_repos.repositories[0].repository,
                "example-owner/unregistered-sentinel-repo"
            );

            let mut next = 0u64;
            let mut fresh = || {
                next += 1;
                Ok(Id::of(next).unwrap())
            };
            let (projects, _) = Projects::default()
                .changed(
                    ProjectChange::AddProject {
                        spot: Spot::in_folder(Dir::parse(&reg_repo).unwrap(), None),
                        name: None,
                    },
                    None,
                    &mut fresh,
                )
                .unwrap();
            core.send(Command::Projects {
                projects: Ok(projects),
                revision: Revision::default(),
            })
            .unwrap();
            let (answer, answered) = tokio::sync::oneshot::channel();
            core.send(Command::HostLocal(answer)).unwrap();
            answered.await.unwrap();

            for denied_dir in [&unreg_repo, &escape_repo] {
                assert_eq!(
                    device
                        .issue_repositories(api::IssueRepositoriesRequest {
                            on: None,
                            dir: denied_dir.clone(),
                        })
                        .await
                        .unwrap_err()
                        .code(),
                    Code::PermissionDenied,
                    "issue_repositories for {denied_dir}"
                );
                assert_eq!(
                    device
                        .prunes(api::PrunesRequest {
                            on: None,
                            dir: denied_dir.clone(),
                        })
                        .await
                        .unwrap_err()
                        .code(),
                    Code::PermissionDenied,
                    "prunes for {denied_dir}"
                );
                assert_eq!(
                    device
                        .prune(api::PruneRequest {
                            on: None,
                            dir: denied_dir.clone(),
                            agreed: vec![],
                        })
                        .await
                        .unwrap_err()
                        .code(),
                    Code::PermissionDenied,
                    "prune for {denied_dir}"
                );
                assert_eq!(
                    device
                        .rebase(api::RebaseRequest {
                            on: None,
                            dir: denied_dir.clone(),
                            branch: None,
                        })
                        .await
                        .unwrap_err()
                        .code(),
                    Code::PermissionDenied,
                    "rebase for {denied_dir}"
                );
            }

            let repos = device
                .issue_repositories(api::IssueRepositoriesRequest {
                    on: None,
                    dir: reg_repo.clone(),
                })
                .await
                .unwrap()
                .into_inner();
            assert_eq!(repos.repositories.len(), 1);
            assert_eq!(
                repos.repositories[0].repository,
                "example-owner/registered-repo"
            );

            let prunes = device
                .prunes(api::PrunesRequest {
                    on: None,
                    dir: reg_repo.clone(),
                })
                .await;
            assert!(prunes.is_ok(), "prunes should pass guard: {prunes:?}");

            let prune = device
                .prune(api::PruneRequest {
                    on: None,
                    dir: reg_repo.clone(),
                    agreed: vec![],
                })
                .await;
            assert!(prune.is_ok(), "prune should pass guard: {prune:?}");

            let rebase = device
                .rebase(api::RebaseRequest {
                    on: None,
                    dir: reg_repo.clone(),
                    branch: None,
                })
                .await;
            assert!(rebase.is_ok(), "rebase should pass guard: {rebase:?}");

            core.send(Command::Projects {
                projects: Err("projects unavailable".to_owned()),
                revision: Revision::default(),
            })
            .unwrap();
            let (answer, answered) = tokio::sync::oneshot::channel();
            core.send(Command::HostLocal(answer)).unwrap();
            answered.await.unwrap();
            assert_eq!(
                device
                    .issue_repositories(api::IssueRepositoriesRequest {
                        on: None,
                        dir: reg_repo,
                    })
                    .await
                    .unwrap_err()
                    .code(),
                Code::PermissionDenied
            );
        });
    }

    #[test]
    fn a_tailnet_device_scopes_bridged_dirs_to_remote_registered_projects() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::Duration;

        use crate::api::{
            IssueRepositoriesRequest, On, PruneRequest, PrunesRequest, RebaseRequest,
        };
        use crate::core::{self, Command, Wakes};
        use crate::remote::{Bridges, Destination, Failed, Line, Named, Reached, TestBridge};

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let folder = tempfile::tempdir().unwrap();
            let calls = Arc::new(AtomicUsize::new(0));
            let upstream_socket = folder.path().join("upstream.sock");
            let upstream_incoming =
                UnixListenerStream::new(UnixListener::bind(&upstream_socket).unwrap());
            tokio::spawn(
                Server::builder()
                    .add_service(DaemonServer::new(upstream::Upstream {
                        calls: Arc::clone(&calls),
                    }))
                    .serve_with_incoming(upstream_incoming),
            );
            let upstream_channel = Endpoint::from_static("http://upstream")
                .connect_with_connector(service_fn(move |_: Uri| {
                    let socket = upstream_socket.clone();
                    async move { UnixStream::connect(socket).await.map(TokioIo::new) }
                }))
                .await
                .unwrap();
            let (upstream, upstream_frames) = crate::client::unwatched_pair(
                upstream_channel,
                crate::client::Answer::of(Duration::from_secs(5)),
            );

            let bridges = Arc::new(Bridges::default());
            let far: Destination = "far".parse().unwrap();
            let bridge = TestBridge::new(Arc::clone(&bridges), far.clone());
            bridge.connected(upstream, upstream_frames);

            let wake = || mpsc::sync_channel(1).0;
            let core = core::start(Wakes {
                git: wake(),
                github: wake(),
                projects: wake(),
            })
            .unwrap();
            core.send(Command::Hosts(
                Named::new(vec![Line::Far(far.clone())], 0).unwrap(),
            ))
            .unwrap();
            let remote_host = api::remote::Host {
                projects: Some(api::Projects {
                    held: Some(api::projects::Held::Kept(api::projects::Kept {
                        projects: vec![api::Project {
                            id: 1,
                            name: "app".to_owned(),
                            dir: "/remote/app".to_owned(),
                            missing: false,
                            holds: Some(api::project::Holds::Clone(api::project::Clone {
                                worktrees: vec![api::Worktree {
                                    id: 2,
                                    name: "wt1".to_owned(),
                                    folder: "/remote/wt1".to_owned(),
                                    ..Default::default()
                                }],
                                listing: None,
                            })),
                        }],
                        version: None,
                    })),
                }),
                ..Default::default()
            };
            let remote_projects = remote_host.projects.clone();
            let (answer, answered) = tokio::sync::oneshot::channel();
            core.send(Command::Remote {
                destination: far.clone(),
                reached: Reached::Host(Box::new(remote_host)),
                answer,
            })
            .unwrap();
            answered.await.unwrap();

            let (layouts, _laid) = mpsc::sync_channel(1);
            let (flows, _flows) = mpsc::sync_channel(1);
            let (review_watch, _review_watch) = mpsc::sync_channel(1);
            let (orchestrators, _orchestrators) = mpsc::sync_channel(1);
            let forwards = Arc::new(crate::forwards::Forwards::new(
                Arc::clone(&bridges),
                core.clone(),
                Arc::default(),
            ));
            let host = Host {
                started: SystemTime::now(),
                machine: None,
                folders: crate::transcripts::Folders::default(),
                core: core.clone(),
                watchers: Arc::default(),
                bridges: Arc::clone(&bridges),
                layouts,
                flows,
                review_watch,
                orchestrators,
                automations: mpsc::sync_channel(1).0,
                talk: crate::talk::TalkHandle::disconnected(),
                listings: Arc::default(),
                git_refresher: crate::git::Refresher::disconnected(),
                github_wake: crate::github::Wake::disconnected(),
                ask_sessions: Arc::new(crate::asks::SessionModes::in_memory()),
                chat_turns: Arc::default(),
                hardware: Arc::default(),
                sessions: Arc::default(),
                push_devices: Arc::new(crate::push_devices::PushDeviceStore::in_memory()),
                devices_file: None,
                pairing: Arc::new(crate::pairing::PairingManager::new()),
                tailnet_state: Arc::new(crate::tailnet::TailnetState::default()),
                tailnet_wake: Arc::new(tokio::sync::Notify::new()),
                cloning: Arc::default(),
                promoting: Arc::default(),
                ack_posts: Arc::default(),
                forwards,
            };

            let tailnet_socket = folder.path().join("tailnet.sock");
            let tailnet_incoming =
                UnixListenerStream::new(UnixListener::bind(&tailnet_socket).unwrap());
            tokio::spawn(
                Server::builder()
                    .add_service(DaemonServer::new(OverTailnet(Arc::new(host))))
                    .serve_with_incoming(tailnet_incoming),
            );
            let channel = Endpoint::from_static("http://luned")
                .connect_with_connector(service_fn(move |_: Uri| {
                    let socket = tailnet_socket.clone();
                    async move { UnixStream::connect(socket).await.map(TokioIo::new) }
                }))
                .await
                .unwrap();
            let mut device = DaemonClient::new(channel);
            let on_far = || {
                Some(On {
                    destination: "far".to_owned(),
                })
            };

            for denied_dir in [
                "/remote/secret",
                "/remote/app-secret",
                "/remote/app/unlisted",
            ] {
                assert_eq!(
                    device
                        .issue_repositories(IssueRepositoriesRequest {
                            on: on_far(),
                            dir: denied_dir.to_owned(),
                        })
                        .await
                        .unwrap_err()
                        .code(),
                    Code::PermissionDenied
                );
                assert_eq!(
                    device
                        .prunes(PrunesRequest {
                            on: on_far(),
                            dir: denied_dir.to_owned(),
                        })
                        .await
                        .unwrap_err()
                        .code(),
                    Code::PermissionDenied
                );
                assert_eq!(
                    device
                        .prune(PruneRequest {
                            on: on_far(),
                            dir: denied_dir.to_owned(),
                            agreed: vec![],
                        })
                        .await
                        .unwrap_err()
                        .code(),
                    Code::PermissionDenied
                );
                assert_eq!(
                    device
                        .rebase(RebaseRequest {
                            on: on_far(),
                            dir: denied_dir.to_owned(),
                            branch: None,
                        })
                        .await
                        .unwrap_err()
                        .code(),
                    Code::PermissionDenied
                );
            }
            assert_eq!(
                device
                    .issue_repositories(IssueRepositoriesRequest {
                        on: Some(On {
                            destination: "unknown".to_owned(),
                        }),
                        dir: "/remote/app".to_owned(),
                    })
                    .await
                    .unwrap_err()
                    .code(),
                Code::PermissionDenied
            );
            assert_eq!(calls.load(Ordering::SeqCst), 0);

            for allowed_dir in ["/remote/app", "/remote/wt1"] {
                device
                    .issue_repositories(IssueRepositoriesRequest {
                        on: on_far(),
                        dir: allowed_dir.to_owned(),
                    })
                    .await
                    .unwrap();
                device
                    .prunes(PrunesRequest {
                        on: on_far(),
                        dir: allowed_dir.to_owned(),
                    })
                    .await
                    .unwrap();
                device
                    .prune(PruneRequest {
                        on: on_far(),
                        dir: allowed_dir.to_owned(),
                        agreed: vec![],
                    })
                    .await
                    .unwrap();
                device
                    .rebase(RebaseRequest {
                        on: on_far(),
                        dir: allowed_dir.to_owned(),
                        branch: None,
                    })
                    .await
                    .unwrap();
            }
            assert_eq!(calls.load(Ordering::SeqCst), 8);

            device
                .ask(api::AskRequest {
                    on: on_far(),
                    chat_words: Some("hello".to_owned()),
                    harness: Some(api::Harness::ClaudeCode.into()),
                    ..Default::default()
                })
                .await
                .expect("a chat runs no tools, so it crosses the bridge");
            assert_eq!(calls.load(Ordering::SeqCst), 9);

            let (answer, answered) = tokio::sync::oneshot::channel();
            core.send(Command::Remote {
                destination: far.clone(),
                reached: Reached::Unreached {
                    since: SystemTime::now(),
                    failed: Failed::lost("the bridge dropped".to_owned()),
                    projects: remote_projects,
                },
                answer,
            })
            .unwrap();
            answered.await.unwrap();
            device
                .issue_repositories(IssueRepositoriesRequest {
                    on: on_far(),
                    dir: "/remote/app".to_owned(),
                })
                .await
                .expect("a dropped machine still serves the projects last heard");
            assert_eq!(calls.load(Ordering::SeqCst), 10);
            assert_eq!(
                device
                    .issue_repositories(IssueRepositoriesRequest {
                        on: on_far(),
                        dir: "/remote/secret".to_owned(),
                    })
                    .await
                    .unwrap_err()
                    .code(),
                Code::PermissionDenied
            );

            let (answer, answered) = tokio::sync::oneshot::channel();
            core.send(Command::Remote {
                destination: far,
                reached: Reached::Reaching,
                answer,
            })
            .unwrap();
            answered.await.unwrap();
            assert_eq!(
                device
                    .issue_repositories(IssueRepositoriesRequest {
                        on: on_far(),
                        dir: "/remote/app".to_owned(),
                    })
                    .await
                    .unwrap_err()
                    .code(),
                Code::PermissionDenied
            );
            drop(bridge);
        });
    }

    #[test]
    fn tailnet_forwards_need_done_for_local_and_bridged_while_rejecting_need_you() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::Duration;

        use crate::api::On;
        use crate::core::{self, Command, Wakes};
        use crate::remote::{Bridges, Destination, Line, Named, TestBridge};

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let folder = tempfile::tempdir().unwrap();
            let calls = Arc::new(AtomicUsize::new(0));
            let upstream_socket = folder.path().join("upstream.sock");
            let upstream_incoming =
                UnixListenerStream::new(UnixListener::bind(&upstream_socket).unwrap());
            tokio::spawn(
                Server::builder()
                    .add_service(DaemonServer::new(upstream::Upstream {
                        calls: Arc::clone(&calls),
                    }))
                    .serve_with_incoming(upstream_incoming),
            );
            let upstream_channel = Endpoint::from_static("http://upstream")
                .connect_with_connector(service_fn(move |_: Uri| {
                    let socket = upstream_socket.clone();
                    async move { UnixStream::connect(socket).await.map(TokioIo::new) }
                }))
                .await
                .unwrap();
            let (upstream, upstream_frames) = crate::client::unwatched_pair(
                upstream_channel,
                crate::client::Answer::of(Duration::from_secs(5)),
            );

            let bridges = Arc::new(Bridges::default());
            let far: Destination = "far".parse().unwrap();
            let bridge = TestBridge::new(Arc::clone(&bridges), far.clone());
            bridge.connected(upstream, upstream_frames);

            let wake = || mpsc::sync_channel(1).0;
            let core = core::start(Wakes {
                git: wake(),
                github: wake(),
                projects: wake(),
            })
            .unwrap();
            core.send(Command::Hosts(
                Named::new(vec![Line::Far(far.clone())], 0).unwrap(),
            ))
            .unwrap();

            let (layouts, _laid) = mpsc::sync_channel(1);
            let (flows, _flows) = mpsc::sync_channel(1);
            let (review_watch, _review_watch) = mpsc::sync_channel(1);
            let (orchestrators, _orchestrators) = mpsc::sync_channel(1);
            let forwards = Arc::new(crate::forwards::Forwards::new(
                Arc::clone(&bridges),
                core.clone(),
                Arc::default(),
            ));
            let host = Host {
                started: SystemTime::now(),
                machine: None,
                folders: crate::transcripts::Folders::default(),
                core,
                watchers: Arc::default(),
                bridges: Arc::clone(&bridges),
                layouts,
                flows,
                review_watch,
                orchestrators,
                automations: mpsc::sync_channel(1).0,
                talk: crate::talk::TalkHandle::disconnected(),
                listings: Arc::default(),
                git_refresher: crate::git::Refresher::disconnected(),
                github_wake: crate::github::Wake::disconnected(),
                ask_sessions: Arc::new(crate::asks::SessionModes::in_memory()),
                chat_turns: Arc::default(),
                hardware: Arc::default(),
                sessions: Arc::default(),
                push_devices: Arc::new(crate::push_devices::PushDeviceStore::in_memory()),
                devices_file: None,
                pairing: Arc::new(crate::pairing::PairingManager::new()),
                tailnet_state: Arc::new(crate::tailnet::TailnetState::default()),
                tailnet_wake: Arc::new(tokio::sync::Notify::new()),
                cloning: Arc::default(),
                promoting: Arc::default(),
                ack_posts: Arc::default(),
                forwards,
            };

            let tailnet_socket = folder.path().join("tailnet.sock");
            let tailnet_incoming =
                UnixListenerStream::new(UnixListener::bind(&tailnet_socket).unwrap());
            tokio::spawn(
                Server::builder()
                    .add_service(DaemonServer::new(OverTailnet(Arc::new(host))))
                    .serve_with_incoming(tailnet_incoming),
            );
            let channel = Endpoint::from_static("http://luned")
                .connect_with_connector(service_fn(move |_: Uri| {
                    let socket = tailnet_socket.clone();
                    async move { UnixStream::connect(socket).await.map(TokioIo::new) }
                }))
                .await
                .unwrap();
            let mut device = DaemonClient::new(channel);

            let need_you_err = device
                .need_you(api::NeedYouRequest {
                    folder: "/tmp".to_owned(),
                    what: "x".to_owned(),
                    action: "y".to_owned(),
                })
                .await
                .unwrap_err();
            assert_eq!(need_you_err.code(), Code::PermissionDenied);

            let list_needs_err = device
                .list_needs(api::ListNeedsRequest::default())
                .await
                .unwrap_err();
            assert_eq!(list_needs_err.code(), Code::PermissionDenied);

            let remote_done = device
                .need_done(api::NeedDoneRequest {
                    id: 42,
                    on: Some(On {
                        destination: "far".to_owned(),
                    }),
                })
                .await
                .unwrap()
                .into_inner();
            assert_eq!(remote_done.need.as_ref().map(|need| need.id), Some(42));
            assert_eq!(calls.load(Ordering::SeqCst), 1);

            let local_err = device
                .need_done(api::NeedDoneRequest { id: 0, on: None })
                .await
                .unwrap_err();
            assert_eq!(local_err.code(), Code::InvalidArgument);
            assert_eq!(calls.load(Ordering::SeqCst), 1);
            drop(bridge);
        });
    }

    #[test]
    fn over_tailnet_rejects_device_management_and_restricts_pairing_only_peers_to_claim() {
        use crate::api::daemon_server::Daemon as _;

        fn pairing_req<T>(body: T) -> tonic::Request<T> {
            let mut request = tonic::Request::new(body);
            request
                .extensions_mut()
                .insert(crate::tailnet::TailnetConnectInfo::for_pairing_test(
                    crate::devices::DeviceId::try_from("nPhone7CNTRL".to_owned()).unwrap(),
                    "phone.tail1.ts.net".to_owned(),
                ));
            request
        }

        let dir = tempfile::tempdir().unwrap();
        let devices_path = dir.path().join(crate::devices::FILE);
        let pairing = Arc::new(crate::pairing::PairingManager::new());
        let session = pairing.start().unwrap();
        let token = session.token.as_str().to_owned();

        let (core, _core_rx) = mpsc::sync_channel(1);
        let (layouts, _layouts_rx) = mpsc::sync_channel(1);
        let (flows, _flows_rx) = mpsc::sync_channel(1);
        let (review_watch, _rw_rx) = mpsc::sync_channel(1);
        let (orchestrators, _orch_rx) = mpsc::sync_channel(1);
        let bridges = Arc::new(crate::remote::Bridges::default());
        let forwards = Arc::new(crate::forwards::Forwards::new(
            Arc::clone(&bridges),
            core.clone(),
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
        ));
        let host = Arc::new(Host {
            started: SystemTime::now(),
            machine: None,
            folders: crate::transcripts::Folders::default(),
            core,
            watchers: Arc::default(),
            bridges,
            layouts,
            flows,
            review_watch,
            orchestrators,
            automations: mpsc::sync_channel(1).0,
            talk: crate::talk::TalkHandle::disconnected(),
            listings: Arc::default(),
            git_refresher: crate::git::Refresher::disconnected(),
            github_wake: crate::github::Wake::disconnected(),
            ask_sessions: Arc::new(crate::asks::SessionModes::in_memory()),
            chat_turns: Arc::default(),
            hardware: Arc::default(),
            sessions: Arc::default(),
            push_devices: Arc::new(crate::push_devices::PushDeviceStore::in_memory()),
            devices_file: Some(devices_path),
            pairing,
            tailnet_state: Arc::new(crate::tailnet::TailnetState::with_host(
                "desktop.tail1.ts.net",
            )),
            tailnet_wake: Arc::new(tokio::sync::Notify::new()),
            cloning: Arc::default(),
            promoting: Arc::default(),
            ack_posts: Arc::default(),
            forwards,
        });
        let service = OverTailnet(host);

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let start_err = service
                .start_pairing(tonic::Request::new(api::StartPairingRequest {}))
                .await
                .err()
                .unwrap();
            assert_eq!(start_err.code(), Code::PermissionDenied);

            let list_err = service
                .list_devices(tonic::Request::new(api::ListDevicesRequest {}))
                .await
                .unwrap_err();
            assert_eq!(list_err.code(), Code::PermissionDenied);

            let revoke_err = service
                .revoke_device(tonic::Request::new(api::RevokeDeviceRequest {
                    id: "nPhone7CNTRL".to_owned(),
                }))
                .await
                .unwrap_err();
            assert_eq!(revoke_err.code(), Code::PermissionDenied);

            assert_eq!(
                service
                    .watch_changes(pairing_req(api::WatchChangesRequest::default()))
                    .await
                    .unwrap_err()
                    .code(),
                Code::PermissionDenied
            );
            assert_eq!(
                service
                    .waiting(pairing_req(api::WaitingRequest::default()))
                    .await
                    .unwrap_err()
                    .code(),
                Code::PermissionDenied
            );
            assert_eq!(
                service
                    .answer(pairing_req(api::AnswerRequest::default()))
                    .await
                    .unwrap_err()
                    .code(),
                Code::PermissionDenied
            );
            assert_eq!(
                service
                    .list_flows(pairing_req(api::ListFlowsRequest::default()))
                    .await
                    .unwrap_err()
                    .code(),
                Code::PermissionDenied
            );
            assert_eq!(
                service
                    .talk_brief(pairing_req(api::TalkBriefRequest::default()))
                    .await
                    .unwrap_err()
                    .code(),
                Code::PermissionDenied
            );
            assert_eq!(
                service
                    .register_push_device(pairing_req(api::RegisterPushDeviceRequest::default()))
                    .await
                    .unwrap_err()
                    .code(),
                Code::PermissionDenied
            );

            let claimed = service
                .claim_pairing(pairing_req(api::ClaimPairingRequest { token }))
                .await
                .unwrap()
                .into_inner();
            assert_eq!(claimed.host, "desktop.tail1.ts.net");
        });
    }

    #[test]
    fn tailnet_gate_blocks_missing_info_and_non_claim_rpcs_for_pairing_only() {
        use tonic::codegen::http;
        use tower::Service as _;

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let echo = tower::service_fn(|_req: http::Request<tonic::body::Body>| async {
                Ok::<_, std::convert::Infallible>(http::Response::new(tonic::body::Body::empty()))
            });
            let mut gate = super::TailnetGate::new(echo);

            let unverified = http::Request::builder()
                .uri("/lune.v1.Daemon/WatchChanges")
                .body(tonic::body::Body::empty())
                .unwrap();
            let resp = gate.call(unverified).await.unwrap();
            assert_eq!(
                resp.headers()
                    .get("grpc-status")
                    .and_then(|v| v.to_str().ok()),
                Some("7")
            );

            let mut pairing_watch = http::Request::builder()
                .uri("/lune.v1.Daemon/WatchChanges")
                .body(tonic::body::Body::empty())
                .unwrap();
            pairing_watch.extensions_mut().insert(
                crate::tailnet::TailnetConnectInfo::for_pairing_test(
                    crate::devices::DeviceId::try_from("nPhone7CNTRL".to_owned()).unwrap(),
                    "phone.tail1.ts.net".to_owned(),
                ),
            );
            let resp = gate.call(pairing_watch).await.unwrap();
            assert_eq!(
                resp.headers()
                    .get("grpc-status")
                    .and_then(|v| v.to_str().ok()),
                Some("7")
            );

            let mut pairing_claim = http::Request::builder()
                .uri("/lune.v1.Daemon/ClaimPairing")
                .body(tonic::body::Body::empty())
                .unwrap();
            pairing_claim.extensions_mut().insert(
                crate::tailnet::TailnetConnectInfo::for_pairing_test(
                    crate::devices::DeviceId::try_from("nPhone7CNTRL".to_owned()).unwrap(),
                    "phone.tail1.ts.net".to_owned(),
                ),
            );
            let resp = gate.call(pairing_claim).await.unwrap();
            assert!(resp.headers().get("grpc-status").is_none());

            let mut allowed_watch = http::Request::builder()
                .uri("/lune.v1.Daemon/WatchChanges")
                .body(tonic::body::Body::empty())
                .unwrap();
            allowed_watch
                .extensions_mut()
                .insert(crate::tailnet::TailnetConnectInfo::for_test(
                    crate::devices::DeviceId::try_from("nPhone7CNTRL".to_owned()).unwrap(),
                ));
            let resp = gate.call(allowed_watch).await.unwrap();
            assert!(resp.headers().get("grpc-status").is_none());
        });
    }
}

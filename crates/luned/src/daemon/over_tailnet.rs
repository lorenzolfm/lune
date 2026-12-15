use std::fs;
use std::sync::Arc;
use std::time::SystemTime;

use lune_domain::projects::{Dir, Opens};
use lune_protocol::said::Said;
use tokio::task;
use tonic::{Request, Response, Status, Streaming};

use super::Host;
use super::status::{BridgeError, InvalidRequest, RequestField, TailnetOpensError, UnservedCall};
use crate::api::change_projects_request::Change;
use crate::api::daemon_server::Daemon;
use crate::api::{
    self, AnswerRequest, AskRequest, AskReviewRequest, ChangeProjectsRequest,
    ChangeProjectsResponse, CloneRepositoryRequest, CloseForwardRequest, CloseForwardResponse,
    ControlFlowRequest, CreateIssueRequest, DraftIssueRequest, FileIssueRequest, FlowStateResponse,
    FramesRequest, HardwareRequest, HardwareResponse, HoldSizeRequest, InfoResponse,
    InspectPullAckRequest, InspectReviewPostRequest, IssueRepositoriesRequest,
    IssueRepositoriesResponse, KeepChecksRequest, KeepImageRequest, KeepPrintedRequest,
    KeepPrintedResponse, ListAgentsResponse, ListContentsRequest, ListContentsResponse,
    ListFlowsRequest, ListFlowsResponse, ListForwardsRequest, ListForwardsResponse,
    ListGithubRepositoriesRequest, ListListeningPortsRequest, ListListeningPortsResponse,
    ListRepositoriesRequest, ListRepositoriesResponse, ListResumeRequest, ListResumeResponse,
    ListSkillsRequest, ListSkillsResponse, ListWorkRequest, MakeWorktreeRequest, NoteInputRequest,
    OpenForwardRequest, OpenForwardResponse, PasteRequest, PostPullAckRequest,
    PostReviewCommentsRequest, PruneRequest, PrunesRequest, ReadDiffRequest, RebaseRequest,
    ReloadResumeRequest, ReloadResumeResponse, ReportFlowStepRequest, ReportFlowStepResponse,
    SayRequest, SetFlowLimitsRequest, SetFlowLimitsResponse, ShowRequest, StartFlowRequest,
    StartReviewFixFlowRequest, StartReviewFlowRequest, TalkBriefRequest, TalkBriefResponse,
    TranscriptEndsRequest, TranscriptEndsResponse, TunnelFromClient, UnwatchReviewRequest,
    UnwatchReviewResponse, WaitingRequest, WaitingResponse, WatchReviewRequest,
};
use crate::mux::own::api::FromViewer;
use crate::remote::Destination;

pub(super) struct OverTailnet(pub(super) Arc<Host>);

fn unserved(call: &str) -> UnservedCall {
    let call = Said::new(call.to_owned()).expect("unserved call name is non-empty");
    UnservedCall::new(call)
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
            | Change::WakeView(_),
        ) => Ok(()),
        None => Err(unserved("ChangeProjects with no change")),
        Some(Change::AddProject(_)) => unserved_change("AddProject"),
        Some(Change::AddWorktree(_)) => unserved_change("AddWorktree"),
        Some(Change::Start(_)) => unserved_change("Start"),
        Some(Change::Join(_)) => unserved_change("Join"),
        Some(Change::Pull(_)) => unserved_change("Pull"),
        Some(Change::ForgetProject(_)) => unserved_change("ForgetProject"),
        Some(Change::CloseProject(_)) => unserved_change("CloseProject"),
        Some(Change::Bring(_)) => unserved_change("Bring"),
        Some(Change::ReviveView(_)) => unserved_change("ReviveView"),
    }
}

fn served_make_target(folder: Option<&str>) -> Result<(), UnservedCall> {
    if folder.is_some() {
        return Err(unserved("MakeWorktree in a folder"));
    }
    Ok(())
}

fn project_dirs(projects: &[api::Project]) -> Vec<Dir> {
    let mut dirs = Vec::new();
    for project in projects {
        if let Ok(dir) = Dir::parse(&project.dir) {
            dirs.push(dir);
        }
        match &project.holds {
            Some(api::project::Holds::Folder(worktree)) => {
                if let Ok(dir) = Dir::parse(&worktree.folder) {
                    dirs.push(dir);
                }
            }
            Some(api::project::Holds::Clone(clone)) => {
                for worktree in &clone.worktrees {
                    if let Ok(dir) = Dir::parse(&worktree.folder) {
                        dirs.push(dir);
                    }
                }
            }
            None => {}
        }
    }
    dirs
}

fn local_dir_served(requested: &Dir, registered: &[Dir]) -> bool {
    let Ok(canonical_requested) = fs::canonicalize(requested.as_path()) else {
        return false;
    };
    registered.iter().any(|dir| {
        fs::canonicalize(dir.as_path())
            .is_ok_and(|canonical| canonical_requested.starts_with(&canonical))
    })
}

fn remote_dir_served(requested: &Dir, registered: &[Dir]) -> bool {
    registered.iter().any(|dir| dir.below(requested).is_some())
}

impl OverTailnet {
    async fn served_dir(&self, call: &str, on: Option<&api::On>, dir: &str) -> Result<(), Status> {
        let requested = super::directory(dir)?;
        let denied = || Status::from(unserved(&format!("{call} outside a registered project")));
        let Some(api::On { destination }) = on else {
            let local = self
                .0
                .host_local()
                .await
                .map_err(|_| denied())?
                .into_local();
            let api::projects::Held::Kept(kept) = &local.projects else {
                return Err(denied());
            };
            let registered = project_dirs(&kept.projects);
            let allowed = task::spawn_blocking(move || local_dir_served(&requested, &registered))
                .await
                .unwrap_or(false);
            if !allowed {
                return Err(denied());
            }
            return Ok(());
        };
        let destination: Destination = destination
            .parse()
            .map_err(BridgeError::InvalidDestination)?;
        let snapshot = self.0.host_all().await.map_err(|_| denied())?;
        let projects = snapshot
            .remotes()
            .iter()
            .find(|remote| remote.destination == destination.as_str())
            .and_then(|remote| match remote.reached.as_ref() {
                Some(api::remote::Reached::Host(host)) => host.projects.as_ref(),
                _ => None,
            })
            .and_then(|projects| match projects.held.as_ref() {
                Some(api::projects::Held::Kept(kept)) => Some(kept.projects.as_slice()),
                _ => None,
            })
            .ok_or_else(denied)?;
        let registered = project_dirs(projects);
        if !remote_dir_served(&requested, &registered) {
            return Err(denied());
        }
        Ok(())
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
    type CreateIssueStream = <Host as Daemon>::CreateIssueStream;
    type DraftIssueStream = <Host as Daemon>::DraftIssueStream;
    type FileIssueStream = <Host as Daemon>::FileIssueStream;
    type FramesStream = <Host as Daemon>::FramesStream;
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
    type TunnelStream = <Host as Daemon>::TunnelStream;

    async fn answer(&self, request: Request<AnswerRequest>) -> Result<Response<()>, Status> {
        Daemon::answer(&*self.0, request).await
    }

    async fn ask(&self, request: Request<AskRequest>) -> Result<Response<Self::AskStream>, Status> {
        if request.get_ref().review_only {
            return Err(unserved("Ask review_only").into());
        }
        Daemon::ask(&*self.0, request).await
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
        served_change(request.get_ref().change.as_ref())?;
        Daemon::change_projects(&*self.0, request).await
    }

    async fn file_issue(
        &self,
        request: Request<FileIssueRequest>,
    ) -> Result<Response<Self::FileIssueStream>, Status> {
        let req = request.get_ref();
        self.served_dir("FileIssue", req.on.as_ref(), &req.dir)
            .await?;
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
        request: Request<IssueRepositoriesRequest>,
    ) -> Result<Response<IssueRepositoriesResponse>, Status> {
        let req = request.get_ref();
        self.served_dir("IssueRepositories", req.on.as_ref(), &req.dir)
            .await?;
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
        _: Request<api::NeedDoneRequest>,
    ) -> Result<Response<api::NeedDoneResponse>, Status> {
        Err(unserved("NeedDone").into())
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
        Daemon::talk_brief(&*self.0, request).await
    }

    async fn note_input(&self, _: Request<NoteInputRequest>) -> Result<Response<()>, Status> {
        Err(unserved("NoteInput").into())
    }

    async fn list_work(
        &self,
        request: Request<ListWorkRequest>,
    ) -> Result<Response<Self::ListWorkStream>, Status> {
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
        served_make_target(request.get_ref().folder.as_deref())?;
        served_opens(request.get_ref().opens.as_ref())?;
        Daemon::make_worktree(&*self.0, request).await
    }

    async fn prune(
        &self,
        request: Request<PruneRequest>,
    ) -> Result<Response<Self::PruneStream>, Status> {
        let req = request.get_ref();
        self.served_dir("Prune", req.on.as_ref(), &req.dir).await?;
        Daemon::prune(&*self.0, request).await
    }

    async fn prunes(
        &self,
        request: Request<PrunesRequest>,
    ) -> Result<Response<Self::PrunesStream>, Status> {
        let req = request.get_ref();
        self.served_dir("Prunes", req.on.as_ref(), &req.dir).await?;
        Daemon::prunes(&*self.0, request).await
    }

    async fn rebase(
        &self,
        request: Request<RebaseRequest>,
    ) -> Result<Response<Self::RebaseStream>, Status> {
        let req = request.get_ref();
        self.served_dir("Rebase", req.on.as_ref(), &req.dir).await?;
        Daemon::rebase(&*self.0, request).await
    }

    async fn waiting(
        &self,
        request: Request<WaitingRequest>,
    ) -> Result<Response<WaitingResponse>, Status> {
        Daemon::waiting(&*self.0, request).await
    }

    async fn watch(
        &self,
        request: Request<api::WatchRequest>,
    ) -> Result<Response<api::Host>, Status> {
        if request.get_ref().kept.is_some() {
            return Err(unserved("Watch as a daemon").into());
        }
        if request.get_ref().after.is_none() {
            self.0.talk.phone_opened(SystemTime::now());
        }
        Daemon::watch(&*self.0, request).await
    }

    async fn watch_changes(
        &self,
        request: Request<api::WatchChangesRequest>,
    ) -> Result<Response<api::WatchResponse>, Status> {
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

    async fn list_contents(
        &self,
        _: Request<ListContentsRequest>,
    ) -> Result<Response<ListContentsResponse>, Status> {
        Err(unserved("ListContents").into())
    }

    async fn transcript_ends(
        &self,
        _: Request<TranscriptEndsRequest>,
    ) -> Result<Response<TranscriptEndsResponse>, Status> {
        Err(unserved("TranscriptEnds").into())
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
        Daemon::start_flow(&*self.0, request).await
    }

    async fn start_review_flow(
        &self,
        request: Request<StartReviewFlowRequest>,
    ) -> Result<Response<FlowStateResponse>, Status> {
        Daemon::start_review_flow(&*self.0, request).await
    }

    async fn start_review_fix_flow(
        &self,
        request: Request<StartReviewFixFlowRequest>,
    ) -> Result<Response<FlowStateResponse>, Status> {
        Daemon::start_review_fix_flow(&*self.0, request).await
    }

    async fn control_flow(
        &self,
        request: Request<ControlFlowRequest>,
    ) -> Result<Response<FlowStateResponse>, Status> {
        Daemon::control_flow(&*self.0, request).await
    }

    async fn set_flow_limits(
        &self,
        request: Request<SetFlowLimitsRequest>,
    ) -> Result<Response<SetFlowLimitsResponse>, Status> {
        Daemon::set_flow_limits(&*self.0, request).await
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
        ];
        for change in &served {
            assert!(served_change(Some(change)).is_ok(), "{change:?}");
        }
        let unserved = [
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
        };
        let agent = opens(Some(Runs::Agent(prompted)));
        assert!(served_opens(Some(&agent)).is_ok());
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
                talk: crate::talk::TalkHandle::disconnected(),
                listings: Arc::default(),
                git_refresher,
                ask_sessions: Arc::new(crate::asks::SessionModes::in_memory()),
                hardware: Arc::default(),
                cloning: Arc::default(),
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
            let refused = [
                ("Info", device.info(()).await.map(drop)),
                ("ListAgents", device.list_agents(()).await.map(drop)),
                (
                    "ListSkills",
                    device
                        .list_skills(api::ListSkillsRequest::default())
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
                    "AskReview",
                    device
                        .ask_review(api::AskReviewRequest::default())
                        .await
                        .map(drop),
                ),
                (
                    "Ask review_only",
                    device
                        .ask(api::AskRequest {
                            review_only: true,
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
                (
                    "Watch as a daemon",
                    device
                        .watch(api::WatchRequest {
                            after: None,
                            kept: Some(true),
                            shown: false,
                        })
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
            let watched = device
                .watch(api::WatchRequest::default())
                .await
                .unwrap_err();
            assert_eq!((watched.code(), watched.message()), stopped);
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

    #[test]
    fn over_tailnet_frames_drops_copied_events_while_host_frames_forwards_them() {
        use std::pin::Pin;
        use std::time::Duration;

        use tokio_stream::{Stream, StreamExt as _};
        use tonic::{Request, Response, Status, Streaming};

        use crate::api::daemon_server::Daemon;
        use crate::api::frames_request::{Event as RequestEvent, Hello};
        use crate::api::{
            AnswerRequest, AskRequest, AskReviewRequest, ChangeProjectsRequest,
            ChangeProjectsResponse, CloneRepositoryRequest, ControlFlowRequest, CreateIssueRequest,
            DraftIssueRequest, FileIssueRequest, FlowStateResponse, HardwareRequest,
            HardwareResponse, InfoResponse, InspectPullAckRequest, IssueRepositoriesRequest,
            IssueRepositoriesResponse, KeepChecksRequest, KeepPrintedRequest, KeepPrintedResponse,
            ListAgentsResponse, ListContentsRequest, ListContentsResponse, ListFlowsRequest,
            ListFlowsResponse, ListGithubRepositoriesRequest, ListRepositoriesRequest,
            ListRepositoriesResponse, ListResumeRequest, ListResumeResponse, ListSkillsRequest,
            ListSkillsResponse, ListWorkRequest, MakeWorktreeRequest, On, PasteRequest,
            PostPullAckRequest, PruneRequest, PrunesRequest, ReadDiffRequest, RebaseRequest,
            ReloadResumeRequest, ReloadResumeResponse, SayRequest, SetFlowLimitsRequest,
            SetFlowLimitsResponse, StartFlowRequest, StartReviewFixFlowRequest,
            StartReviewFlowRequest, TranscriptEndsRequest, TranscriptEndsResponse, WaitingRequest,
            WaitingResponse,
        };
        use crate::client::{Older, Within};
        use crate::mux::own::api::{self as mux, ToViewer, to_viewer};
        use crate::remote::{Bridges, Destination, TestBridge};

        struct UpstreamFrames;

        type NeverStream<T> = Pin<Box<dyn Stream<Item = Result<T, Status>> + Send>>;

        #[tonic::async_trait]
        impl Daemon for UpstreamFrames {
            type AskReviewStream = <Host as Daemon>::AskReviewStream;
            type AskStream = <Host as Daemon>::AskStream;
            type CloneRepositoryStream = <Host as Daemon>::CloneRepositoryStream;
            type CreateIssueStream = <Host as Daemon>::CreateIssueStream;
            type DraftIssueStream = <Host as Daemon>::DraftIssueStream;
            type FileIssueStream = <Host as Daemon>::FileIssueStream;
            type FramesStream = NeverStream<ToViewer>;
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
                _: Request<AskRequest>,
            ) -> Result<Response<Self::AskStream>, Status> {
                Err(Status::unimplemented("unused"))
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
                Err(Status::unimplemented("unused"))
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
                Err(Status::unimplemented("unused"))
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
                _: Request<api::NeedDoneRequest>,
            ) -> Result<Response<api::NeedDoneResponse>, Status> {
                Err(Status::unimplemented("unused"))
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
            async fn list_work(
                &self,
                _: Request<ListWorkRequest>,
            ) -> Result<Response<Self::ListWorkStream>, Status> {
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
                Err(Status::unimplemented("unused"))
            }
            async fn prunes(
                &self,
                _: Request<PrunesRequest>,
            ) -> Result<Response<Self::PrunesStream>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn rebase(
                &self,
                _: Request<RebaseRequest>,
            ) -> Result<Response<Self::RebaseStream>, Status> {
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
            async fn list_contents(
                &self,
                _: Request<ListContentsRequest>,
            ) -> Result<Response<ListContentsResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn transcript_ends(
                &self,
                _: Request<TranscriptEndsRequest>,
            ) -> Result<Response<TranscriptEndsResponse>, Status> {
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
                    .add_service(DaemonServer::new(UpstreamFrames))
                    .serve_with_incoming(upstream_incoming),
            );
            let upstream_channel = Endpoint::from_static("http://upstream")
                .connect_with_connector(service_fn(move |_: Uri| {
                    let socket = upstream_socket.clone();
                    async move { UnixStream::connect(socket).await.map(TokioIo::new) }
                }))
                .await
                .unwrap();
            let upstream = DaemonClient::new(Older::new(
                Within::new(upstream_channel, Duration::from_secs(5), |_| {
                    Status::deadline_exceeded("upstream timed out")
                }),
                "luned",
            ));

            let bridges = Arc::new(Bridges::default());
            let far: Destination = "far".parse().unwrap();
            let bridge = TestBridge::new(Arc::clone(&bridges), far);
            bridge.connected(upstream);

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
                    talk: crate::talk::TalkHandle::disconnected(),
                    listings: Arc::default(),
                    git_refresher: crate::git::Refresher::disconnected(),
                    ask_sessions: Arc::new(crate::asks::SessionModes::in_memory()),
                    hardware: Arc::default(),
                    cloning: Arc::default(),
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
    fn local_and_remote_dir_scoping_blocks_unregistered_siblings_and_symlink_escapes() {
        use std::os::unix::fs::symlink;

        use lune_domain::projects::Dir;

        use super::{local_dir_served, project_dirs, remote_dir_served};

        let temp = tempfile::tempdir().unwrap();
        let proj = temp.path().join("proj");
        let proj_sub = proj.join("nested");
        let worktree = temp.path().join("wt-outside");
        let sibling = temp.path().join("proj-evil");
        let unreg = temp.path().join("unregistered");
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
        let registered = project_dirs(&projects);

        assert!(local_dir_served(&dir_of(&proj), &registered));
        assert!(local_dir_served(&dir_of(&proj_sub), &registered));
        assert!(local_dir_served(&dir_of(&worktree), &registered));
        assert!(!local_dir_served(&dir_of(&sibling), &registered));
        assert!(!local_dir_served(&dir_of(&unreg), &registered));
        assert!(!local_dir_served(&dir_of(&escape), &registered));
        assert!(!local_dir_served(
            &dir_of(&temp.path().join("does-not-exist")),
            &registered
        ));

        assert!(remote_dir_served(&dir_of(&proj), &registered));
        assert!(remote_dir_served(&dir_of(&proj_sub), &registered));
        assert!(remote_dir_served(&dir_of(&worktree), &registered));
        assert!(!remote_dir_served(&dir_of(&sibling), &registered));
        assert!(!remote_dir_served(&dir_of(&unreg), &registered));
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
                    .env("GIT_AUTHOR_NAME", "Test")
                    .env("GIT_AUTHOR_EMAIL", "test@example.com")
                    .env("GIT_COMMITTER_NAME", "Test")
                    .env("GIT_COMMITTER_EMAIL", "test@example.com")
                    .status()
                    .unwrap();
                assert!(status.success(), "git {args:?} failed");
            };
            run(&["init", "-b", "main"]);
            run(&["remote", "add", "origin", remote_url]);
            std::fs::write(path.join("README.md"), "hello\n").unwrap();
            run(&["add", "README.md"]);
            run(&["commit", "-m", "initial"]);
        }

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let folder = tempfile::tempdir().unwrap();
            let unreg_path = folder.path().join("unregistered");
            let reg_path = folder.path().join("registered");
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
                    talk: crate::talk::TalkHandle::disconnected(),
                    listings: Arc::default(),
                    git_refresher: crate::git::Refresher::disconnected(),
                    ask_sessions: Arc::new(crate::asks::SessionModes::in_memory()),
                    hardware: Arc::default(),
                    cloning: Arc::default(),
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

            // Zero registered projects: OverTailnet denies all five RPCs + MakeWorktree(folder).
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
            assert_eq!(
                device
                    .file_issue(api::FileIssueRequest {
                        on: None,
                        dir: unreg_repo.clone(),
                        ..Default::default()
                    })
                    .await
                    .unwrap_err()
                    .code(),
                Code::PermissionDenied
            );

            // Local Unix socket (Host) still serves unregistered directories.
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

            // Register reg_repo in core.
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

            // Unregistered path and symlink escape remain denied.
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
                assert_eq!(
                    device
                        .file_issue(api::FileIssueRequest {
                            on: None,
                            dir: denied_dir.clone(),
                            ..Default::default()
                        })
                        .await
                        .unwrap_err()
                        .code(),
                    Code::PermissionDenied,
                    "file_issue for {denied_dir}"
                );
            }

            // Registered project passes OverTailnet for all five RPCs.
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

            // FileIssue passes the OverTailnet dir guard and reaches Host validation.
            let file_issue = device
                .file_issue(api::FileIssueRequest {
                    on: None,
                    dir: reg_repo.clone(),
                    ..Default::default()
                })
                .await
                .unwrap_err();
            assert_eq!(file_issue.code(), Code::InvalidArgument);

            // When project state is unkept, OverTailnet fails closed with PermissionDenied.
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
        use std::pin::Pin;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::Duration;

        use tokio_stream::Stream;
        use tonic::{Request, Response, Status, Streaming};

        use crate::api::daemon_server::Daemon;
        use crate::api::{
            AnswerRequest, AskRequest, AskReviewRequest, ChangeProjectsRequest,
            ChangeProjectsResponse, CloneRepositoryRequest, ControlFlowRequest, CreateIssueRequest,
            DraftIssueRequest, FileIssueRequest, FileIssueResponse, FlowStateResponse,
            HardwareRequest, HardwareResponse, InfoResponse, InspectPullAckRequest,
            IssueRepositoriesRequest, IssueRepositoriesResponse, KeepChecksRequest,
            KeepPrintedRequest, KeepPrintedResponse, ListAgentsResponse, ListContentsRequest,
            ListContentsResponse, ListFlowsRequest, ListFlowsResponse,
            ListGithubRepositoriesRequest, ListRepositoriesRequest, ListRepositoriesResponse,
            ListResumeRequest, ListResumeResponse, ListSkillsRequest, ListSkillsResponse,
            ListWorkRequest, MakeWorktreeRequest, On, PasteRequest, PostPullAckRequest,
            PruneRequest, PruneResponse, PrunesRequest, PrunesResponse, ReadDiffRequest,
            RebaseRequest, RebaseResponse, ReloadResumeRequest, ReloadResumeResponse, SayRequest,
            SetFlowLimitsRequest, SetFlowLimitsResponse, StartFlowRequest,
            StartReviewFixFlowRequest, StartReviewFlowRequest, TranscriptEndsRequest,
            TranscriptEndsResponse, WaitingRequest, WaitingResponse,
        };
        use crate::client::{Older, Within};
        use crate::core::{self, Command, Wakes};
        use crate::remote::{Bridges, Destination, Line, Named, Reached, TestBridge};

        type BoxStream<T> = Pin<Box<dyn Stream<Item = Result<T, Status>> + Send>>;

        struct UpstreamScoped {
            calls: Arc<AtomicUsize>,
        }

        #[tonic::async_trait]
        impl Daemon for UpstreamScoped {
            type AskReviewStream = <Host as Daemon>::AskReviewStream;
            type AskStream = <Host as Daemon>::AskStream;
            type CloneRepositoryStream = <Host as Daemon>::CloneRepositoryStream;
            type CreateIssueStream = <Host as Daemon>::CreateIssueStream;
            type DraftIssueStream = <Host as Daemon>::DraftIssueStream;
            type FileIssueStream = BoxStream<FileIssueResponse>;
            type FramesStream = <Host as Daemon>::FramesStream;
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
            type PruneStream = BoxStream<PruneResponse>;
            type PrunesStream = BoxStream<PrunesResponse>;
            type ReadDiffStream = <Host as Daemon>::ReadDiffStream;
            type RebaseStream = BoxStream<RebaseResponse>;
            type ShowStream = <Host as Daemon>::ShowStream;
            type TunnelStream = <Host as Daemon>::TunnelStream;

            async fn issue_repositories(
                &self,
                _: Request<IssueRepositoriesRequest>,
            ) -> Result<Response<IssueRepositoriesResponse>, Status> {
                self.calls.fetch_add(1, Ordering::SeqCst);
                Ok(Response::new(IssueRepositoriesResponse::default()))
            }

            async fn prunes(
                &self,
                _: Request<PrunesRequest>,
            ) -> Result<Response<Self::PrunesStream>, Status> {
                self.calls.fetch_add(1, Ordering::SeqCst);
                Ok(Response::new(Box::pin(tokio_stream::once(Ok(
                    PrunesResponse::default(),
                )))))
            }

            async fn prune(
                &self,
                _: Request<PruneRequest>,
            ) -> Result<Response<Self::PruneStream>, Status> {
                self.calls.fetch_add(1, Ordering::SeqCst);
                Ok(Response::new(Box::pin(tokio_stream::once(Ok(
                    PruneResponse::default(),
                )))))
            }

            async fn rebase(
                &self,
                _: Request<RebaseRequest>,
            ) -> Result<Response<Self::RebaseStream>, Status> {
                self.calls.fetch_add(1, Ordering::SeqCst);
                Ok(Response::new(Box::pin(tokio_stream::once(Ok(
                    RebaseResponse::default(),
                )))))
            }

            async fn file_issue(
                &self,
                _: Request<FileIssueRequest>,
            ) -> Result<Response<Self::FileIssueStream>, Status> {
                self.calls.fetch_add(1, Ordering::SeqCst);
                Ok(Response::new(Box::pin(tokio_stream::once(Ok(
                    FileIssueResponse::default(),
                )))))
            }

            async fn frames(
                &self,
                _: Request<Streaming<FramesRequest>>,
            ) -> Result<Response<Self::FramesStream>, Status> {
                Err(Status::unimplemented("unused"))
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
                _: Request<AskRequest>,
            ) -> Result<Response<Self::AskStream>, Status> {
                Err(Status::unimplemented("unused"))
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
                _: Request<api::NeedDoneRequest>,
            ) -> Result<Response<api::NeedDoneResponse>, Status> {
                Err(Status::unimplemented("unused"))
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
            async fn list_work(
                &self,
                _: Request<ListWorkRequest>,
            ) -> Result<Response<Self::ListWorkStream>, Status> {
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
            async fn list_contents(
                &self,
                _: Request<ListContentsRequest>,
            ) -> Result<Response<ListContentsResponse>, Status> {
                Err(Status::unimplemented("unused"))
            }
            async fn transcript_ends(
                &self,
                _: Request<TranscriptEndsRequest>,
            ) -> Result<Response<TranscriptEndsResponse>, Status> {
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
                    .add_service(DaemonServer::new(UpstreamScoped {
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
            let upstream = DaemonClient::new(Older::new(
                Within::new(upstream_channel, Duration::from_secs(5), |_| {
                    Status::deadline_exceeded("upstream timed out")
                }),
                "luned",
            ));

            let bridges = Arc::new(Bridges::default());
            let far: Destination = "far".parse().unwrap();
            let bridge = TestBridge::new(Arc::clone(&bridges), far.clone());
            bridge.connected(upstream);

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
            let (answer, answered) = tokio::sync::oneshot::channel();
            core.send(Command::Remote {
                destination: far.clone(),
                reached: Reached::Host(remote_host),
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
                talk: crate::talk::TalkHandle::disconnected(),
                listings: Arc::default(),
                git_refresher: crate::git::Refresher::disconnected(),
                ask_sessions: Arc::new(crate::asks::SessionModes::in_memory()),
                hardware: Arc::default(),
                cloning: Arc::default(),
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

            // Unregistered remote dirs and prefix collisions are denied before reaching upstream.
            for denied_dir in ["/remote/secret", "/remote/app-secret"] {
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
                assert_eq!(
                    device
                        .file_issue(FileIssueRequest {
                            on: on_far(),
                            dir: denied_dir.to_owned(),
                            words: "bug".to_owned(),
                            repository: "owner/repo".to_owned(),
                            harness: None,
                        })
                        .await
                        .unwrap_err()
                        .code(),
                    Code::PermissionDenied
                );
            }
            // Unknown destination fails closed with PermissionDenied.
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

            // Registered project root and worktree on the bridged host succeed and forward.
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
                device
                    .file_issue(FileIssueRequest {
                        on: on_far(),
                        dir: allowed_dir.to_owned(),
                        words: "bug".to_owned(),
                        repository: "owner/repo".to_owned(),
                        harness: None,
                    })
                    .await
                    .unwrap();
            }
            assert_eq!(calls.load(Ordering::SeqCst), 10);

            // When the remote host is no longer reached, OverTailnet fails closed.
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
}

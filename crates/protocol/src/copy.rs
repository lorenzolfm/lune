use std::borrow::Cow;
use std::fmt;

pub const BANNED_TERMS: &[&str] = &[
    "luned",
    "lune-mux",
    "the core",
    "review.json",
    "asking panicked",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PaneState {
    SessionEnded,
    Reconnecting,
    ActionRefused,
    UnexpectedOutput,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ActionKind {
    CreateWorktree,
    PullBranch,
    Rename,
    Move,
    Close,
    RestoreView,
    ListWork,
    ListReviews,
    UnwatchReview,
    HideReview,
    UnhideReview,
    LoadChanges,
    RunFlow,
    SleepView,
    WakeView,
    ResolveNeed,
    UpdateAutomation,
    RunAutomation,
    LoadAutomation,
    StartOrchestrator,
    ListOvernightQueue,
    ListLanded,
    ListInboxEnded,
    RemoveOvernightOrder,
    ClearOvernightOrders,
}

impl ActionKind {
    #[must_use]
    pub const fn phrase(self) -> &'static str {
        match self {
            ActionKind::CreateWorktree => "create the worktree",
            ActionKind::PullBranch => "pull the branch",
            ActionKind::Rename => "rename the item",
            ActionKind::Move => "move the item",
            ActionKind::Close => "close the item",
            ActionKind::RestoreView => "restore the view",
            ActionKind::ListWork => "list work items",
            ActionKind::ListReviews => "list reviews",
            ActionKind::UnwatchReview => "stop watching the review",
            ActionKind::HideReview => "hide the review",
            ActionKind::UnhideReview => "show the review",
            ActionKind::LoadChanges => "load changes",
            ActionKind::RunFlow => "run the flow",
            ActionKind::SleepView => "put the view to sleep",
            ActionKind::WakeView => "wake the view",
            ActionKind::ResolveNeed => "mark the need done",
            ActionKind::UpdateAutomation => "update the automation",
            ActionKind::RunAutomation => "run the automation",
            ActionKind::LoadAutomation => "load the automation",
            ActionKind::StartOrchestrator => "start the orchestrator",
            ActionKind::ListOvernightQueue => "list the overnight queue",
            ActionKind::ListLanded => "list what landed today",
            ActionKind::ListInboxEnded => "list finished agents",
            ActionKind::RemoveOvernightOrder => "remove the overnight order",
            ActionKind::ClearOvernightOrders => "clear the overnight orders",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ServiceState {
    NotRunning,
    Unreachable,
    TimedOut { secs: u64 },
    StartFailed,
    VersionMismatch,
    VersionAhead,
    ConnectionLost,
    FocusRefused,
    RequestRefused,
    UnexpectedResponse,
    RequestFailed(ActionKind),
    RequestUnconfirmed(ActionKind),
    ProjectUnavailable,
    AgentUnavailable,
    WorktreesUnavailable,
    ActionFailedTitle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WorktreeOp {
    UnexpectedOpen,
    UnexpectedCreate,
    UnexpectedResponse,
    InvalidId,
    UpdateFailed,
    ProjectsUnavailable,
    MissingResult,
    ShellOpened,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ReviewPostState {
    Checking,
    HeadMovedAfterConfirm,
    ReviewChanged,
    ReviewChangedCli,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum UpdateState {
    ServiceRestarting,
    ServiceRestartingKeepTerminals,
    TerminalsRestarting,
    TerminalsUpdated,
    TerminalsUpToDate,
    TerminalsNotRunning,
    TerminalsStatusUnknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CatalogEntry {
    Pane(PaneState),
    Service(ServiceState),
    Worktree(WorktreeOp),
    ReviewPost(ReviewPostState),
    Update(UpdateState),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CopyMessage {
    summary: Cow<'static, str>,
    hint: Cow<'static, str>,
}

impl CopyMessage {
    #[must_use]
    pub const fn borrowed(summary: &'static str, hint: &'static str) -> Self {
        Self {
            summary: Cow::Borrowed(summary),
            hint: Cow::Borrowed(hint),
        }
    }

    #[must_use]
    pub fn owned(summary: String, hint: &'static str) -> Self {
        Self {
            summary: Cow::Owned(summary),
            hint: Cow::Borrowed(hint),
        }
    }

    #[must_use]
    pub fn summary(&self) -> &str {
        &self.summary
    }

    #[must_use]
    pub fn hint(&self) -> &str {
        &self.hint
    }

    #[must_use]
    pub fn render(&self) -> String {
        let summary = self.summary.trim_end_matches('.');
        let hint = self.hint.trim();
        if hint.is_empty() {
            return format!("{summary}.");
        }
        format!("{summary}. {hint}")
    }
}

impl fmt::Display for CopyMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.render())
    }
}

#[must_use]
pub fn format(entry: CatalogEntry) -> CopyMessage {
    match entry {
        CatalogEntry::Pane(state) => format_pane(state),
        CatalogEntry::Service(state) => format_service(state),
        CatalogEntry::Worktree(op) => format_worktree(op),
        CatalogEntry::ReviewPost(state) => format_review_post(state),
        CatalogEntry::Update(state) => format_update(state),
    }
}

#[must_use]
pub fn has_banned_term(text: &str) -> Option<&'static str> {
    let lower = text.to_ascii_lowercase();
    BANNED_TERMS
        .iter()
        .copied()
        .find(|term| lower.contains(term))
}

#[must_use]
pub fn has_debug_braces(text: &str) -> bool {
    text.contains('{') || text.contains('}')
}

fn format_pane(state: PaneState) -> CopyMessage {
    match state {
        PaneState::SessionEnded => CopyMessage::borrowed(
            "Terminal session ended",
            "Close this pane or open a new terminal to continue.",
        ),
        PaneState::Reconnecting => CopyMessage::borrowed(
            "Reconnecting to terminal",
            "Wait a moment, or reopen the pane if it does not return.",
        ),
        PaneState::ActionRefused => CopyMessage::borrowed(
            "Terminal action was refused",
            "Try again, or check the logs for details.",
        ),
        PaneState::UnexpectedOutput => CopyMessage::borrowed(
            "Terminal sent an unexpected update",
            "Reconnecting automatically. Check the logs if this repeats.",
        ),
    }
}

fn format_service(state: ServiceState) -> CopyMessage {
    match state {
        ServiceState::NotRunning => CopyMessage::borrowed(
            "Background service is not running",
            "Run `lune` to start it.",
        ),
        ServiceState::Unreachable => CopyMessage::borrowed(
            "Could not connect to the background service",
            "Try again, or run with `--verbose` and check the logs for details.",
        ),
        ServiceState::TimedOut { secs } => CopyMessage::owned(
            format!("Background service did not respond within {secs}s"),
            "Try again, or check the logs for details.",
        ),
        ServiceState::StartFailed => CopyMessage::borrowed(
            "Background service failed to start",
            "Try again, or run with `--verbose` and check the logs for details.",
        ),
        ServiceState::VersionMismatch => CopyMessage::borrowed(
            "Running background service is incompatible with this version of Lune",
            "Run `lune update` to align versions, or pass `--verbose` for details.",
        ),
        ServiceState::VersionAhead => CopyMessage::borrowed(
            "A newer background service is already running",
            "Update Lune, or run with `--verbose` to see how to stop the running service.",
        ),
        ServiceState::ConnectionLost => CopyMessage::borrowed(
            "Connection to the background service was lost",
            "Lune will reconnect automatically. Try again in a moment.",
        ),
        ServiceState::FocusRefused => CopyMessage::borrowed(
            "Could not change pane focus",
            "Try selecting the pane again.",
        ),
        ServiceState::RequestRefused => CopyMessage::borrowed(
            "Background service refused the request",
            "Try again, or check the logs for details.",
        ),
        ServiceState::UnexpectedResponse => CopyMessage::borrowed(
            "Received an unexpected response from the background service",
            "Try again, or check the logs for details.",
        ),
        ServiceState::RequestFailed(action) => CopyMessage::owned(
            format!("Could not {}", action.phrase()),
            "Try again, or check the logs for details.",
        ),
        ServiceState::RequestUnconfirmed(action) => CopyMessage::owned(
            format!("Could not confirm the request to {}", action.phrase()),
            "Check whether it was done before trying again.",
        ),
        ServiceState::ProjectUnavailable => CopyMessage::borrowed(
            "Project unavailable",
            "It may have been closed or removed. Refresh the list to check.",
        ),
        ServiceState::AgentUnavailable => CopyMessage::borrowed(
            "Agent unavailable",
            "The session may have ended. Return to the project list to check.",
        ),
        ServiceState::WorktreesUnavailable => CopyMessage::borrowed(
            "Worktrees could not be loaded",
            "Try refreshing, or check the connection to this machine.",
        ),
        ServiceState::ActionFailedTitle => CopyMessage::borrowed(
            "Action failed",
            "Try again, or check the connection and logs.",
        ),
    }
}

fn format_worktree(op: WorktreeOp) -> CopyMessage {
    match op {
        WorktreeOp::UnexpectedOpen => CopyMessage::borrowed(
            "Could not confirm the worktree update",
            "Refresh the workspace, or check the logs for details.",
        ),
        WorktreeOp::UnexpectedCreate => CopyMessage::borrowed(
            "Could not confirm the worktree change",
            "Refresh the workspace, or check the logs for details.",
        ),
        WorktreeOp::UnexpectedResponse => CopyMessage::borrowed(
            "Could not read the worktree response",
            "Try again, or check the logs for details.",
        ),
        WorktreeOp::InvalidId => CopyMessage::borrowed(
            "Received an invalid worktree identifier",
            "Try again, or check the logs for details.",
        ),
        WorktreeOp::UpdateFailed => CopyMessage::borrowed(
            "Could not update the worktree",
            "Try again, or check the logs for details.",
        ),
        WorktreeOp::ProjectsUnavailable => CopyMessage::borrowed(
            "Projects are currently unavailable",
            "Check the logs for details, or run `lune update` if versions are out of sync.",
        ),
        WorktreeOp::MissingResult => CopyMessage::borrowed(
            "Worktree operation returned no result",
            "Try again, or check the logs for details.",
        ),
        WorktreeOp::ShellOpened => CopyMessage::borrowed(
            "Created the worktree with a shell instead of an agent",
            "Open the terminal to start working.",
        ),
    }
}

fn format_review_post(state: ReviewPostState) -> CopyMessage {
    match state {
        ReviewPostState::Checking => CopyMessage::borrowed(
            "Checking review findings and pull request status",
            "Wait a moment while GitHub is queried.",
        ),
        ReviewPostState::HeadMovedAfterConfirm => CopyMessage::borrowed(
            "Review may have been posted, because the pull request head moved again",
            "Check the pull request on GitHub before trying again.",
        ),
        ReviewPostState::ReviewChanged => CopyMessage::borrowed(
            "Review findings changed since inspection",
            "Reopen to review the updated comments.",
        ),
        ReviewPostState::ReviewChangedCli => CopyMessage::borrowed(
            "Review findings changed before confirmation",
            "Re-run to review the updated comments. Every finding remains unposted.",
        ),
    }
}

fn format_update(state: UpdateState) -> CopyMessage {
    match state {
        UpdateState::ServiceRestarting => CopyMessage::borrowed(
            "Background service restarts",
            "Wait a moment for the update to complete.",
        ),
        UpdateState::ServiceRestartingKeepTerminals => CopyMessage::borrowed(
            "Background service restarts while open terminals keep running",
            "Wait a moment for the update to complete.",
        ),
        UpdateState::TerminalsRestarting => CopyMessage::borrowed(
            "Terminal sessions restart and agents resume automatically",
            "Wait a moment for sessions to reconnect.",
        ),
        UpdateState::TerminalsUpdated => CopyMessage::borrowed(
            "Terminal service updated; every terminal restarts and agents resume",
            "Wait a moment for sessions to reconnect.",
        ),
        UpdateState::TerminalsUpToDate => CopyMessage::borrowed(
            "Terminal service is already up to date and keeps running",
            "No further action is needed.",
        ),
        UpdateState::TerminalsNotRunning => CopyMessage::borrowed(
            "No terminal service is running; the next session will use the new version",
            "Open a terminal whenever you are ready.",
        ),
        UpdateState::TerminalsStatusUnknown => CopyMessage::borrowed(
            "Could not confirm whether the terminal service updated",
            "Run `lune info` or check the logs to verify the active version.",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all_entries() -> Vec<CatalogEntry> {
        vec![
            CatalogEntry::Pane(PaneState::SessionEnded),
            CatalogEntry::Pane(PaneState::Reconnecting),
            CatalogEntry::Pane(PaneState::ActionRefused),
            CatalogEntry::Pane(PaneState::UnexpectedOutput),
            CatalogEntry::Service(ServiceState::NotRunning),
            CatalogEntry::Service(ServiceState::Unreachable),
            CatalogEntry::Service(ServiceState::TimedOut { secs: 5 }),
            CatalogEntry::Service(ServiceState::StartFailed),
            CatalogEntry::Service(ServiceState::VersionMismatch),
            CatalogEntry::Service(ServiceState::VersionAhead),
            CatalogEntry::Service(ServiceState::ConnectionLost),
            CatalogEntry::Service(ServiceState::FocusRefused),
            CatalogEntry::Service(ServiceState::RequestRefused),
            CatalogEntry::Service(ServiceState::UnexpectedResponse),
            CatalogEntry::Service(ServiceState::RequestFailed(ActionKind::CreateWorktree)),
            CatalogEntry::Service(ServiceState::RequestFailed(ActionKind::PullBranch)),
            CatalogEntry::Service(ServiceState::RequestFailed(ActionKind::Rename)),
            CatalogEntry::Service(ServiceState::RequestFailed(ActionKind::Move)),
            CatalogEntry::Service(ServiceState::RequestFailed(ActionKind::Close)),
            CatalogEntry::Service(ServiceState::RequestFailed(ActionKind::RestoreView)),
            CatalogEntry::Service(ServiceState::RequestFailed(ActionKind::ListWork)),
            CatalogEntry::Service(ServiceState::RequestFailed(ActionKind::ListReviews)),
            CatalogEntry::Service(ServiceState::RequestFailed(ActionKind::UnwatchReview)),
            CatalogEntry::Service(ServiceState::RequestFailed(ActionKind::HideReview)),
            CatalogEntry::Service(ServiceState::RequestFailed(ActionKind::UnhideReview)),
            CatalogEntry::Service(ServiceState::RequestFailed(ActionKind::LoadChanges)),
            CatalogEntry::Service(ServiceState::RequestFailed(ActionKind::RunFlow)),
            CatalogEntry::Service(ServiceState::RequestFailed(ActionKind::SleepView)),
            CatalogEntry::Service(ServiceState::RequestFailed(ActionKind::WakeView)),
            CatalogEntry::Service(ServiceState::RequestFailed(ActionKind::ResolveNeed)),
            CatalogEntry::Service(ServiceState::RequestFailed(ActionKind::UpdateAutomation)),
            CatalogEntry::Service(ServiceState::RequestFailed(ActionKind::RunAutomation)),
            CatalogEntry::Service(ServiceState::RequestFailed(ActionKind::LoadAutomation)),
            CatalogEntry::Service(ServiceState::RequestFailed(ActionKind::StartOrchestrator)),
            CatalogEntry::Service(ServiceState::RequestFailed(ActionKind::ListOvernightQueue)),
            CatalogEntry::Service(ServiceState::RequestFailed(ActionKind::ListLanded)),
            CatalogEntry::Service(ServiceState::RequestFailed(ActionKind::ListInboxEnded)),
            CatalogEntry::Service(ServiceState::RequestFailed(
                ActionKind::RemoveOvernightOrder,
            )),
            CatalogEntry::Service(ServiceState::RequestFailed(
                ActionKind::ClearOvernightOrders,
            )),
            CatalogEntry::Service(ServiceState::RequestUnconfirmed(ActionKind::Rename)),
            CatalogEntry::Service(ServiceState::ProjectUnavailable),
            CatalogEntry::Service(ServiceState::AgentUnavailable),
            CatalogEntry::Service(ServiceState::WorktreesUnavailable),
            CatalogEntry::Service(ServiceState::ActionFailedTitle),
            CatalogEntry::Worktree(WorktreeOp::UnexpectedOpen),
            CatalogEntry::Worktree(WorktreeOp::UnexpectedCreate),
            CatalogEntry::Worktree(WorktreeOp::UnexpectedResponse),
            CatalogEntry::Worktree(WorktreeOp::InvalidId),
            CatalogEntry::Worktree(WorktreeOp::UpdateFailed),
            CatalogEntry::Worktree(WorktreeOp::ProjectsUnavailable),
            CatalogEntry::Worktree(WorktreeOp::MissingResult),
            CatalogEntry::Worktree(WorktreeOp::ShellOpened),
            CatalogEntry::ReviewPost(ReviewPostState::Checking),
            CatalogEntry::ReviewPost(ReviewPostState::HeadMovedAfterConfirm),
            CatalogEntry::ReviewPost(ReviewPostState::ReviewChanged),
            CatalogEntry::ReviewPost(ReviewPostState::ReviewChangedCli),
            CatalogEntry::Update(UpdateState::ServiceRestarting),
            CatalogEntry::Update(UpdateState::ServiceRestartingKeepTerminals),
            CatalogEntry::Update(UpdateState::TerminalsRestarting),
            CatalogEntry::Update(UpdateState::TerminalsUpdated),
            CatalogEntry::Update(UpdateState::TerminalsUpToDate),
            CatalogEntry::Update(UpdateState::TerminalsNotRunning),
            CatalogEntry::Update(UpdateState::TerminalsStatusUnknown),
        ]
    }

    #[test]
    fn every_catalog_entry_has_plain_summary_and_recovery_hint_without_banned_jargon() {
        for entry in all_entries() {
            let message = format(entry);
            assert!(
                !message.summary().trim().is_empty(),
                "empty summary for {entry:?}"
            );
            assert!(
                !message.hint().trim().is_empty(),
                "empty hint for {entry:?}"
            );
            let rendered = message.render();
            assert_eq!(
                has_banned_term(&rendered),
                None,
                "banned term in {entry:?}: {rendered}"
            );
            assert!(
                !has_debug_braces(&rendered),
                "debug braces in {entry:?}: {rendered}"
            );
        }
    }

    #[test]
    fn banned_term_and_debug_brace_detectors_catch_regressions() {
        assert_eq!(has_banned_term("luned did not answer"), Some("luned"));
        assert_eq!(
            has_banned_term("lost: LUNE-MUX no longer holds it"),
            Some("lune-mux")
        );
        assert_eq!(
            has_banned_term("the core can't read answer"),
            Some("the core")
        );
        assert_eq!(
            has_banned_term("review.json changed on disk"),
            Some("review.json")
        );
        assert_eq!(
            has_banned_term("could not ask: asking panicked"),
            Some("asking panicked")
        );
        assert_eq!(has_banned_term("Terminal session ended."), None);
        assert!(has_debug_braces("Some(Worktree { id: 1 })"));
        assert!(!has_debug_braces("Could not update the worktree."));
    }
}

use std::fmt::Write as _;
use std::path::Path;
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use clap::ValueEnum;
use lune_domain::agent::Harness;
use luned::api::{On, SearchSessionsRequest};
use luned::sessions::{SessionScope, SessionSummary};
use luned::{Destination, Shared};
use serde::Serialize;

use crate::commands::causes;
use crate::daemon;

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum Scope {
    Workspace,
    Project,
    All,
}

impl Scope {
    #[must_use]
    const fn to_session_scope(self) -> SessionScope {
        match self {
            Scope::Workspace => SessionScope::Workspace,
            Scope::Project => SessionScope::Project,
            Scope::All => SessionScope::All,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum SearchHarness {
    Claude,
    Pi,
    Agy,
    Codex,
}

impl SearchHarness {
    #[must_use]
    const fn to_harness(self) -> Harness {
        match self {
            SearchHarness::Claude => Harness::ClaudeCode,
            SearchHarness::Pi => Harness::Pi,
            SearchHarness::Agy => Harness::Antigravity,
            SearchHarness::Codex => Harness::Codex,
        }
    }
}

#[derive(Debug, Serialize)]
struct JsonSession {
    session_id: String,
    harness: String,
    cwd: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    first_prompt: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    latest_reply: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    snippet: Option<String>,
    last_activity_secs: u64,
    match_count: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    worktree_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    project_name: Option<String>,
    live: bool,
    resume_command: String,
}

impl JsonSession {
    fn from_summary(summary: &SessionSummary) -> Self {
        let last_activity_secs = summary
            .last_activity
            .duration_since(UNIX_EPOCH)
            .map_or(0, |dur| dur.as_secs());
        let resume_command = summary
            .harness
            .resume_argv(summary.session_id.as_str())
            .join(" ");
        Self {
            session_id: summary.session_id.as_str().to_owned(),
            harness: summary.harness.program().to_owned(),
            cwd: summary.cwd.clone(),
            title: summary.title.clone(),
            first_prompt: summary.first_prompt.clone(),
            latest_reply: summary.latest_reply.clone(),
            snippet: summary.snippet.clone(),
            last_activity_secs,
            match_count: summary.match_count,
            worktree_name: summary.worktree_name.clone(),
            project_name: summary.project_name.clone(),
            live: summary.live,
            resume_command,
        }
    }
}

pub struct SearchArgs<'a> {
    pub query: &'a str,
    pub scope: Scope,
    pub harness: Option<SearchHarness>,
    pub limit: u32,
    pub json: bool,
    pub on: Option<&'a Destination>,
}

pub fn run(args: &SearchArgs<'_>, folder: &Path) -> ExitCode {
    let cwd = std::env::current_dir()
        .ok()
        .and_then(|dir| dir.to_str().map(str::to_owned));
    let workspace_dir = matches!(args.scope, Scope::Workspace | Scope::Project)
        .then(|| cwd.clone())
        .flatten();
    let project_dir = (args.scope == Scope::Project).then_some(cwd).flatten();
    let request = SearchSessionsRequest {
        on: args.on.map(|dest| On {
            destination: dest.as_str().to_owned(),
        }),
        query: args.query.to_owned(),
        scope: args.scope.to_session_scope().to_api().into(),
        workspace_dir,
        project_dir,
        harness: args
            .harness
            .map(|harness| harness.to_harness().to_api().into()),
        limit: args.limit,
    };

    let tasks = luned::tasks::shared();
    let daemon = match tasks.block_on(daemon::running(folder)) {
        Ok(daemon) => daemon,
        Err(unreached) => {
            eprintln!("lune: {unreached}");
            return unreached.exit_code();
        }
    };
    let response = match tasks.block_on(async move { ask_search(daemon, request).await }) {
        Ok(response) => response,
        Err(why) => {
            eprintln!("lune: {why}");
            return ExitCode::FAILURE;
        }
    };

    let sessions: Vec<SessionSummary> = response
        .sessions
        .into_iter()
        .filter_map(|raw| SessionSummary::of_api(raw).ok())
        .collect();

    if args.json {
        for session in &sessions {
            let line = serde_json::to_string(&JsonSession::from_summary(session))
                .expect("json session serializes");
            println!("{line}");
        }
        return ExitCode::SUCCESS;
    }

    let formatted = format_sessions(&sessions, response.truncated, SystemTime::now());
    print!("{formatted}");
    ExitCode::SUCCESS
}

async fn ask_search(
    daemon: Shared,
    request: SearchSessionsRequest,
) -> Result<luned::api::SearchSessionsResponse, String> {
    daemon
        .search_sessions(luned::ANSWER, request)
        .await
        .map_err(|error| causes(&error))
}

#[must_use]
pub fn format_sessions(sessions: &[SessionSummary], truncated: bool, now: SystemTime) -> String {
    if sessions.is_empty() {
        return "no matching sessions\n".to_owned();
    }
    let mut out = String::new();
    for session in sessions {
        let harness = session.harness.program();
        let state = if session.live { " [live]" } else { "" };
        let location = match (&session.project_name, &session.worktree_name) {
            (Some(project), Some(wt)) => format!("{project}/{wt}"),
            (_, Some(wt)) => wt.clone(),
            _ if !session.cwd.is_empty() => session.cwd.clone(),
            _ => "-".to_owned(),
        };
        let age = format_age(session.last_activity, now);
        let hits = if session.match_count > 0 {
            format!(" ({} hits)", session.match_count)
        } else {
            String::new()
        };
        let title = session.display_title();
        let resume = session
            .harness
            .resume_argv(session.session_id.as_str())
            .join(" ");
        let _ = writeln!(out, "[{harness}]{state} {title}  {location}  {age}{hits}");
        if let Some(snippet) = session.snippet.as_deref().filter(|text| !text.is_empty()) {
            let _ = writeln!(out, "  match: {snippet}");
        }
        let _ = writeln!(out, "  resume: {resume}");
    }
    if truncated {
        out.push_str("(results truncated; narrow your query or increase --limit)\n");
    }
    out
}

#[must_use]
pub fn format_age(at: SystemTime, now: SystemTime) -> String {
    let Ok(delta) = now.duration_since(at) else {
        return "just now".to_owned();
    };
    let secs = delta.as_secs();
    if secs < 60 {
        return format!("{secs}s ago");
    }
    let mins = secs / 60;
    if mins < 60 {
        return format!("{mins}m ago");
    }
    let hours = mins / 60;
    if hours < 24 {
        return format!("{hours}h ago");
    }
    let days = hours / 24;
    format!("{days}d ago")
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use luned::transcripts::SessionId;

    use super::*;

    #[test]
    fn format_sessions_includes_title_snippet_and_resume_command() {
        let now = UNIX_EPOCH + Duration::from_secs(1_800_000_001);
        let id = SessionId::parse("11111111-1111-4111-8111-111111111111").unwrap();
        let summary = SessionSummary {
            session_id: id,
            harness: Harness::ClaudeCode,
            cwd: "/repo/alpha".to_owned(),
            title: Some("Fix timeout".to_owned()),
            first_prompt: Some("Investigate timeout".to_owned()),
            latest_reply: Some("Done".to_owned()),
            snippet: Some("...deadline exceeded in daemon...".to_owned()),
            last_activity: now - Duration::from_secs(7200),
            match_count: 3,
            worktree_id: Some(1),
            worktree_name: Some("alpha".to_owned()),
            project_id: Some(1),
            project_name: Some("repo".to_owned()),
            live: false,
        };
        let rendered = format_sessions(&[summary], false, now);
        assert!(rendered.contains("[claude] Fix timeout"));
        assert!(rendered.contains("repo/alpha"));
        assert!(rendered.contains("2h ago"));
        assert!(rendered.contains("(3 hits)"));
        assert!(rendered.contains("match: ...deadline exceeded in daemon..."));
        assert!(rendered.contains("resume: claude --resume 11111111-1111-4111-8111-111111111111"));
    }
}

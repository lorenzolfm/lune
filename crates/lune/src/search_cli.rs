use std::fmt::Write as _;
use std::path::Path;
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use clap::ValueEnum;
use lune_domain::projects::{Dir, quoted};
use luned::Destination;
use luned::api::{On, SearchSessionsRequest};
use luned::sessions::{SessionScope, SessionSummary, SessionsPage};
use serde::Serialize;

use crate::commands::causes;
use crate::daemon;
use crate::start::StartHarness;

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum Scope {
    Workspace,
    Project,
    All,
}

impl Scope {
    fn here(self, on: Option<&Destination>) -> Result<SessionScope, String> {
        let within = match self {
            Scope::All => return Ok(SessionScope::All),
            Scope::Workspace => SessionScope::Workspace,
            Scope::Project => SessionScope::Project,
        };
        if let Some(on) = on {
            return Err(format!(
                "--scope workspace and project read this folder, which is not on {on}: search {on} with --scope all"
            ));
        }
        let here =
            std::env::current_dir().map_err(|error| format!("no folder to run in: {error}"))?;
        let here = here
            .to_str()
            .ok_or_else(|| format!("{} is not UTF-8", here.display()))?;
        Dir::parse(here).map(within)
    }
}

#[derive(Debug, Serialize)]
struct JsonSession<'a> {
    session_id: &'a str,
    harness: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    cwd: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    first_prompt: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    latest_reply: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    snippet: Option<&'a str>,
    last_activity_secs: u64,
    match_count: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    worktree_name: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    project_name: Option<&'a str>,
    live: bool,
    resume_command: String,
}

impl<'a> JsonSession<'a> {
    fn from_summary(summary: &'a SessionSummary) -> Self {
        let place = summary.place.as_ref();
        let matched = summary.matched.as_ref();
        Self {
            session_id: summary.session_id.as_str(),
            harness: summary.harness.program(),
            cwd: summary.cwd.as_ref().map(Dir::as_str),
            title: summary.title.as_deref(),
            first_prompt: summary.first_prompt.as_deref(),
            latest_reply: summary.latest_reply.as_deref(),
            snippet: matched.map(|matched| matched.snippet.as_str()),
            last_activity_secs: summary
                .last_activity
                .duration_since(UNIX_EPOCH)
                .map_or(0, |since| since.as_secs()),
            match_count: matched.map_or(0, |matched| matched.count.get()),
            worktree_name: place.map(|place| place.worktree_name.as_str()),
            project_name: place.map(|place| place.project_name.as_str()),
            live: summary.live,
            resume_command: resume_command(summary),
        }
    }
}

pub struct SearchArgs<'a> {
    pub query: &'a str,
    pub scope: Scope,
    pub harness: Option<StartHarness>,
    pub limit: u32,
    pub json: bool,
    pub on: Option<&'a Destination>,
}

pub fn run(args: &SearchArgs<'_>, folder: &Path) -> ExitCode {
    let scope = match args.scope.here(args.on) {
        Ok(scope) => scope,
        Err(why) => {
            eprintln!("lune: {why}");
            return ExitCode::FAILURE;
        }
    };
    let request = SearchSessionsRequest {
        on: args.on.map(|on| On {
            destination: on.as_str().to_owned(),
        }),
        query: args.query.to_owned(),
        scope: Some(scope.to_api()),
        harness: args
            .harness
            .map(|harness| harness.into_harness().to_api().into()),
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
    let found = match tasks.block_on(daemon.search_sessions(daemon::ASKING, request)) {
        Ok(found) => SessionsPage::of_api(found.sessions, found.truncated),
        Err(unasked) => {
            eprintln!("lune: {}", causes(&unasked));
            return ExitCode::FAILURE;
        }
    };
    if args.json {
        for session in &found.sessions {
            let line = serde_json::to_string(&JsonSession::from_summary(session))
                .expect("json session serializes");
            println!("{line}");
        }
    } else {
        print!("{}", format_sessions(&found.sessions, SystemTime::now()));
    }
    if found.truncated {
        eprintln!("lune: not every session was searched or shown; narrow the search");
    }
    ExitCode::SUCCESS
}

fn resume_command(session: &SessionSummary) -> String {
    let resume = quoted(&session.harness.resume_argv(session.session_id.as_str()));
    match &session.cwd {
        Some(cwd) => format!("cd {} && {resume}", quoted(&[cwd.to_string()])),
        None => resume,
    }
}

#[must_use]
pub fn format_sessions(sessions: &[SessionSummary], now: SystemTime) -> String {
    if sessions.is_empty() {
        return "no matching sessions\n".to_owned();
    }
    let mut out = String::new();
    for session in sessions {
        let harness = session.harness.program();
        let state = if session.live { " [live]" } else { "" };
        let location = match (&session.place, &session.cwd) {
            (Some(place), _) => format!("{}/{}", place.project_name, place.worktree_name),
            (None, Some(cwd)) => cwd.to_string(),
            (None, None) => "-".to_owned(),
        };
        let age = format_age(session.last_activity, now);
        let matched = session.matched.as_ref();
        let hits = matched.map_or_else(String::new, |matched| format!(" ({})", matched.hits()));
        let title = session.display_title();
        let _ = writeln!(out, "[{harness}]{state} {title}  {location}  {age}{hits}");
        if let Some(matched) = matched {
            let _ = writeln!(out, "  match: {}", matched.snippet);
        }
        if session.live {
            let _ = writeln!(
                out,
                "  status: live session (focus in lune instead of resuming)"
            );
        } else {
            let _ = writeln!(out, "  resume: {}", resume_command(session));
        }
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

    use std::num::NonZeroU32;

    use lune_domain::agent::Harness;
    use lune_domain::projects::{ProjectId, WorktreeId};
    use luned::sessions::{SessionMatch, SessionPlace};
    use luned::transcripts::SessionId;

    use super::*;

    fn session() -> SessionSummary {
        SessionSummary {
            session_id: SessionId::parse("11111111-1111-4111-8111-111111111111").unwrap(),
            harness: Harness::ClaudeCode,
            cwd: Some(Dir::parse("/repo/alpha beta").unwrap()),
            title: Some("Fix timeout".to_owned()),
            first_prompt: Some("Investigate timeout".to_owned()),
            latest_reply: Some("Done".to_owned()),
            last_activity: UNIX_EPOCH + Duration::from_hours(500_000),
            matched: Some(SessionMatch {
                count: NonZeroU32::new(3).unwrap(),
                snippet: "deadline exceeded in daemon".to_owned(),
            }),
            place: Some(SessionPlace {
                worktree: WorktreeId::of(1).unwrap(),
                worktree_name: "alpha".to_owned(),
                project: ProjectId::of(1).unwrap(),
                project_name: "repo".to_owned(),
            }),
            live: false,
        }
    }

    #[test]
    fn a_session_says_its_place_match_and_a_command_that_resumes_it_anywhere() {
        let later = session().last_activity + Duration::from_hours(2);
        assert_eq!(
            format_sessions(&[session()], later),
            "[claude] Fix timeout  repo/alpha  2h ago (3 hits)\n  \
             match: deadline exceeded in daemon\n  \
             resume: cd '/repo/alpha beta' && claude --resume \
             11111111-1111-4111-8111-111111111111\n"
        );
        let nowhere = SessionSummary {
            cwd: None,
            place: None,
            matched: None,
            ..session()
        };
        assert_eq!(
            format_sessions(&[nowhere], later),
            "[claude] Fix timeout  -  2h ago\n  \
             resume: claude --resume 11111111-1111-4111-8111-111111111111\n"
        );
        let live = SessionSummary {
            cwd: None,
            place: None,
            matched: None,
            live: true,
            ..session()
        };
        assert_eq!(
            format_sessions(&[live], later),
            "[claude] [live] Fix timeout  -  2h ago\n  \
             status: live session (focus in lune instead of resuming)\n"
        );
        assert_eq!(format_sessions(&[], later), "no matching sessions\n");
    }

    #[test]
    fn live_session_json_keeps_live_and_resume_command_fields() {
        let live = SessionSummary {
            live: true,
            ..session()
        };
        let encoded = serde_json::to_value(JsonSession::from_summary(&live)).unwrap();
        assert_eq!(encoded["live"], serde_json::Value::Bool(true));
        assert_eq!(
            encoded["resume_command"],
            serde_json::Value::String(
                "cd '/repo/alpha beta' && claude --resume 11111111-1111-4111-8111-111111111111"
                    .to_owned()
            )
        );
        let formatted = format_sessions(&[live], session().last_activity + Duration::from_hours(1));
        assert!(formatted.contains("[live]"));
        assert!(formatted.contains("status: live session (focus in lune instead of resuming)"));
        assert!(!formatted.contains("resume:"));
    }

    #[test]
    fn a_scope_of_this_folder_is_refused_for_another_machine() {
        let there: Destination = "you@mac".parse().unwrap();
        for scope in [Scope::Workspace, Scope::Project] {
            assert!(scope.here(Some(&there)).is_err());
            assert!(scope.here(None).is_ok());
        }
        assert_eq!(Scope::All.here(Some(&there)), Ok(SessionScope::All));
    }
}

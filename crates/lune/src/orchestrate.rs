use std::path::Path;
use std::process::ExitCode;
use std::time::{Duration, SystemTime};

use lune_domain::agent::Harness;
use lune_domain::projects::{Role, WorktreeId};
use lune_domain::rows::OrchestratorState;
use luned::api::{
    self, ListOrchestratorsRequest, OrchestratorEntry, StartOrchestratorRequest,
    StopOrchestratorRequest,
};
use luned::orchestrators::Target;
use luned::{Answer, log};

use crate::daemon;
use crate::start::StartHarness;

pub const ASKING: Answer = Answer::of(Duration::from_secs(15));

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Start {
        target: Target,
        harness: Option<Harness>,
    },
    Stop {
        target: Target,
    },
    List,
}

impl Action {
    pub fn parse(
        project: Option<&str>,
        main: bool,
        list: bool,
        stop: bool,
        harness: Option<StartHarness>,
    ) -> Result<Action, String> {
        if list {
            return Ok(Action::List);
        }
        let target = if main {
            Target::Main
        } else if let Some(project) = project {
            let trimmed = project.trim();
            if trimmed.is_empty() {
                return Err("project name is blank".to_owned());
            }
            Target::Project(trimmed.to_owned())
        } else if stop {
            return Err("say which orchestrator to stop: `<project>` or `--main`".to_owned());
        } else {
            return Err("say a project name, `--main`, or `--list`".to_owned());
        };
        if stop {
            return Ok(Action::Stop { target });
        }
        let harness = harness.map(StartHarness::into_harness);
        Ok(Action::Start { target, harness })
    }
}

pub fn run(action: Action, folder: &Path) -> ExitCode {
    match action {
        Action::Start { target, harness } => run_start(&target, harness, folder),
        Action::Stop { target } => run_stop(&target, folder),
        Action::List => run_list(folder),
    }
}

fn run_start(target: &Target, harness: Option<Harness>, folder: &Path) -> ExitCode {
    let tasks = luned::tasks::shared();
    let daemon = match tasks.block_on(daemon::current(folder)) {
        Ok(current) => current.daemon,
        Err(why) => {
            eprintln!("lune: orchestrate: {why}");
            return ExitCode::FAILURE;
        }
    };
    let request = StartOrchestratorRequest {
        on: None,
        target: Some(target.to_api()),
        harness: harness.map(|harness| harness.to_api().into()),
        launch_options: None,
    };
    let response = match tasks.block_on(daemon.start_orchestrator(ASKING, request)) {
        Ok(response) => response,
        Err(unasked) => {
            eprintln!("lune: orchestrate: {}", unasked.said(None));
            return ExitCode::FAILURE;
        }
    };
    let label = target_label(target);
    let verb = if response.created { "started" } else { "shown" };
    println!("orchestrator {label}: {verb} (view {})", response.view);
    if let Some(worktree) = WorktreeId::of(response.worktree)
        && !crate::start::went(folder, worktree)
    {
        return ExitCode::from(crate::start::UNFINISHED);
    }
    ExitCode::SUCCESS
}

fn run_stop(target: &Target, folder: &Path) -> ExitCode {
    let tasks = luned::tasks::shared();
    let daemon = match tasks.block_on(daemon::running(folder)) {
        Ok(daemon) => daemon,
        Err(unreached) => {
            eprintln!("lune: {unreached}");
            return unreached.exit_code();
        }
    };
    let request = StopOrchestratorRequest {
        on: None,
        target: Some(target.to_api()),
    };
    let response = match tasks.block_on(daemon.stop_orchestrator(ASKING, request)) {
        Ok(response) => response,
        Err(unasked) => {
            eprintln!("lune: orchestrate: {}", unasked.said(None));
            return ExitCode::FAILURE;
        }
    };
    let label = target_label(target);
    if response.was_pacing {
        println!(
            "orchestrator {label}: stopped (view {} left open)",
            response.view
        );
    } else {
        println!(
            "orchestrator {label}: already stopped (view {} left open)",
            response.view
        );
    }
    ExitCode::SUCCESS
}

fn run_list(folder: &Path) -> ExitCode {
    let tasks = luned::tasks::shared();
    let daemon = match tasks.block_on(daemon::running(folder)) {
        Ok(daemon) => daemon,
        Err(unreached) => {
            eprintln!("lune: {unreached}");
            return unreached.exit_code();
        }
    };
    let request = ListOrchestratorsRequest { on: None };
    let response = match tasks.block_on(daemon.list_orchestrators(ASKING, request)) {
        Ok(response) => response,
        Err(unasked) => {
            eprintln!("lune: orchestrate: {}", unasked.said(None));
            return ExitCode::FAILURE;
        }
    };
    for warning in &response.config_warnings {
        eprintln!("lune: warning: {warning}");
    }
    if response.orchestrators.is_empty() {
        println!("no orchestrators");
        return ExitCode::SUCCESS;
    }
    for entry in &response.orchestrators {
        println!("{}", format_entry(entry));
    }
    ExitCode::SUCCESS
}

fn target_label(target: &Target) -> &str {
    match target {
        Target::Main => "main",
        Target::Project(name) => name,
    }
}

fn format_entry(entry: &OrchestratorEntry) -> String {
    let target = match Role::of_api(entry.role) {
        Ok(Some(Role::MainOrchestrator)) => "main",
        Ok(Some(Role::ProjectOrchestrator)) => entry.project.as_deref().unwrap_or("unknown"),
        Ok(None) | Err(_) => "unknown",
    };
    let state = OrchestratorState::of_api(entry.state, None).ok().flatten();
    let pacing = match (state, entry.pacing) {
        (Some(OrchestratorState::Ended { .. }), _) => "ended",
        (_, true) => "pacing",
        (_, false) => "stopped",
    };
    let harness = entry
        .harness
        .and_then(|raw| Harness::said(Some(raw)).ok())
        .map_or("-", Harness::program);
    let status = entry
        .agent_status
        .and_then(|raw| api::Status::try_from(raw).ok())
        .map_or_else(
            || match state {
                Some(OrchestratorState::Asleep) => "asleep",
                Some(OrchestratorState::Looking) => "looking",
                Some(OrchestratorState::Running | OrchestratorState::Ended { .. }) | None => "-",
            },
            status_label,
        );
    let last_pass = entry
        .last_pass
        .and_then(|ts| SystemTime::try_from(ts).ok())
        .map_or_else(|| "never".to_owned(), log::utc);
    format!("{target}  {pacing}  {harness}  {status}  last pass: {last_pass}")
}

const fn status_label(status: api::Status) -> &'static str {
    match status {
        api::Status::Busy => "working",
        api::Status::Idle => "idle",
        api::Status::Waiting => "waiting",
        api::Status::Shell => "shell",
        api::Status::Done => "done",
        api::Status::Error => "error",
        api::Status::Stopped => "stopped",
        api::Status::Unspecified => "-",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cli_actions_and_rejects_missing_target() {
        assert_eq!(
            Action::parse(Some("lune"), false, false, false, None),
            Ok(Action::Start {
                target: Target::Project("lune".to_owned()),
                harness: None,
            })
        );
        assert_eq!(
            Action::parse(None, true, false, false, Some(StartHarness::Agy)),
            Ok(Action::Start {
                target: Target::Main,
                harness: Some(Harness::Antigravity),
            })
        );
        assert_eq!(
            Action::parse(None, false, true, false, None),
            Ok(Action::List)
        );
        assert_eq!(
            Action::parse(Some("lune"), false, false, true, None),
            Ok(Action::Stop {
                target: Target::Project("lune".to_owned()),
            })
        );
        assert_eq!(
            Action::parse(None, true, false, true, None),
            Ok(Action::Stop {
                target: Target::Main,
            })
        );
        assert!(Action::parse(None, false, false, false, None).is_err());
        assert!(Action::parse(None, false, false, true, None).is_err());
    }

    #[test]
    fn a_listed_orchestrator_says_its_state() {
        let entry = |state: api::OrchestratorState, pacing| OrchestratorEntry {
            role: api::TerminalRole::MainOrchestrator.into(),
            pacing,
            harness: Some(api::Harness::ClaudeCode.into()),
            state: state.into(),
            ..OrchestratorEntry::default()
        };
        for (state, pacing, said) in [
            (api::OrchestratorState::Ended, true, "ended  claude  -"),
            (api::OrchestratorState::Ended, false, "ended  claude  -"),
            (
                api::OrchestratorState::Asleep,
                true,
                "pacing  claude  asleep",
            ),
            (
                api::OrchestratorState::Asleep,
                false,
                "stopped  claude  asleep",
            ),
            (
                api::OrchestratorState::Looking,
                true,
                "pacing  claude  looking",
            ),
            (api::OrchestratorState::Running, true, "pacing  claude  -"),
            (
                api::OrchestratorState::Unspecified,
                true,
                "pacing  claude  -",
            ),
        ] {
            assert_eq!(
                format_entry(&entry(state, pacing)),
                format!("main  {said}  last pass: never")
            );
        }
    }
}

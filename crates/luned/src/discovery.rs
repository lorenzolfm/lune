use std::convert::Infallible;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::SyncSender;
use std::thread;
use std::time::Duration;

use lune_domain::agent::Harness;
use tokio::sync::watch::Receiver;

use crate::agent::Agent;
use crate::codex;
use crate::core::{self, Command};
use crate::custom_agents::{CUSTOM_AGENTS_MAX, CustomAgentRegistry, CustomSeenAgent};
use crate::process;
use crate::remote::Standing;
use crate::statuses::{AGENTS_MAX, ReportedAgent};
use crate::tasks;
use crate::watch::Troubles;

const IDLE_SWEEP_MAX: Duration = Duration::from_secs(30);

const _: () = assert!(!IDLE_SWEEP_MAX.is_zero());

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScanTarget<'a> {
    Codex,
    Custom(&'a str),
}

struct SweepResult {
    codex_threads: codex::Held,
    codex_agents: Vec<ReportedAgent>,
    custom_agents: Vec<CustomSeenAgent>,
}

struct Discovery {
    codex: Option<codex::Threads>,
    registry: Arc<CustomAgentRegistry>,
    custom_troubles: Troubles,
}

impl Discovery {
    fn new(codex: Option<PathBuf>, registry: Arc<CustomAgentRegistry>) -> Self {
        assert!(registry.len() <= CUSTOM_AGENTS_MAX);
        Self {
            codex: codex.map(codex::Threads::new),
            registry,
            custom_troubles: Troubles::default(),
        }
    }

    fn sweep(&mut self, agents: &[Agent]) -> SweepResult {
        self.sweep_with(agents, |targets| process::mine(targets))
    }

    fn sweep_with<F>(&mut self, agents: &[Agent], scan: F) -> SweepResult
    where
        F: for<'a> FnOnce(&[(ScanTarget<'a>, &str)]) -> process::Mine<ScanTarget<'a>>,
    {
        assert!(agents.len() <= AGENTS_MAX);
        let codex = self
            .codex
            .as_mut()
            .filter(|threads| threads.should_scan(agents));
        let mut targets = Vec::with_capacity(self.registry.len() + usize::from(codex.is_some()));
        if codex.is_some() {
            targets.push((ScanTarget::Codex, Harness::Codex.program()));
        }
        for spec in self.registry.iter() {
            targets.push((ScanTarget::Custom(spec.id()), spec.program()));
        }
        assert!(targets.len() <= CUSTOM_AGENTS_MAX + 1);
        let mut codex_mine: process::Mine<()> = process::Mine::default();
        let mut custom_mine: process::Mine<&str> = process::Mine::default();
        if !targets.is_empty() {
            let scanned = scan(&targets);
            for found in scanned.found {
                match found.program {
                    ScanTarget::Codex => codex_mine.found.push(process::Found {
                        id: found.id,
                        program: (),
                        argv: found.argv,
                        environ: found.environ,
                    }),
                    ScanTarget::Custom(custom_id) => custom_mine.found.push(process::Found {
                        id: found.id,
                        program: custom_id,
                        argv: found.argv,
                        environ: found.environ,
                    }),
                }
            }
            for unreadable in scanned.unreadable {
                match unreadable.program {
                    ScanTarget::Codex => codex_mine.unreadable.push(process::Unreadable {
                        id: unreadable.id,
                        program: (),
                        why: unreadable.why,
                    }),
                    ScanTarget::Custom(custom_id) => {
                        custom_mine.unreadable.push(process::Unreadable {
                            id: unreadable.id,
                            program: custom_id,
                            why: unreadable.why,
                        });
                    }
                }
            }
        }
        let (codex_threads, codex_agents) = codex
            .map(|threads| threads.discovered(agents, &codex_mine))
            .unwrap_or_default();
        let custom_agents = self.registry.scan(custom_mine, &mut self.custom_troubles);
        self.custom_troubles.done();
        SweepResult {
            codex_threads,
            codex_agents,
            custom_agents,
        }
    }
}

fn is_active(shown: bool, standing: Standing, tracked_agents: bool) -> bool {
    shown || standing == Standing::Window || tracked_agents
}

fn next_wait(sweep: Duration, active: bool, previous: Duration) -> Duration {
    assert!(previous >= sweep);
    assert!(previous <= IDLE_SWEEP_MAX);
    if active {
        sweep
    } else {
        previous.saturating_mul(2).min(IDLE_SWEEP_MAX)
    }
}

async fn wait_or_wake(
    wait: Duration,
    was_active: bool,
    shown: &mut Receiver<bool>,
    standing: &mut Receiver<Standing>,
    tracked: &mut Receiver<bool>,
) -> bool {
    assert!(!wait.is_zero());
    if was_active {
        tokio::time::sleep(wait).await;
        return false;
    }
    tokio::select! {
        () = tokio::time::sleep(wait) => false,
        Ok(_) = shown.wait_for(|&shown| shown) => true,
        Ok(_) = standing.wait_for(|&state| state == Standing::Window) => true,
        Ok(_) = tracked.wait_for(|&present| present) => true,
    }
}

pub fn follow(
    core: SyncSender<Command>,
    codex: Option<PathBuf>,
    registry: Arc<CustomAgentRegistry>,
    mut standing: Receiver<Standing>,
    mut shown: Receiver<bool>,
    sweep: Duration,
) -> io::Result<()> {
    assert!(
        !sweep.is_zero(),
        "a sweep that takes no time asks the core without a rest"
    );
    assert!(sweep <= IDLE_SWEEP_MAX);
    if codex.is_none() && registry.is_empty() {
        return Ok(());
    }
    thread::Builder::new()
        .name("agent-discovery".to_owned())
        .spawn(move || {
            let mut discovery = Discovery::new(codex, registry);
            let mut told_threads = codex::Held::new();
            let mut told_agents: Vec<ReportedAgent> = Vec::new();
            let mut told_custom: Vec<CustomSeenAgent> = Vec::new();
            let Some(mut tracked) = core::ask(&core, Command::AgentPresence) else {
                return;
            };
            let mut wait = sweep;
            let _endless: Infallible = loop {
                let was_tracking = *tracked.borrow();
                let Some(agents) = core::ask(&core, Command::AllAgents) else {
                    return;
                };
                let is_shown = *shown.borrow();
                let current_standing = *standing.borrow();
                let SweepResult {
                    codex_threads,
                    codex_agents,
                    custom_agents,
                } = discovery.sweep(&agents);
                if codex_threads != told_threads {
                    if core
                        .send(Command::CodexThreads(codex_threads.clone()))
                        .is_err()
                    {
                        return;
                    }
                    told_threads = codex_threads;
                }
                if codex_agents != told_agents {
                    if core
                        .send(Command::CodexAgents(codex_agents.clone()))
                        .is_err()
                    {
                        return;
                    }
                    told_agents = codex_agents;
                }
                if custom_agents != told_custom {
                    if core
                        .send(Command::CustomAgents(custom_agents.clone()))
                        .is_err()
                    {
                        return;
                    }
                    told_custom = custom_agents;
                }
                let tracked_agents = was_tracking
                    || !agents.is_empty()
                    || !told_threads.is_empty()
                    || !told_agents.is_empty()
                    || !told_custom.is_empty();
                let active = is_active(is_shown, current_standing, tracked_agents);
                wait = next_wait(sweep, active, wait);
                if tasks::shared().block_on(wait_or_wake(
                    wait,
                    active,
                    &mut shown,
                    &mut standing,
                    &mut tracked,
                )) {
                    wait = sweep;
                }
            };
        })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::fs;
    use std::sync::Arc;
    use std::time::Duration;

    use lune_domain::agent::{Harness, OscReads};
    use lune_domain::projects::Cwd;
    use lune_protocol::said::Said;

    use super::*;
    use crate::custom_agents::parse_agents_toml;
    use crate::process::{AgentPid, Found, Id, Mine};
    use crate::statuses::ActiveStatus;
    use crate::statuses::tests::decided;

    const THREAD_ID: &str = "01a222f4-cde9-75d3-9267-061cca269c80";

    fn codex_agent(pid: AgentPid) -> Agent {
        Agent {
            pid,
            harness: Harness::Codex,
            session_id: None,
            cwd: Cwd::parse("/w").unwrap(),
            status: decided(
                OscReads::of(Harness::Codex).declared(),
                ActiveStatus::Working,
                None,
            ),
            started_at: None,
            name: None,
            entrypoint: None,
            terminal: None,
            transcript: None,
        }
    }

    #[test]
    fn shared_sweep_scans_once_for_codex_and_custom_agents() {
        let home = tempfile::tempdir().unwrap();
        let codex = home.path().canonicalize().unwrap();
        let registry = Arc::new(parse_agents_toml(
            r#"
[agents.opencode]
program = "opencode"

[agents.aider]
program = "aider"
"#,
        ));
        let mut discovery = Discovery::new(Some(codex), registry);
        let me = std::process::id();
        let start = process::start(me).unwrap();
        let mut scan_calls = 0_usize;
        let mut seen_targets: Vec<(String, String)> = Vec::new();
        let result = discovery.sweep_with(&[], |targets| {
            scan_calls += 1;
            seen_targets = targets
                .iter()
                .map(|(target, program)| {
                    let label = match target {
                        ScanTarget::Codex => "codex".to_owned(),
                        ScanTarget::Custom(id) => format!("custom:{id}"),
                    };
                    (label, (*program).to_owned())
                })
                .collect();
            Mine {
                found: vec![
                    Found {
                        id: Id {
                            pid: me,
                            start: start.clone(),
                        },
                        program: ScanTarget::Codex,
                        argv: vec![
                            OsString::from("codex"),
                            OsString::from("resume"),
                            OsString::from(THREAD_ID),
                        ],
                        environ: Vec::new(),
                    },
                    Found {
                        id: Id {
                            pid: me,
                            start: start.clone(),
                        },
                        program: ScanTarget::Custom("opencode"),
                        argv: vec![OsString::from("opencode")],
                        environ: Vec::new(),
                    },
                ],
                unreadable: Vec::new(),
            }
        });
        assert_eq!(scan_calls, 1);
        assert_eq!(
            seen_targets,
            vec![
                ("codex".to_owned(), Harness::Codex.program().to_owned()),
                ("custom:aider".to_owned(), "aider".to_owned()),
                ("custom:opencode".to_owned(), "opencode".to_owned()),
            ]
        );
        assert_eq!(result.codex_agents.len(), 1);
        assert_eq!(
            result.codex_agents[0]
                .seen()
                .session_id
                .as_ref()
                .map(Said::as_str),
            Some(THREAD_ID)
        );
        assert_eq!(result.custom_agents.len(), 1);
        assert_eq!(result.custom_agents[0].custom_id, "opencode");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn wrapped_codex_resolves_thread_with_single_scan_call() {
        use std::os::unix::fs::PermissionsExt as _;
        use std::process::{Command, Stdio};

        use crate::process::AgentId;

        let home = tempfile::tempdir().unwrap();
        let codex = home.path().canonicalize().unwrap();
        let locks = codex.join("thread-writer-locks");
        fs::create_dir(&locks).unwrap();
        let held = locks.join(format!("{THREAD_ID}.lock"));
        let inner = codex.join("codex");
        let holds = format!("#!/bin/sh\nexec 9>'{}'\nread -r _\n", held.display());
        fs::write(&inner, holds).unwrap();
        fs::set_permissions(&inner, fs::Permissions::from_mode(0o755)).unwrap();
        let starts = format!("'{}'; :", inner.display());
        let mut shell = Command::new("sh")
            .args(["-c", &starts])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let pid = AgentPid::new(shell.id()).unwrap();
        let wrapped_id = AgentId::new(pid, process::start(shell.id()).unwrap());
        let wrapped = codex_agent(pid);
        let mut discovery = Discovery::new(Some(codex), Arc::new(CustomAgentRegistry::default()));
        let found = lune_waits::eventually("wrapped codex resolves thread in one scan", || {
            let mut scan_calls = 0_usize;
            let result = discovery.sweep_with(std::slice::from_ref(&wrapped), |targets| {
                scan_calls += 1;
                process::mine(targets)
            });
            assert_eq!(scan_calls, 1);
            result
                .codex_threads
                .get(&wrapped_id)
                .map(|thread| thread.session.as_str().to_owned())
        });
        assert_eq!(found, THREAD_ID);
        drop(shell.stdin.take());
        shell.wait().unwrap();
    }

    #[test]
    fn codex_absence_skips_process_scan_until_folder_exists_or_agent_tracked() {
        let home = tempfile::tempdir().unwrap();
        let missing = home.path().join("missing-codex");
        let mut discovery = Discovery::new(
            Some(missing.clone()),
            Arc::new(CustomAgentRegistry::default()),
        );
        let mut scan_calls = 0_usize;
        let result = discovery.sweep_with(&[], |_| {
            scan_calls += 1;
            Mine::default()
        });
        assert_eq!(scan_calls, 0);
        assert_eq!(result.codex_threads, codex::Held::new());
        assert_eq!(result.codex_agents, Vec::new());
        assert_eq!(result.custom_agents, Vec::new());

        let tracked = codex_agent(AgentPid::new(std::process::id()).unwrap());
        let _ = discovery.sweep_with(std::slice::from_ref(&tracked), |targets| {
            scan_calls += 1;
            assert_eq!(targets, &[(ScanTarget::Codex, Harness::Codex.program())]);
            Mine::default()
        });
        assert_eq!(scan_calls, 1);

        fs::create_dir(&missing).unwrap();
        let _ = discovery.sweep_with(&[], |targets| {
            scan_calls += 1;
            assert_eq!(targets, &[(ScanTarget::Codex, Harness::Codex.program())]);
            Mine::default()
        });
        assert_eq!(scan_calls, 2);
    }

    #[test]
    fn an_unreadable_codex_home_does_not_hide_resumed_processes() {
        let home = tempfile::tempdir().unwrap();
        let cycle = home.path().join("cycle");
        std::os::unix::fs::symlink(&cycle, &cycle).unwrap();
        assert!(cycle.try_exists().is_err());
        let mut discovery = Discovery::new(Some(cycle), Arc::new(CustomAgentRegistry::default()));
        let mut scanned = false;
        discovery.sweep_with(&[], |targets| {
            scanned = true;
            assert_eq!(targets, &[(ScanTarget::Codex, Harness::Codex.program())]);
            Mine::default()
        });
        assert!(scanned);
    }

    #[test]
    fn idle_backoff_grows_when_idle_and_resets_when_active() {
        let sweep = Duration::from_secs(2);
        let mut wait = sweep;
        for seconds in [4, 8, 16, 30, 30] {
            wait = next_wait(sweep, false, wait);
            assert_eq!(wait, Duration::from_secs(seconds));
        }
        assert_eq!(next_wait(sweep, true, wait), sweep);

        assert!(!is_active(false, Standing::Idle, false));
        assert!(!is_active(false, Standing::Kept, false));
        assert!(is_active(true, Standing::Idle, false));
        assert!(is_active(false, Standing::Window, false));
        assert!(is_active(false, Standing::Idle, true));
    }

    #[tokio::test]
    async fn idle_wait_wakes_for_windows_and_newly_tracked_agents() {
        const LONG_IDLE: Duration = Duration::from_secs(30);
        enum Wake {
            Shown,
            Window,
            Tracked,
        }
        for source in [Wake::Shown, Wake::Window, Wake::Tracked] {
            let (shown, mut shown_rx) = tokio::sync::watch::channel(false);
            let (standing, mut standing_rx) = tokio::sync::watch::channel(Standing::Kept);
            let (tracked, mut tracked_rx) = tokio::sync::watch::channel(false);
            let wait = tokio::spawn(async move {
                wait_or_wake(
                    LONG_IDLE,
                    false,
                    &mut shown_rx,
                    &mut standing_rx,
                    &mut tracked_rx,
                )
                .await
            });
            tokio::task::yield_now().await;
            assert!(!wait.is_finished());
            match source {
                Wake::Shown => shown.send(true).unwrap(),
                Wake::Window => standing.send(Standing::Window).unwrap(),
                Wake::Tracked => tracked.send(true).unwrap(),
            }
            assert!(
                lune_waits::awaited("idle discovery wakes", wait)
                    .await
                    .unwrap()
            );
        }
    }
}

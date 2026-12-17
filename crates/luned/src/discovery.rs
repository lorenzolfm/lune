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
use crate::custom_agents::{CustomAgentRegistry, CustomSeenAgent};
use crate::process;
use crate::remote::Standing;
use crate::statuses::ReportedAgent;
use crate::tasks;
use crate::watch::Troubles;

const IDLE_SWEEP_MAX: Duration = Duration::from_secs(30);

const IDLE_SHIFT_MAX: u32 = 4;

const _: () = assert!(!IDLE_SWEEP_MAX.is_zero());
const _: () = assert!(IDLE_SHIFT_MAX > 0);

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
    codex: Option<(PathBuf, codex::Threads)>,
    registry: Arc<CustomAgentRegistry>,
    custom_troubles: Troubles,
}

impl Discovery {
    fn new(codex: Option<PathBuf>, registry: Arc<CustomAgentRegistry>) -> Self {
        let codex = codex.map(|path| {
            let threads = codex::Threads::new(path.clone());
            (path, threads)
        });
        Self {
            codex,
            registry,
            custom_troubles: Troubles::default(),
        }
    }

    fn sweep(&mut self, agents: &[Agent]) -> SweepResult {
        self.sweep_with(agents, |targets| process::mine(targets))
    }

    fn sweep_with<F>(&mut self, agents: &[Agent], mut scan: F) -> SweepResult
    where
        F: for<'a> FnMut(&[(ScanTarget<'a>, &str)]) -> process::Mine<ScanTarget<'a>>,
    {
        let has_codex_agents = agents.iter().any(|agent| agent.harness == Harness::Codex);
        let scan_codex = self
            .codex
            .as_ref()
            .is_some_and(|(path, _)| has_codex_agents || path.exists());
        let mut targets: Vec<(ScanTarget<'_>, &str)> = Vec::new();
        if scan_codex {
            targets.push((ScanTarget::Codex, Harness::Codex.program()));
        }
        for spec in self.registry.iter() {
            targets.push((ScanTarget::Custom(spec.id()), spec.program()));
        }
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
        let (codex_threads, codex_agents) = if scan_codex {
            if let Some((_, threads)) = &mut self.codex {
                threads.discovered(agents, codex_mine)
            } else {
                (codex::Held::new(), Vec::new())
            }
        } else {
            (codex::Held::new(), Vec::new())
        };
        let custom_agents = if self.registry.is_empty() {
            Vec::new()
        } else {
            let seen = self.registry.scan(custom_mine, &mut self.custom_troubles);
            self.custom_troubles.done();
            seen
        };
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

fn next_wait(sweep: Duration, active: bool, idle_streak: &mut u32) -> Duration {
    if active {
        *idle_streak = 0;
        return sweep;
    }
    *idle_streak = idle_streak.saturating_add(1).min(IDLE_SHIFT_MAX);
    let factor = 1_u32
        .checked_shl(*idle_streak)
        .unwrap_or(1 << IDLE_SHIFT_MAX);
    sweep.saturating_mul(factor).min(IDLE_SWEEP_MAX)
}

async fn wait_or_wake(
    wait: Duration,
    was_active: bool,
    shown: &mut Receiver<bool>,
    standing: &mut Receiver<Standing>,
) -> bool {
    if was_active {
        tokio::time::sleep(wait).await;
        return false;
    }
    let sleep = tokio::time::sleep(wait);
    let became_shown = async {
        if shown.wait_for(|&is_shown| is_shown).await.is_err() {
            std::future::pending::<()>().await;
        }
    };
    let became_window = async {
        if standing
            .wait_for(|&state| state == Standing::Window)
            .await
            .is_err()
        {
            std::future::pending::<()>().await;
        }
    };
    tokio::select! {
        () = sleep => false,
        () = became_shown => true,
        () = became_window => true,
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
            let mut idle_streak = 0_u32;
            loop {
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
                let tracked_agents = !agents.is_empty()
                    || !told_threads.is_empty()
                    || !told_agents.is_empty()
                    || !told_custom.is_empty();
                let active = is_active(is_shown, current_standing, tracked_agents);
                let wait = next_wait(sweep, active, &mut idle_streak);
                let woke =
                    tasks::shared().block_on(wait_or_wake(wait, active, &mut shown, &mut standing));
                if woke {
                    idle_streak = 0;
                }
            }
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
    fn idle_backoff_grows_when_idle_and_resets_when_active() {
        let sweep = Duration::from_secs(2);
        let mut streak = 0_u32;
        assert_eq!(next_wait(sweep, true, &mut streak), Duration::from_secs(2));
        assert_eq!(streak, 0);
        assert_eq!(next_wait(sweep, false, &mut streak), Duration::from_secs(4));
        assert_eq!(next_wait(sweep, false, &mut streak), Duration::from_secs(8));
        assert_eq!(
            next_wait(sweep, false, &mut streak),
            Duration::from_secs(16)
        );
        assert_eq!(
            next_wait(sweep, false, &mut streak),
            Duration::from_secs(30)
        );
        assert_eq!(
            next_wait(sweep, false, &mut streak),
            Duration::from_secs(30)
        );
        assert_eq!(next_wait(sweep, true, &mut streak), Duration::from_secs(2));
        assert_eq!(streak, 0);

        assert!(!is_active(false, Standing::Idle, false));
        assert!(!is_active(false, Standing::Kept, false));
        assert!(is_active(true, Standing::Idle, false));
        assert!(is_active(false, Standing::Window, false));
        assert!(is_active(false, Standing::Idle, true));
    }

    #[test]
    fn idle_wait_wakes_immediately_when_window_is_shown() {
        const LONG_IDLE: Duration = Duration::from_secs(60);

        let (shown_tx, mut shown_rx) = tokio::sync::watch::channel(false);
        let (_standing_tx, mut standing_rx) = tokio::sync::watch::channel(Standing::Idle);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let woke = runtime.block_on(async {
            let wait = tokio::spawn(async move {
                wait_or_wake(LONG_IDLE, false, &mut shown_rx, &mut standing_rx).await
            });
            tokio::task::yield_now().await;
            shown_tx.send_replace(true);
            lune_waits::awaited("idle discovery wakes when shown becomes true", wait)
                .await
                .unwrap()
        });
        assert!(woke);
    }
}

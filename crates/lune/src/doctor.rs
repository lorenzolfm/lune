use std::fmt::Write as _;
use std::fs;
use std::io;
use std::os::unix::fs::FileTypeExt as _;
use std::path::Path;
use std::process::{Command, ExitCode};
use std::thread;
use std::time::Duration;

use luned::mcp::{
    EnvLookup, PreflightSeverity, default_config_path, load_from, preflight_registry,
    read_process_env,
};
use luned::mux::own::server::{self, Probed};
use luned::program::{self, Ran};
use luned::release::{self, Side};
use luned::{Incompatible, PeerPid};

use crate::agents::{self, Harness};
use crate::daemon::{self, Unreached};

const PROBE_TIMEOUT: Duration = Duration::from_secs(3);

const GH_HOSTNAME: &str = "github.com";

const GH_AUTH_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Status {
    Pass,
    Warn,
    Fail,
}

impl Status {
    const fn label(self) -> &'static str {
        match self {
            Status::Pass => "ok",
            Status::Warn => "warn",
            Status::Fail => "error",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Check {
    name: String,
    status: Status,
    detail: String,
}

impl Check {
    fn new(name: impl Into<String>, status: Status, detail: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            status,
            detail: detail.into(),
        }
    }
}

#[must_use]
pub fn run(folder: &Path) -> ExitCode {
    let checks = collect(folder);
    print!("{}", format_report(&checks));
    exit_code(&checks)
}

fn collect(folder: &Path) -> Vec<Check> {
    collect_with(
        &|program, required, missing_detail| {
            probe_binary(
                program,
                &["--version"],
                PROBE_TIMEOUT,
                required,
                missing_detail,
            )
        },
        &|| probe_gh_auth(GH_AUTH_TIMEOUT),
        &|| check_luned(folder),
        &|| check_mux(folder),
        &check_mcp,
    )
}

fn collect_with(
    probe_bin: &(impl Fn(&str, bool, &str) -> Check + Sync),
    gh_auth: &(impl Fn() -> Check + Sync),
    luned: &(impl Fn() -> (Check, Option<u32>) + Sync),
    mux: &(impl Fn() -> Check + Sync),
    mcp: &(impl Fn(Option<u32>) -> Check + Sync),
) -> Vec<Check> {
    thread::scope(|scope| {
        let git = scope.spawn(|| probe_bin("git", true, "not found in PATH (required)"));
        let gh_chain = scope.spawn(|| {
            let gh = probe_bin(
                "gh",
                false,
                "not found in PATH (optional; needed for GitHub pull requests and issues)",
            );
            let auth = if gh.status == Status::Pass {
                gh_auth()
            } else {
                Check::new("gh auth", Status::Warn, "skipped (gh unavailable)")
            };
            (gh, auth)
        });
        let zoxide = scope.spawn(|| {
            probe_bin(
                "zoxide",
                false,
                "not found in PATH (optional; needed for directory discovery)",
            )
        });
        let eza = scope.spawn(|| {
            probe_bin(
                "eza",
                false,
                "not found in PATH (optional; needed for directory listing)",
            )
        });
        let harnesses: Vec<_> = Harness::ALL
            .into_iter()
            .map(|harness| {
                scope.spawn(move || {
                    probe_bin(
                        agents::name(harness),
                        false,
                        "not found in PATH (optional agent harness)",
                    )
                })
            })
            .collect();
        let luned_chain = scope.spawn(|| {
            let (luned_check, daemon_pid) = luned();
            let mcp_check = mcp(daemon_pid);
            (luned_check, mcp_check)
        });
        let mux_handle = scope.spawn(mux);

        let mut checks = Vec::with_capacity(8 + Harness::ALL.len());
        checks.push(join_probe(git));
        let (gh, auth) = join_probe(gh_chain);
        checks.push(gh);
        checks.push(auth);
        checks.push(join_probe(zoxide));
        checks.push(join_probe(eza));
        for handle in harnesses {
            checks.push(join_probe(handle));
        }
        let (luned_check, mcp_check) = join_probe(luned_chain);
        checks.push(luned_check);
        checks.push(join_probe(mux_handle));
        checks.push(mcp_check);
        checks
    })
}

fn join_probe<T>(handle: thread::ScopedJoinHandle<'_, T>) -> T {
    match handle.join() {
        Ok(value) => value,
        Err(payload) => std::panic::resume_unwind(payload),
    }
}

fn probe_binary(
    program: &str,
    args: &[&str],
    timeout: Duration,
    required: bool,
    missing_detail: &str,
) -> Check {
    let failure = if required { Status::Fail } else { Status::Warn };
    let mut command = Command::new(program);
    command.args(args);
    match program::run(&mut command, timeout) {
        Ok(Ran::Ended {
            status,
            stdout,
            stderr,
        }) if status.success() => {
            let detail = version_line(&stdout)
                .or_else(|| version_line(&stderr))
                .unwrap_or_else(|| "available".to_owned());
            Check::new(program, Status::Pass, detail)
        }
        Ok(Ran::Ended {
            status,
            stdout,
            stderr,
        }) => {
            let detail = first_line(&stderr)
                .or_else(|| first_line(&stdout))
                .unwrap_or_else(|| format!("exited with {status}"));
            Check::new(program, failure, detail)
        }
        Ok(Ran::Stuck) => Check::new(program, failure, "timed out"),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            Check::new(program, failure, missing_detail)
        }
        Err(error) => Check::new(program, failure, error.to_string()),
    }
}

fn probe_gh_auth(timeout: Duration) -> Check {
    let mut command = Command::new("gh");
    command.args(["auth", "status", "--hostname", GH_HOSTNAME]);
    match program::run(&mut command, timeout) {
        Ok(Ran::Ended { status, .. }) if status.success() => {
            Check::new("gh auth", Status::Pass, "logged in")
        }
        Ok(Ran::Ended { stdout, stderr, .. }) => {
            let detail = gh_auth_failure(&stderr)
                .or_else(|| gh_auth_failure(&stdout))
                .unwrap_or_else(|| "not logged in (run `gh auth login`)".to_owned());
            Check::new("gh auth", Status::Warn, detail)
        }
        Ok(Ran::Stuck) => Check::new("gh auth", Status::Warn, "timed out"),
        Err(error) => Check::new("gh auth", Status::Warn, error.to_string()),
    }
}

fn check_luned(folder: &Path) -> (Check, Option<u32>) {
    let tasks = luned::tasks::shared();
    match tasks.block_on(daemon::info(folder)) {
        Ok(info) => {
            let pid = PeerPid::new(info.pid);
            let daemon_pid = pid.map(|_| info.pid);
            let check =
                match release::of(&info.version, info.built, info.protocol, info.protocol_min) {
                    release::Of::Compatible(peer) => {
                        let pid = pid.map_or_default(|pid| format!(", pid {pid}"));
                        Check::new("luned", Status::Pass, format!("running ({peer}{pid})"))
                    }
                    release::Of::Incompatible(build) => {
                        let status = incompatible(build.side());
                        Check::new("luned", status, Incompatible::of(build, pid).to_string())
                    }
                };
            (check, daemon_pid)
        }
        Err(Unreached::NoneRuns(path)) => (
            Check::new(
                "luned",
                Status::Warn,
                format!(
                    "not running in {} (starts when lune launches)",
                    path.display()
                ),
            ),
            None,
        ),
        Err(Unreached::Failed(why)) => (Check::new("luned", Status::Fail, why), None),
    }
}

fn check_mcp(daemon_pid: Option<u32>) -> Check {
    let config_path = default_config_path();
    let daemon_env = daemon_pid.and_then(read_process_env);
    let current_env = |name: &str| std::env::var(name).ok();
    let daemon_lookup = daemon_env
        .as_ref()
        .map(|env| move |name: &str| env.lookup(name));
    check_mcp_with(
        config_path.as_deref(),
        &current_env,
        daemon_lookup
            .as_ref()
            .map(|lookup| lookup as &EnvLookup<'_>),
    )
}

fn check_mcp_with(
    config_path: Option<&Path>,
    current_env: &impl Fn(&str) -> Option<String>,
    daemon_env: Option<&EnvLookup<'_>>,
) -> Check {
    let Some(path) = config_path else {
        return Check::new(
            "mcp",
            Status::Warn,
            "could not resolve ~/.config/lune/config.toml (HOME/XDG_CONFIG_HOME unset)",
        );
    };
    let loaded = load_from(path);
    let report = preflight_registry(&loaded.registry, None, current_env, daemon_env);
    let of_severity = |severity: PreflightSeverity| {
        report
            .issues
            .iter()
            .filter(move |issue| issue.severity == severity)
            .map(|issue| format!("{}: {} ({})", issue.server, issue.message, issue.hint))
    };
    let unapplied = loaded
        .warnings
        .iter()
        .map(|warning| format!("config.toml: {warning}"));
    if report.has_errors() {
        let details: Vec<String> = of_severity(PreflightSeverity::Error)
            .chain(unapplied)
            .collect();
        return Check::new(
            "mcp",
            Status::Fail,
            format!(
                "{} error(s) across {} enabled server(s): {}",
                report.error_count(),
                report.enabled_count,
                details.join("; ")
            ),
        );
    }
    let details: Vec<String> = unapplied
        .chain(of_severity(PreflightSeverity::Warning))
        .collect();
    if !details.is_empty() {
        return Check::new("mcp", Status::Warn, details.join("; "));
    }
    if report.server_count == 0 {
        return Check::new("mcp", Status::Pass, "no MCP servers configured");
    }
    Check::new(
        "mcp",
        Status::Pass,
        format!(
            "{} enabled of {} server(s) ready",
            report.enabled_count, report.server_count
        ),
    )
}

fn check_mux(folder: &Path) -> Check {
    let socket = folder.join(server::SOCKET);
    match fs::symlink_metadata(&socket) {
        Ok(meta) if !meta.file_type().is_socket() => {
            return Check::new(
                "lune-mux",
                Status::Fail,
                format!("{} exists and is not a socket", socket.display()),
            );
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Check::new(
                "lune-mux",
                Status::Warn,
                format!("not running at {} (luned starts it)", socket.display()),
            );
        }
        Err(error) => {
            return Check::new(
                "lune-mux",
                Status::Fail,
                format!("{}: {error}", socket.display()),
            );
        }
    }
    match luned::tasks::shared().block_on(server::probed(&socket)) {
        Ok(Probed::Answers(ran)) => {
            let build = ran.build.map_or_default(|build| format!("{build}, "));
            let pid = ran.pid.map_or_default(|pid| format!("pid {pid}, "));
            Check::new(
                "lune-mux",
                Status::Pass,
                format!("running ({build}{pid}at {})", socket.display()),
            )
        }
        Ok(Probed::Incompatible { said, side }) => Check::new("lune-mux", incompatible(side), said),
        Ok(Probed::NoneRuns) => Check::new(
            "lune-mux",
            Status::Warn,
            format!("not running at {} (luned starts it)", socket.display()),
        ),
        Err(error) => Check::new(
            "lune-mux",
            Status::Fail,
            format!("{}: {error}", socket.display()),
        ),
    }
}

const fn incompatible(side: Side) -> Status {
    match side {
        Side::Behind => Status::Warn,
        Side::Ahead => Status::Fail,
    }
}

fn version_line(bytes: &[u8]) -> Option<String> {
    String::from_utf8_lossy(bytes)
        .lines()
        .map(str::trim)
        .find(|line| line.contains(|c: char| c.is_ascii_digit()))
        .map(str::to_owned)
        .or_else(|| first_line(bytes))
}

fn gh_auth_failure(bytes: &[u8]) -> Option<String> {
    String::from_utf8_lossy(bytes)
        .lines()
        .find_map(|line| line.trim().strip_prefix("X "))
        .map(str::to_owned)
        .or_else(|| first_line(bytes))
}

fn first_line(bytes: &[u8]) -> Option<String> {
    String::from_utf8_lossy(bytes)
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_owned)
}

fn format_report(checks: &[Check]) -> String {
    let width = checks
        .iter()
        .map(|check| check.name.len())
        .max()
        .unwrap_or(0);
    let mut out = String::new();
    for check in checks {
        let label = check.status.label();
        let name = &check.name;
        let detail = &check.detail;
        let _ = writeln!(out, "{label:<5}  {name:<width$}  {detail}");
    }
    out
}

fn exit_code(checks: &[Check]) -> ExitCode {
    if checks.iter().any(|check| check.status == Status::Fail) {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::net::UnixListener;
    use std::process::ExitCode;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Barrier, Mutex};

    use super::*;

    #[test]
    fn format_report_aligns_status_and_names() {
        let checks = vec![
            Check::new("git", Status::Pass, "git version 2.45.0"),
            Check::new("gh auth", Status::Warn, "not logged in"),
            Check::new("lune-mux", Status::Fail, "permission denied"),
        ];
        let rendered = format_report(&checks);
        assert_eq!(
            rendered,
            "ok     git       git version 2.45.0\n\
             warn   gh auth   not logged in\n\
             error  lune-mux  permission denied\n"
        );
    }

    #[test]
    fn exit_code_succeeds_when_only_optional_checks_warn() {
        let checks = vec![
            Check::new("git", Status::Pass, "git version 2.45.0"),
            Check::new("gh", Status::Warn, "not found"),
            Check::new("zoxide", Status::Warn, "not found"),
            Check::new("luned", Status::Warn, "not running"),
            Check::new("lune-mux", Status::Warn, "not running"),
        ];
        assert_eq!(exit_code(&checks), ExitCode::SUCCESS);
    }

    #[test]
    fn exit_code_fails_when_git_or_required_socket_fails() {
        let missing_git = vec![
            Check::new("git", Status::Fail, "not found in PATH (required)"),
            Check::new("gh", Status::Pass, "gh version 2.50.0"),
        ];
        assert_eq!(exit_code(&missing_git), ExitCode::FAILURE);

        let broken_socket = vec![
            Check::new("git", Status::Pass, "git version 2.45.0"),
            Check::new("lune-mux", Status::Fail, "exists and is not a socket"),
        ];
        assert_eq!(exit_code(&broken_socket), ExitCode::FAILURE);
    }

    #[test]
    fn probe_binary_distinguishes_required_and_optional_missing_tools() {
        let missing = "lune-doctor-definitely-missing-binary-xyz";
        let required = probe_binary(missing, &["--version"], PROBE_TIMEOUT, true, "missing req");
        assert_eq!(required.status, Status::Fail);
        assert_eq!(required.detail, "missing req");

        let optional = probe_binary(missing, &["--version"], PROBE_TIMEOUT, false, "missing opt");
        assert_eq!(optional.status, Status::Warn);
        assert_eq!(optional.detail, "missing opt");
    }

    #[test]
    fn read_only_socket_checks_report_stopped_without_spawning() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = dir.path().join("lune");
        let (luned_check, _) = check_luned(&missing);
        assert_eq!(luned_check.status, Status::Warn, "{luned_check:?}");
        assert!(
            luned_check.detail.contains("not running"),
            "{luned_check:?}"
        );
        assert!(
            !missing.exists(),
            "doctor must not create the daemon folder"
        );

        let mux_check = check_mux(&missing);
        assert_eq!(mux_check.status, Status::Warn, "{mux_check:?}");
        assert!(mux_check.detail.contains("not running"), "{mux_check:?}");

        let entries: Vec<_> = fs::read_dir(dir.path()).expect("read_dir").collect();
        assert!(
            entries.is_empty(),
            "doctor must not create socket or lock files"
        );
    }

    #[test]
    fn a_mux_socket_that_never_answers_or_is_no_socket_fails() {
        let dir = tempfile::tempdir().expect("tempdir");
        let socket_path = dir.path().join(server::SOCKET);

        let listener = UnixListener::bind(&socket_path).expect("bind mux socket");
        let silent = check_mux(dir.path());
        assert_eq!(silent.status, Status::Fail, "{silent:?}");
        assert!(
            silent.detail.contains("did not say its build"),
            "{silent:?}"
        );
        drop(listener);

        let left_behind = check_mux(dir.path());
        assert_eq!(left_behind.status, Status::Warn, "{left_behind:?}");
        assert!(
            left_behind.detail.contains("not running"),
            "{left_behind:?}"
        );

        fs::remove_file(&socket_path).expect("remove socket");
        fs::write(&socket_path, b"not a socket").expect("write regular file");
        let broken = check_mux(dir.path());
        assert_eq!(broken.status, Status::Fail, "{broken:?}");
        assert!(broken.detail.contains("not a socket"), "{broken:?}");
    }

    #[test]
    fn only_a_peer_this_lune_cannot_replace_fails() {
        assert_eq!(incompatible(Side::Behind), Status::Warn);
        assert_eq!(incompatible(Side::Ahead), Status::Fail);
    }

    #[test]
    fn a_failed_gh_login_says_why_and_not_only_the_host() {
        let said = b"github.com\n  X Failed to log in to github.com using token (GH_TOKEN)\n  \
            - Active account: true\n";
        assert_eq!(
            gh_auth_failure(said).as_deref(),
            Some("Failed to log in to github.com using token (GH_TOKEN)")
        );
        let none = b"You are not logged into any GitHub hosts. To log in, run: gh auth login\n";
        assert_eq!(
            gh_auth_failure(none).as_deref(),
            Some("You are not logged into any GitHub hosts. To log in, run: gh auth login")
        );
        assert_eq!(gh_auth_failure(b""), None);
    }

    #[test]
    fn a_version_is_read_past_a_line_that_names_only_the_program() {
        let eza = b"eza - A modern, maintained replacement for ls\nv0.23.5 [+git]\n";
        assert_eq!(version_line(eza).as_deref(), Some("v0.23.5 [+git]"));
        assert_eq!(version_line(b"nightly\n").as_deref(), Some("nightly"));
    }

    #[test]
    fn mcp_check_reports_pass_warn_and_fail_without_leaking_secrets() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = dir.path().join("absent.toml");
        let empty_env = |_: &str| None;

        let none = check_mcp_with(Some(&missing), &empty_env, None);
        assert_eq!(none.name, "mcp");
        assert_eq!(none.status, Status::Pass);

        let config_path = dir.path().join("config.toml");
        fs::write(
            &config_path,
            "[mcp.servers.github]\ncommand = \"npx\"\nenv = { GITHUB_TOKEN = \"${GITHUB_TOKEN}\" }\n",
        )
        .expect("write config");
        let ok_env = |name: &str| (name == "GITHUB_TOKEN").then(|| "ghp_secret_value".to_owned());

        let healthy = check_mcp_with(Some(&config_path), &ok_env, Some(&ok_env));
        assert_eq!(healthy.status, Status::Pass, "{healthy:?}");
        assert!(!healthy.detail.contains("ghp_secret_value"));

        let failed = check_mcp_with(Some(&config_path), &empty_env, None);
        assert_eq!(failed.status, Status::Fail, "{failed:?}");
        assert!(failed.detail.contains("GITHUB_TOKEN"), "{failed:?}");
        assert!(failed.detail.contains("export GITHUB_TOKEN"), "{failed:?}");

        let dropped_path = dir.path().join("dropped.toml");
        fs::write(
            &dropped_path,
            "[mcp.servers.github]\ncommand = \"npx\"\nargs = [\"${GITHUB_TOKEN}\"]\n\
             [mcp.servers.dropped]\nargs = [\"alone\"]\n",
        )
        .expect("write config");
        let both = check_mcp_with(Some(&dropped_path), &empty_env, None);
        assert_eq!(both.status, Status::Fail, "{both:?}");
        assert!(both.detail.contains("GITHUB_TOKEN"), "{both:?}");
        assert!(both.detail.contains("mcp.servers.dropped"), "{both:?}");

        let daemon_drift = check_mcp_with(Some(&config_path), &ok_env, Some(&empty_env));
        assert_eq!(daemon_drift.status, Status::Fail, "{daemon_drift:?}");
        assert!(
            daemon_drift.detail.contains("missing in running luned"),
            "{daemon_drift:?}"
        );
        assert!(!daemon_drift.detail.contains("ghp_secret_value"));

        let warn_only = check_mcp_with(Some(&config_path), &empty_env, Some(&ok_env));
        assert_eq!(warn_only.status, Status::Warn, "{warn_only:?}");
        assert!(!warn_only.detail.contains("ghp_secret_value"));
    }

    #[test]
    fn collect_runs_independent_probe_chains_concurrently_and_preserves_order() {
        let barrier = Barrier::new(10);
        let gh_auth_called = AtomicBool::new(false);
        let mcp_pid = Mutex::new(None);

        let checks = collect_with(
            &|program, _required, _missing_detail| {
                barrier.wait();
                Check::new(program, Status::Pass, format!("ok {program}"))
            },
            &|| {
                gh_auth_called.store(true, Ordering::SeqCst);
                Check::new("gh auth", Status::Pass, "logged in")
            },
            &|| {
                barrier.wait();
                (Check::new("luned", Status::Pass, "running"), Some(4242))
            },
            &|| {
                barrier.wait();
                Check::new("lune-mux", Status::Pass, "running")
            },
            &|daemon_pid| {
                *mcp_pid.lock().expect("lock mcp_pid") = daemon_pid;
                Check::new("mcp", Status::Pass, "ready")
            },
        );

        let names: Vec<&str> = checks.iter().map(|check| check.name.as_str()).collect();
        let mut expected = vec!["git", "gh", "gh auth", "zoxide", "eza"];
        expected.extend(Harness::ALL.into_iter().map(agents::name));
        expected.extend(["luned", "lune-mux", "mcp"]);

        assert_eq!(names.len(), 12);
        assert_eq!(names, expected);
        assert!(gh_auth_called.load(Ordering::SeqCst));
        assert_eq!(*mcp_pid.lock().expect("lock mcp_pid"), Some(4242));
    }

    #[test]
    fn collect_skips_gh_auth_when_gh_fails_and_passes_missing_pid_to_mcp() {
        let gh_auth_called = AtomicBool::new(false);
        let mcp_pid = Mutex::new(Some(9999));

        let checks = collect_with(
            &|program, _required, missing_detail| {
                if program == "gh" {
                    Check::new("gh", Status::Warn, missing_detail)
                } else {
                    Check::new(program, Status::Pass, "ok")
                }
            },
            &|| {
                gh_auth_called.store(true, Ordering::SeqCst);
                Check::new("gh auth", Status::Pass, "logged in")
            },
            &|| (Check::new("luned", Status::Warn, "not running"), None),
            &|| Check::new("lune-mux", Status::Warn, "not running"),
            &|daemon_pid| {
                *mcp_pid.lock().expect("lock mcp_pid") = daemon_pid;
                Check::new("mcp", Status::Pass, "no MCP servers configured")
            },
        );

        assert!(!gh_auth_called.load(Ordering::SeqCst));
        assert_eq!(checks[1].name, "gh");
        assert_eq!(checks[1].status, Status::Warn);
        assert_eq!(
            checks[2],
            Check::new("gh auth", Status::Warn, "skipped (gh unavailable)")
        );
        assert_eq!(checks[9].name, "luned");
        assert_eq!(checks[10].name, "lune-mux");
        assert_eq!(checks[11].name, "mcp");
        assert_eq!(*mcp_pid.lock().expect("lock mcp_pid"), None);
    }
}

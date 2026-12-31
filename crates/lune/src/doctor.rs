use std::fmt::{self, Write as _};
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

const GH_TOKEN_VARIABLES: [&str; 2] = ["GH_TOKEN", "GITHUB_TOKEN"];

const GH_AUTH_TIMEOUT: Duration = Duration::from_secs(5);

const FIXED_CHECK_COUNT: usize = 8;

const CHECK_COUNT: usize = FIXED_CHECK_COUNT + Harness::ALL.len();

const CONCURRENT_PROBE_COUNT: usize = 6 + Harness::ALL.len();

const _: () = assert!(!PROBE_TIMEOUT.is_zero());
const _: () = assert!(!GH_AUTH_TIMEOUT.is_zero());
const _: () = assert!(CHECK_COUNT > FIXED_CHECK_COUNT);
const _: () = assert!(CHECK_COUNT == CONCURRENT_PROBE_COUNT + 2);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Requirement {
    Required,
    Optional,
}

impl Requirement {
    const fn failure_status(self) -> Status {
        match self {
            Requirement::Required => Status::Fail,
            Requirement::Optional => Status::Warn,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BinaryProbe {
    program: &'static str,
    requirement: Requirement,
    need: &'static str,
}

impl BinaryProbe {
    fn missing_detail(self) -> String {
        let BinaryProbe { program, need, .. } = self;
        format!("not found in PATH ({need}; install `{program}` and add it to PATH)")
    }
}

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

fn collect(folder: &Path) -> [Check; CHECK_COUNT] {
    collect_with(
        &|probe| probe_binary(probe, &["--version"], PROBE_TIMEOUT),
        &|| probe_gh_auth(GH_AUTH_TIMEOUT),
        &|| check_luned(folder),
        &|| check_mux(folder),
        &check_mcp,
    )
}

fn collect_with(
    probe_binary: &(impl Fn(BinaryProbe) -> Check + Sync),
    probe_gh_auth: &(impl Fn() -> Check + Sync),
    probe_luned: &(impl Fn() -> (Check, Option<PeerPid>) + Sync),
    probe_mux: &(impl Fn() -> Check + Sync),
    probe_mcp: &(impl Fn(Option<PeerPid>) -> Check + Sync),
) -> [Check; CHECK_COUNT] {
    thread::scope(|scope| {
        let git = scope.spawn(|| {
            probe_binary(BinaryProbe {
                program: "git",
                requirement: Requirement::Required,
                need: "required",
            })
        });
        let gh_chain = scope.spawn(|| {
            let gh = probe_binary(BinaryProbe {
                program: "gh",
                requirement: Requirement::Optional,
                need: "optional; needed for GitHub pull requests and issues",
            });
            let auth = if gh.status == Status::Pass {
                probe_gh_auth()
            } else {
                Check::new("gh auth", Status::Warn, "skipped (gh unavailable)")
            };
            (gh, auth)
        });
        let zoxide = scope.spawn(|| {
            probe_binary(BinaryProbe {
                program: "zoxide",
                requirement: Requirement::Optional,
                need: "optional; needed for directory discovery",
            })
        });
        let eza = scope.spawn(|| {
            probe_binary(BinaryProbe {
                program: "eza",
                requirement: Requirement::Optional,
                need: "optional; needed for directory listing",
            })
        });
        let harnesses = Harness::ALL.map(|harness| {
            scope.spawn(move || {
                probe_binary(BinaryProbe {
                    program: agents::name(harness),
                    requirement: Requirement::Optional,
                    need: "optional agent harness",
                })
            })
        });
        let luned_chain = scope.spawn(|| {
            let (luned_check, daemon_pid) = probe_luned();
            let mcp_check = probe_mcp(daemon_pid);
            (luned_check, mcp_check)
        });
        let mux = scope.spawn(probe_mux);

        let git_check = join_probe(git);
        let (gh_check, auth_check) = join_probe(gh_chain);
        let zoxide_check = join_probe(zoxide);
        let eza_check = join_probe(eza);
        let harness_checks = harnesses.map(join_probe);
        let (luned_check, mcp_check) = join_probe(luned_chain);
        let mux_check = join_probe(mux);

        let mut checks = [git_check, gh_check, auth_check, zoxide_check, eza_check]
            .into_iter()
            .chain(harness_checks)
            .chain([luned_check, mux_check, mcp_check]);
        let collected = std::array::from_fn(|_| {
            checks
                .next()
                .expect("doctor probe count matches CHECK_COUNT")
        });
        assert!(
            checks.next().is_none(),
            "every doctor probe is included in the report"
        );
        collected
    })
}

fn join_probe<T>(handle: thread::ScopedJoinHandle<'_, T>) -> T {
    match handle.join() {
        Ok(value) => value,
        Err(payload) => std::panic::resume_unwind(payload),
    }
}

fn probe_binary(probe: BinaryProbe, args: &[&str], timeout: Duration) -> Check {
    assert!(!probe.program.is_empty(), "binary probe requires a program");
    assert!(
        !probe.need.is_empty(),
        "binary probe says how much its program is needed"
    );
    assert!(!timeout.is_zero(), "binary probe timeout must be non-zero");
    let failure = probe.requirement.failure_status();
    let mut command = Command::new(probe.program);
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
            Check::new(probe.program, Status::Pass, detail)
        }
        Ok(Ran::Ended {
            status,
            stdout,
            stderr,
        }) => {
            let detail = first_line(&stderr)
                .or_else(|| first_line(&stdout))
                .unwrap_or_else(|| format!("exited with {status}"));
            Check::new(probe.program, failure, detail)
        }
        Ok(Ran::Stuck) => Check::new(probe.program, failure, "timed out"),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            Check::new(probe.program, failure, probe.missing_detail())
        }
        Err(error) => Check::new(probe.program, failure, error.to_string()),
    }
}

fn probe_gh_auth(timeout: Duration) -> Check {
    let mut command = Command::new("gh");
    command.args(["auth", "status", "--hostname", GH_HOSTNAME]);
    match program::run(&mut command, timeout) {
        Ok(Ran::Ended { status, .. }) if status.success() => {
            Check::new("gh auth", Status::Pass, "logged in")
        }
        Ok(Ran::Ended { stdout, stderr, .. }) => Check::new(
            "gh auth",
            Status::Warn,
            format_gh_auth_failure(&stdout, &stderr),
        ),
        Ok(Ran::Stuck) => Check::new("gh auth", Status::Warn, "timed out (run `gh auth status`)"),
        Err(error) => Check::new(
            "gh auth",
            Status::Warn,
            format!("{error} (run `gh auth status`)"),
        ),
    }
}

fn check_luned(folder: &Path) -> (Check, Option<PeerPid>) {
    let tasks = luned::tasks::shared();
    match tasks.block_on(daemon::info(folder)) {
        Ok(info) => {
            let pid = PeerPid::new(info.pid);
            let check =
                match release::of(&info.version, info.built, info.protocol, info.protocol_min) {
                    release::Of::Compatible(peer) => {
                        let pid_suffix = pid.map_or_default(|pid| format!(", pid {pid}"));
                        Check::new(
                            "luned",
                            Status::Pass,
                            format!("running ({peer}{pid_suffix})"),
                        )
                    }
                    release::Of::Incompatible(build) => {
                        let side = build.side();
                        let status = incompatible(side);
                        let detail = format_luned_incompatible(side, Incompatible::of(build, pid));
                        Check::new("luned", status, detail)
                    }
                };
            (check, pid)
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

fn check_mcp(daemon_pid: Option<PeerPid>) -> Check {
    let config_path = default_config_path();
    let daemon_env = daemon_pid.map(PeerPid::get).and_then(read_process_env);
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
            return Check::new("lune-mux", Status::Fail, format_mux_not_socket(&socket));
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
                format_mux_path_error(&socket, &error),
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
        Ok(Probed::Incompatible { said, side }) => Check::new(
            "lune-mux",
            incompatible(side),
            format_mux_incompatible(side, &said),
        ),
        Ok(Probed::NoneRuns) => Check::new(
            "lune-mux",
            Status::Warn,
            format!("not running at {} (luned starts it)", socket.display()),
        ),
        Err(error) => Check::new(
            "lune-mux",
            Status::Fail,
            format_mux_probe_error(&socket, &error),
        ),
    }
}

fn format_gh_auth_failure(stdout: &[u8], stderr: &[u8]) -> String {
    let Some(detail) = gh_auth_failure(stderr).or_else(|| gh_auth_failure(stdout)) else {
        return "not logged in (run `gh auth login`)".to_owned();
    };
    if detail.contains("gh auth login") {
        return detail;
    }
    if detail.starts_with("Timeout") {
        return format!("{detail} (run `gh auth status`)");
    }
    let token_variable = GH_TOKEN_VARIABLES
        .into_iter()
        .find(|variable| detail.ends_with(&format!("({variable})")));
    match token_variable {
        Some(variable) => format!("{detail} (check or unset `{variable}`)"),
        None => format!("{detail} (run `gh auth login`)"),
    }
}

fn format_luned_incompatible(side: Side, detail: impl fmt::Display) -> String {
    match side {
        Side::Behind => format!("{detail} (run `lune update`)"),
        Side::Ahead => format!("{detail} (upgrade `lune` on PATH)"),
    }
}

fn format_mux_incompatible(side: Side, said: &str) -> String {
    match side {
        Side::Behind => format!("{said} (run `lune update --mux`, which restarts every terminal)"),
        Side::Ahead => format!("{said} (upgrade `lune` on PATH)"),
    }
}

fn format_mux_not_socket(socket: &Path) -> String {
    format!(
        "{} exists and is not a socket (remove it, and luned starts lune-mux there)",
        socket.display()
    )
}

fn format_mux_path_error(socket: &Path, error: &io::Error) -> String {
    format!(
        "{}: {error} (check who owns that path and its permissions)",
        socket.display()
    )
}

fn format_mux_probe_error(socket: &Path, error: &io::Error) -> String {
    if error.kind() == io::ErrorKind::PermissionDenied {
        return format_mux_path_error(socket, error);
    }
    format!(
        "{}: {error} (try again; if it repeats, end that lune-mux, which ends its terminals, \
         and luned starts another)",
        socket.display()
    )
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
    use std::os::unix::fs::PermissionsExt as _;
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
        let required = probe_binary(
            BinaryProbe {
                program: missing,
                requirement: Requirement::Required,
                need: "missing req",
            },
            &["--version"],
            PROBE_TIMEOUT,
        );
        assert_eq!(required.status, Status::Fail);
        assert_eq!(
            required.detail,
            format!("not found in PATH (missing req; install `{missing}` and add it to PATH)")
        );

        let optional = probe_binary(
            BinaryProbe {
                program: missing,
                requirement: Requirement::Optional,
                need: "missing opt",
            },
            &["--version"],
            PROBE_TIMEOUT,
        );
        assert_eq!(optional.status, Status::Warn);
        assert_eq!(
            optional.detail,
            format!("not found in PATH (missing opt; install `{missing}` and add it to PATH)")
        );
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
        let barrier = Barrier::new(CONCURRENT_PROBE_COUNT);
        let gh_auth_called = AtomicBool::new(false);
        let expected_pid = PeerPid::new(4242).expect("valid test pid");
        let mcp_pid = Mutex::new(None);

        let checks = collect_with(
            &|probe| {
                let expected_requirement = if probe.program == "git" {
                    Requirement::Required
                } else {
                    Requirement::Optional
                };
                assert_eq!(probe.requirement, expected_requirement);
                barrier.wait();
                Check::new(probe.program, Status::Pass, format!("ok {}", probe.program))
            },
            &|| {
                gh_auth_called.store(true, Ordering::SeqCst);
                Check::new("gh auth", Status::Pass, "logged in")
            },
            &|| {
                barrier.wait();
                (
                    Check::new("luned", Status::Pass, "running"),
                    Some(expected_pid),
                )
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

        assert_eq!(names.len(), CHECK_COUNT);
        assert_eq!(names, expected);
        assert!(gh_auth_called.load(Ordering::SeqCst));
        assert_eq!(*mcp_pid.lock().expect("lock mcp_pid"), Some(expected_pid));
    }

    #[test]
    fn collect_skips_gh_auth_when_gh_fails_and_passes_missing_pid_to_mcp() {
        let gh_auth_called = AtomicBool::new(false);
        let initial_pid = PeerPid::new(9999).expect("valid test pid");
        let mcp_pid = Mutex::new(Some(initial_pid));

        let checks = collect_with(
            &|probe| {
                if probe.program == "gh" {
                    Check::new("gh", Status::Warn, probe.missing_detail())
                } else {
                    Check::new(probe.program, Status::Pass, "ok")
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
        let tail = &checks[CHECK_COUNT - 3..];
        assert_eq!(tail[0].name, "luned");
        assert_eq!(tail[1].name, "lune-mux");
        assert_eq!(tail[2].name, "mcp");
        assert_eq!(*mcp_pid.lock().expect("lock mcp_pid"), None);
    }

    #[test]
    fn a_gh_auth_failure_hints_at_what_can_mend_it() {
        for (said, detail) in [
            (
                "github.com\n  X Failed to log in to github.com account me (keyring)\n",
                "Failed to log in to github.com account me (keyring) (run `gh auth login`)",
            ),
            (
                "github.com\n  X Failed to log in to github.com using token (GH_TOKEN)\n",
                "Failed to log in to github.com using token (GH_TOKEN) (check or unset `GH_TOKEN`)",
            ),
            (
                "github.com\n  X Failed to log in to github.com using token (GITHUB_TOKEN)\n",
                "Failed to log in to github.com using token (GITHUB_TOKEN) \
                 (check or unset `GITHUB_TOKEN`)",
            ),
            (
                "github.com\n  X Timeout trying to log in to github.com account me (keyring)\n",
                "Timeout trying to log in to github.com account me (keyring) \
                 (run `gh auth status`)",
            ),
            (
                "You are not logged into any GitHub hosts. To log in, run: gh auth login\n",
                "You are not logged into any GitHub hosts. To log in, run: gh auth login",
            ),
            ("", "not logged in (run `gh auth login`)"),
        ] {
            assert_eq!(format_gh_auth_failure(b"", said.as_bytes()), detail);
            assert_eq!(format_gh_auth_failure(said.as_bytes(), b""), detail);
        }
    }

    #[test]
    fn an_incompatible_peer_hints_at_the_update_of_the_older_side() {
        assert_eq!(
            format_luned_incompatible(Side::Behind, "update luned"),
            "update luned (run `lune update`)"
        );
        assert_eq!(
            format_luned_incompatible(Side::Ahead, "update this lune"),
            "update this lune (upgrade `lune` on PATH)"
        );
        assert_eq!(
            format_mux_incompatible(Side::Behind, "lune-mux is older"),
            "lune-mux is older (run `lune update --mux`, which restarts every terminal)"
        );
        assert_eq!(
            format_mux_incompatible(Side::Ahead, "lune-mux is newer"),
            "lune-mux is newer (upgrade `lune` on PATH)"
        );
    }

    #[test]
    fn a_luned_that_cannot_be_asked_is_not_sent_to_an_update_that_fails_the_same_way() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755)).expect("open folder");
        let (refused, pid) = check_luned(dir.path());
        assert_eq!(refused.status, Status::Fail, "{refused:?}");
        assert!(
            refused.detail.contains("is open to other users"),
            "{refused:?}"
        );
        assert!(!refused.detail.contains("lune update"), "{refused:?}");
        assert_eq!(pid, None);
    }

    #[test]
    fn a_mux_socket_failure_hints_at_a_repair_that_does_not_ask_the_socket() {
        let socket = Path::new("/tmp/lune/mux.sock");
        assert_eq!(
            format_mux_not_socket(socket),
            "/tmp/lune/mux.sock exists and is not a socket \
             (remove it, and luned starts lune-mux there)"
        );

        let denied = io::Error::new(io::ErrorKind::PermissionDenied, "permission denied");
        let path_hint = "/tmp/lune/mux.sock: permission denied \
             (check who owns that path and its permissions)";
        assert_eq!(format_mux_path_error(socket, &denied), path_hint);
        assert_eq!(format_mux_probe_error(socket, &denied), path_hint);

        let silent = io::Error::new(io::ErrorKind::TimedOut, "it did not say its build in 4s");
        assert_eq!(
            format_mux_probe_error(socket, &silent),
            "/tmp/lune/mux.sock: it did not say its build in 4s (try again; if it repeats, end \
             that lune-mux, which ends its terminals, and luned starts another)"
        );
    }

    #[test]
    fn missing_tool_details_include_install_and_path_hints() {
        let checks = collect_with(
            &|probe| {
                Check::new(
                    probe.program,
                    probe.requirement.failure_status(),
                    probe.missing_detail(),
                )
            },
            &|| Check::new("gh auth", Status::Pass, "logged in"),
            &|| (Check::new("luned", Status::Pass, "running"), None),
            &|| Check::new("lune-mux", Status::Pass, "running"),
            &|_| Check::new("mcp", Status::Pass, "ready"),
        );

        let git = checks
            .iter()
            .find(|check| check.name == "git")
            .expect("git");
        assert_eq!(git.status, Status::Fail);
        assert!(git.detail.contains("required"), "{git:?}");
        assert!(git.detail.contains("install `git`"), "{git:?}");
        assert!(git.detail.contains("PATH"), "{git:?}");

        for optional in ["gh", "zoxide", "eza"] {
            let check = checks
                .iter()
                .find(|check| check.name == optional)
                .expect(optional);
            assert_eq!(check.status, Status::Warn);
            assert!(check.detail.contains("optional"), "{check:?}");
            assert!(
                check.detail.contains(&format!("install `{optional}`")),
                "{check:?}"
            );
            assert!(check.detail.contains("PATH"), "{check:?}");
        }

        for harness in Harness::ALL {
            let name = agents::name(harness);
            let check = checks.iter().find(|check| check.name == name).expect(name);
            assert_eq!(check.status, Status::Warn);
            assert!(check.detail.contains("optional agent harness"), "{check:?}");
            assert!(
                check.detail.contains(&format!("install `{name}`")),
                "{check:?}"
            );
            assert!(check.detail.contains("PATH"), "{check:?}");
        }
    }
}

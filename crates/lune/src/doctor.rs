use std::fmt::Write as _;
use std::fs;
use std::io;
use std::os::unix::fs::FileTypeExt as _;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Command, ExitCode};
use std::time::Duration;

use luned::program::{self, Ran};
use luned::{PeerPid, release};

use crate::agents::{self, Harness};
use crate::daemon::{self, Unreached};

const PROBE_TIMEOUT: Duration = Duration::from_secs(3);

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
    let mut checks = Vec::new();
    checks.push(probe_binary(
        "git",
        &["--version"],
        PROBE_TIMEOUT,
        true,
        "not found in PATH (required)",
    ));
    let gh = probe_binary(
        "gh",
        &["--version"],
        PROBE_TIMEOUT,
        false,
        "not found in PATH (optional; needed for GitHub pull requests and issues)",
    );
    let gh_ok = gh.status == Status::Pass;
    checks.push(gh);
    checks.push(if gh_ok {
        probe_gh_auth(GH_AUTH_TIMEOUT)
    } else {
        Check::new("gh auth", Status::Warn, "skipped (gh unavailable)")
    });
    checks.push(probe_binary(
        "zoxide",
        &["--version"],
        PROBE_TIMEOUT,
        false,
        "not found in PATH (optional; needed for directory discovery)",
    ));
    checks.push(probe_binary(
        "eza",
        &["--version"],
        PROBE_TIMEOUT,
        false,
        "not found in PATH (optional; needed for directory listing)",
    ));
    for harness in Harness::ALL {
        let program = agents::name(harness);
        checks.push(probe_binary(
            program,
            &["--version"],
            PROBE_TIMEOUT,
            false,
            "not found in PATH (optional agent harness)",
        ));
    }
    checks.push(check_luned(folder));
    checks.push(check_mux_socket(folder));
    checks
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
            let detail = first_line(&stdout)
                .or_else(|| first_line(&stderr))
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
    command.args(["auth", "status"]);
    match program::run(&mut command, timeout) {
        Ok(Ran::Ended { status, .. }) if status.success() => {
            Check::new("gh auth", Status::Pass, "logged in")
        }
        Ok(Ran::Ended { stdout, stderr, .. }) => {
            let detail = first_line(&stderr)
                .or_else(|| first_line(&stdout))
                .unwrap_or_else(|| "not logged in (run `gh auth login`)".to_owned());
            Check::new("gh auth", Status::Warn, detail)
        }
        Ok(Ran::Stuck) => Check::new("gh auth", Status::Warn, "timed out"),
        Err(error) => Check::new("gh auth", Status::Warn, error.to_string()),
    }
}

fn check_luned(folder: &Path) -> Check {
    let tasks = luned::tasks::shared();
    match tasks.block_on(daemon::info(folder)) {
        Ok(info) => {
            let build = release::spelled(&info.version, info.built);
            let pid = PeerPid::new(info.pid).map_or_default(|pid| format!(" (pid {pid})"));
            Check::new("luned", Status::Pass, format!("running ({build}{pid})"))
        }
        Err(Unreached::NoneRuns(path)) => Check::new(
            "luned",
            Status::Warn,
            format!(
                "not running in {} (starts when lune launches)",
                path.display()
            ),
        ),
        Err(Unreached::Failed(why)) => Check::new("luned", Status::Fail, why),
    }
}

fn check_mux_socket(folder: &Path) -> Check {
    let socket = folder.join(luned::mux::own::server::SOCKET);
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
                format!("not running at {} (starts with luned)", socket.display()),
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
    match UnixStream::connect(&socket) {
        Ok(_stream) => Check::new(
            "lune-mux",
            Status::Pass,
            format!("listening at {}", socket.display()),
        ),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) =>
        {
            Check::new(
                "lune-mux",
                Status::Warn,
                format!("not running at {} (starts with luned)", socket.display()),
            )
        }
        Err(error) => Check::new(
            "lune-mux",
            Status::Fail,
            format!("{}: {error}", socket.display()),
        ),
    }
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
        let luned_check = check_luned(&missing);
        assert_eq!(luned_check.status, Status::Warn, "{luned_check:?}");
        assert!(
            luned_check.detail.contains("not running"),
            "{luned_check:?}"
        );
        assert!(
            !missing.exists(),
            "doctor must not create the daemon folder"
        );

        let mux_check = check_mux_socket(&missing);
        assert_eq!(mux_check.status, Status::Warn, "{mux_check:?}");
        assert!(mux_check.detail.contains("not running"), "{mux_check:?}");

        let entries: Vec<_> = fs::read_dir(dir.path()).expect("read_dir").collect();
        assert!(
            entries.is_empty(),
            "doctor must not create socket or lock files"
        );
    }

    #[test]
    fn mux_socket_check_reports_listening_and_non_socket_collision() {
        let dir = tempfile::tempdir().expect("tempdir");
        let socket_path = dir.path().join(luned::mux::own::server::SOCKET);

        let listener = UnixListener::bind(&socket_path).expect("bind mux socket");
        let listening = check_mux_socket(dir.path());
        assert_eq!(listening.status, Status::Pass, "{listening:?}");
        assert!(listening.detail.contains("listening"), "{listening:?}");
        drop(listener);

        fs::remove_file(&socket_path).expect("remove socket");
        fs::write(&socket_path, b"not a socket").expect("write regular file");
        let broken = check_mux_socket(dir.path());
        assert_eq!(broken.status, Status::Fail, "{broken:?}");
        assert!(broken.detail.contains("not a socket"), "{broken:?}");
    }
}

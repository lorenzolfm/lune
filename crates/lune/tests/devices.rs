use std::env;
use std::fs;
use std::io::{BufRead as _, BufReader, Read as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::thread;

use lune_waits::built;
use rustix::process::{Pid, Signal, kill_process};

static LUNE: LazyLock<String> = LazyLock::new(|| built::program("lune"));

const STDOUT_LINES_MAX: usize = 256;

struct IsolatedDaemon {
    _root: tempfile::TempDir,
    runtime_dir: PathBuf,
    config_dir: PathBuf,
    state_dir: PathBuf,
    home_dir: PathBuf,
    bin_dir: PathBuf,
}

impl IsolatedDaemon {
    fn new() -> Self {
        let root = tempfile::tempdir().expect("create tempdir");
        let runtime_dir = root.path().join("run");
        let config_dir = root.path().join("config");
        let state_dir = root.path().join("state");
        let home_dir = root.path().join("home");
        for dir in [&runtime_dir, &config_dir, &state_dir, &home_dir] {
            fs::create_dir_all(dir).expect("create isolated dir");
        }
        fs::set_permissions(&runtime_dir, fs::Permissions::from_mode(0o700))
            .expect("chmod runtime dir");

        let lune_path = PathBuf::from(LUNE.as_str());
        let lune_bin_dir = lune_path
            .parent()
            .expect("lune binary has parent dir")
            .to_path_buf();
        assert!(
            lune_bin_dir.join("luned").exists(),
            "build luned first so {} exists",
            lune_bin_dir.join("luned").display()
        );

        Self {
            _root: root,
            runtime_dir,
            config_dir,
            state_dir,
            home_dir,
            bin_dir: lune_bin_dir,
        }
    }

    fn folder(&self) -> PathBuf {
        self.runtime_dir.join("lune")
    }

    fn lune_command(&self, args: &[&str]) -> Command {
        let original_path = env::var_os("PATH").unwrap_or_default();
        let mut paths = vec![self.bin_dir.clone()];
        paths.extend(env::split_paths(&original_path));
        let joined_path = env::join_paths(paths).expect("join PATH");

        let mut command = Command::new(LUNE.as_str());
        command
            .args(args)
            .env("XDG_RUNTIME_DIR", &self.runtime_dir)
            .env("XDG_CONFIG_HOME", &self.config_dir)
            .env("XDG_STATE_HOME", &self.state_dir)
            .env("HOME", &self.home_dir)
            .env("PATH", joined_path);
        command
    }

    fn run_lune(&self, args: &[&str]) -> Output {
        self.lune_command(args).output().expect("run lune")
    }
}

impl Drop for IsolatedDaemon {
    fn drop(&mut self) {
        if !self.folder().exists() {
            return;
        }
        let planned = self.run_lune(&["terminate"]);
        let stderr = String::from_utf8_lossy(&planned.stderr);
        let plan = stderr
            .split_once("--yes ")
            .and_then(|(_, rest)| rest.split_whitespace().next());
        if let Some(plan) = plan {
            let ended = self.run_lune(&["terminate", "--yes", plan]);
            if !ended.status.success() {
                eprintln!(
                    "isolated luned was left running: {}",
                    String::from_utf8_lossy(&ended.stderr)
                );
            }
        }
    }
}

fn assert_luned_started(folder: &Path) {
    assert!(
        folder.join(luned::folder::SOCKET).exists(),
        "expected luned socket in {}",
        folder.display()
    );
}

#[test]
fn devices_list_cold_starts_luned() {
    let env = IsolatedDaemon::new();
    assert!(!env.folder().join(luned::folder::SOCKET).exists());

    let output = env.run_lune(&["devices", "list"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_ne!(
        output.status.code(),
        Some(5),
        "must not exit 5 (luned not running); stderr={stderr}"
    );
    assert!(
        !stderr.contains("no luned runs"),
        "must not report luned not running; stderr={stderr}"
    );
    assert!(
        (output.status.success() && stdout.contains("No paired devices."))
            || stderr.contains("tailnet device allowlist is unavailable"),
        "unexpected `lune devices list` output on cold start; status={:?}\nstdout={stdout}\nstderr={stderr}",
        output.status.code()
    );
    assert_luned_started(&env.folder());
}

#[test]
fn devices_revoke_cold_starts_luned() {
    let env = IsolatedDaemon::new();
    assert!(!env.folder().join(luned::folder::SOCKET).exists());

    let output = env.run_lune(&["devices", "revoke", "nonexistentdevice"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_ne!(
        output.status.code(),
        Some(5),
        "must not exit 5 (luned not running); stderr={stderr}"
    );
    assert!(
        !stderr.contains("no luned runs"),
        "must not report luned not running; stderr={stderr}"
    );
    assert!(
        (output.status.success() && stdout.contains("nonexistentdevice was not paired."))
            || stderr.contains("tailnet device allowlist is unavailable"),
        "unexpected `lune devices revoke` output on cold start; status={:?}\nstdout={stdout}\nstderr={stderr}",
        output.status.code()
    );
    assert_luned_started(&env.folder());
}

enum PairProgress {
    Exited(ExitStatus),
    WaitingForClaim,
}

#[test]
fn devices_pair_cold_starts_luned() {
    let env = IsolatedDaemon::new();
    assert!(!env.folder().join(luned::folder::SOCKET).exists());

    let mut child = env
        .lune_command(&["devices", "pair"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn lune devices pair");

    let stdout_pipe = child.stdout.take().expect("stdout piped");
    let mut stderr_pipe = child.stderr.take().expect("stderr piped");
    let waiting = Arc::new(AtomicBool::new(false));
    let waiting_reader = Arc::clone(&waiting);

    let stdout_thread = thread::spawn(move || {
        let mut reader = BufReader::new(stdout_pipe);
        let mut collected = String::new();
        let mut line = String::new();
        for _ in 0..STDOUT_LINES_MAX {
            let read = reader.read_line(&mut line).expect("read stdout");
            if read == 0 {
                break;
            }
            if line.contains("Waiting for phone to pair") {
                waiting_reader.store(true, Ordering::Release);
            }
            collected.push_str(&line);
            line.clear();
        }
        collected
    });
    let stderr_thread = thread::spawn(move || {
        let mut collected = String::new();
        stderr_pipe
            .read_to_string(&mut collected)
            .expect("read stderr");
        collected
    });

    let progress = lune_waits::eventually("lune devices pair starts or exits", || {
        if let Some(exited) = child.try_wait().expect("poll lune devices pair") {
            return Some(PairProgress::Exited(exited));
        }
        waiting
            .load(Ordering::Acquire)
            .then_some(PairProgress::WaitingForClaim)
    });

    let (status, canceled) = match progress {
        PairProgress::Exited(exited) => (exited, false),
        PairProgress::WaitingForClaim => {
            let raw_pid = i32::try_from(child.id()).expect("child pid fits in i32");
            let pid = Pid::from_raw(raw_pid).expect("child pid is non-zero");
            let killed = kill_process(pid, Signal::TERM);
            assert!(
                matches!(killed, Ok(()) | Err(rustix::io::Errno::SRCH)),
                "SIGTERM to child failed unexpectedly: {killed:?}"
            );
            let exited = lune_waits::ended("canceled lune devices pair exits", &mut child);
            (exited, true)
        }
    };

    let stdout = stdout_thread.join().expect("join stdout thread");
    let stderr = stderr_thread.join().expect("join stderr thread");

    assert_ne!(
        status.code(),
        Some(5),
        "must not exit 5 (luned not running); stderr={stderr}"
    );
    assert!(
        !stderr.contains("no luned runs"),
        "must not report luned not running; stderr={stderr}"
    );
    if canceled {
        assert!(
            stdout.contains("lune://pair?"),
            "pairing banner must print link; stdout={stdout}"
        );
        assert!(
            !stdout.contains('\x1b'),
            "non-TTY pairing banner must omit ANSI escapes; stdout={stdout}"
        );
    }
    assert_luned_started(&env.folder());
}

#[test]
fn devices_revoke_rejects_invalid_id_without_starting_luned() {
    let env = IsolatedDaemon::new();
    assert!(!env.folder().join(luned::folder::SOCKET).exists());

    let output = env.run_lune(&["devices", "revoke", "bad-id!"]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("StableID"),
        "expected StableID validation error, got stderr={stderr}"
    );
    assert!(
        !env.folder().join(luned::folder::SOCKET).exists(),
        "invalid device id must fail before starting luned"
    );
}

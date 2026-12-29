use std::env;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::LazyLock;

use lune_waits::built;

static LUNE: LazyLock<String> = LazyLock::new(|| built::program("lune"));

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

    fn run_lune(&self, args: &[&str]) -> Output {
        let original_path = env::var_os("PATH").unwrap_or_default();
        let mut paths = vec![self.bin_dir.clone()];
        paths.extend(env::split_paths(&original_path));
        let joined_path = env::join_paths(paths).expect("join PATH");

        Command::new(LUNE.as_str())
            .args(args)
            .env("XDG_RUNTIME_DIR", &self.runtime_dir)
            .env("XDG_CONFIG_HOME", &self.config_dir)
            .env("XDG_STATE_HOME", &self.state_dir)
            .env("HOME", &self.home_dir)
            .env("PATH", joined_path)
            .output()
            .expect("run lune")
    }
}

impl Drop for IsolatedDaemon {
    fn drop(&mut self) {
        let folder = self.folder();
        if folder.exists() {
            let folders = luned::terminate::Folders::of(&folder);
            let running = luned::terminate::running(&folders);
            let ids = running.lune_ids();
            if !ids.is_empty() {
                let _ = luned::terminate::end(&ids);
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

    let output = env.run_lune(&["devices", "revoke", "nonexistent-device"]);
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
    assert_luned_started(&env.folder());
}

#[test]
fn devices_pair_cold_starts_luned() {
    let env = IsolatedDaemon::new();
    assert!(!env.folder().join(luned::folder::SOCKET).exists());

    let output = env.run_lune(&["devices", "pair"]);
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
    assert_luned_started(&env.folder());
}

use std::env;
use std::fs;
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::LazyLock;

use lune_waits::built;
use serde_json::Value;

static LUNE: LazyLock<String> = LazyLock::new(|| built::program("lune"));
const PR_URL: &str = "https://github.com/owner/repo/pull/42";
const REVIEW_URL: &str = "https://github.com/owner/repo/pull/42#pullrequestreview-777";

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "Tester")
        .env("GIT_AUTHOR_EMAIL", "tester@example.com")
        .env("GIT_COMMITTER_NAME", "Tester")
        .env("GIT_COMMITTER_EMAIL", "tester@example.com")
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn init_worktree(dir: &Path) -> String {
    git(dir, &["init", "-q", "-b", "feat"]);
    git(
        dir,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/owner/repo.git",
        ],
    );
    fs::write(dir.join("file.txt"), "hello\n").expect("write file");
    git(dir, &["add", "file.txt"]);
    git(dir, &["commit", "-q", "-m", "initial"]);
    git(dir, &["rev-parse", "HEAD"])
}

fn install_fake_gh(bin: &Path, head_file: &Path, posts_log: &Path) {
    let script = format!(
        "#!/bin/sh\n\
         if [ \"$1\" = 'pr' ] && [ \"$2\" = 'view' ]; then\n\
             head=$(cat '{head}')\n\
             printf '{{\"state\":\"OPEN\",\"headRefOid\":\"%s\"}}\\n' \"$head\"\n\
             exit 0\n\
         fi\n\
         if [ \"$1\" = 'api' ]; then\n\
             payload=$(cat)\n\
             printf '%s\\n' \"$payload\" >> '{posts}'\n\
             printf '{{\"html_url\":\"{review_url}\"}}\\n'\n\
             exit 0\n\
         fi\n\
         printf 'unexpected gh args: %s\\n' \"$*\" >&2\n\
         exit 2\n",
        head = head_file.display(),
        posts = posts_log.display(),
        review_url = REVIEW_URL,
    );
    let gh = bin.join("gh");
    fs::write(&gh, script).expect("write fake gh");
    fs::set_permissions(&gh, fs::Permissions::from_mode(0o755)).expect("chmod fake gh");
}

fn run_lune_ack(cwd: &Path, bin: &Path, stdin_text: &str) -> (bool, String, String) {
    let current_path = env::var_os("PATH").unwrap_or_default();
    let path =
        env::join_paths(std::iter::once(bin.to_path_buf()).chain(env::split_paths(&current_path)))
            .expect("join PATH");
    let mut child = Command::new(&*LUNE)
        .args(["review", "--ack", PR_URL])
        .current_dir(cwd)
        .env("PATH", path)
        .env("XDG_STATE_HOME", bin.join("state"))
        .env("XDG_RUNTIME_DIR", bin.join("run"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn lune");
    child
        .stdin
        .take()
        .expect("piped stdin")
        .write_all(stdin_text.as_bytes())
        .expect("write stdin");
    let output = child.wait_with_output().expect("wait for lune");
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

#[test]
fn review_ack_cli_checks_head_posts_comment_and_handles_moved_head_and_repush() {
    let scratch = tempfile::tempdir().unwrap();
    let repo = scratch.path().join("repo");
    let bin = scratch.path().join("bin");
    fs::create_dir_all(&repo).unwrap();
    fs::create_dir_all(&bin).unwrap();

    let local_sha = init_worktree(&repo);
    let head_file = scratch.path().join("pr_head");
    let posts_log = scratch.path().join("posts.jsonl");
    fs::write(&head_file, &local_sha).unwrap();
    install_fake_gh(&bin, &head_file, &posts_log);

    let (ok, stdout, stderr) = run_lune_ack(&repo, &bin, "a\n\nn\n");
    assert!(!ok, "stdout={stdout}\nstderr={stderr}");
    assert!(!posts_log.exists(), "must not post when confirmation is no");

    let (ok, stdout, stderr) = run_lune_ack(&repo, &bin, "a\nchecked `foo` & $bar\ny\n");
    assert!(ok, "stdout={stdout}\nstderr={stderr}");
    assert_eq!(stdout.trim(), REVIEW_URL);
    assert!(
        !stderr.contains("you reviewed one commit and would ACK another"),
        "{stderr}"
    );

    let repushed_sha = "cccccccccccccccccccccccccccccccccccccccc";
    fs::write(&head_file, repushed_sha).unwrap();

    let (ok, stdout, stderr) = run_lune_ack(&repo, &bin, "n\n");
    assert!(!ok, "stdout={stdout}\nstderr={stderr}");
    assert!(
        stderr.contains("you reviewed one commit and would ACK another"),
        "expected moved-head question in stderr:\n{stderr}"
    );

    let (ok, stdout, stderr) = run_lune_ack(&repo, &bin, "y\nu\n\ny\n");
    assert!(ok, "stdout={stdout}\nstderr={stderr}");
    assert_eq!(stdout.trim(), REVIEW_URL);
    assert!(
        stderr.contains("you reviewed one commit and would ACK another"),
        "{stderr}"
    );

    let logged = fs::read_to_string(&posts_log).unwrap();
    let payloads: Vec<Value> = logged
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(
        payloads.len(),
        2,
        "expected exactly 2 posted reviews: {payloads:?}"
    );

    assert_eq!(payloads[0]["event"], "COMMENT");
    assert_eq!(payloads[0]["commit_id"], local_sha);
    assert_eq!(
        payloads[0]["body"],
        format!("checked `foo` & $bar\n\nACK {local_sha}")
    );
    assert!(
        payloads[0]["body"]
            .as_str()
            .unwrap()
            .ends_with(&format!("ACK {local_sha}"))
    );

    assert_eq!(payloads[1]["event"], "COMMENT");
    assert_eq!(payloads[1]["commit_id"], repushed_sha);
    assert_eq!(payloads[1]["body"], format!("utACK {repushed_sha}"));

    let ack_with_harness = Command::new(&*LUNE)
        .args(["review", "--ack", "--harness", "claude", PR_URL])
        .current_dir(&repo)
        .output()
        .expect("spawn lune with --ack and --harness");
    assert!(!ack_with_harness.status.success());

    let bare = scratch.path().join("bare.git");
    fs::create_dir_all(&bare).unwrap();
    git(&bare, &["init", "-q", "--bare"]);
    git(
        &bare,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/owner/repo.git",
        ],
    );
    let (ok, stdout, stderr) = run_lune_ack(&bare, &bin, "a\n\ny\n");
    assert!(
        ok,
        "bare repo should skip worktree head check: stdout={stdout}\nstderr={stderr}"
    );
    assert_eq!(stdout.trim(), REVIEW_URL);
}

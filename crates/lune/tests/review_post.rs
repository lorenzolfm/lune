use std::fs;
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use lune_domain::reviews::{FindingId, ReviewLink, ReviewReport};
use lune_waits::built;
use serde_json::Value;
use tempfile::TempDir;

const SHA_1: &str = "0123456789abcdef0123456789abcdef01234567";
const SHA_2: &str = "fedcba9876543210fedcba9876543210fedcba98";
const PR_URL: &str = "https://github.com/acme/widget/pull/42";

fn write_fake_gh(dir: &Path, body: &str) -> PathBuf {
    let path = dir.join("gh");
    fs::write(&path, body).expect("write fake gh");
    let mut perms = fs::metadata(&path).expect("stat fake gh").permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&path, perms).expect("chmod fake gh");
    path
}

fn path_with_fake_gh(fake_dir: &Path) -> std::ffi::OsString {
    let mut paths = vec![fake_dir.to_path_buf()];
    if let Some(existing) = std::env::var_os("PATH") {
        paths.extend(std::env::split_paths(&existing));
    }
    std::env::join_paths(paths).expect("join PATH")
}

fn write_review_json(state_home: &Path, sha: &str, json: &str) -> PathBuf {
    let dir = state_home
        .join("lune")
        .join("reviews")
        .join("acme")
        .join("widget")
        .join("42")
        .join(sha);
    fs::create_dir_all(&dir).expect("create review dir");
    let path = dir.join("review.json");
    fs::write(&path, json).expect("write review.json");
    path
}

fn run_lune_review_post(
    fake_bin: &Path,
    state_home: &Path,
    work_dir: &Path,
    pr_link: &str,
    stdin_text: &str,
) -> std::process::Output {
    let mut child = Command::new(built::program("lune"))
        .args(["review", "--post", pr_link])
        .current_dir(work_dir)
        .env("PATH", path_with_fake_gh(fake_bin))
        .env("XDG_STATE_HOME", state_home)
        .env("XDG_RUNTIME_DIR", state_home.join("run"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn lune");
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(stdin_text.as_bytes()).expect("write stdin");
    }
    child.wait_with_output().expect("wait for lune")
}

fn fake_gh_script(log_dir: &Path, live_head: &str, mode: &str) -> String {
    let log = log_dir.display();
    format!(
        r#"#!/bin/sh
set -eu
log_dir="{log}"
live_head="{live_head}"
mode="{mode}"

if [ "${{1:-}}" = "pr" ] && [ "${{2:-}}" = "view" ]; then
    printf '{{"headRefOid":"%s"}}\n' "$live_head"
    exit 0
fi

if [ "${{1:-}}" = "api" ]; then
    shift
    endpoint=""
    method="GET"
    input_file=""
    while [ "$#" -gt 0 ]; do
        case "$1" in
            --method|-X)
                method="$2"
                shift 2
                ;;
            --input)
                input_file="$2"
                shift 2
                ;;
            --paginate)
                shift
                ;;
            *)
                endpoint="$1"
                shift
                ;;
        esac
    done

    if [ "$method" = "POST" ] && [ "$endpoint" = "repos/acme/widget/pulls/42/reviews" ]; then
        count_file="$log_dir/post_count"
        n=0
        if [ -f "$count_file" ]; then
            n=$(cat "$count_file")
        fi
        n=$((n + 1))
        printf '%s' "$n" > "$count_file"
        printf '%s\n' "$endpoint" > "$log_dir/post_${{n}}_endpoint"
        printf '%s\n' "$input_file" > "$log_dir/post_${{n}}_input_arg"
        if [ -z "$input_file" ] || [ "$input_file" = "-" ] || [ ! -f "$input_file" ]; then
            echo "expected --input to point to a real file" >&2
            exit 2
        fi
        cp "$input_file" "$log_dir/post_${{n}}_body.json"

        if [ "$mode" = "422" ]; then
            printf '{{"message":"Unprocessable Entity","errors":[{{"message":"Line could not be resolved"}}]}}'
            echo "gh: Unprocessable Entity (HTTP 422)" >&2
            exit 1
        fi
        if [ "$mode" = "403" ]; then
            printf '{{"message":"Resource not accessible by integration"}}'
            echo "gh: Resource not accessible by integration (HTTP 403)" >&2
            exit 1
        fi

        review_id=$((700 + n))
        printf '{{"id":%d,"html_url":"https://github.com/acme/widget/pull/42#pullrequestreview-%d"}}\n' "$review_id" "$review_id"
        exit 0
    fi

    if [ "$method" = "GET" ]; then
        case "$endpoint" in
            repos/acme/widget/pulls/42/reviews/*/comments)
                count_file="$log_dir/post_count"
                n=$(cat "$count_file")
                if [ "$n" = "1" ]; then
                    cat <<'JSON'
[
  {{
    "path": "src/client.rs",
    "line": 14,
    "side": "RIGHT",
    "body": "avoid `$HOME` and `run()`\nnext line with \"quotes\" and $(sub)",
    "html_url": "https://github.com/acme/widget/pull/42#discussion_r101"
  }},
  {{
    "path": "src/old.rs",
    "line": 9,
    "side": "LEFT",
    "body": "should we keep this fallback?",
    "html_url": "https://github.com/acme/widget/pull/42#discussion_r102"
  }}
]
JSON
                else
                    cat <<'JSON'
[
  {{
    "path": "src/extra.rs",
    "line": 22,
    "side": "RIGHT",
    "body": "later unskipped comment",
    "html_url": "https://github.com/acme/widget/pull/42#discussion_r103"
  }}
]
JSON
                fi
                exit 0
                ;;
        esac
    fi
fi

echo "unexpected gh args: $*" >&2
exit 2
"#
    )
}

fn sample_review_json(sha: &str) -> String {
    format!(
        r#"{{
  "head_sha": "{sha}",
  "summary": "Adds retry backoff to the client.",
  "findings": [
    {{
      "id": "f1",
      "tag": "comment",
      "skill": "thermo-nuclear",
      "path": "src/client.rs",
      "start_line": 10,
      "line": 14,
      "side": "RIGHT",
      "summary": "Shell expansion and quoting edge case",
      "body": "avoid `$HOME` and `run()`\nnext line with \"quotes\" and $(sub)"
    }},
    {{
      "id": "f2",
      "tag": "comment",
      "skill": "illegal-states",
      "path": "src/old.rs",
      "line": 9,
      "side": "LEFT",
      "summary": "Removed fallback path",
      "body": "should we keep this fallback?"
    }},
    {{
      "id": "f3",
      "tag": "comment",
      "skill": "thermo-nuclear",
      "path": "src/extra.rs",
      "line": 22,
      "side": "RIGHT",
      "summary": "Initially skipped finding",
      "body": "later unskipped comment",
      "skipped": true
    }},
    {{
      "id": "f4",
      "tag": "follow-up",
      "skill": "illegal-states",
      "path": "src/config.rs",
      "line": 5,
      "side": "RIGHT",
      "summary": "Out of scope follow-up",
      "body": "follow-up only"
    }},
    {{
      "id": "f5",
      "tag": "drop",
      "skill": "both",
      "path": "src/noise.rs",
      "line": 3,
      "side": "RIGHT",
      "summary": "Noise"
    }}
  ]
}}"#
    )
}

#[test]
fn posts_review_via_file_records_comment_urls_and_never_double_posts() {
    let tmp = TempDir::new().unwrap();
    let fake_bin = tmp.path().join("bin");
    let state_home = tmp.path().join("state");
    let log_dir = tmp.path().join("logs");
    let work_dir = tmp.path().join("work");
    fs::create_dir_all(&fake_bin).unwrap();
    fs::create_dir_all(&log_dir).unwrap();
    fs::create_dir_all(&work_dir).unwrap();

    write_fake_gh(&fake_bin, &fake_gh_script(&log_dir, SHA_1, "ok"));
    let review_path = write_review_json(&state_home, SHA_1, &sample_review_json(SHA_1));

    let declined = run_lune_review_post(&fake_bin, &state_home, &work_dir, PR_URL, "n\n");
    assert!(!declined.status.success());
    let declined_err = String::from_utf8_lossy(&declined.stderr);
    assert!(declined_err.contains("2 comments"), "{declined_err}");
    assert!(declined_err.contains("acme/widget!42"), "{declined_err}");
    assert!(declined_err.contains("cancelled"), "{declined_err}");
    assert!(!log_dir.join("post_count").exists());
    let still_unposted = ReviewReport::parse(&fs::read_to_string(&review_path).unwrap()).unwrap();
    assert!(
        still_unposted
            .findings()
            .iter()
            .all(|f| f.posted_url().is_none())
    );

    let posted = run_lune_review_post(&fake_bin, &state_home, &work_dir, PR_URL, "y\n");
    assert!(
        posted.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&posted.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&posted.stdout).trim(),
        "https://github.com/acme/widget/pull/42#pullrequestreview-701"
    );
    assert_eq!(fs::read_to_string(log_dir.join("post_count")).unwrap(), "1");

    let payload: Value =
        serde_json::from_str(&fs::read_to_string(log_dir.join("post_1_body.json")).unwrap())
            .unwrap();
    assert_eq!(payload["commit_id"], SHA_1);
    assert_eq!(payload["event"], "COMMENT");
    assert_ne!(payload["body"].as_str().unwrap().trim(), "");
    let comments = payload["comments"].as_array().unwrap();
    assert_eq!(comments.len(), 2);
    assert_eq!(comments[0]["path"], "src/client.rs");
    assert_eq!(comments[0]["start_line"], 10);
    assert_eq!(comments[0]["start_side"], "RIGHT");
    assert_eq!(comments[0]["line"], 14);
    assert_eq!(comments[0]["side"], "RIGHT");
    assert_eq!(
        comments[0]["body"],
        "avoid `$HOME` and `run()`\nnext line with \"quotes\" and $(sub)"
    );
    assert_eq!(comments[1]["path"], "src/old.rs");
    assert!(comments[1].get("start_line").is_none());
    assert_eq!(comments[1]["line"], 9);
    assert_eq!(comments[1]["side"], "LEFT");
    assert_eq!(comments[1]["body"], "should we keep this fallback?");

    let after_first = ReviewReport::parse(&fs::read_to_string(&review_path).unwrap()).unwrap();
    assert_eq!(
        after_first.findings()[0].posted_url().map(ReviewLink::url),
        Some("https://github.com/acme/widget/pull/42#discussion_r101")
    );
    assert_eq!(
        after_first.findings()[1].posted_url().map(ReviewLink::url),
        Some("https://github.com/acme/widget/pull/42#discussion_r102")
    );
    assert!(after_first.findings()[2].posted_url().is_none());
    assert!(after_first.findings()[3].posted_url().is_none());
    assert!(after_first.findings()[4].posted_url().is_none());

    let repeat = run_lune_review_post(&fake_bin, &state_home, &work_dir, PR_URL, "y\n");
    assert!(repeat.status.success());
    let repeat_err = String::from_utf8_lossy(&repeat.stderr);
    assert!(repeat_err.contains("already posted"), "{repeat_err}");
    assert_eq!(fs::read_to_string(log_dir.join("post_count")).unwrap(), "1");

    let mut updated = after_first;
    updated
        .set_finding_picked(&FindingId::parse("f3").unwrap(), true)
        .unwrap();
    fs::write(
        &review_path,
        serde_json::to_string_pretty(&updated).unwrap(),
    )
    .unwrap();

    let second = run_lune_review_post(&fake_bin, &state_home, &work_dir, PR_URL, "y\n");
    assert!(
        second.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&second.stderr)
    );
    let second_err = String::from_utf8_lossy(&second.stderr);
    assert!(second_err.contains("1 comment"), "{second_err}");
    assert!(second_err.contains("2 already posted"), "{second_err}");
    assert_eq!(fs::read_to_string(log_dir.join("post_count")).unwrap(), "2");

    let payload2: Value =
        serde_json::from_str(&fs::read_to_string(log_dir.join("post_2_body.json")).unwrap())
            .unwrap();
    let comments2 = payload2["comments"].as_array().unwrap();
    assert_eq!(comments2.len(), 1);
    assert_eq!(comments2[0]["path"], "src/extra.rs");
    assert_eq!(comments2[0]["line"], 22);
    assert_eq!(comments2[0]["body"], "later unskipped comment");

    let after_second = ReviewReport::parse(&fs::read_to_string(&review_path).unwrap()).unwrap();
    assert_eq!(
        after_second.findings()[0].posted_url().map(ReviewLink::url),
        Some("https://github.com/acme/widget/pull/42#discussion_r101")
    );
    assert_eq!(
        after_second.findings()[1].posted_url().map(ReviewLink::url),
        Some("https://github.com/acme/widget/pull/42#discussion_r102")
    );
    assert_eq!(
        after_second.findings()[2].posted_url().map(ReviewLink::url),
        Some("https://github.com/acme/widget/pull/42#discussion_r103")
    );
}

#[test]
fn warns_when_pr_head_moved_and_posts_on_reviewed_commit_only_after_confirm() {
    let tmp = TempDir::new().unwrap();
    let fake_bin = tmp.path().join("bin");
    let state_home = tmp.path().join("state");
    let log_dir = tmp.path().join("logs");
    let work_dir = tmp.path().join("work");
    fs::create_dir_all(&fake_bin).unwrap();
    fs::create_dir_all(&log_dir).unwrap();
    fs::create_dir_all(&work_dir).unwrap();

    write_fake_gh(&fake_bin, &fake_gh_script(&log_dir, SHA_2, "ok"));
    let review_path = write_review_json(&state_home, SHA_1, &sample_review_json(SHA_1));

    let declined = run_lune_review_post(&fake_bin, &state_home, &work_dir, PR_URL, "n\n");
    assert!(!declined.status.success());
    let declined_err = String::from_utf8_lossy(&declined.stderr);
    assert!(declined_err.contains("head moved"), "{declined_err}");
    assert!(declined_err.contains(&SHA_1[..12]), "{declined_err}");
    assert!(declined_err.contains(&SHA_2[..12]), "{declined_err}");
    assert!(declined_err.contains("outdated"), "{declined_err}");
    assert!(!log_dir.join("post_count").exists());

    let confirmed = run_lune_review_post(&fake_bin, &state_home, &work_dir, PR_URL, "y\n");
    assert!(
        confirmed.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&confirmed.stderr)
    );
    let payload: Value =
        serde_json::from_str(&fs::read_to_string(log_dir.join("post_1_body.json")).unwrap())
            .unwrap();
    assert_eq!(payload["commit_id"], SHA_1);
    let after = ReviewReport::parse(&fs::read_to_string(&review_path).unwrap()).unwrap();
    assert!(after.findings()[0].posted_url().is_some());
    assert!(after.findings()[1].posted_url().is_some());
}

#[test]
fn refused_post_reports_reason_and_leaves_every_finding_unposted() {
    for (mode, expected) in [
        ("422", "Line could not be resolved"),
        ("403", "Resource not accessible by integration"),
    ] {
        let tmp = TempDir::new().unwrap();
        let fake_bin = tmp.path().join("bin");
        let state_home = tmp.path().join("state");
        let log_dir = tmp.path().join("logs");
        let work_dir = tmp.path().join("work");
        fs::create_dir_all(&fake_bin).unwrap();
        fs::create_dir_all(&log_dir).unwrap();
        fs::create_dir_all(&work_dir).unwrap();

        write_fake_gh(&fake_bin, &fake_gh_script(&log_dir, SHA_1, mode));
        let review_path = write_review_json(&state_home, SHA_1, &sample_review_json(SHA_1));

        let output = run_lune_review_post(&fake_bin, &state_home, &work_dir, PR_URL, "y\n");
        assert!(!output.status.success());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(expected), "{mode}: {stderr}");
        assert!(
            stderr.contains("every finding remains unposted"),
            "{mode}: {stderr}"
        );
        let after = ReviewReport::parse(&fs::read_to_string(&review_path).unwrap()).unwrap();
        assert!(
            after.findings().iter().all(|f| f.posted_url().is_none()),
            "{mode}: findings must stay unposted"
        );
        assert!(
            after.pending_post().is_none(),
            "{mode}: refused post must clear pending_post"
        );
    }
}

#[test]
fn posts_thread_replies_registers_watch_and_never_double_posts() {
    let tmp = TempDir::new().unwrap();
    let fake_bin = tmp.path().join("bin");
    let state_home = tmp.path().join("state");
    let log_dir = tmp.path().join("logs");
    let work_dir = tmp.path().join("work");
    fs::create_dir_all(&fake_bin).unwrap();
    fs::create_dir_all(&log_dir).unwrap();
    fs::create_dir_all(&work_dir).unwrap();

    let payloads_log = log_dir.join("replies.log");
    let gh_script = format!(
        "#!/bin/sh\n\
if [ \"$1\" = \"pr\" ] && [ \"$2\" = \"view\" ]; then\n\
  printf '{{\"headRefOid\":\"{SHA_2}\"}}\\n'\n\
  exit 0\n\
fi\n\
if [ \"$1\" = \"api\" ]; then\n\
  prev=\"\"\n\
  endpoint=\"\"\n\
  input_file=\"\"\n\
  for arg in \"$@\"; do\n\
    if [ \"$prev\" = \"--input\" ]; then\n\
      input_file=\"$arg\"\n\
    fi\n\
    case \"$arg\" in\n\
      repos/*) endpoint=\"$arg\" ;;\n\
    esac\n\
    prev=\"$arg\"\n\
  done\n\
  if [ -n \"$input_file\" ]; then\n\
    printf '%s => %s\\n' \"$endpoint\" \"$(cat \"$input_file\")\" >> \"{}\"\n\
  fi\n\
  printf '{{\"html_url\":\"https://github.com/acme/widget/pull/42#discussion_r999\"}}\\n'\n\
  exit 0\n\
fi\n\
exit 1\n",
        payloads_log.display()
    );
    write_fake_gh(&fake_bin, &gh_script);

    let review_json = format!(
        r#"{{
            "head_sha": "{SHA_2}",
            "previous_head_sha": "{SHA_1}",
            "next_step": "reply",
            "findings": [],
            "thread_replies": [
                {{"id":"r1","comment_id":101,"path":"src/a.rs","line":10,"status":"addressed","reason":"fixed","body":"ty"}},
                {{"id":"r2","comment_id":102,"path":"src/b.rs","line":20,"status":"answered","reason":"explained","body":"makes sense, ty"}},
                {{"id":"r3","comment_id":103,"path":"src/c.rs","status":"open","reason":"missing check","body":"still missing check?"}}
            ]
        }}"#
    );
    let review_path = write_review_json(&state_home, SHA_2, &review_json);

    let declined = run_lune_review_post(&fake_bin, &state_home, &work_dir, PR_URL, "n\n");
    assert!(!declined.status.success());
    assert!(!payloads_log.exists());

    let confirmed = run_lune_review_post(&fake_bin, &state_home, &work_dir, PR_URL, "y\n");
    assert!(
        confirmed.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&confirmed.stderr)
    );
    let payloads = fs::read_to_string(&payloads_log).unwrap();
    assert!(
        payloads.contains("repos/acme/widget/pulls/42/comments/101/replies => {\"body\":\"ty\"}")
    );
    assert!(payloads.contains(
        "repos/acme/widget/pulls/42/comments/102/replies => {\"body\":\"makes sense, ty\"}"
    ));
    assert!(payloads.contains(
        "repos/acme/widget/pulls/42/comments/103/replies => {\"body\":\"still missing check?\"}"
    ));

    let after = ReviewReport::parse(&fs::read_to_string(&review_path).unwrap()).unwrap();
    assert!(
        after
            .thread_replies()
            .iter()
            .all(lune_domain::reviews::ThreadReply::is_posted)
    );
    assert_eq!(after.cycle_step_ready(), None);

    let watch_file = state_home
        .join("lune")
        .join(lune_domain::review_watch::WATCHED_REVIEWS_FILE);
    let watched_raw = fs::read_to_string(&watch_file).unwrap();
    assert!(watched_raw.contains(PR_URL), "{watched_raw}");
    assert!(watched_raw.contains(SHA_2), "{watched_raw}");
    assert!(
        watched_raw.contains(r#""harness": "claude""#),
        "the agent lune starts with runs the follow-ups: {watched_raw}"
    );

    let repeat = run_lune_review_post(&fake_bin, &state_home, &work_dir, PR_URL, "y\n");
    assert!(repeat.status.success());
    let repeat_err = String::from_utf8_lossy(&repeat.stderr);
    assert!(repeat_err.contains("already posted"), "{repeat_err}");
    assert_eq!(
        fs::read_to_string(&payloads_log).unwrap().lines().count(),
        3
    );
}

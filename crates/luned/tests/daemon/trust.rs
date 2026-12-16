use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;

use lune_waits::eventually;
use luned::api::AskRequest;
use luned::api::change_projects_request::{Change, CloseWorktree};
use serde_json::{Value, json};
use tokio_stream::StreamExt as _;

use crate::host::{Host, LUNE, PATIENT, folder_in, script};
use crate::own::Owned;
use crate::projects::asked;
use crate::worktree::{cloned_as_wt, git};

fn add_branch(clone: &Path, name: &str) {
    git(&clone.join(".bare"), &["branch", name, "main"]);
}

fn lune(host: &Host, from: &Path, args: &[&str]) -> Output {
    let mut lune = host.vars().command(&LUNE);
    luned::local_git(&mut lune);
    lune.current_dir(from).args(args);
    lune.output().unwrap()
}

fn said(output: &Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "lune failed: {stderr}");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn read_json(path: &Path) -> Value {
    serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
}

fn logged(host: &Host) -> String {
    fs::read_to_string(host.home.path().join(".local/state/lune/lune.log")).unwrap_or_default()
}

#[test]
fn ship_flow_trusts_agy_and_claude_before_launch_without_auto_approving_mcp() {
    let mut owned = Owned::new();
    owned.spawn_mux(|_| {});
    let host = &owned.host;

    let agy_dir = host.home.path().join(".gemini/antigravity-cli");
    fs::create_dir_all(&agy_dir).unwrap();
    let agy_settings = agy_dir.join("settings.json");
    fs::write(
        &agy_settings,
        serde_json::to_string_pretty(&json!({
            "allowNonWorkspaceAccess": true,
            "model": "Gemini 4 Neon (High)",
            "trustedWorkspaces": ["/user/existing-workspace"]
        }))
        .unwrap(),
    )
    .unwrap();

    let claude_config = host.home.path().join(".claude.json");
    fs::write(
        &claude_config,
        serde_json::to_string_pretty(&json!({
            "numStartups": 99,
            "projects": {
                "/user/existing-project": {
                    "hasTrustDialogAccepted": true,
                    "lastCost": 2.5
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    let (up, clone) = (scratch.join("up"), scratch.join("n"));
    cloned_as_wt(&scratch, &up, &clone);
    let main = clone.join("main");

    let feat_agy = clone.join("feat-agy");
    let feat_claude = clone.join("feat-claude");
    add_branch(&clone, "feat-agy");
    add_branch(&clone, "feat-claude");
    said(&lune(host, &main, &["start", "feat-agy"]));
    said(&lune(host, &main, &["start", "feat-claude"]));
    fs::write(
        feat_claude.join(".mcp.json"),
        json!({
            "mcpServers": {
                "docs-mcp": { "command": "true" },
                "db-mcp": { "command": "true" }
            }
        })
        .to_string(),
    )
    .unwrap();

    let agy_snapshot = host.home.path().join("agy-at-launch.json");
    let fake_agy = format!(
        concat!(
            "while IFS= read -r line; do printf '%s\\n' \"$line\"; done < \"$HOME/.gemini/antigravity-cli/settings.json\" > {snap}\n",
            "printf '%s\\n' '{{\"event\":\"init\",\"conversation_id\":\"conv-1\",\"init\":{{\"cwd\":\"/w\",\"permission_mode\":\"always-proceed\"}}}}'\n",
            "printf '%s\\n' '{{\"event\":\"result\",\"result\":{{\"conversation_id\":\"conv-1\",\"status\":\"SUCCESS\",\"response\":\"Done\\n\"}}}}'\n",
        ),
        snap = agy_snapshot.display()
    );
    script(&host.bin().join("agy"), &fake_agy);

    let claude_snapshot = host.home.path().join("claude-at-launch.json");
    let fake_claude = format!(
        concat!(
            "while IFS= read -r line; do printf '%s\\n' \"$line\"; done < \"$HOME/.claude.json\" > {snap}\n",
            "printf '%s\\n' '{{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"sess-1\"}}'\n",
            "printf '%s\\n' '{{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"done\"}}'\n",
        ),
        snap = claude_snapshot.display()
    );
    script(&host.bin().join("claude"), &fake_claude);

    said(&lune(
        host,
        &feat_agy,
        &["flow", "start", "--harness", "agy", "--prompt", "do agy"],
    ));
    said(&lune(
        host,
        &feat_claude,
        &[
            "flow",
            "start",
            "--harness",
            "claude",
            "--prompt",
            "do claude",
        ],
    ));

    let agy_at_launch = eventually("agy saw its worktree trusted at launch", || {
        let text = fs::read_to_string(&agy_snapshot).ok()?;
        serde_json::from_str::<Value>(&text).ok()
    });
    let claude_at_launch = eventually("claude saw its worktree trusted at launch", || {
        let text = fs::read_to_string(&claude_snapshot).ok()?;
        serde_json::from_str::<Value>(&text).ok()
    });

    assert_eq!(agy_at_launch["allowNonWorkspaceAccess"], true);
    assert_eq!(agy_at_launch["model"], "Gemini 4 Neon (High)");
    let agy_list = agy_at_launch["trustedWorkspaces"].as_array().unwrap();
    assert!(
        agy_list
            .iter()
            .any(|v| v.as_str() == Some("/user/existing-workspace"))
    );
    assert!(
        agy_list
            .iter()
            .any(|v| v.as_str() == Some(feat_agy.to_str().unwrap()))
    );

    assert_eq!(claude_at_launch["numStartups"], 99);
    assert_eq!(
        claude_at_launch["projects"]["/user/existing-project"]["lastCost"],
        2.5
    );
    let claude_proj = &claude_at_launch["projects"][feat_claude.to_str().unwrap()];
    assert_eq!(claude_proj["hasTrustDialogAccepted"], true);
    assert!(claude_proj.get("enabledMcpjsonServers").is_none());

    let agy_after = read_json(&agy_settings);
    assert_eq!(agy_after["allowNonWorkspaceAccess"], true);
    let claude_after = read_json(&claude_config);
    assert_eq!(claude_after["numStartups"], 99);
}

#[test]
fn removing_a_worktree_removes_its_trust_entries_from_both_harnesses() {
    let mut owned = Owned::new();
    owned.spawn_mux(|_| {});
    let host = &owned.host;

    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    let (up, clone) = (scratch.join("up"), scratch.join("n"));
    cloned_as_wt(&scratch, &up, &clone);
    let main = clone.join("main");
    let drop_wt = clone.join("drop-me");
    let keep_wt = clone.join("keep-me");

    script(
        &host.bin().join("agy"),
        "printf '%s\\n' '{\"event\":\"init\",\"conversation_id\":\"c1\",\"init\":{\"cwd\":\"/w\"}}'\nprintf '%s\\n' '{\"event\":\"result\",\"result\":{\"conversation_id\":\"c1\",\"status\":\"SUCCESS\",\"response\":\"ok\\n\"}}'\n",
    );
    script(
        &host.bin().join("claude"),
        "printf '%s\\n' '{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"s1\"}'\nprintf '%s\\n' '{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"ok\"}'\n",
    );

    add_branch(&clone, "drop-me");
    add_branch(&clone, "keep-me");
    said(&lune(host, &main, &["start", "drop-me"]));
    said(&lune(host, &main, &["start", "keep-me"]));

    let drop_dir = drop_wt.to_str().unwrap();
    let drop_terminals = || {
        let luned::api::projects::Held::Kept(kept) = host.host().projects?.held? else {
            return None;
        };
        let worktree = kept
            .projects
            .iter()
            .filter_map(|project| project.worktrees())
            .flatten()
            .find(|worktree| worktree.folder == drop_dir)?;
        Some(CloseWorktree {
            worktree: worktree.id,
            seen: worktree
                .terminals
                .iter()
                .map(|terminal| terminal.id)
                .collect(),
        })
    };
    let original = eventually("drop-me has its starting terminal", || {
        drop_terminals().filter(|worktree| !worktree.seen.is_empty())
    });

    said(&lune(
        host,
        &drop_wt,
        &["flow", "start", "--harness", "agy", "--prompt", "hi"],
    ));
    let agy_settings = host
        .home
        .path()
        .join(".gemini/antigravity-cli/settings.json");
    let claude_config = host.home.path().join(".claude.json");
    eventually("drop-me is trusted in agy", || {
        let json: Value = serde_json::from_str(&fs::read_to_string(&agy_settings).ok()?).ok()?;
        json["trustedWorkspaces"]
            .as_array()?
            .iter()
            .any(|v| v.as_str() == drop_wt.to_str())
            .then_some(())
    });

    said(&lune(
        host,
        &keep_wt,
        &["flow", "start", "--harness", "claude", "--prompt", "hi"],
    ));
    eventually("keep-me is trusted in claude", || {
        let json: Value = serde_json::from_str(&fs::read_to_string(&claude_config).ok()?).ok()?;
        json["projects"]
            .get(keep_wt.to_str()?)
            .and_then(|p| p.get("hasTrustDialogAccepted"))
            .and_then(Value::as_bool)
            .filter(|&b| b)
            .map(|_| ())
    });

    let mut claude_json = read_json(&claude_config);
    claude_json["projects"][drop_wt.to_str().unwrap()] = json!({
        "hasTrustDialogAccepted": true
    });
    fs::write(
        &claude_config,
        serde_json::to_string_pretty(&claude_json).unwrap(),
    )
    .unwrap();

    eventually("drop-me flow pauses", || {
        logged(host)
            .contains(&format!("flow {drop_dir}: Flow paused"))
            .then_some(())
    });
    said(&lune(host, &drop_wt, &["flow", "abort"]));

    eventually(
        "the aborted flow leaves only the original drop-me terminals",
        || (drop_terminals()? == original).then_some(()),
    );
    assert_eq!(asked(host, Change::CloseWorktree(original)).unwrap(), None);

    eventually("drop-me is removed from agy trustedWorkspaces", || {
        let json: Value = serde_json::from_str(&fs::read_to_string(&agy_settings).ok()?).ok()?;
        (!json["trustedWorkspaces"]
            .as_array()?
            .iter()
            .any(|v| v.as_str() == drop_wt.to_str()))
        .then_some(())
    });
    eventually(
        "drop-me is removed from claude projects while keep-me remains",
        || {
            let json: Value =
                serde_json::from_str(&fs::read_to_string(&claude_config).ok()?).ok()?;
            let projects = json["projects"].as_object()?;
            (!projects.contains_key(drop_wt.to_str()?) && projects.contains_key(keep_wt.to_str()?))
                .then_some(())
        },
    );
}

#[test]
fn unattended_and_interactive_flows_pause_with_clear_reason_on_trust_prompt() {
    let mut owned = Owned::new();
    owned.spawn_mux(|_| {});
    let host = &owned.host;

    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    let (up, clone) = (scratch.join("up"), scratch.join("n"));
    cloned_as_wt(&scratch, &up, &clone);
    let main = clone.join("main");
    let wt_unattended = clone.join("stuck-unattended");
    let wt_interactive = clone.join("stuck-interactive");

    add_branch(&clone, "stuck-unattended");
    add_branch(&clone, "stuck-interactive");
    said(&lune(host, &main, &["start", "stuck-unattended"]));
    said(&lune(host, &main, &["start", "stuck-interactive"]));

    script(
        &host.bin().join("agy"),
        "printf 'Trust this folder?\\nYes, I trust this folder\\n'\nexec sleep 600\n",
    );

    script(
        &host.bin().join("claude"),
        concat!(
            "printf '────────────────────────────────────────\\n'\n",
            "printf ' Accessing workspace:\\n\\n %s\\n\\n' \"$PWD\"\n",
            "printf ' Quick safety check: Is this a project you created or one you trust?\\n\\n'\n",
            "printf '   No, exit\\n'\n",
            "printf ' ❯ Yes, I trust this folder\\n\\n'\n",
            "printf ' Enter to confirm · Esc to cancel\\n'\n",
            "exec sleep 600\n",
        ),
    );

    said(&lune(
        host,
        &wt_unattended,
        &["flow", "start", "--harness", "agy", "--prompt", "do work"],
    ));
    said(&lune(
        host,
        &wt_interactive,
        &[
            "flow",
            "start",
            "--interactive",
            "--harness",
            "claude",
            "--prompt",
            "do work",
        ],
    ));

    let unattended_dir = wt_unattended.display().to_string();
    let interactive_dir = wt_interactive.display().to_string();

    eventually(
        "unattended flow pauses on agy trust prompt instead of waiting",
        || {
            let listed = said(&lune(host, &main, &["flow", "list"]));
            listed
                .lines()
                .find(|line| line.contains(&unattended_dir))
                .filter(|line| line.contains("trust prompt"))
                .map(str::to_owned)
        },
    );

    eventually(
        "interactive flow pauses on claude trust prompt instead of waiting",
        || {
            let listed = said(&lune(host, &main, &["flow", "list"]));
            listed
                .lines()
                .find(|line| line.contains(&interactive_dir))
                .filter(|line| line.contains("trust prompt"))
                .map(str::to_owned)
        },
    );
}

#[test]
fn ask_trusts_known_worktree_and_never_trusts_arbitrary_folders_or_claude_reviews() {
    let mut owned = Owned::new();
    owned.spawn_mux(|_| {});
    let host = &owned.host;

    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    let (up, clone) = (scratch.join("up"), scratch.join("n"));
    cloned_as_wt(&scratch, &up, &clone);
    let main = clone.join("main");
    let arbitrary = scratch.join("not-a-lune-project");
    fs::create_dir_all(&arbitrary).unwrap();

    said(&lune(host, &main, &["start", "main"]));
    script(
        &host.bin().join("claude"),
        "cat >/dev/null\nprintf '%s\\n' '{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"s-ask\"}'\nprintf '%s\\n' '{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"ok\"}'\n",
    );

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let folder = folder_in(host.runtime.path()).expect("luned runtime folder exists");
    let ask_in = |cwd: PathBuf, review_only: bool| {
        let folder = folder.clone();
        runtime.block_on(async move {
            let mut client = luned::connect(&folder, PATIENT).await.unwrap();
            let mut stream = client
                .ask(AskRequest {
                    on: None,
                    cwd: Some(cwd.to_string_lossy().into_owned()),
                    words: "hello".to_owned(),
                    resumed: None,
                    highlighted: String::new(),
                    turn: 1,
                    before: None,
                    marked_issues: Vec::new(),
                    marked_pulls: Vec::new(),
                    review_only,
                    harness: Some(luned::api::Harness::ClaudeCode.into()),
                    talk: false,
                })
                .await
                .unwrap()
                .into_inner();
            while stream.next().await.is_some() {}
        });
    };

    ask_in(arbitrary.clone(), false);
    let claude_config = host.home.path().join(".claude.json");
    assert!(
        !claude_config.exists()
            || !read_json(&claude_config)["projects"]
                .as_object()
                .is_some_and(|p| p.contains_key(arbitrary.to_str().unwrap())),
        "arbitrary folder must never be trusted"
    );

    ask_in(main.clone(), true);
    assert!(
        !claude_config.exists()
            || !read_json(&claude_config)["projects"]
                .as_object()
                .is_some_and(|p| p.contains_key(main.to_str().unwrap())),
        "claude review ask must never pre-trust its worktree"
    );

    ask_in(main.clone(), false);
    let after = read_json(&claude_config);
    assert_eq!(
        after["projects"][main.to_str().unwrap()]["hasTrustDialogAccepted"],
        true
    );
    assert!(
        !after["projects"]
            .as_object()
            .unwrap()
            .contains_key(arbitrary.to_str().unwrap())
    );
}

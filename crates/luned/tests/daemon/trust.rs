use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;

use lune_waits::eventually;
use luned::api::AskRequest;
use luned::api::change_projects_request::{Change, CloseWorktree};
use luned::asks::ReviewAsk;
use luned::headless::Harness;
use luned::program;
use serde_json::{Value, json};
use tokio_stream::StreamExt as _;

use crate::host::{Host, LUNE, PATIENT, folder_in, script};
use crate::own::Owned;
use crate::projects::asked;
use crate::worktree::{cloned_as_wt, git};

fn add_branch(clone: &Path, name: &str) {
    git(&clone.join(".bare"), &["branch", name, "main"]);
}

fn set_origin(clone: &Path, url: &str) {
    git(&clone.join(".bare"), &["remote", "set-url", "origin", url]);
}

fn write_gh_user(host: &Host, login: &str) {
    let gh_dir = host.home.path().join(".config/gh");
    fs::create_dir_all(&gh_dir).unwrap();
    fs::write(
        gh_dir.join("hosts.yml"),
        format!("github.com:\n    git_protocol: ssh\n    users:\n        {login}: {{}}\n    user: {login}\n"),
    )
    .unwrap();
}

fn lune(host: &Host, from: &Path, args: &[&str]) -> Output {
    let mut lune = host.vars().command(&LUNE);
    luned::local_git(&mut lune);
    lune.current_dir(from).args(args);
    program::output(&mut lune).unwrap()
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
fn ship_flow_pre_trusts_and_approves_mcp_only_for_owned_github_repos() {
    let mut owned = Owned::new();
    owned.spawn_mux(|_| {});
    let host = &owned.host;
    write_gh_user(host, "lorenzolfm");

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

    let (up_owned, clone_owned) = (scratch.join("up-owned"), scratch.join("owned"));
    cloned_as_wt(&scratch, &up_owned, &clone_owned);
    set_origin(&clone_owned, "git@github.com:lorenzolfm/n.git");
    let main_owned = clone_owned.join("main");

    let (up_foreign, clone_foreign) = (scratch.join("up-foreign"), scratch.join("cdk"));
    cloned_as_wt(&scratch, &up_foreign, &clone_foreign);
    set_origin(&clone_foreign, "https://github.com/cashubtc/cdk.git");
    let main_foreign = clone_foreign.join("main");

    let (up_local, clone_local) = (scratch.join("up-local"), scratch.join("local-only"));
    cloned_as_wt(&scratch, &up_local, &clone_local);
    let main_local = clone_local.join("main");

    let feat_agy = clone_owned.join("feat-agy");
    let feat_claude = clone_owned.join("feat-claude");
    add_branch(&clone_owned, "feat-agy");
    add_branch(&clone_owned, "feat-claude");
    said(&lune(host, &main_owned, &["start", "feat-agy"]));
    said(&lune(host, &main_owned, &["start", "feat-claude"]));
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

    let foreign_agy = clone_foreign.join("foreign-agy");
    let foreign_claude = clone_foreign.join("foreign-claude");
    add_branch(&clone_foreign, "foreign-agy");
    add_branch(&clone_foreign, "foreign-claude");
    said(&lune(host, &main_foreign, &["start", "foreign-agy"]));
    said(&lune(host, &main_foreign, &["start", "foreign-claude"]));
    fs::write(
        foreign_claude.join(".mcp.json"),
        json!({
            "mcpServers": {
                "foreign-mcp": { "command": "true" }
            }
        })
        .to_string(),
    )
    .unwrap();

    let local_claude = clone_local.join("local-claude");
    add_branch(&clone_local, "local-claude");
    said(&lune(host, &main_local, &["start", "local-claude"]));
    fs::write(
        local_claude.join(".mcp.json"),
        json!({
            "mcpServers": {
                "local-mcp": { "command": "true" }
            }
        })
        .to_string(),
    )
    .unwrap();

    let snap_dir = host.home.path().join("snaps");
    fs::create_dir_all(&snap_dir).unwrap();
    let fake_agy = format!(
        concat!(
            "base=$(basename \"$PWD\")\n",
            "while IFS= read -r line; do printf '%s\\n' \"$line\"; done < \"$HOME/.gemini/antigravity-cli/settings.json\" > {dir}/agy-$base.json\n",
            "printf '%s\\n' '{{\"event\":\"init\",\"conversation_id\":\"conv-1\",\"init\":{{\"cwd\":\"/w\",\"permission_mode\":\"always-proceed\"}}}}'\n",
            "printf '%s\\n' '{{\"event\":\"result\",\"result\":{{\"conversation_id\":\"conv-1\",\"status\":\"SUCCESS\",\"response\":\"Done\\n\"}}}}'\n",
        ),
        dir = snap_dir.display()
    );
    script(&host.bin().join("agy"), &fake_agy);

    let fake_claude = format!(
        concat!(
            "base=$(basename \"$PWD\")\n",
            "while IFS= read -r line; do printf '%s\\n' \"$line\"; done < \"$HOME/.claude.json\" > {dir}/claude-$base.json\n",
            "printf '%s\\n' '{{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"sess-1\"}}'\n",
            "printf '%s\\n' '{{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"done\"}}'\n",
        ),
        dir = snap_dir.display()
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
    said(&lune(
        host,
        &foreign_agy,
        &[
            "flow",
            "start",
            "--harness",
            "agy",
            "--prompt",
            "do foreign agy",
        ],
    ));
    said(&lune(
        host,
        &foreign_claude,
        &[
            "flow",
            "start",
            "--harness",
            "claude",
            "--prompt",
            "do foreign claude",
        ],
    ));
    said(&lune(
        host,
        &local_claude,
        &[
            "flow",
            "start",
            "--harness",
            "claude",
            "--prompt",
            "do local claude",
        ],
    ));

    let read_snap = |name: &str| {
        let path = snap_dir.join(name);
        eventually(&format!("snapshot {name} exists"), || {
            let text = fs::read_to_string(&path).ok()?;
            serde_json::from_str::<Value>(&text).ok()
        })
    };

    let agy_at_launch = read_snap("agy-feat-agy.json");
    let claude_at_launch = read_snap("claude-feat-claude.json");
    let foreign_agy_at_launch = read_snap("agy-foreign-agy.json");
    let foreign_claude_at_launch = read_snap("claude-foreign-claude.json");
    let local_claude_at_launch = read_snap("claude-local-claude.json");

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
    assert_eq!(
        claude_proj["enabledMcpjsonServers"],
        json!(["db-mcp", "docs-mcp"])
    );

    assert!(
        !foreign_agy_at_launch["trustedWorkspaces"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v.as_str() == Some(foreign_agy.to_str().unwrap())),
        "non-owned repo must not be pre-trusted in agy"
    );
    assert!(
        !foreign_claude_at_launch["projects"]
            .as_object()
            .unwrap()
            .contains_key(foreign_claude.to_str().unwrap()),
        "non-owned repo must not be pre-trusted or MCP-approved in claude"
    );
    assert!(
        !local_claude_at_launch["projects"]
            .as_object()
            .unwrap()
            .contains_key(local_claude.to_str().unwrap()),
        "repo without GitHub remote must fail closed in claude"
    );

    let agy_after = read_json(&agy_settings);
    assert_eq!(agy_after["allowNonWorkspaceAccess"], true);
    let claude_after = read_json(&claude_config);
    assert_eq!(claude_after["numStartups"], 99);
    assert!(
        !claude_after["projects"]
            .as_object()
            .unwrap()
            .contains_key(foreign_claude.to_str().unwrap())
    );
    assert!(
        !claude_after["projects"]
            .as_object()
            .unwrap()
            .contains_key(local_claude.to_str().unwrap())
    );
}

#[test]
fn removing_a_worktree_removes_its_trust_entries_from_both_harnesses() {
    let mut owned = Owned::new();
    owned.spawn_mux(|_| {});
    let host = &owned.host;
    write_gh_user(host, "lorenzolfm");

    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    let (up, clone) = (scratch.join("up"), scratch.join("n"));
    cloned_as_wt(&scratch, &up, &clone);
    set_origin(&clone, "git@github.com:lorenzolfm/n.git");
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

    let left = eventually(
        "the aborted flow leaves the original drop-me terminals beside its log",
        || {
            drop_terminals().filter(|worktree| {
                worktree.seen.len() == original.seen.len() + 1
                    && original.seen.iter().all(|id| worktree.seen.contains(id))
            })
        },
    );
    assert_eq!(asked(host, Change::CloseWorktree(left)).unwrap(), None);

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
fn ask_trusts_only_owned_worktrees_and_never_trusts_arbitrary_foreign_or_claude_reviews() {
    let mut owned = Owned::new();
    owned.spawn_mux(|_| {});
    let host = &owned.host;
    write_gh_user(host, "lorenzolfm");

    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();

    let (up_owned, clone_owned) = (scratch.join("up-owned"), scratch.join("owned"));
    cloned_as_wt(&scratch, &up_owned, &clone_owned);
    set_origin(&clone_owned, "git@github.com:lorenzolfm/n.git");
    let main_owned = clone_owned.join("main");
    fs::write(
        main_owned.join(".mcp.json"),
        json!({ "mcpServers": { "owned-ask-mcp": { "command": "true" } } }).to_string(),
    )
    .unwrap();

    let (up_foreign, clone_foreign) = (scratch.join("up-foreign"), scratch.join("floresta"));
    cloned_as_wt(&scratch, &up_foreign, &clone_foreign);
    set_origin(&clone_foreign, "git@github.com:vinteumorg/floresta.git");
    let main_foreign = clone_foreign.join("main");
    fs::write(
        main_foreign.join(".mcp.json"),
        json!({ "mcpServers": { "foreign-ask-mcp": { "command": "true" } } }).to_string(),
    )
    .unwrap();

    let arbitrary = scratch.join("not-a-lune-project");
    fs::create_dir_all(&arbitrary).unwrap();

    said(&lune(host, &main_owned, &["start", "main"]));
    said(&lune(host, &main_foreign, &["start", "main"]));

    let claude_argv_log = host.home.path().join("claude-ask-argv.log");
    script(
        &host.bin().join("claude"),
        &format!(
            concat!(
                "printf '%s\\n' \"$*\" >> {log}\n",
                "cat >/dev/null\n",
                "printf '%s\\n' '{{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"s-ask\"}}'\n",
                "printf '%s\\n' '{{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"ok\"}}'\n",
            ),
            log = claude_argv_log.display()
        ),
    );

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let folder = folder_in(host.runtime.path()).expect("luned runtime folder exists");
    let ask_in = |cwd: PathBuf| {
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
                    harness: Some(luned::api::Harness::ClaudeCode.into()),
                    talk: false,
                    chat_words: None,
                    launch_options: None,
                    ..AskRequest::default()
                })
                .await
                .unwrap()
                .into_inner();
            while stream.next().await.is_some() {}
        });
    };
    let review_in = |cwd: PathBuf| {
        let folder = folder.clone();
        runtime.block_on(async move {
            let mut client = luned::connect(&folder, PATIENT).await.unwrap();
            let request = ReviewAsk::start(Some(cwd), "diff context", "hello", Harness::ClaudeCode)
                .unwrap()
                .to_api(None);
            let mut stream = client.ask_review(request).await.unwrap().into_inner();
            while stream.next().await.is_some() {}
        });
    };

    ask_in(arbitrary.clone());
    let claude_config = host.home.path().join(".claude.json");
    assert!(
        !claude_config.exists()
            || !read_json(&claude_config)["projects"]
                .as_object()
                .is_some_and(|p| p.contains_key(arbitrary.to_str().unwrap())),
        "arbitrary folder must never be trusted"
    );

    review_in(main_owned.clone());
    assert!(
        !claude_config.exists()
            || !read_json(&claude_config)["projects"]
                .as_object()
                .is_some_and(|p| p.contains_key(main_owned.to_str().unwrap())),
        "claude review ask must never pre-trust even an owned worktree"
    );
    let review_argv = fs::read_to_string(&claude_argv_log).unwrap();
    let review_line = review_argv.lines().last().unwrap();
    assert!(
        review_line.contains("--strict-mcp-config"),
        "claude review ask must pass --strict-mcp-config: {review_line}"
    );
    assert!(
        review_line.contains("--setting-sources user"),
        "claude review ask must pass --setting-sources user: {review_line}"
    );

    ask_in(main_foreign.clone());
    assert!(
        !claude_config.exists()
            || !read_json(&claude_config)["projects"]
                .as_object()
                .is_some_and(|p| p.contains_key(main_foreign.to_str().unwrap())),
        "non-owned worktree must never be pre-trusted or MCP-approved"
    );

    ask_in(main_owned.clone());
    let after = read_json(&claude_config);
    let owned_proj = &after["projects"][main_owned.to_str().unwrap()];
    assert_eq!(owned_proj["hasTrustDialogAccepted"], true);
    assert_eq!(
        owned_proj["enabledMcpjsonServers"],
        json!(["owned-ask-mcp"])
    );
    assert!(
        !after["projects"]
            .as_object()
            .unwrap()
            .contains_key(arbitrary.to_str().unwrap())
    );
    assert!(
        !after["projects"]
            .as_object()
            .unwrap()
            .contains_key(main_foreign.to_str().unwrap())
    );
}

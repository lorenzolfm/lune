use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::sync::atomic::{AtomicU64, Ordering};

use clap::ValueEnum;
use serde_json::json;

use crate::step::StepHarness;

const PI_REVIEW_GUARD_TEMPLATE: &str = include_str!("pi_review_guard.ts");
const PI_WORKTREE_ROOTS_PLACEHOLDER: &str = "[\"LUNE_WORKTREE_ROOTS\"]";
const GUARD_DIR_ENV: &str = "LUNE_REVIEW_GUARD_DIR";
const GUARD_DIR_ATTEMPTS_MAX: u64 = 64;
const EXIT_REFUSED: u8 = 126;
const EXIT_NOT_FOUND: u8 = 127;

static GUARD_DIR_SEQUENCE: AtomicU64 = AtomicU64::new(0);

const _: () = assert!(GUARD_DIR_ATTEMPTS_MAX > 0);

const CLAUDE_BASE_DISALLOWED_TOOLS: [&str; 65] = [
    "Edit",
    "NotebookEdit",
    "Write(./**)",
    "Bash(git commit*)",
    "Bash(git push*)",
    "Bash(git add*)",
    "Bash(git checkout*)",
    "Bash(git switch*)",
    "Bash(git reset*)",
    "Bash(git rebase*)",
    "Bash(git merge*)",
    "Bash(git rm*)",
    "Bash(git mv*)",
    "Bash(git clean*)",
    "Bash(git restore*)",
    "Bash(git apply*)",
    "Bash(git am*)",
    "Bash(git cherry-pick*)",
    "Bash(git revert*)",
    "Bash(git stash*)",
    "Bash(git pull*)",
    "Bash(git tag*)",
    "Bash(git update-ref*)",
    "Bash(git branch -d*)",
    "Bash(git branch -D*)",
    "Bash(git branch -m*)",
    "Bash(git branch -M*)",
    "Bash(git branch -f*)",
    "Bash(gh pr review*)",
    "Bash(gh pr comment*)",
    "Bash(gh pr merge*)",
    "Bash(gh pr edit*)",
    "Bash(gh pr close*)",
    "Bash(gh pr create*)",
    "Bash(gh pr reopen*)",
    "Bash(gh pr ready*)",
    "Bash(gh pr lock*)",
    "Bash(gh pr unlock*)",
    "Bash(gh issue create*)",
    "Bash(gh issue comment*)",
    "Bash(gh issue edit*)",
    "Bash(gh issue close*)",
    "Bash(gh issue reopen*)",
    "Bash(gh issue delete*)",
    "Bash(gh issue transfer*)",
    "Bash(gh issue lock*)",
    "Bash(gh issue unlock*)",
    "Bash(gh release create*)",
    "Bash(gh release edit*)",
    "Bash(gh release delete*)",
    "Bash(gh gist create*)",
    "Bash(gh gist edit*)",
    "Bash(gh gist delete*)",
    "Bash(gh repo create*)",
    "Bash(gh repo delete*)",
    "Bash(gh repo edit*)",
    "Bash(gh repo fork*)",
    "Bash(gh workflow run*)",
    "Bash(gh run rerun*)",
    "Bash(gh run cancel*)",
    "Bash(gh api *POST*)",
    "Bash(gh api *PUT*)",
    "Bash(gh api *PATCH*)",
    "Bash(gh api *DELETE*)",
    "Bash(gh api *post*)",
];

const CLAUDE_EXTRA_GH_API_DISALLOWED: [&str; 11] = [
    "Bash(gh api *put*)",
    "Bash(gh api *patch*)",
    "Bash(gh api *delete*)",
    "Bash(gh api *-X*)",
    "Bash(gh api *--method*)",
    "Bash(gh api *-f *)",
    "Bash(gh api *-F *)",
    "Bash(gh api *--field*)",
    "Bash(gh api *--raw-field*)",
    "Bash(gh api *--input*)",
    "Bash(gh api *graphql*)",
];

const AGY_DENIED_COMMANDS: [&str; 58] = [
    "command(git commit)",
    "command(git push)",
    "command(git add)",
    "command(git checkout)",
    "command(git switch)",
    "command(git reset)",
    "command(git rebase)",
    "command(git merge)",
    "command(git rm)",
    "command(git mv)",
    "command(git clean)",
    "command(git restore)",
    "command(git apply)",
    "command(git am)",
    "command(git cherry-pick)",
    "command(git revert)",
    "command(git stash)",
    "command(git pull)",
    "command(git tag)",
    "command(git update-ref)",
    "command(git branch -d)",
    "command(git branch -D)",
    "command(git branch -m)",
    "command(git branch -M)",
    "command(git branch -f)",
    "command(gh pr review)",
    "command(gh pr comment)",
    "command(gh pr merge)",
    "command(gh pr edit)",
    "command(gh pr close)",
    "command(gh pr create)",
    "command(gh pr reopen)",
    "command(gh pr ready)",
    "command(gh pr lock)",
    "command(gh pr unlock)",
    "command(gh issue create)",
    "command(gh issue comment)",
    "command(gh issue edit)",
    "command(gh issue close)",
    "command(gh issue reopen)",
    "command(gh issue delete)",
    "command(gh issue transfer)",
    "command(gh issue lock)",
    "command(gh issue unlock)",
    "command(gh release create)",
    "command(gh release edit)",
    "command(gh release delete)",
    "command(gh gist create)",
    "command(gh gist edit)",
    "command(gh gist delete)",
    "command(gh repo create)",
    "command(gh repo delete)",
    "command(gh repo edit)",
    "command(gh repo fork)",
    "command(gh workflow run)",
    "command(gh run rerun)",
    "command(gh run cancel)",
    "command(gh api)",
];

const GIT_READONLY_SUBCOMMANDS: [&str; 29] = [
    "annotate",
    "blame",
    "cat-file",
    "check-attr",
    "check-ignore",
    "check-ref-format",
    "count-objects",
    "describe",
    "diff",
    "diff-files",
    "diff-index",
    "diff-tree",
    "for-each-ref",
    "grep",
    "help",
    "log",
    "ls-files",
    "ls-remote",
    "ls-tree",
    "merge-base",
    "name-rev",
    "rev-list",
    "rev-parse",
    "shortlog",
    "show",
    "show-ref",
    "status",
    "verify-commit",
    "verify-tag",
];

const GIT_GLOBAL_VALUE_FLAGS: [&str; 9] = [
    "-C",
    "-c",
    "--attr-source",
    "--config-env",
    "--git-dir",
    "--list-cmds",
    "--namespace",
    "--super-prefix",
    "--work-tree",
];

const GIT_DANGEROUS_CONFIG_PREFIXES: [&str; 9] = [
    "alias.",
    "core.editor",
    "core.fsmonitor",
    "core.hookspath",
    "core.pager",
    "core.sshcommand",
    "credential.",
    "diff.external",
    "pager.",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum GuardedTool {
    Git,
    Gh,
}

impl GuardedTool {
    const fn program(self) -> &'static str {
        match self {
            GuardedTool::Git => "git",
            GuardedTool::Gh => "gh",
        }
    }
}

#[derive(Debug)]
pub struct ReviewGuard {
    dir: PathBuf,
    harness: HarnessGuard,
}

#[derive(Debug)]
enum HarnessGuard {
    Claude { disallowed_tools: String },
    Agy { settings_json: String },
    Pi { extension_path: PathBuf },
}

impl Drop for ReviewGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

impl ReviewGuard {
    pub fn prepare(harness: StepHarness, worktree: &Path) -> Result<ReviewGuard, String> {
        let roots = worktree_roots(worktree)?;
        let exe = std::env::current_exe()
            .map_err(|error| format!("review-only guard could not locate lune: {error}"))?;
        let exe_str = exe
            .to_str()
            .ok_or_else(|| format!("review-only guard: {} is not UTF-8", exe.display()))?;
        let dir = make_guard_dir()?;

        let setup = (|| -> Result<HarnessGuard, String> {
            write_tool_shim(&dir, GuardedTool::Git, exe_str)?;
            write_tool_shim(&dir, GuardedTool::Gh, exe_str)?;
            match harness {
                StepHarness::Claude => Ok(HarnessGuard::Claude {
                    disallowed_tools: claude_disallowed_tools_for_roots(&roots)?,
                }),
                StepHarness::Agy => Ok(HarnessGuard::Agy {
                    settings_json: agy_review_settings_for_roots(&roots)?,
                }),
                StepHarness::Pi => {
                    let source = pi_review_extension_source_for_roots(&roots)?;
                    let extension_path = dir.join("review-guard.ts");
                    fs::write(&extension_path, source)
                        .map_err(|error| format!("{}: {error}", extension_path.display()))?;
                    Ok(HarnessGuard::Pi { extension_path })
                }
            }
        })();

        match setup {
            Ok(harness_guard) => Ok(ReviewGuard {
                dir,
                harness: harness_guard,
            }),
            Err(why) => {
                let _ = fs::remove_dir_all(&dir);
                Err(why)
            }
        }
    }

    #[must_use]
    pub fn shim_dir(&self) -> &Path {
        &self.dir
    }

    pub fn apply_harness_args(&self, command: &mut Command) {
        match &self.harness {
            HarnessGuard::Claude { disallowed_tools } => {
                command.args(["--disallowedTools", disallowed_tools.as_str()]);
            }
            HarnessGuard::Agy { settings_json } => {
                command.args(["--settings", settings_json.as_str()]);
            }
            HarnessGuard::Pi { extension_path } => {
                command.args(["--exclude-tools", "edit", "--extension"]);
                command.arg(extension_path);
            }
        }
    }

    pub fn apply_env(&self, command: &mut Command) {
        let mut entries = vec![self.dir.clone()];
        if let Some(existing) = std::env::var_os("PATH") {
            entries.extend(std::env::split_paths(&existing));
        }
        if let Ok(joined) = std::env::join_paths(entries) {
            command.env("PATH", joined);
        }
        command.env(GUARD_DIR_ENV, &self.dir);
    }
}

pub fn claude_disallowed_tools(worktree: &Path) -> Result<String, String> {
    let roots = worktree_roots(worktree)?;
    claude_disallowed_tools_for_roots(&roots)
}

pub fn agy_review_settings(worktree: &Path) -> Result<String, String> {
    let roots = worktree_roots(worktree)?;
    agy_review_settings_for_roots(&roots)
}

pub fn pi_review_extension_source(worktree: &Path) -> Result<String, String> {
    let roots = worktree_roots(worktree)?;
    pi_review_extension_source_for_roots(&roots)
}

fn worktree_roots(worktree: &Path) -> Result<Vec<String>, String> {
    if worktree.as_os_str().is_empty() {
        return Err("review-only guard requires a non-empty worktree path".to_owned());
    }
    let absolute = if worktree.is_absolute() {
        worktree.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|error| format!("review-only guard could not read cwd: {error}"))?
            .join(worktree)
    };
    let mut paths = Vec::with_capacity(2);
    let abs_str = absolute
        .to_str()
        .ok_or_else(|| format!("review-only guard: {} is not UTF-8", absolute.display()))?
        .to_owned();
    paths.push(abs_str);
    if let Ok(canonical) = fs::canonicalize(&absolute)
        && let Some(canon_str) = canonical.to_str()
        && !paths.iter().any(|existing| existing == canon_str)
    {
        paths.push(canon_str.to_owned());
    }
    Ok(paths)
}

fn validate_rule_path(path: &str, harness: &str, forbid_comma: bool) -> Result<(), String> {
    if path.is_empty()
        || path.contains('\0')
        || path.contains('\n')
        || path.contains('\r')
        || path.contains(')')
        || (forbid_comma && path.contains(','))
    {
        return Err(format!(
            "review-only step refused on {harness}: worktree path {path:?} cannot be safely encoded in deny rules"
        ));
    }
    Ok(())
}

fn claude_disallowed_tools_for_roots(roots: &[String]) -> Result<String, String> {
    let mut rules: Vec<String> = Vec::with_capacity(
        CLAUDE_BASE_DISALLOWED_TOOLS.len() + CLAUDE_EXTRA_GH_API_DISALLOWED.len() + roots.len(),
    );
    rules.extend(CLAUDE_BASE_DISALLOWED_TOOLS.iter().map(|s| (*s).to_owned()));
    for root in roots {
        validate_rule_path(root, "claude", true)?;
        let trimmed = root.trim_end_matches('/');
        let without_leading = trimmed.trim_start_matches('/');
        if without_leading.is_empty() {
            return Err(
                "review-only step refused on claude: worktree path cannot be filesystem root"
                    .to_owned(),
            );
        }
        rules.push(format!("Write(//{without_leading}/**)"));
    }
    rules.extend(
        CLAUDE_EXTRA_GH_API_DISALLOWED
            .iter()
            .map(|s| (*s).to_owned()),
    );
    Ok(rules.join(","))
}

fn agy_review_settings_for_roots(roots: &[String]) -> Result<String, String> {
    let mut deny: Vec<String> = Vec::with_capacity(roots.len() + AGY_DENIED_COMMANDS.len());
    for root in roots {
        validate_rule_path(root, "agy", false)?;
        let trimmed = root.trim_end_matches('/');
        if trimmed.is_empty() {
            return Err(
                "review-only step refused on agy: worktree path cannot be filesystem root"
                    .to_owned(),
            );
        }
        deny.push(format!("write_file({trimmed})"));
    }
    deny.extend(AGY_DENIED_COMMANDS.iter().map(|s| (*s).to_owned()));
    let settings = json!({
        "permissions": {
            "deny": deny,
        }
    });
    serde_json::to_string(&settings)
        .map_err(|error| format!("review-only guard could not encode agy settings: {error}"))
}

fn pi_review_extension_source_for_roots(roots: &[String]) -> Result<String, String> {
    assert!(
        PI_REVIEW_GUARD_TEMPLATE.contains(PI_WORKTREE_ROOTS_PLACEHOLDER),
        "pi review guard template contains worktree roots placeholder"
    );
    let encoded = serde_json::to_string(roots).map_err(|error| {
        format!("review-only guard could not encode pi worktree roots: {error}")
    })?;
    Ok(PI_REVIEW_GUARD_TEMPLATE.replacen(PI_WORKTREE_ROOTS_PLACEHOLDER, &encoded, 1))
}

fn make_guard_dir() -> Result<PathBuf, String> {
    let base = std::env::temp_dir();
    let pid = std::process::id();
    for _ in 0..GUARD_DIR_ATTEMPTS_MAX {
        let seq = GUARD_DIR_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let candidate = base.join(format!("lune-review-guard-{pid}-{seq}"));
        let mut builder = fs::DirBuilder::new();
        builder.mode(0o700);
        match builder.create(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => {
                return Err(format!(
                    "review-only guard could not create {}: {error}",
                    candidate.display()
                ));
            }
        }
    }
    Err(format!(
        "review-only guard could not allocate a temporary folder under {}",
        base.display()
    ))
}

fn shell_single_quote(raw: &str) -> String {
    let mut quoted = String::with_capacity(raw.len() + 2);
    quoted.push('\'');
    for ch in raw.chars() {
        if ch == '\'' {
            quoted.push_str("'\\''");
        } else {
            quoted.push(ch);
        }
    }
    quoted.push('\'');
    quoted
}

fn write_tool_shim(dir: &Path, tool: GuardedTool, exe: &str) -> Result<(), String> {
    let path = dir.join(tool.program());
    let script = format!(
        "#!/bin/sh\nexec {} _review-guard {} \"$@\"\n",
        shell_single_quote(exe),
        tool.program()
    );
    fs::write(&path, script).map_err(|error| format!("{}: {error}", path.display()))?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755))
        .map_err(|error| format!("{}: {error}", path.display()))?;
    Ok(())
}

#[must_use]
pub fn run_shim(tool: GuardedTool, args: &[OsString]) -> ExitCode {
    let decision = match tool {
        GuardedTool::Git => check_git(args),
        GuardedTool::Gh => check_gh(args),
    };
    if let Err(why) = decision {
        eprintln!("{why}");
        return ExitCode::from(EXIT_REFUSED);
    }
    let Some(real_program) = find_real_program(tool.program()) else {
        eprintln!(
            "review-only guard: could not find real `{}` on PATH",
            tool.program()
        );
        return ExitCode::from(EXIT_NOT_FOUND);
    };
    let error = Command::new(&real_program).args(args).exec();
    eprintln!("review-only guard: {}: {error}", real_program.display());
    ExitCode::from(EXIT_NOT_FOUND)
}

fn find_real_program(program: &str) -> Option<PathBuf> {
    let guard_dir = std::env::var_os(GUARD_DIR_ENV).map(PathBuf::from);
    let guard_canon = guard_dir
        .as_deref()
        .and_then(|dir| fs::canonicalize(dir).ok());
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        if is_guard_dir(&dir, guard_dir.as_deref(), guard_canon.as_deref()) {
            continue;
        }
        let candidate = dir.join(program);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn is_guard_dir(candidate: &Path, guard_dir: Option<&Path>, guard_canon: Option<&Path>) -> bool {
    if guard_dir == Some(candidate) {
        return true;
    }
    if let (Some(canon), Ok(cand_canon)) = (guard_canon, fs::canonicalize(candidate))
        && cand_canon == canon
    {
        return true;
    }
    false
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    meta.is_file() && (meta.permissions().mode() & 0o111) != 0
}

fn os_to_str(arg: &OsStr) -> Option<&str> {
    arg.to_str()
}

fn is_dangerous_git_config(spec: &str) -> bool {
    let key = spec.split_once('=').map_or(spec, |(k, _)| k).trim();
    if key.is_empty() {
        return true;
    }
    let lowered = key.to_ascii_lowercase();
    GIT_DANGEROUS_CONFIG_PREFIXES.iter().any(|prefix| {
        if prefix.ends_with('.') {
            lowered.starts_with(prefix)
        } else {
            lowered == *prefix
        }
    })
}

pub fn check_git(args: &[OsString]) -> Result<(), String> {
    let mut index = 0;
    while index < args.len() {
        let Some(arg) = os_to_str(&args[index]) else {
            return Err("review-only step: non-UTF-8 git flag is not allowed".to_owned());
        };
        if arg == "--" {
            index += 1;
            break;
        }
        if matches!(arg, "-v" | "--version" | "-h" | "--help") {
            return Ok(());
        }
        if GIT_GLOBAL_VALUE_FLAGS.contains(&arg) {
            let Some(val) = args.get(index + 1).and_then(|v| os_to_str(v)) else {
                return Err(format!("review-only step: malformed git {arg} option"));
            };
            if arg == "-c" && is_dangerous_git_config(val) {
                return Err(format!("review-only step: git -c {val} is not allowed"));
            }
            index += 2;
            continue;
        }
        if let Some(rest) = arg.strip_prefix("-c")
            && !rest.is_empty()
        {
            if is_dangerous_git_config(rest) {
                return Err(format!("review-only step: git {arg} is not allowed"));
            }
            index += 1;
            continue;
        }
        if let Some(rest) = arg.strip_prefix("-C")
            && !rest.is_empty()
        {
            index += 1;
            continue;
        }
        if arg.starts_with('-') {
            index += 1;
            continue;
        }
        break;
    }

    let Some(sub_os) = args.get(index) else {
        return Ok(());
    };
    let Some(subcommand) = os_to_str(sub_os) else {
        return Err("review-only step: non-UTF-8 git subcommand is not allowed".to_owned());
    };
    let rest = &args[index + 1..];

    if subcommand == "version" {
        return Ok(());
    }
    if GIT_READONLY_SUBCOMMANDS.contains(&subcommand) {
        for token in rest {
            if let Some(text) = os_to_str(token)
                && (text == "--output" || text.starts_with("--output="))
            {
                return Err(format!(
                    "review-only step: git {subcommand} --output is not allowed"
                ));
            }
        }
        return Ok(());
    }

    match subcommand {
        "branch" => check_git_branch(rest),
        "tag" => check_git_tag(rest),
        "remote" => check_git_remote(rest),
        "config" => check_git_config(rest),
        "stash" => match rest.first().and_then(|v| os_to_str(v)) {
            Some("list" | "show") => Ok(()),
            _ => Err("review-only step: modifying git stash is not allowed".to_owned()),
        },
        "worktree" => match rest.first().and_then(|v| os_to_str(v)) {
            Some("list") => Ok(()),
            _ => Err("review-only step: modifying git worktrees is not allowed".to_owned()),
        },
        "reflog" => match rest.first().and_then(|v| os_to_str(v)) {
            None | Some("show" | "exists") => Ok(()),
            _ => Err("review-only step: modifying git reflog is not allowed".to_owned()),
        },
        "submodule" => match rest.first().and_then(|v| os_to_str(v)) {
            None | Some("status" | "summary") => Ok(()),
            _ => Err("review-only step: modifying git submodules is not allowed".to_owned()),
        },
        "hash-object" => {
            if rest
                .iter()
                .filter_map(|v| os_to_str(v))
                .any(|t| t == "-w" || t == "--literally")
            {
                return Err("review-only step: git hash-object -w is not allowed".to_owned());
            }
            Ok(())
        }
        _ => Err(format!("review-only step: git {subcommand} is not allowed")),
    }
}

fn check_git_branch(rest: &[OsString]) -> Result<(), String> {
    let mut has_list_flag = false;
    let mut positional = 0usize;
    let mut idx = 0usize;
    while idx < rest.len() {
        let Some(token) = os_to_str(&rest[idx]) else {
            return Err("review-only step: non-UTF-8 git branch argument".to_owned());
        };
        if matches!(
            token,
            "-d" | "-D"
                | "--delete"
                | "-m"
                | "-M"
                | "--move"
                | "-c"
                | "-C"
                | "--copy"
                | "-f"
                | "--force"
                | "-u"
                | "--set-upstream-to"
                | "--unset-upstream"
                | "--edit-description"
                | "--create-reflog"
                | "-t"
                | "--track"
                | "--no-track"
        ) || token.starts_with("--set-upstream-to=")
        {
            return Err(format!(
                "review-only step: git branch {token} is not allowed"
            ));
        }
        if matches!(
            token,
            "--contains"
                | "--no-contains"
                | "--merged"
                | "--no-merged"
                | "--points-at"
                | "--format"
                | "--sort"
        ) {
            has_list_flag = true;
            idx += 2;
            continue;
        }
        if matches!(
            token,
            "-l" | "--list"
                | "-a"
                | "--all"
                | "-r"
                | "--remotes"
                | "-v"
                | "-vv"
                | "--verbose"
                | "--show-current"
        ) || token.starts_with("--contains=")
            || token.starts_with("--no-contains=")
            || token.starts_with("--merged=")
            || token.starts_with("--no-merged=")
            || token.starts_with("--points-at=")
            || token.starts_with("--format=")
            || token.starts_with("--sort=")
        {
            has_list_flag = true;
            idx += 1;
            continue;
        }
        if !token.starts_with('-') {
            positional += 1;
        }
        idx += 1;
    }
    if positional > 0 && !has_list_flag {
        return Err("review-only step: creating a git branch is not allowed".to_owned());
    }
    Ok(())
}

fn check_git_tag(rest: &[OsString]) -> Result<(), String> {
    if rest.is_empty() {
        return Ok(());
    }
    let mut has_read_flag = false;
    for arg in rest {
        let Some(token) = os_to_str(arg) else {
            return Err("review-only step: modifying git tags is not allowed".to_owned());
        };
        if matches!(
            token,
            "-l" | "--list" | "-v" | "--verify" | "--contains" | "--points-at"
        ) {
            has_read_flag = true;
        } else if token.starts_with('-')
            && !token.starts_with("--sort=")
            && !token.starts_with("--format=")
        {
            return Err(format!("review-only step: git tag {token} is not allowed"));
        }
    }
    if has_read_flag {
        Ok(())
    } else {
        Err("review-only step: creating a git tag is not allowed".to_owned())
    }
}

fn check_git_remote(rest: &[OsString]) -> Result<(), String> {
    match rest.first().and_then(|v| os_to_str(v)) {
        None | Some("-v" | "--verbose" | "show" | "get-url") => Ok(()),
        Some(sub) => Err(format!("review-only step: git remote {sub} is not allowed")),
    }
}

fn check_git_config(rest: &[OsString]) -> Result<(), String> {
    let mut has_read = false;
    for arg in rest {
        let Some(token) = os_to_str(arg) else {
            return Err("review-only step: modifying git config is not allowed".to_owned());
        };
        if matches!(
            token,
            "--unset"
                | "--unset-all"
                | "--add"
                | "--replace-all"
                | "--rename-section"
                | "--remove-section"
                | "-e"
                | "--edit"
                | "-f"
                | "--file"
        ) {
            return Err(format!(
                "review-only step: git config {token} is not allowed"
            ));
        }
        if matches!(
            token,
            "--get" | "--get-all" | "--get-regexp" | "--get-urlmatch" | "--list" | "-l"
        ) {
            has_read = true;
        }
    }
    if has_read {
        Ok(())
    } else {
        Err("review-only step: modifying git config is not allowed".to_owned())
    }
}

pub fn check_gh(args: &[OsString]) -> Result<(), String> {
    let Some(first_os) = args.first() else {
        return Ok(());
    };
    let Some(first) = os_to_str(first_os) else {
        return Err("review-only step: non-UTF-8 gh command is not allowed".to_owned());
    };
    if matches!(
        first,
        "-h" | "--help" | "-v" | "--version" | "help" | "version" | "status"
    ) {
        return Ok(());
    }
    if first == "api" {
        return check_gh_api(&args[1..]);
    }
    let sub = args.get(1).and_then(|v| os_to_str(v));
    if matches!(sub, Some("-h" | "--help")) {
        return Ok(());
    }
    let allowed = matches!(
        (first, sub),
        ("pr", Some("view" | "diff" | "list" | "status" | "checks"))
            | ("issue", Some("view" | "list" | "status"))
            | (
                "repo" | "release" | "gist" | "workflow",
                Some("view" | "list")
            )
            | ("run", Some("view" | "list" | "watch"))
            | ("label", Some("list"))
            | (
                "search",
                Some("code" | "commits" | "issues" | "prs" | "repos")
            )
            | ("auth", Some("status"))
    );
    if allowed {
        Ok(())
    } else {
        match sub {
            Some(sub) => Err(format!("review-only step: gh {first} {sub} is not allowed")),
            None => Err(format!("review-only step: gh {first} is not allowed")),
        }
    }
}

fn check_gh_api(args: &[OsString]) -> Result<(), String> {
    let mut index = 0;
    while index < args.len() {
        let Some(token) = os_to_str(&args[index]) else {
            return Err("review-only step: non-UTF-8 gh api argument is not allowed".to_owned());
        };
        if token == "--" {
            for rest in &args[index + 1..] {
                if os_to_str(rest).is_some_and(|t| t.eq_ignore_ascii_case("graphql")) {
                    return Err("review-only step: gh api graphql is not allowed".to_owned());
                }
            }
            break;
        }
        if token.eq_ignore_ascii_case("graphql") {
            return Err("review-only step: gh api graphql is not allowed".to_owned());
        }
        if token == "-X" || token == "--method" {
            let method = args
                .get(index + 1)
                .and_then(|v| os_to_str(v))
                .unwrap_or_default();
            if !method.eq_ignore_ascii_case("GET") && !method.eq_ignore_ascii_case("HEAD") {
                return Err(format!(
                    "review-only step: gh api --method {method} is not allowed"
                ));
            }
            index += 2;
            continue;
        }
        if let Some(method) = token.strip_prefix("--method=") {
            if !method.eq_ignore_ascii_case("GET") && !method.eq_ignore_ascii_case("HEAD") {
                return Err(format!("review-only step: gh api {token} is not allowed"));
            }
            index += 1;
            continue;
        }
        if let Some(rest) = token.strip_prefix("-X")
            && !rest.is_empty()
        {
            let method = rest.strip_prefix('=').unwrap_or(rest);
            if !method.eq_ignore_ascii_case("GET") && !method.eq_ignore_ascii_case("HEAD") {
                return Err(format!("review-only step: gh api {token} is not allowed"));
            }
            index += 1;
            continue;
        }
        if matches!(token, "-f" | "-F" | "--field" | "--raw-field" | "--input")
            || token.starts_with("-f=")
            || token.starts_with("-F=")
            || token.starts_with("--field=")
            || token.starts_with("--raw-field=")
            || token.starts_with("--input=")
            || (token.starts_with("-f") && token.len() > 2)
            || (token.starts_with("-F") && token.len() > 2)
        {
            return Err(format!(
                "review-only step: gh api {token} sends a mutating request and is not allowed"
            ));
        }
        index += 1;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(words: &[&str]) -> Vec<OsString> {
        words.iter().map(OsString::from).collect()
    }

    #[test]
    fn check_git_allows_read_only_and_blocks_mutating_commands() {
        for allowed in [
            &["diff", "main..HEAD"][..],
            &["-C", "/tmp/repo", "log", "-n", "5"],
            &["status", "--porcelain"],
            &["show", "HEAD"],
            &["rev-parse", "HEAD"],
            &["merge-base", "main", "HEAD"],
            &["branch", "--show-current"],
            &["branch", "-a"],
            &["tag", "-l"],
            &["remote", "-v"],
            &["config", "--get", "remote.origin.url"],
            &["stash", "list"],
            &["worktree", "list"],
            &["-c", "color.ui=never", "diff"],
        ] {
            assert_eq!(check_git(&os(allowed)), Ok(()), "should allow {allowed:?}");
        }

        for denied in [
            &["commit", "-m", "nope"][..],
            &["-C", "/tmp/repo", "commit", "-m", "nope"],
            &["push", "origin", "HEAD"],
            &["add", "retry.rs"],
            &["checkout", "main"],
            &["switch", "main"],
            &["reset", "--hard"],
            &["rebase", "main"],
            &["merge", "main"],
            &["rm", "retry.rs"],
            &["mv", "a.rs", "b.rs"],
            &["clean", "-fd"],
            &["restore", "retry.rs"],
            &["apply", "patch.diff"],
            &["stash", "push"],
            &["branch", "new-branch"],
            &["branch", "-D", "old"],
            &["tag", "v1.0.0"],
            &["diff", "--output=retry.rs"],
            &["-c", "core.pager=touch pwned", "diff"],
            &["-c", "alias.d=!rm -rf .", "d"],
        ] {
            assert!(check_git(&os(denied)).is_err(), "should deny {denied:?}");
        }
    }

    #[test]
    fn check_gh_allows_read_only_and_blocks_posting_and_mutating_api() {
        for allowed in [
            &["pr", "diff", "42", "-R", "acme/widget"][..],
            &["pr", "view", "42", "--json", "title"],
            &["issue", "view", "10"],
            &["api", "repos/acme/widget/pulls/42/comments?per_page=100"],
            &["api", "--method", "GET", "repos/acme/widget/pulls/42"],
            &["api", "-X", "HEAD", "repos/acme/widget/pulls/42"],
        ] {
            assert_eq!(check_gh(&os(allowed)), Ok(()), "should allow {allowed:?}");
        }

        for denied in [
            &["pr", "review", "42", "--approve"][..],
            &["pr", "comment", "42", "--body", "hi"],
            &["pr", "merge", "42"],
            &["pr", "edit", "42", "--title", "x"],
            &["pr", "close", "42"],
            &["pr", "create", "--title", "x"],
            &["issue", "create", "--title", "x"],
            &["issue", "comment", "10", "--body", "x"],
            &[
                "api",
                "repos/acme/widget/pulls/42/reviews",
                "--method",
                "POST",
            ],
            &["api", "repos/acme/widget/pulls/42/reviews", "--method=post"],
            &["api", "repos/acme/widget/pulls/42/reviews", "-X", "PUT"],
            &["api", "repos/acme/widget/pulls/42/reviews", "-XDELETE"],
            &[
                "api",
                "repos/acme/widget/pulls/42/comments",
                "-f",
                "body=hi",
            ],
            &[
                "api",
                "repos/acme/widget/pulls/42/comments",
                "-F",
                "body=@x",
            ],
            &[
                "api",
                "repos/acme/widget/pulls/42/comments",
                "--raw-field=body=hi",
            ],
            &[
                "api",
                "repos/acme/widget/pulls/42/comments",
                "--input",
                "body.json",
            ],
            &["api", "graphql", "-f", "query=mutation { x }"],
            &["api", "graphql"],
        ] {
            assert!(check_gh(&os(denied)).is_err(), "should deny {denied:?}");
        }
    }

    #[test]
    fn harness_guard_configs_encode_worktree_and_refuse_unsafe_paths() {
        let dir = tempfile::tempdir().unwrap();
        let claude = claude_disallowed_tools(dir.path()).unwrap();
        assert!(claude.contains("Edit"), "{claude}");
        assert!(claude.contains("NotebookEdit"), "{claude}");
        assert!(claude.contains("Write(./**)"), "{claude}");
        let trimmed = dir.path().to_str().unwrap().trim_start_matches('/');
        assert!(
            claude.contains(&format!("Write(//{trimmed}/**)")),
            "{claude}"
        );
        assert!(claude.contains("Bash(gh api *--method*)"), "{claude}");
        assert!(claude.contains("Bash(gh api *-f *)"), "{claude}");

        let agy_raw = agy_review_settings(dir.path()).unwrap();
        let agy_json: serde_json::Value = serde_json::from_str(&agy_raw).unwrap();
        let deny = agy_json["permissions"]["deny"].as_array().unwrap();
        assert!(
            deny.iter()
                .any(|rule| rule.as_str() == Some(&format!("write_file({})", dir.path().display()))),
            "{agy_raw}"
        );
        assert!(
            deny.iter()
                .any(|rule| rule.as_str() == Some("command(git commit)")),
            "{agy_raw}"
        );
        assert!(
            deny.iter()
                .any(|rule| rule.as_str() == Some("command(gh api)")),
            "{agy_raw}"
        );

        assert!(claude_disallowed_tools(Path::new("/tmp/bad,path")).is_err());
        assert!(claude_disallowed_tools(Path::new("/tmp/bad)path")).is_err());
        assert!(agy_review_settings(Path::new("/tmp/bad)path")).is_err());
    }
}

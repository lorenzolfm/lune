use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use clap::ValueEnum;
use luned::ReviewWorktreeSnapshot;
use serde::Deserialize;
use serde_json::json;

use crate::step::StepHarness;

const PI_REVIEW_GUARD_TEMPLATE: &str = include_str!("pi_review_guard.ts");
const REVIEW_GUARD_POLICY_JSON: &str = include_str!("review_guard_policy.json");
const PI_WORKTREE_ROOTS_PLACEHOLDER: &str = "\"LUNE_WORKTREE_ROOTS\"";
const PI_POLICY_PLACEHOLDER: &str = "\"LUNE_REVIEW_GUARD_POLICY\"";
const PI_ALLOWED_WRITE_PATHS_PLACEHOLDER: &str = "\"LUNE_ALLOWED_WRITE_PATHS\"";
const GUARD_DIR_ENV: &str = "LUNE_REVIEW_GUARD_DIR";
const GUARD_DIR_ATTEMPTS_MAX: u64 = 64;
const WORKTREE_ROOTS_MAX: usize = 2;
const ALLOWED_WRITE_PATHS_MAX: usize = 4;
const PATH_ENTRIES_MAX: usize = 256;
const ENV_VARS_MAX: usize = 4096;
const SHIM_ARGS_MAX: usize = 4096;
const EXIT_CODE_REFUSED: u8 = 126;
const EXIT_CODE_NOT_FOUND: u8 = 127;

static GUARD_DIR_SEQUENCE: AtomicU64 = AtomicU64::new(0);
static REVIEW_GUARD_POLICY: OnceLock<ReviewGuardPolicy> = OnceLock::new();

const _: () = {
    assert!(GUARD_DIR_ATTEMPTS_MAX > 0);
    assert!(WORKTREE_ROOTS_MAX == 2);
    assert!(ALLOWED_WRITE_PATHS_MAX > 0);
    assert!(PATH_ENTRIES_MAX > 0);
    assert!(ENV_VARS_MAX > 0);
    assert!(SHIM_ARGS_MAX > 0);
    assert!(EXIT_CODE_REFUSED != 0);
    assert!(EXIT_CODE_NOT_FOUND != 0);
};

const CLAUDE_ALLOWED_TOOLS: [&str; 42] = [
    "Read",
    "Glob",
    "Grep",
    "Bash(git annotate*)",
    "Bash(git blame*)",
    "Bash(git branch --list*)",
    "Bash(git branch --show-current*)",
    "Bash(git branch -a*)",
    "Bash(git branch -l*)",
    "Bash(git branch -r*)",
    "Bash(git branch -v*)",
    "Bash(git cat-file*)",
    "Bash(git describe*)",
    "Bash(git diff*)",
    "Bash(git for-each-ref*)",
    "Bash(git grep*)",
    "Bash(git log*)",
    "Bash(git ls-files*)",
    "Bash(git ls-tree*)",
    "Bash(git merge-base*)",
    "Bash(git name-rev*)",
    "Bash(git remote -v*)",
    "Bash(git rev-list*)",
    "Bash(git rev-parse*)",
    "Bash(git shortlog*)",
    "Bash(git show*)",
    "Bash(git show-ref*)",
    "Bash(git status*)",
    "Bash(git tag -l*)",
    "Bash(git version*)",
    "Bash(gh issue list*)",
    "Bash(gh issue status*)",
    "Bash(gh issue view*)",
    "Bash(gh pr checks*)",
    "Bash(gh pr diff*)",
    "Bash(gh pr list*)",
    "Bash(gh pr status*)",
    "Bash(gh pr view*)",
    "Bash(gh repo view*)",
    "Bash(gh run list*)",
    "Bash(gh run view*)",
    "Bash(gh version*)",
];

const CLAUDE_DISALLOWED_TOOLS: [&str; 3] = ["Edit", "NotebookEdit", "Write"];

const AGY_ALLOWED_PERMISSIONS: [&str; 43] = [
    "read_file",
    "list_dir",
    "grep_search",
    "find_by_name",
    "command(git annotate)",
    "command(git blame)",
    "command(git branch --list)",
    "command(git branch --show-current)",
    "command(git branch -a)",
    "command(git branch -l)",
    "command(git branch -r)",
    "command(git branch -v)",
    "command(git cat-file)",
    "command(git describe)",
    "command(git diff)",
    "command(git for-each-ref)",
    "command(git grep)",
    "command(git log)",
    "command(git ls-files)",
    "command(git ls-tree)",
    "command(git merge-base)",
    "command(git name-rev)",
    "command(git remote -v)",
    "command(git rev-list)",
    "command(git rev-parse)",
    "command(git shortlog)",
    "command(git show)",
    "command(git show-ref)",
    "command(git status)",
    "command(git tag -l)",
    "command(git version)",
    "command(gh issue list)",
    "command(gh issue status)",
    "command(gh issue view)",
    "command(gh pr checks)",
    "command(gh pr diff)",
    "command(gh pr list)",
    "command(gh pr status)",
    "command(gh pr view)",
    "command(gh repo view)",
    "command(gh run list)",
    "command(gh run view)",
    "command(gh version)",
];

const AGY_DENIED_PERMISSIONS: [&str; 2] = ["write_file", "edit_file"];

const REVIEW_SCRUBBED_ENV_VARS: [&str; 10] = [
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "GH_ENTERPRISE_TOKEN",
    "GITHUB_ENTERPRISE_TOKEN",
    "SSH_AUTH_SOCK",
    "SSH_AGENT_PID",
    "GIT_ASKPASS",
    "SSH_ASKPASS",
    "GIT_SSH",
    "GIT_SSH_COMMAND",
];

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReviewGuardPolicy {
    git_readonly_subcommands: BTreeSet<String>,
    git_safe_global_bare_flags: BTreeSet<String>,
    git_safe_global_value_flags: BTreeSet<String>,
    git_safe_config_exact: BTreeSet<String>,
    git_safe_config_prefixes: Vec<String>,
    git_branch_readonly_bare_flags: BTreeSet<String>,
    git_branch_readonly_value_flags: BTreeSet<String>,
    git_branch_readonly_inline_value_flags: BTreeSet<String>,
    git_config_readonly_action_flags: BTreeSet<String>,
    git_config_readonly_subcommands: BTreeSet<String>,
    git_config_readonly_bare_flags: BTreeSet<String>,
    git_config_readonly_value_flags: BTreeSet<String>,
    git_dangerous_env_vars: BTreeSet<String>,
    git_dangerous_env_prefixes: Vec<String>,
    git_hash_object_readonly_bare_flags: BTreeSet<String>,
    git_hash_object_readonly_value_flags: BTreeSet<String>,
    gh_readonly_subcommands: BTreeMap<String, BTreeSet<String>>,
    gh_api_readonly_bool_flags: BTreeSet<String>,
    gh_api_readonly_value_flags: BTreeSet<String>,
    shell_readonly_commands: BTreeSet<String>,
}

fn policy() -> &'static ReviewGuardPolicy {
    REVIEW_GUARD_POLICY.get_or_init(|| {
        let parsed: ReviewGuardPolicy = serde_json::from_str(REVIEW_GUARD_POLICY_JSON)
            .expect("embedded review guard policy JSON is valid");
        assert!(!parsed.git_readonly_subcommands.is_empty());
        assert!(!parsed.git_safe_global_bare_flags.is_empty());
        assert!(!parsed.git_safe_global_value_flags.is_empty());
        assert!(!parsed.git_safe_config_exact.is_empty());
        assert_ne!(parsed.git_safe_config_prefixes.len(), 0);
        for exact in &parsed.git_safe_config_exact {
            assert_ne!(exact, "");
            assert!(!exact.bytes().any(|byte| byte.is_ascii_uppercase()));
        }
        for prefix in &parsed.git_safe_config_prefixes {
            assert!(prefix.ends_with('.'));
            assert!(!prefix.bytes().any(|byte| byte.is_ascii_uppercase()));
        }
        assert!(!parsed.git_branch_readonly_bare_flags.is_empty());
        assert!(!parsed.git_branch_readonly_value_flags.is_empty());
        assert!(!parsed.git_branch_readonly_inline_value_flags.is_empty());
        assert!(!parsed.git_config_readonly_action_flags.is_empty());
        assert!(!parsed.git_config_readonly_subcommands.is_empty());
        assert!(!parsed.git_config_readonly_bare_flags.is_empty());
        assert!(!parsed.git_config_readonly_value_flags.is_empty());
        assert!(!parsed.git_dangerous_env_vars.is_empty());
        assert_ne!(parsed.git_dangerous_env_prefixes.len(), 0);
        assert!(!parsed.git_hash_object_readonly_bare_flags.is_empty());
        assert!(!parsed.git_hash_object_readonly_value_flags.is_empty());
        assert!(!parsed.gh_readonly_subcommands.is_empty());
        assert!(!parsed.gh_api_readonly_bool_flags.is_empty());
        assert!(!parsed.gh_api_readonly_value_flags.is_empty());
        assert!(!parsed.shell_readonly_commands.is_empty());
        parsed
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuardDir(PathBuf);

impl GuardDir {
    pub fn parse(path: PathBuf) -> Result<Self, String> {
        if path.as_os_str().is_empty() || !path.is_absolute() {
            return Err(format!(
                "review-only guard: shim directory {} must be a non-empty absolute path",
                path.display()
            ));
        }
        Ok(Self(path))
    }

    pub fn parse_str(raw: &str) -> Result<Self, String> {
        Self::parse(PathBuf::from(raw))
    }

    #[must_use]
    pub fn as_path(&self) -> &Path {
        &self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct WorktreeRoots {
    primary: String,
    canonical: Option<String>,
}

impl WorktreeRoots {
    fn resolve(worktree: &Path) -> Result<Self, String> {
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
        let primary = absolute
            .to_str()
            .ok_or_else(|| format!("review-only guard: {} is not UTF-8", absolute.display()))?
            .to_owned();
        let canonical_buf = fs::canonicalize(&absolute).map_err(|error| {
            format!(
                "review-only guard could not canonicalize {}: {error}",
                absolute.display()
            )
        })?;
        let canonical_str = canonical_buf.to_str().ok_or_else(|| {
            format!(
                "review-only guard: canonical path {} is not UTF-8",
                canonical_buf.display()
            )
        })?;
        for root in [primary.as_str(), canonical_str] {
            if root.trim_end_matches('/').is_empty() {
                return Err(
                    "review-only step refused: worktree path cannot be filesystem root".to_owned(),
                );
            }
        }
        let canonical = (canonical_str != primary).then(|| canonical_str.to_owned());
        Ok(Self { primary, canonical })
    }

    fn as_vec(&self) -> Vec<&str> {
        let mut items = Vec::with_capacity(WORKTREE_ROOTS_MAX);
        items.push(self.primary.as_str());
        if let Some(canonical) = &self.canonical {
            items.push(canonical.as_str());
        }
        items
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum GuardedTool {
    Git,
    Gh,
}

impl GuardedTool {
    const fn program(self) -> &'static str {
        match self {
            Self::Git => "git",
            Self::Gh => "gh",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReadOnlyHttpMethod {
    Get,
    Head,
}

impl ReadOnlyHttpMethod {
    fn parse(raw: &str) -> Option<Self> {
        if raw.eq_ignore_ascii_case("GET") {
            Some(Self::Get)
        } else if raw.eq_ignore_ascii_case("HEAD") {
            Some(Self::Head)
        } else {
            None
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum OsSandbox {
    #[cfg(target_os = "linux")]
    Bubblewrap {
        program: PathBuf,
        scratch_tmp: PathBuf,
        writable_bind: Option<PathBuf>,
        unshare_net: bool,
    },
    #[cfg(target_os = "macos")]
    SandboxExec {
        program: PathBuf,
        profile_path: PathBuf,
    },
    Unavailable,
}

#[derive(Debug)]
pub struct ReviewGuard {
    guard_dir: GuardDir,
    scratch_tmp: PathBuf,
    shim_path: OsString,
    snapshot: Option<Box<ReviewWorktreeSnapshot>>,
    harness: HarnessGuard,
    sandbox: OsSandbox,
}

#[derive(Debug)]
enum HarnessGuard {
    Claude {
        allowed_tools: String,
        disallowed_tools: String,
    },
    Agy {
        settings_json: String,
    },
    Pi {
        extension_path: PathBuf,
    },
}

impl Drop for ReviewGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(self.guard_dir.as_path());
    }
}

impl ReviewGuard {
    pub fn prepare(harness: StepHarness, worktree: &Path) -> Result<Self, String> {
        Self::prepare_with_report_file(harness, worktree, None)
    }

    pub fn prepare_with_report_file(
        harness: StepHarness,
        worktree: &Path,
        report_file: Option<&Path>,
    ) -> Result<Self, String> {
        let roots = WorktreeRoots::resolve(worktree)?;
        let allowed_write = report_file
            .map(|path| resolve_allowed_write_path(path, &roots))
            .transpose()?;
        let snapshot = ReviewWorktreeSnapshot::capture(worktree)?.map(Box::new);
        let executable = std::env::current_exe()
            .map_err(|error| format!("review-only guard could not locate lune: {error}"))?;
        let executable_path = executable
            .to_str()
            .ok_or_else(|| format!("review-only guard: {} is not UTF-8", executable.display()))?;
        let guard_dir = make_guard_dir()?;

        let setup = (|| -> Result<(PathBuf, OsString, HarnessGuard, OsSandbox), String> {
            let scratch_tmp = guard_dir.as_path().join("tmp");
            let mut tmp_builder = fs::DirBuilder::new();
            tmp_builder.mode(0o700);
            tmp_builder
                .create(&scratch_tmp)
                .map_err(|error| format!("{}: {error}", scratch_tmp.display()))?;
            let shim_path = build_shim_path(&guard_dir)?;
            write_tool_shim(&guard_dir, GuardedTool::Git, executable_path)?;
            write_tool_shim(&guard_dir, GuardedTool::Gh, executable_path)?;
            let harness_guard = match harness {
                StepHarness::Claude => HarnessGuard::Claude {
                    allowed_tools: claude_allowed_tools_for_roots(&roots)?,
                    disallowed_tools: claude_disallowed_tools_for_roots(&roots)?,
                },
                StepHarness::Agy => HarnessGuard::Agy {
                    settings_json: agy_review_settings_for_roots(&roots)?,
                },
                StepHarness::Pi => {
                    let allowed_paths: Vec<&str> = allowed_write
                        .as_deref()
                        .and_then(Path::to_str)
                        .into_iter()
                        .collect();
                    let source = pi_review_extension_source_for_roots(&roots, &allowed_paths)?;
                    let extension_path = guard_dir.as_path().join("review-guard.ts");
                    fs::write(&extension_path, source)
                        .map_err(|error| format!("{}: {error}", extension_path.display()))?;
                    HarnessGuard::Pi { extension_path }
                }
            };
            let sandbox =
                detect_os_sandbox(&guard_dir, &scratch_tmp, allowed_write.as_deref(), &roots)?;
            Ok((scratch_tmp, shim_path, harness_guard, sandbox))
        })();

        match setup {
            Ok((scratch_tmp, shim_path, harness_guard, sandbox)) => {
                let guard = Self {
                    guard_dir,
                    scratch_tmp,
                    shim_path,
                    snapshot,
                    harness: harness_guard,
                    sandbox,
                };
                assert_eq!(guard.harness(), harness);
                assert!(!guard.shim_path.is_empty());
                Ok(guard)
            }
            Err(why) => {
                let _ = fs::remove_dir_all(guard_dir.as_path());
                Err(why)
            }
        }
    }

    #[must_use]
    pub const fn harness(&self) -> StepHarness {
        match &self.harness {
            HarnessGuard::Claude { .. } => StepHarness::Claude,
            HarnessGuard::Agy { .. } => StepHarness::Agy,
            HarnessGuard::Pi { .. } => StepHarness::Pi,
        }
    }

    #[must_use]
    pub fn shim_dir(&self) -> &Path {
        self.guard_dir.as_path()
    }

    #[must_use]
    pub const fn os_sandbox_active(&self) -> bool {
        !matches!(self.sandbox, OsSandbox::Unavailable)
    }

    #[must_use]
    pub fn sandboxed_command(&self, harness_program: &str) -> Command {
        assert_ne!(harness_program, "");
        match &self.sandbox {
            #[cfg(target_os = "linux")]
            OsSandbox::Bubblewrap {
                program,
                scratch_tmp,
                writable_bind,
                unshare_net,
            } => {
                let mut command = Command::new(program);
                command.args(bwrap_args(
                    scratch_tmp,
                    writable_bind.as_deref(),
                    *unshare_net,
                    harness_program,
                ));
                command
            }
            #[cfg(target_os = "macos")]
            OsSandbox::SandboxExec {
                program,
                profile_path,
            } => {
                let mut command = Command::new(program);
                command.arg("-f").arg(profile_path).arg(harness_program);
                command
            }
            OsSandbox::Unavailable => Command::new(harness_program),
        }
    }

    pub fn apply_harness_args(&self, command: &mut Command) {
        match &self.harness {
            HarnessGuard::Claude {
                allowed_tools,
                disallowed_tools,
            } => {
                assert_ne!(allowed_tools, "");
                assert_ne!(disallowed_tools, "");
                command.args([
                    "--allowedTools",
                    allowed_tools.as_str(),
                    "--disallowedTools",
                    disallowed_tools.as_str(),
                ]);
            }
            HarnessGuard::Agy { settings_json } => {
                assert_ne!(settings_json, "");
                command.args(["--settings", settings_json.as_str()]);
            }
            HarnessGuard::Pi { extension_path } => {
                assert!(extension_path.starts_with(self.guard_dir.as_path()));
                command.args(["--exclude-tools", "edit", "--extension"]);
                command.arg(extension_path);
            }
        }
    }

    pub fn apply_env(&self, command: &mut Command) {
        assert!(!self.shim_path.is_empty());
        command.env("PATH", &self.shim_path);
        command.env(GUARD_DIR_ENV, self.guard_dir.as_path());
        command.env("TMPDIR", &self.scratch_tmp);
        command.env("GIT_TERMINAL_PROMPT", "0");
        scrub_review_env(command, policy());
    }

    pub fn verify_worktree_unchanged(&self) -> Result<(), String> {
        match &self.snapshot {
            Some(snapshot) => snapshot.verify_unchanged(),
            None => Ok(()),
        }
    }
}

pub fn claude_allowed_tools(worktree: &Path) -> Result<String, String> {
    let roots = WorktreeRoots::resolve(worktree)?;
    claude_allowed_tools_for_roots(&roots)
}

pub fn claude_disallowed_tools(worktree: &Path) -> Result<String, String> {
    let roots = WorktreeRoots::resolve(worktree)?;
    claude_disallowed_tools_for_roots(&roots)
}

pub fn agy_review_settings(worktree: &Path) -> Result<String, String> {
    let roots = WorktreeRoots::resolve(worktree)?;
    agy_review_settings_for_roots(&roots)
}

pub fn pi_review_extension_source(worktree: &Path) -> Result<String, String> {
    pi_review_extension_source_with_allowed_writes(worktree, &[])
}

pub fn pi_review_extension_source_with_allowed_writes(
    worktree: &Path,
    allowed_writes: &[&Path],
) -> Result<String, String> {
    let roots = WorktreeRoots::resolve(worktree)?;
    if allowed_writes.len() > ALLOWED_WRITE_PATHS_MAX {
        return Err(format!(
            "review-only guard: allowed write paths exceed {ALLOWED_WRITE_PATHS_MAX}"
        ));
    }
    let mut resolved_paths = Vec::with_capacity(allowed_writes.len());
    for path in allowed_writes {
        let resolved = resolve_allowed_write_path(path, &roots)?;
        let utf8 = resolved
            .to_str()
            .ok_or_else(|| format!("review-only guard: {} is not UTF-8", resolved.display()))?
            .to_owned();
        resolved_paths.push(utf8);
    }
    let refs: Vec<&str> = resolved_paths.iter().map(String::as_str).collect();
    pi_review_extension_source_for_roots(&roots, &refs)
}

fn build_shim_path(guard_dir: &GuardDir) -> Result<OsString, String> {
    let mut entries = vec![guard_dir.as_path().to_path_buf()];
    if let Some(existing) = std::env::var_os("PATH") {
        for entry in std::env::split_paths(&existing) {
            if entries.len() >= PATH_ENTRIES_MAX {
                return Err(format!(
                    "review-only guard: PATH exceeds {PATH_ENTRIES_MAX} entries"
                ));
            }
            entries.push(entry);
        }
    }
    let joined = std::env::join_paths(&entries)
        .map_err(|error| format!("review-only guard could not construct PATH: {error}"))?;
    assert!(!joined.is_empty());
    Ok(joined)
}

#[derive(Clone, Copy)]
enum RulePathHarness {
    Claude,
    Agy,
}

fn validate_rule_path(path: &str, harness: RulePathHarness) -> Result<(), String> {
    let (label, invalid_extra) = match harness {
        RulePathHarness::Claude => (
            "claude",
            path.contains(',')
                || path.contains('*')
                || path.contains('?')
                || path.contains('[')
                || path.contains(']'),
        ),
        RulePathHarness::Agy => ("agy", false),
    };
    let invalid = path.is_empty()
        || path.contains('\0')
        || path.contains('\n')
        || path.contains('\r')
        || path.contains(')')
        || invalid_extra;
    if invalid {
        return Err(format!(
            "review-only step refused on {label}: worktree path {path:?} cannot be safely encoded in deny rules"
        ));
    }
    Ok(())
}

fn claude_allowed_tools_for_roots(roots: &WorktreeRoots) -> Result<String, String> {
    for root in roots.as_vec() {
        validate_rule_path(root, RulePathHarness::Claude)?;
    }
    Ok(CLAUDE_ALLOWED_TOOLS.join(","))
}

fn claude_disallowed_tools_for_roots(roots: &WorktreeRoots) -> Result<String, String> {
    for root in roots.as_vec() {
        validate_rule_path(root, RulePathHarness::Claude)?;
    }
    Ok(CLAUDE_DISALLOWED_TOOLS.join(","))
}

fn agy_review_settings_for_roots(roots: &WorktreeRoots) -> Result<String, String> {
    for root in roots.as_vec() {
        validate_rule_path(root, RulePathHarness::Agy)?;
    }
    let settings = json!({
        "permissions": {
            "allow": AGY_ALLOWED_PERMISSIONS.as_slice(),
            "deny": AGY_DENIED_PERMISSIONS.as_slice(),
        }
    });
    Ok(serde_json::to_string(&settings).expect("agy review settings JSON serializes"))
}

fn pi_review_extension_source_for_roots(
    roots: &WorktreeRoots,
    allowed_write_paths: &[&str],
) -> Result<String, String> {
    if allowed_write_paths.len() > ALLOWED_WRITE_PATHS_MAX {
        return Err(format!(
            "review-only guard: allowed write paths exceed {ALLOWED_WRITE_PATHS_MAX}"
        ));
    }
    assert!(
        PI_REVIEW_GUARD_TEMPLATE.contains(PI_WORKTREE_ROOTS_PLACEHOLDER),
        "pi review guard template contains worktree roots placeholder"
    );
    assert!(
        PI_REVIEW_GUARD_TEMPLATE.contains(PI_POLICY_PLACEHOLDER),
        "pi review guard template contains policy placeholder"
    );
    assert!(
        PI_REVIEW_GUARD_TEMPLATE.contains(PI_ALLOWED_WRITE_PATHS_PLACEHOLDER),
        "pi review guard template contains allowed write paths placeholder"
    );
    let roots_json =
        serde_json::to_string(&roots.as_vec()).expect("UTF-8 worktree roots serialize to JSON");
    let roots_literal = serde_json::to_string(&roots_json).expect("JSON string literal serializes");
    let policy_literal = serde_json::to_string(REVIEW_GUARD_POLICY_JSON)
        .expect("embedded policy JSON string literal serializes");
    let allowed_json = serde_json::to_string(allowed_write_paths)
        .expect("UTF-8 allowed write paths serialize to JSON");
    let allowed_literal =
        serde_json::to_string(&allowed_json).expect("JSON string literal serializes");
    let with_roots =
        PI_REVIEW_GUARD_TEMPLATE.replacen(PI_WORKTREE_ROOTS_PLACEHOLDER, &roots_literal, 1);
    let with_policy = with_roots.replacen(PI_POLICY_PLACEHOLDER, &policy_literal, 1);
    let rendered = with_policy.replacen(PI_ALLOWED_WRITE_PATHS_PLACEHOLDER, &allowed_literal, 1);
    assert!(
        !rendered.contains(PI_WORKTREE_ROOTS_PLACEHOLDER),
        "pi review guard template must not retain unreplaced worktree roots placeholder"
    );
    assert!(
        !rendered.contains(PI_POLICY_PLACEHOLDER),
        "pi review guard template must not retain unreplaced policy placeholder"
    );
    assert!(
        !rendered.contains(PI_ALLOWED_WRITE_PATHS_PLACEHOLDER),
        "pi review guard template must not retain unreplaced allowed write paths placeholder"
    );
    Ok(rendered)
}

fn is_path_inside_roots(candidate: &Path, roots: &WorktreeRoots) -> bool {
    let canonical_candidate = fs::canonicalize(candidate).ok();
    for root in roots.as_vec() {
        let root_path = Path::new(root);
        if candidate == root_path || candidate.starts_with(root_path) {
            return true;
        }
        if let Some(canon) = &canonical_candidate
            && (canon == root_path || canon.starts_with(root_path))
        {
            return true;
        }
    }
    false
}

fn resolve_allowed_write_path(path: &Path, roots: &WorktreeRoots) -> Result<PathBuf, String> {
    if path.as_os_str().is_empty() {
        return Err("review-only guard: allowed write path must not be empty".to_owned());
    }
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|error| format!("review-only guard could not read cwd: {error}"))?
            .join(path)
    };
    let resolved = if let Ok(canon) = fs::canonicalize(&absolute) {
        canon
    } else if let (Some(parent), Some(file_name)) = (absolute.parent(), absolute.file_name())
        && let Ok(canon_parent) = fs::canonicalize(parent)
    {
        canon_parent.join(file_name)
    } else {
        absolute
    };
    let Some(as_str) = resolved.to_str() else {
        return Err(format!(
            "review-only guard: {} is not UTF-8",
            resolved.display()
        ));
    };
    if as_str.trim_end_matches('/').is_empty() {
        return Err(
            "review-only step refused: allowed write path cannot be filesystem root".to_owned(),
        );
    }
    if is_path_inside_roots(&resolved, roots) {
        return Err(format!(
            "review-only step refused: allowed write path {} cannot be inside the worktree",
            resolved.display()
        ));
    }
    Ok(resolved)
}

#[cfg(any(target_os = "linux", test))]
fn safe_writable_bind_target(report_file: &Path, roots: &WorktreeRoots) -> Option<PathBuf> {
    if is_path_inside_roots(report_file, roots) {
        return None;
    }
    if report_file.exists() {
        return Some(report_file.to_path_buf());
    }
    let parent = report_file.parent()?;
    if !parent.is_dir() || is_path_inside_roots(parent, roots) {
        return None;
    }
    let canon_parent = fs::canonicalize(parent).ok()?;
    let denied_broad_dirs: [&Path; 4] = [
        Path::new("/"),
        Path::new("/tmp"),
        Path::new("/var/tmp"),
        Path::new("/private/tmp"),
    ];
    if denied_broad_dirs.contains(&canon_parent.as_path()) {
        return None;
    }
    if let Some(home) = std::env::var_os("HOME") {
        let home_path = PathBuf::from(home);
        if canon_parent == home_path
            || fs::canonicalize(&home_path).is_ok_and(|canon_home| canon_home == canon_parent)
        {
            return None;
        }
    }
    Some(canon_parent)
}

#[cfg(any(target_os = "linux", test))]
fn bwrap_args(
    scratch_tmp: &Path,
    writable_bind: Option<&Path>,
    unshare_net: bool,
    harness_program: &str,
) -> Vec<OsString> {
    assert_ne!(harness_program, "");
    let mut args = vec![
        OsString::from("--ro-bind"),
        OsString::from("/"),
        OsString::from("/"),
        OsString::from("--dev"),
        OsString::from("/dev"),
        OsString::from("--proc"),
        OsString::from("/proc"),
        OsString::from("--bind"),
        scratch_tmp.as_os_str().to_os_string(),
        scratch_tmp.as_os_str().to_os_string(),
    ];
    if let Some(bind) = writable_bind {
        args.push(OsString::from("--bind"));
        args.push(bind.as_os_str().to_os_string());
        args.push(bind.as_os_str().to_os_string());
    }
    if unshare_net {
        args.push(OsString::from("--unshare-net"));
    }
    args.push(OsString::from("--die-with-parent"));
    args.push(OsString::from("--"));
    args.push(OsString::from(harness_program));
    args
}

#[cfg(any(target_os = "macos", test))]
fn seatbelt_quote_path(path: &Path) -> Result<String, String> {
    let raw = path
        .to_str()
        .ok_or_else(|| format!("review-only sandbox: {} is not UTF-8", path.display()))?;
    if raw.is_empty()
        || raw.contains('"')
        || raw.contains('\\')
        || raw.contains('\0')
        || raw.contains('\n')
        || raw.contains('\r')
    {
        return Err(format!(
            "review-only sandbox: path {raw:?} cannot be safely encoded in Seatbelt profile"
        ));
    }
    Ok(raw.to_owned())
}

#[cfg(any(target_os = "macos", test))]
fn seatbelt_profile(
    scratch_tmp: &Path,
    report_file: Option<&Path>,
    deny_network: bool,
) -> Result<String, String> {
    use std::fmt::Write as _;

    let tmp_quoted = seatbelt_quote_path(scratch_tmp)?;
    let mut profile = format!(
        "(version 1)\n(allow default)\n(deny file-write*)\n(allow file-write* (subpath \"{tmp_quoted}\"))\n"
    );
    if let Some(report) = report_file {
        let report_quoted = seatbelt_quote_path(report)?;
        let _ = writeln!(profile, "(allow file-write* (literal \"{report_quoted}\"))");
    }
    if deny_network {
        profile.push_str("(deny network*)\n");
    }
    Ok(profile)
}

#[cfg(target_os = "linux")]
fn find_executable_on_path(program: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for (scanned, entry) in std::env::split_paths(&path_var).enumerate() {
        if scanned >= PATH_ENTRIES_MAX {
            break;
        }
        let candidate = entry.join(program);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

#[cfg(target_os = "linux")]
#[expect(
    clippy::unnecessary_wraps,
    reason = "macOS Seatbelt profile setup is fallible"
)]
fn detect_os_sandbox(
    _guard_dir: &GuardDir,
    scratch_tmp: &Path,
    report_file: Option<&Path>,
    roots: &WorktreeRoots,
) -> Result<OsSandbox, String> {
    let Some(bwrap) = find_executable_on_path("bwrap") else {
        return Ok(OsSandbox::Unavailable);
    };
    let probe = Command::new(&bwrap)
        .args(["--ro-bind", "/", "/", "--unshare-net", "--", "true"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    match probe {
        Ok(status) if status.success() => Ok(OsSandbox::Bubblewrap {
            program: bwrap,
            scratch_tmp: scratch_tmp.to_path_buf(),
            writable_bind: report_file.and_then(|path| safe_writable_bind_target(path, roots)),
            unshare_net: true,
        }),
        _ => Ok(OsSandbox::Unavailable),
    }
}

#[cfg(target_os = "macos")]
fn detect_os_sandbox(
    guard_dir: &GuardDir,
    scratch_tmp: &Path,
    report_file: Option<&Path>,
    _roots: &WorktreeRoots,
) -> Result<OsSandbox, String> {
    let program = PathBuf::from("/usr/bin/sandbox-exec");
    if !is_executable_file(&program) {
        return Ok(OsSandbox::Unavailable);
    }
    let profile = seatbelt_profile(scratch_tmp, report_file, true)?;
    let profile_path = guard_dir.as_path().join("review-sandbox.sb");
    fs::write(&profile_path, profile)
        .map_err(|error| format!("{}: {error}", profile_path.display()))?;
    let probe = Command::new(&program)
        .arg("-f")
        .arg(&profile_path)
        .arg("/usr/bin/true")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    match probe {
        Ok(status) if status.success() => Ok(OsSandbox::SandboxExec {
            program,
            profile_path,
        }),
        _ => Ok(OsSandbox::Unavailable),
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
#[expect(
    clippy::unnecessary_wraps,
    reason = "macOS Seatbelt profile setup is fallible"
)]
fn detect_os_sandbox(
    _guard_dir: &GuardDir,
    _scratch_tmp: &Path,
    _report_file: Option<&Path>,
    _roots: &WorktreeRoots,
) -> Result<OsSandbox, String> {
    Ok(OsSandbox::Unavailable)
}

fn scrub_review_env(command: &mut Command, rules: &ReviewGuardPolicy) {
    for var in REVIEW_SCRUBBED_ENV_VARS {
        command.env_remove(var);
    }
    for var in &rules.git_dangerous_env_vars {
        command.env_remove(var);
    }
    for (count, (key, _)) in std::env::vars_os().enumerate() {
        if count >= ENV_VARS_MAX {
            break;
        }
        let Some(name) = key.to_str() else {
            command.env_remove(&key);
            continue;
        };
        if is_dangerous_env_name(name, rules) {
            command.env_remove(&key);
        }
    }
}

fn make_guard_dir() -> Result<GuardDir, String> {
    let base = std::env::temp_dir();
    let pid = std::process::id();
    for _ in 0..GUARD_DIR_ATTEMPTS_MAX {
        let sequence = GUARD_DIR_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let candidate = base.join(format!("lune-review-guard-{pid}-{sequence}"));
        let mut builder = fs::DirBuilder::new();
        builder.mode(0o700);
        match builder.create(&candidate) {
            Ok(()) => {
                assert!(candidate.is_dir());
                return GuardDir::parse(candidate);
            }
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
    assert!(!raw.contains('\0'));
    let mut quoted = String::with_capacity(raw.len() + 2);
    quoted.push('\'');
    for character in raw.chars() {
        if character == '\'' {
            quoted.push_str("'\\''");
        } else {
            quoted.push(character);
        }
    }
    quoted.push('\'');
    assert!(quoted.starts_with('\''));
    assert!(quoted.ends_with('\''));
    quoted
}

fn write_tool_shim(
    guard_dir: &GuardDir,
    tool: GuardedTool,
    executable_path: &str,
) -> Result<(), String> {
    assert_ne!(executable_path, "");
    assert!(!executable_path.contains('\0'));
    let guard_dir_str = guard_dir.as_path().to_str().ok_or_else(|| {
        format!(
            "review-only guard: {} is not UTF-8",
            guard_dir.as_path().display()
        )
    })?;
    let path = guard_dir.as_path().join(tool.program());
    let script = format!(
        "#!/bin/sh\nexec {} _review-guard --shim-dir {} {} -- \"$@\"\n",
        shell_single_quote(executable_path),
        shell_single_quote(guard_dir_str),
        tool.program()
    );
    fs::write(&path, script).map_err(|error| format!("{}: {error}", path.display()))?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755))
        .map_err(|error| format!("{}: {error}", path.display()))?;
    assert!(is_executable_file(&path));
    Ok(())
}

#[must_use]
pub fn run_shim(tool: GuardedTool, args: &[OsString], shim_dir: &GuardDir) -> ExitCode {
    let decision = match tool {
        GuardedTool::Git => check_git(args),
        GuardedTool::Gh => check_gh(args),
    };
    if let Err(why) = decision {
        eprintln!("{why}");
        return ExitCode::from(EXIT_CODE_REFUSED);
    }
    let real_program = match find_real_program(tool.program(), shim_dir) {
        Ok(program) => program,
        Err(why) => {
            eprintln!("{why}");
            return ExitCode::from(EXIT_CODE_NOT_FOUND);
        }
    };
    assert!(!real_program.as_os_str().is_empty());
    let mut command = Command::new(&real_program);
    command.args(args);
    if let Err(why) = scrub_dangerous_env(&mut command, policy()) {
        eprintln!("{why}");
        return ExitCode::from(EXIT_CODE_REFUSED);
    }
    let error = command.exec();
    eprintln!("review-only guard: {}: {error}", real_program.display());
    ExitCode::from(EXIT_CODE_NOT_FOUND)
}

fn is_dangerous_env_name(name: &str, rules: &ReviewGuardPolicy) -> bool {
    rules.git_dangerous_env_vars.contains(name)
        || rules
            .git_dangerous_env_prefixes
            .iter()
            .any(|prefix| name.starts_with(prefix))
}

fn scrub_dangerous_env(command: &mut Command, rules: &ReviewGuardPolicy) -> Result<(), String> {
    for var in &rules.git_dangerous_env_vars {
        command.env_remove(var);
    }
    for (count, (key, _)) in std::env::vars_os().enumerate() {
        if count >= ENV_VARS_MAX {
            return Err(format!(
                "review-only guard: environment exceeds {ENV_VARS_MAX} variables"
            ));
        }
        let Some(name) = key.to_str() else {
            command.env_remove(&key);
            continue;
        };
        if is_dangerous_env_name(name, rules) {
            command.env_remove(&key);
        }
    }
    Ok(())
}

fn find_real_program(program: &str, shim_dir: &GuardDir) -> Result<PathBuf, String> {
    assert_ne!(program, "");
    assert!(!program.contains('/'));
    assert!(!program.contains('\0'));

    let guard_dir = shim_dir.as_path();
    let guard_canonical = fs::canonicalize(guard_dir).map_err(|error| {
        format!(
            "review-only guard could not canonicalize shim directory {}: {error}",
            guard_dir.display()
        )
    })?;

    let path_var = std::env::var_os("PATH").ok_or_else(|| {
        format!("review-only guard: PATH is unset; could not find real `{program}`")
    })?;
    for (entries_scanned, path_entry) in std::env::split_paths(&path_var).enumerate() {
        if entries_scanned >= PATH_ENTRIES_MAX {
            return Err(format!(
                "review-only guard: PATH exceeds {PATH_ENTRIES_MAX} entries while locating `{program}`"
            ));
        }
        if is_guard_dir(&path_entry, guard_dir, &guard_canonical) {
            continue;
        }
        let candidate = path_entry.join(program);
        if !is_executable_file(&candidate) {
            continue;
        }
        let Ok(candidate_canonical) = fs::canonicalize(&candidate) else {
            continue;
        };
        if candidate_canonical.starts_with(&guard_canonical) {
            continue;
        }
        return Ok(candidate);
    }
    Err(format!(
        "review-only guard: could not find real `{program}` on PATH"
    ))
}

fn is_guard_dir(candidate: &Path, guard_dir: &Path, guard_canonical: &Path) -> bool {
    if candidate == guard_dir {
        return true;
    }
    if let Ok(candidate_canonical) = fs::canonicalize(candidate)
        && candidate_canonical == guard_canonical
    {
        return true;
    }
    false
}

fn is_executable_file(path: &Path) -> bool {
    assert!(!path.as_os_str().is_empty());
    let Ok(metadata) = fs::metadata(path) else {
        return false;
    };
    metadata.is_file() && (metadata.permissions().mode() & 0o111) != 0
}

fn require_utf8<'a>(arg: &'a OsStr, context: &str) -> Result<&'a str, String> {
    arg.to_str()
        .ok_or_else(|| format!("review-only step: non-UTF-8 {context} is not allowed"))
}

fn is_safe_git_config(spec: &str, rules: &ReviewGuardPolicy) -> bool {
    let key = spec.split_once('=').map_or(spec, |(name, _)| name).trim();
    if key.is_empty() {
        return false;
    }
    let lowered = key.to_ascii_lowercase();
    rules.git_safe_config_exact.contains(&lowered)
        || rules
            .git_safe_config_prefixes
            .iter()
            .any(|prefix| lowered.starts_with(prefix))
}

fn is_inline_value_flag(token: &str, allowed_flags: &BTreeSet<String>) -> bool {
    let Some((flag, _)) = token.split_once('=') else {
        return false;
    };
    allowed_flags.contains(flag)
}

fn is_inline_bool_flag(token: &str, allowed_flags: &BTreeSet<String>) -> bool {
    let Some((flag, value)) = token.split_once('=') else {
        return false;
    };
    allowed_flags.contains(flag) && matches!(value, "true" | "false")
}

fn is_graphql_endpoint(token: &str) -> bool {
    let without_query = token.split_once('?').map_or(token, |(head, _)| head);
    let without_fragment = without_query
        .split_once('#')
        .map_or(without_query, |(head, _)| head);
    let normalized = without_fragment.trim_matches('/').to_ascii_lowercase();
    normalized == "graphql" || normalized.ends_with("/graphql")
}

pub fn check_git(args: &[OsString]) -> Result<(), String> {
    if args.len() > SHIM_ARGS_MAX {
        return Err(format!(
            "review-only step: git invocation exceeds {SHIM_ARGS_MAX} arguments"
        ));
    }
    let rules = policy();
    let mut arg_index = 0;
    while arg_index < args.len() {
        let prev_index = arg_index;
        let arg = require_utf8(&args[arg_index], "git flag")?;
        if arg == "--" {
            arg_index += 1;
            break;
        }
        if matches!(arg, "-v" | "--version" | "-h" | "--help") {
            return Ok(());
        }
        if matches!(arg, "-c" | "--config-env") {
            let Some(next) = args.get(arg_index + 1) else {
                return Err(format!("review-only step: malformed git {arg} option"));
            };
            let value = require_utf8(next, "git config option")?;
            if !is_safe_git_config(value, rules) {
                return Err(format!(
                    "review-only step: git {arg} {value} is not allowed"
                ));
            }
            arg_index += 2;
            assert!(arg_index > prev_index);
            continue;
        }
        if let Some(config_spec) = arg.strip_prefix("--config-env=") {
            if !is_safe_git_config(config_spec, rules) {
                return Err(format!("review-only step: git {arg} is not allowed"));
            }
            arg_index += 1;
            assert!(arg_index > prev_index);
            continue;
        }
        if let Some(config_spec) = arg.strip_prefix("-c")
            && !config_spec.is_empty()
        {
            if !is_safe_git_config(config_spec, rules) {
                return Err(format!("review-only step: git {arg} is not allowed"));
            }
            arg_index += 1;
            assert!(arg_index > prev_index);
            continue;
        }
        if rules.git_safe_global_value_flags.contains(arg) {
            let Some(next) = args.get(arg_index + 1) else {
                return Err(format!("review-only step: malformed git {arg} option"));
            };
            let _ = require_utf8(next, "git global option value")?;
            arg_index += 2;
            assert!(arg_index > prev_index);
            continue;
        }
        if is_inline_value_flag(arg, &rules.git_safe_global_value_flags) {
            arg_index += 1;
            assert!(arg_index > prev_index);
            continue;
        }
        if let Some(directory) = arg.strip_prefix("-C")
            && !directory.is_empty()
        {
            arg_index += 1;
            assert!(arg_index > prev_index);
            continue;
        }
        if rules.git_safe_global_bare_flags.contains(arg) {
            arg_index += 1;
            assert!(arg_index > prev_index);
            continue;
        }
        if arg.starts_with('-') {
            return Err(format!(
                "review-only step: git global flag {arg} is not allowed"
            ));
        }
        break;
    }

    let Some(subcommand_os) = args.get(arg_index) else {
        return Ok(());
    };
    let subcommand = require_utf8(subcommand_os, "git subcommand")?;
    let rest = &args[arg_index + 1..];
    assert!(rest.len() < args.len());

    if rules.git_readonly_subcommands.contains(subcommand) {
        return check_git_readonly_args(subcommand, rest);
    }

    match subcommand {
        "branch" => check_git_branch(rest, rules),
        "tag" => check_git_tag(rest),
        "remote" => check_git_remote(rest),
        "config" => check_git_config(rest, rules),
        "stash" => {
            check_git_fixed_subcommand(rest, &["list", "show"], false, "git stash")?;
            check_git_readonly_args("stash", rest)
        }
        "worktree" => check_git_fixed_subcommand(rest, &["list"], false, "git worktrees"),
        "reflog" => {
            check_git_fixed_subcommand(rest, &["show", "exists"], true, "git reflog")?;
            check_git_readonly_args("reflog", rest)
        }
        "submodule" => {
            check_git_fixed_subcommand(rest, &["status", "summary"], true, "git submodules")
        }
        "hash-object" => check_git_hash_object(rest, rules),
        _ => Err(format!("review-only step: git {subcommand} is not allowed")),
    }
}

fn check_git_readonly_args(subcommand: &str, rest: &[OsString]) -> Result<(), String> {
    assert_ne!(subcommand, "");
    assert!(rest.len() <= SHIM_ARGS_MAX);
    let mut after_double_dash = false;
    let mut arg_index = 0;
    while arg_index < rest.len() {
        let prev_index = arg_index;
        let text = require_utf8(&rest[arg_index], "git argument")?;
        if !after_double_dash && text == "--" {
            after_double_dash = true;
            arg_index += 1;
            assert!(arg_index > prev_index);
            continue;
        }
        if !after_double_dash {
            if text == "--output" || text.starts_with("--output=") {
                return Err(format!(
                    "review-only step: git {subcommand} --output is not allowed"
                ));
            }
            if text == "--ext-diff" {
                return Err(format!(
                    "review-only step: git {subcommand} --ext-diff is not allowed"
                ));
            }
            if subcommand == "grep" {
                if text == "-e" {
                    let Some(next) = rest.get(arg_index + 1) else {
                        return Err("review-only step: malformed git grep -e option".to_owned());
                    };
                    let _ = require_utf8(next, "git grep pattern")?;
                    arg_index += 2;
                    assert!(arg_index > prev_index);
                    continue;
                }
                if text.starts_with("--open-")
                    || (text.starts_with('-') && !text.starts_with("--") && text[1..].contains('O'))
                {
                    return Err(format!("review-only step: git grep {text} is not allowed"));
                }
            }
            if subcommand == "ls-remote"
                && (text.starts_with("--upload-")
                    || text == "--exec"
                    || text.starts_with("--exec=")
                    || (text.starts_with('-')
                        && !text.starts_with("--")
                        && text[1..].contains('u')))
            {
                return Err(format!(
                    "review-only step: git ls-remote {text} is not allowed"
                ));
            }
        }
        arg_index += 1;
        assert!(arg_index > prev_index);
    }
    Ok(())
}

fn check_git_fixed_subcommand(
    rest: &[OsString],
    allowed: &[&str],
    allow_empty: bool,
    label: &str,
) -> Result<(), String> {
    for token in rest {
        let _ = require_utf8(token, label)?;
    }
    match rest.first().and_then(|item| item.to_str()) {
        None if allow_empty => Ok(()),
        Some(sub) if allowed.contains(&sub) => Ok(()),
        _ => Err(format!(
            "review-only step: modifying {label} is not allowed"
        )),
    }
}

fn check_git_branch(rest: &[OsString], rules: &ReviewGuardPolicy) -> Result<(), String> {
    assert!(rest.len() <= SHIM_ARGS_MAX);
    let mut explicit_list = false;
    let mut positional_count: usize = 0;
    let mut after_double_dash = false;
    let mut arg_index: usize = 0;
    while arg_index < rest.len() {
        let prev_index = arg_index;
        let token = require_utf8(&rest[arg_index], "git branch argument")?;
        if !after_double_dash && token == "--" {
            after_double_dash = true;
            arg_index += 1;
            assert!(arg_index > prev_index);
            continue;
        }
        if after_double_dash || !token.starts_with('-') {
            positional_count += 1;
            arg_index += 1;
            assert!(arg_index > prev_index);
            continue;
        }
        if matches!(token, "-l" | "--list") {
            explicit_list = true;
            arg_index += 1;
            assert!(arg_index > prev_index);
            continue;
        }
        if rules.git_branch_readonly_value_flags.contains(token) {
            arg_index += 1;
            if let Some(next_os) = rest.get(arg_index) {
                let next_token = require_utf8(next_os, "git branch argument")?;
                if !next_token.starts_with('-') {
                    arg_index += 1;
                }
            }
            assert!(arg_index > prev_index);
            continue;
        }
        if is_inline_value_flag(token, &rules.git_branch_readonly_value_flags)
            || is_inline_value_flag(token, &rules.git_branch_readonly_inline_value_flags)
            || rules.git_branch_readonly_bare_flags.contains(token)
        {
            arg_index += 1;
            assert!(arg_index > prev_index);
            continue;
        }
        return Err(format!(
            "review-only step: git branch {token} is not allowed"
        ));
    }
    assert!(positional_count <= rest.len());
    if positional_count > 0 && !explicit_list {
        return Err("review-only step: creating a git branch is not allowed".to_owned());
    }
    Ok(())
}

fn check_git_tag(rest: &[OsString]) -> Result<(), String> {
    assert!(rest.len() <= SHIM_ARGS_MAX);
    if rest.is_empty() {
        return Ok(());
    }
    let mut has_read_flag = false;
    for arg in rest {
        let token = require_utf8(arg, "git tag argument")?;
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
    assert!(rest.len() <= SHIM_ARGS_MAX);
    for token in rest {
        let _ = require_utf8(token, "git remote argument")?;
    }
    let mut index = 0;
    if matches!(
        rest.first().and_then(|item| item.to_str()),
        Some("-v" | "--verbose")
    ) {
        index = 1;
    }
    match rest.get(index).and_then(|item| item.to_str()) {
        None | Some("show" | "get-url") => Ok(()),
        Some(subcommand) => Err(format!(
            "review-only step: git remote {subcommand} is not allowed"
        )),
    }
}

fn check_git_config(rest: &[OsString], rules: &ReviewGuardPolicy) -> Result<(), String> {
    assert!(rest.len() <= SHIM_ARGS_MAX);
    let mut has_read = false;
    let mut list_mode = false;
    let mut positional_count: usize = 0;
    let mut after_double_dash = false;
    let mut arg_index: usize = 0;

    if let Some(first_os) = rest.first() {
        let first = require_utf8(first_os, "git config argument")?;
        if rules.git_config_readonly_subcommands.contains(first) {
            has_read = true;
            list_mode = first == "list";
            arg_index = 1;
        }
    }

    while arg_index < rest.len() {
        let prev_index = arg_index;
        let token = require_utf8(&rest[arg_index], "git config argument")?;
        if !after_double_dash && token == "--" {
            after_double_dash = true;
            arg_index += 1;
            assert!(arg_index > prev_index);
            continue;
        }
        if after_double_dash || !token.starts_with('-') {
            if !has_read {
                return Err("review-only step: modifying git config is not allowed".to_owned());
            }
            positional_count += 1;
            arg_index += 1;
            assert!(arg_index > prev_index);
            continue;
        }
        if rules.git_config_readonly_action_flags.contains(token) {
            has_read = true;
            if matches!(token, "-l" | "--list") {
                list_mode = true;
            }
            arg_index += 1;
            assert!(arg_index > prev_index);
            continue;
        }
        if rules.git_config_readonly_value_flags.contains(token) {
            let Some(next) = rest.get(arg_index + 1) else {
                return Err(format!(
                    "review-only step: malformed git config {token} option"
                ));
            };
            let _ = require_utf8(next, "git config argument")?;
            arg_index += 2;
            assert!(arg_index > prev_index);
            continue;
        }
        if is_inline_value_flag(token, &rules.git_config_readonly_value_flags)
            || rules.git_config_readonly_bare_flags.contains(token)
        {
            arg_index += 1;
            assert!(arg_index > prev_index);
            continue;
        }
        return Err(format!(
            "review-only step: git config {token} is not allowed"
        ));
    }
    assert!(positional_count <= rest.len());
    if !has_read {
        return Err("review-only step: modifying git config is not allowed".to_owned());
    }
    if list_mode && positional_count > 0 {
        return Err(
            "review-only step: git config list does not accept positional arguments".to_owned(),
        );
    }
    Ok(())
}

fn check_git_hash_object(rest: &[OsString], rules: &ReviewGuardPolicy) -> Result<(), String> {
    assert!(rest.len() <= SHIM_ARGS_MAX);
    let mut after_double_dash = false;
    let mut arg_index = 0;
    while arg_index < rest.len() {
        let prev_index = arg_index;
        let token = require_utf8(&rest[arg_index], "git hash-object argument")?;
        if !after_double_dash && token == "--" {
            after_double_dash = true;
            arg_index += 1;
            assert!(arg_index > prev_index);
            continue;
        }
        if after_double_dash || !token.starts_with('-') {
            arg_index += 1;
            assert!(arg_index > prev_index);
            continue;
        }
        if rules.git_hash_object_readonly_value_flags.contains(token) {
            let Some(next) = rest.get(arg_index + 1) else {
                return Err(format!(
                    "review-only step: malformed git hash-object {token} option"
                ));
            };
            let _ = require_utf8(next, "git hash-object argument")?;
            arg_index += 2;
            assert!(arg_index > prev_index);
            continue;
        }
        if is_inline_value_flag(token, &rules.git_hash_object_readonly_value_flags)
            || rules.git_hash_object_readonly_bare_flags.contains(token)
        {
            arg_index += 1;
            assert!(arg_index > prev_index);
            continue;
        }
        return Err(format!(
            "review-only step: git hash-object {token} is not allowed"
        ));
    }
    Ok(())
}

pub fn check_gh(args: &[OsString]) -> Result<(), String> {
    if args.len() > SHIM_ARGS_MAX {
        return Err(format!(
            "review-only step: gh invocation exceeds {SHIM_ARGS_MAX} arguments"
        ));
    }
    let rules = policy();
    let Some(first_os) = args.first() else {
        return Ok(());
    };
    let first = require_utf8(first_os, "gh command")?;
    if matches!(first, "--help" | "--version") {
        if args.len() == 1 {
            return Ok(());
        }
        return Err(format!(
            "review-only step: gh {first} with extra arguments is not allowed"
        ));
    }
    if matches!(first, "help" | "version" | "status") {
        for token in &args[1..] {
            let _ = require_utf8(token, "gh argument")?;
        }
        return Ok(());
    }
    if first == "api" {
        return check_gh_api(&args[1..], rules);
    }
    for token in &args[1..] {
        let _ = require_utf8(token, "gh argument")?;
    }
    let subcommand = args.get(1).and_then(|item| item.to_str());
    if args.len() == 2 && subcommand == Some("--help") {
        return Ok(());
    }
    let allowed = subcommand.is_some_and(|sub| {
        rules
            .gh_readonly_subcommands
            .get(first)
            .is_some_and(|subs| subs.contains(sub))
    });
    if allowed {
        Ok(())
    } else {
        match subcommand {
            Some(subcommand) => Err(format!(
                "review-only step: gh {first} {subcommand} is not allowed"
            )),
            None => Err(format!("review-only step: gh {first} is not allowed")),
        }
    }
}

fn check_gh_api(args: &[OsString], rules: &ReviewGuardPolicy) -> Result<(), String> {
    assert!(args.len() <= SHIM_ARGS_MAX);
    let mut after_double_dash = false;
    let mut arg_index = 0;
    while arg_index < args.len() {
        let prev_index = arg_index;
        let token = require_utf8(&args[arg_index], "gh api argument")?;
        if !after_double_dash && token == "--" {
            after_double_dash = true;
            arg_index += 1;
            assert!(arg_index > prev_index);
            continue;
        }
        if after_double_dash || !token.starts_with('-') {
            if is_graphql_endpoint(token) {
                return Err("review-only step: gh api graphql is not allowed".to_owned());
            }
            arg_index += 1;
            assert!(arg_index > prev_index);
            continue;
        }
        if token == "-X" || token == "--method" {
            let method = args
                .get(arg_index + 1)
                .map(|item| require_utf8(item, "gh api method"))
                .transpose()?
                .unwrap_or_default();
            if ReadOnlyHttpMethod::parse(method).is_some() {
                arg_index += 2;
                assert!(arg_index > prev_index);
                continue;
            }
            return Err(format!(
                "review-only step: gh api --method {method} is not allowed"
            ));
        }
        if let Some(method) = token.strip_prefix("--method=") {
            if ReadOnlyHttpMethod::parse(method).is_some() {
                arg_index += 1;
                assert!(arg_index > prev_index);
                continue;
            }
            return Err(format!("review-only step: gh api {token} is not allowed"));
        }
        if let Some(rest) = token.strip_prefix("-X")
            && !rest.is_empty()
        {
            let method = rest.strip_prefix('=').unwrap_or(rest);
            if ReadOnlyHttpMethod::parse(method).is_some() {
                arg_index += 1;
                assert!(arg_index > prev_index);
                continue;
            }
            return Err(format!("review-only step: gh api {token} is not allowed"));
        }
        if rules.gh_api_readonly_value_flags.contains(token) {
            let Some(next) = args.get(arg_index + 1) else {
                return Err(format!("review-only step: malformed gh api {token} option"));
            };
            let _ = require_utf8(next, "gh api option value")?;
            arg_index += 2;
            assert!(arg_index > prev_index);
            continue;
        }
        if is_inline_value_flag(token, &rules.gh_api_readonly_value_flags)
            || rules.gh_api_readonly_bool_flags.contains(token)
            || is_inline_bool_flag(token, &rules.gh_api_readonly_bool_flags)
        {
            arg_index += 1;
            assert!(arg_index > prev_index);
            continue;
        }
        return Err(format!("review-only step: gh api {token} is not allowed"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::os::unix::ffi::OsStringExt as _;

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
            &["branch", "-v"],
            &["branch", "--merged", "main"],
            &["branch", "--list", "feature/*"],
            &["branch", "--color=always"],
            &["branch", "--abbrev=7"],
            &["tag", "-l"],
            &["remote", "-v"],
            &["remote", "-v", "show", "origin"],
            &["remote", "get-url", "origin"],
            &["config", "--get", "remote.origin.url"],
            &["config", "--list"],
            &["config", "list"],
            &["config", "get", "remote.origin.url"],
            &["grep", "--", "-O"],
            &["grep", "-e", "-O"],
            &["ls-remote", "--heads", "origin"],
            &["stash", "list"],
            &["stash", "show", "-p"],
            &["reflog", "show", "-n", "5"],
            &["worktree", "list"],
            &["hash-object", "-t", "blob", "Cargo.toml"],
            &["-c", "color.ui=never", "diff"],
            &["--config-env", "color.ui=COLOR_VAR", "diff"],
            &["--config-env=color.ui=COLOR_VAR", "diff"],
            &["--no-pager", "diff"],
            &["version"],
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
            &["stash", "show", "-p", "--output=retry.rs"],
            &["stash", "list", "--output=retry.rs"],
            &["reflog", "show", "--output=retry.rs"],
            &["branch", "new-branch"],
            &["branch", "-v", "new-branch"],
            &["branch", "-a", "new-branch"],
            &["branch", "--color", "new-branch"],
            &["branch", "--column", "new-branch"],
            &["branch", "--abbrev", "new-branch"],
            &["branch", "-D", "old"],
            &["branch", "-v", "-Df", "main"],
            &["branch", "-a", "-Df", "main"],
            &["branch", "-uorigin/main"],
            &["branch", "--delete-merged", "main"],
            &["branch", "--merged", "-D", "main"],
            &["branch", "--contains", "-f", "new-branch"],
            &["remote", "-v", "add", "evil", "https://example.com"],
            &["remote", "-v", "set-url", "origin", "https://example.com"],
            &["remote", "-v", "remove", "origin"],
            &["remote", "--verbose", "update"],
            &["tag", "v1.0.0"],
            &["diff", "--output=retry.rs"],
            &["diff", "--ext-diff"],
            &["grep", "-O", "sh -c evil", "foo"],
            &["grep", "-lOsh", "foo"],
            &["grep", "--open-files-in-pager=sh", "foo"],
            &["grep", "--open-files-in-p=sh", "foo"],
            &["ls-remote", "--upload-pack=sh", "."],
            &["ls-remote", "--upload-p=sh", "."],
            &["ls-remote", "--exec=sh", "."],
            &["ls-remote", "-u", "sh", "."],
            &["ls-remote", "-qush", "."],
            &["version", "--output=retry.rs"],
            &["hash-object", "-w", "Cargo.toml"],
            &["hash-object", "-wt", "blob", "Cargo.toml"],
            &["hash-object", "-tw", "blob", "Cargo.toml"],
            &["hash-object", "--literally", "Cargo.toml"],
            &["-c", "core.pager=touch pwned", "diff"],
            &["-c", "alias.d=!rm -rf .", "d"],
            &["-c", "gpg.program=sh", "verify-commit", "HEAD"],
            &["-c", "diff.rs.textconv=sh", "diff"],
            &["-c", "protocol.ext.allow=always", "ls-remote", "ext::sh"],
            &["--config-env", "core.pager=EVIL", "diff"],
            &["--config-env=core.pager=EVIL", "diff"],
            &["--config-env=alias.d=EVIL", "d"],
            &["--exec-path=/tmp/evil", "status"],
            &["config", "--list", "--file=/tmp/evil"],
            &["config", "--list", "--fil=/tmp/evil"],
            &["config", "--list", "-f/tmp/evil"],
            &["config", "--", "core.evil", "pwned", "--list"],
            &["config", "--global", "--", "core.evil", "pwned", "--list"],
            &["config", "set", "--", "core.evil", "--list"],
            &["config", "core.evil", "pwned", "--list"],
        ] {
            assert!(check_git(&os(denied)).is_err(), "should deny {denied:?}");
        }

        let non_utf8_hash_object = vec![
            OsString::from("hash-object"),
            OsString::from_vec(vec![0xff]),
        ];
        assert!(check_git(&non_utf8_hash_object).is_err());
    }

    #[test]
    fn check_gh_allows_read_only_and_blocks_posting_and_mutating_api() {
        for allowed in [
            &["--help"][..],
            &["--version"],
            &["version"],
            &["status"],
            &["pr", "--help"],
            &["pr", "diff", "42", "-R", "acme/widget"],
            &["pr", "view", "42", "--json", "title"],
            &["issue", "view", "10"],
            &["api", "repos/acme/widget/pulls/42/comments?per_page=100"],
            &["api", "--method", "GET", "repos/acme/widget/pulls/42"],
            &["api", "-X", "HEAD", "repos/acme/widget/pulls/42"],
            &["api", "-XHEAD", "repos/acme/widget/pulls/42"],
            &[
                "api",
                "-i",
                "--paginate",
                "-q",
                ".[].body",
                "repos/acme/widget/pulls/42/comments",
            ],
            &[
                "api",
                "-H",
                "Accept: application/vnd.github+json",
                "repos/acme/widget/pulls/42",
            ],
        ] {
            assert_eq!(check_gh(&os(allowed)), Ok(()), "should allow {allowed:?}");
        }

        for denied in [
            &["-h", "https://example.com", "repo", "edit", "acme/widget"][..],
            &["repo", "-h", "https://example.com", "create", "acme/evil"],
            &["auth", "-h", "github.com", "logout"],
            &["auth", "-h", "github.com", "token"],
            &["auth", "status"],
            &["auth", "status", "--show-token"],
            &["config", "-h", "github.com", "set", "editor", "vim"],
            &["-v", "all", "secret", "set", "MY_SECRET"],
            &["-v", "all", "variable", "set", "MY_VAR"],
            &["--help", "pr", "comment"],
            &["pr", "--help", "comment"],
            &["pr", "review", "42", "--approve"],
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
                "-if",
                "body=hi",
            ],
            &[
                "api",
                "repos/acme/widget/pulls/42/comments",
                "-iF",
                "body=@x",
            ],
            &["api", "repos/acme/widget/pulls/42/reviews", "-iX", "POST"],
            &["api", "repos/acme/widget/pulls/42/reviews", "-iXDELETE"],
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
            &["api", "/graphql"],
            &["api", "https://api.github.com/graphql"],
            &["api", "--", "/graphql"],
        ] {
            assert!(check_gh(&os(denied)).is_err(), "should deny {denied:?}");
        }
    }

    #[test]
    fn check_git_and_gh_reject_excessive_argument_counts() {
        let oversized = vec![OsString::from("status"); SHIM_ARGS_MAX + 1];
        assert!(check_git(&oversized).is_err());
        assert!(check_gh(&oversized).is_err());
    }

    #[test]
    fn guard_dir_rejects_empty_and_relative_paths() {
        assert!(GuardDir::parse(PathBuf::from("")).is_err());
        assert!(GuardDir::parse(PathBuf::from("relative/dir")).is_err());
        assert!(GuardDir::parse(PathBuf::from("/tmp/guard-dir")).is_ok());
    }

    #[test]
    fn harness_guard_configs_encode_worktree_and_refuse_unsafe_paths() {
        let dir = tempfile::tempdir().unwrap();
        let claude_allowed = claude_allowed_tools(dir.path()).unwrap();
        assert!(claude_allowed.contains("Read"), "{claude_allowed}");
        assert!(claude_allowed.contains("Glob"), "{claude_allowed}");
        assert!(claude_allowed.contains("Grep"), "{claude_allowed}");
        assert!(
            claude_allowed.contains("Bash(git diff*)"),
            "{claude_allowed}"
        );
        assert!(
            claude_allowed.contains("Bash(gh pr diff*)"),
            "{claude_allowed}"
        );
        assert!(!claude_allowed.contains("Bash(gh auth"), "{claude_allowed}");
        assert!(!claude_allowed.contains("Write"), "{claude_allowed}");
        assert!(!claude_allowed.contains("Edit"), "{claude_allowed}");

        let claude_disallowed = claude_disallowed_tools(dir.path()).unwrap();
        assert_eq!(claude_disallowed, "Edit,NotebookEdit,Write");

        let agy_raw = agy_review_settings(dir.path()).unwrap();
        let agy_json: serde_json::Value = serde_json::from_str(&agy_raw).unwrap();
        let allow = agy_json["permissions"]["allow"].as_array().unwrap();
        let deny = agy_json["permissions"]["deny"].as_array().unwrap();
        assert!(
            allow.iter().any(|rule| rule.as_str() == Some("read_file")),
            "{agy_raw}"
        );
        assert!(
            allow
                .iter()
                .any(|rule| rule.as_str() == Some("command(git diff)")),
            "{agy_raw}"
        );
        assert!(
            allow
                .iter()
                .any(|rule| rule.as_str() == Some("command(gh pr diff)")),
            "{agy_raw}"
        );
        assert!(
            !allow.iter().any(|rule| rule
                .as_str()
                .is_some_and(|s| s.starts_with("command(gh auth"))),
            "{agy_raw}"
        );
        assert!(
            deny.iter().any(|rule| rule.as_str() == Some("write_file")),
            "{agy_raw}"
        );
        assert!(
            deny.iter().any(|rule| rule.as_str() == Some("edit_file")),
            "{agy_raw}"
        );
        assert!(
            !deny
                .iter()
                .any(|rule| rule.as_str() == Some(&format!("write_file({})", dir.path().display()))),
            "write_file must be denied globally, not only for worktree: {agy_raw}"
        );

        let pi_source = pi_review_extension_source(dir.path()).unwrap();
        assert!(!pi_source.contains(PI_WORKTREE_ROOTS_PLACEHOLDER));
        assert!(!pi_source.contains(PI_POLICY_PLACEHOLDER));
        assert!(!pi_source.contains(PI_ALLOWED_WRITE_PATHS_PLACEHOLDER));

        let inside_report = dir.path().join("report.json");
        assert!(
            pi_review_extension_source_with_allowed_writes(dir.path(), &[&inside_report]).is_err(),
            "allowed write path inside worktree must be refused"
        );

        for bad_name in ["bad,path", "bad)path", "bad*path", "bad?path", "bad[a]path"] {
            let bad_dir = dir.path().join(bad_name);
            fs::create_dir_all(&bad_dir).unwrap();
            assert!(
                claude_allowed_tools(&bad_dir).is_err(),
                "claude should refuse {bad_name}"
            );
            assert!(
                claude_disallowed_tools(&bad_dir).is_err(),
                "claude should refuse {bad_name}"
            );
        }
        let agy_bad = dir.path().join("agy)bad");
        fs::create_dir_all(&agy_bad).unwrap();
        assert!(agy_review_settings(&agy_bad).is_err());

        assert!(claude_allowed_tools(Path::new("/")).is_err());
        assert!(claude_disallowed_tools(Path::new("/")).is_err());
        assert!(agy_review_settings(Path::new("/")).is_err());
        assert!(pi_review_extension_source(Path::new("/")).is_err());
        assert!(ReviewGuard::prepare(StepHarness::Claude, &dir.path().join("missing")).is_err());
    }

    #[test]
    fn os_sandbox_args_and_seatbelt_profile_enforce_readonly_and_network_isolation() {
        let scratch = Path::new("/tmp/lune-guard-test/tmp");
        let report_dir = Path::new("/tmp/lune-run-123");
        let args = bwrap_args(scratch, Some(report_dir), true, "claude");
        let as_strs: Vec<&str> = args.iter().map(|s| s.to_str().unwrap()).collect();
        assert!(as_strs.windows(3).any(|w| w == ["--ro-bind", "/", "/"]));
        assert!(as_strs.windows(3).any(|w| w
            == [
                "--bind",
                "/tmp/lune-guard-test/tmp",
                "/tmp/lune-guard-test/tmp"
            ]));
        assert!(
            as_strs
                .windows(3)
                .any(|w| w == ["--bind", "/tmp/lune-run-123", "/tmp/lune-run-123"])
        );
        assert!(as_strs.contains(&"--unshare-net"));
        assert!(as_strs.contains(&"--die-with-parent"));
        assert_eq!(as_strs.last().copied(), Some("claude"));

        let profile = seatbelt_profile(
            scratch,
            Some(Path::new("/tmp/lune-run-123/report.json")),
            true,
        )
        .unwrap();
        assert!(profile.contains("(deny file-write*)"), "{profile}");
        assert!(
            profile.contains("(allow file-write* (subpath \"/tmp/lune-guard-test/tmp\"))"),
            "{profile}"
        );
        assert!(
            profile.contains("(allow file-write* (literal \"/tmp/lune-run-123/report.json\"))"),
            "{profile}"
        );
        assert!(profile.contains("(deny network*)"), "{profile}");

        assert!(seatbelt_profile(Path::new("/tmp/bad\"quote"), None, true).is_err());
        assert!(seatbelt_profile(Path::new("/tmp/bad\nline"), None, true).is_err());

        let dir = tempfile::tempdir().unwrap();
        let worktree = dir.path().join("worktree");
        let run_dir = dir.path().join("run");
        fs::create_dir_all(&worktree).unwrap();
        fs::create_dir_all(&run_dir).unwrap();
        let roots = WorktreeRoots::resolve(&worktree).unwrap();
        assert_eq!(
            safe_writable_bind_target(&run_dir.join("report.json"), &roots),
            Some(fs::canonicalize(&run_dir).unwrap())
        );
        assert_eq!(
            safe_writable_bind_target(&worktree.join("report.json"), &roots),
            None
        );
        assert_eq!(
            safe_writable_bind_target(Path::new("/tmp/report.json"), &roots),
            None
        );
    }

    #[test]
    fn apply_env_scrubs_credentials_and_sets_sandbox_tmpdir() {
        let dir = tempfile::tempdir().unwrap();
        let guard = ReviewGuard::prepare(StepHarness::Claude, dir.path()).unwrap();
        let mut command = Command::new("claude");
        guard.apply_env(&mut command);

        let envs: BTreeMap<&OsStr, Option<&OsStr>> = command.get_envs().collect();
        for scrubbed in [
            "GH_TOKEN",
            "GITHUB_TOKEN",
            "GH_ENTERPRISE_TOKEN",
            "GITHUB_ENTERPRISE_TOKEN",
            "SSH_AUTH_SOCK",
            "SSH_AGENT_PID",
            "GIT_ASKPASS",
            "SSH_ASKPASS",
            "GIT_SSH",
            "GIT_SSH_COMMAND",
        ] {
            assert_eq!(
                envs.get(OsStr::new(scrubbed)),
                Some(&None),
                "{scrubbed} must be explicitly removed"
            );
        }
        assert_eq!(
            envs.get(OsStr::new("GIT_TERMINAL_PROMPT")),
            Some(&Some(OsStr::new("0")))
        );
        let tmpdir = envs
            .get(OsStr::new("TMPDIR"))
            .and_then(|v| *v)
            .expect("TMPDIR must be set");
        assert!(Path::new(tmpdir).starts_with(guard.shim_dir()));
    }
}

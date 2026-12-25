use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs;
use std::io::{self, ErrorKind};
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
const GUARD_DIR_ENV: &str = "LUNE_REVIEW_GUARD_DIR";
const GUARD_DIR_ATTEMPTS_MAX: u64 = 64;
const WORKTREE_ROOTS_MAX: usize = 2;
const PATH_ENTRIES_MAX: usize = 256;
const SHIM_ARGS_MAX: usize = 4096;
const EXIT_CODE_REFUSED: u8 = 126;
const EXIT_CODE_NOT_FOUND: u8 = 127;

static GUARD_DIR_SEQUENCE: AtomicU64 = AtomicU64::new(0);
static REVIEW_GUARD_POLICY: OnceLock<ReviewGuardPolicy> = OnceLock::new();

const _: () = {
    assert!(GUARD_DIR_ATTEMPTS_MAX > 0);
    assert!(WORKTREE_ROOTS_MAX == 2);
    assert!(PATH_ENTRIES_MAX > 0);
    assert!(SHIM_ARGS_MAX > 0);
    assert!(EXIT_CODE_REFUSED != 0);
    assert!(EXIT_CODE_NOT_FOUND != 0);
};

const CLAUDE_BASE_DISALLOWED_TOOLS: [&str; 66] = [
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
    "Bash(gh auth*)",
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

const AGY_DENIED_COMMANDS: [&str; 59] = [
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
    "command(gh auth)",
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
    "command(gh api graphql)",
];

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

#[derive(Debug)]
pub enum ReviewGuardError {
    InvalidGuardDir(PathBuf),
    EmptyWorktreePath,
    CurrentDir(io::Error),
    NonUtf8Path(PathBuf),
    Canonicalize { path: PathBuf, source: io::Error },
    NonUtf8CanonicalPath(PathBuf),
    FilesystemRootWorktree,
    WorktreeSnapshot(String),
    CurrentExe(io::Error),
    AllocateGuardDir(PathBuf),
    CreateGuardDir { path: PathBuf, source: io::Error },
    Io { path: PathBuf, source: io::Error },
    PathTooLong { max: usize, program: Option<String> },
    JoinPaths(std::env::JoinPathsError),
    UnsafeRulePath { harness: &'static str, path: String },
    CanonicalizeShimDir { path: PathBuf, source: io::Error },
    PathUnset { program: String },
    ProgramNotFound { program: String },
    NonUtf8Argument { context: &'static str },
    TooManyArguments { tool: GuardedTool, max: usize },
    GitRefused(String),
    GhRefused(String),
}

impl fmt::Display for ReviewGuardError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidGuardDir(path) => write!(
                f,
                "review-only guard: shim directory {} must be a non-empty absolute path",
                path.display()
            ),
            Self::EmptyWorktreePath => {
                f.write_str("review-only guard requires a non-empty worktree path")
            }
            Self::CurrentDir(source) => {
                write!(f, "review-only guard could not read cwd: {source}")
            }
            Self::NonUtf8Path(path) => {
                write!(f, "review-only guard: {} is not UTF-8", path.display())
            }
            Self::Canonicalize { path, source } => write!(
                f,
                "review-only guard could not canonicalize {}: {source}",
                path.display()
            ),
            Self::NonUtf8CanonicalPath(path) => write!(
                f,
                "review-only guard: canonical path {} is not UTF-8",
                path.display()
            ),
            Self::FilesystemRootWorktree => {
                f.write_str("review-only step refused: worktree path cannot be filesystem root")
            }
            Self::WorktreeSnapshot(message) => f.write_str(message),
            Self::CurrentExe(source) => {
                write!(f, "review-only guard could not locate lune: {source}")
            }
            Self::AllocateGuardDir(base) => write!(
                f,
                "review-only guard could not allocate a temporary folder under {}",
                base.display()
            ),
            Self::CreateGuardDir { path, source } => write!(
                f,
                "review-only guard could not create {}: {source}",
                path.display()
            ),
            Self::Io { path, source } => write!(f, "{}: {source}", path.display()),
            Self::PathTooLong {
                max,
                program: Some(program),
            } => write!(
                f,
                "review-only guard: PATH exceeds {max} entries while locating `{program}`"
            ),
            Self::PathTooLong { max, program: None } => {
                write!(f, "review-only guard: PATH exceeds {max} entries")
            }
            Self::JoinPaths(source) => {
                write!(f, "review-only guard could not construct PATH: {source}")
            }
            Self::UnsafeRulePath { harness, path } => write!(
                f,
                "review-only step refused on {harness}: worktree path {path:?} cannot be safely encoded in deny rules"
            ),
            Self::CanonicalizeShimDir { path, source } => write!(
                f,
                "review-only guard could not canonicalize shim directory {}: {source}",
                path.display()
            ),
            Self::PathUnset { program } => write!(
                f,
                "review-only guard: PATH is unset; could not find real `{program}`"
            ),
            Self::ProgramNotFound { program } => write!(
                f,
                "review-only guard: could not find real `{program}` on PATH"
            ),
            Self::NonUtf8Argument { context } => {
                write!(f, "review-only step: non-UTF-8 {context} is not allowed")
            }
            Self::TooManyArguments { tool, max } => write!(
                f,
                "review-only step: {} invocation exceeds {max} arguments",
                tool.program()
            ),
            Self::GitRefused(reason) | Self::GhRefused(reason) => {
                write!(f, "review-only step: {reason}")
            }
        }
    }
}

impl std::error::Error for ReviewGuardError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::CurrentDir(source)
            | Self::Canonicalize { source, .. }
            | Self::CurrentExe(source)
            | Self::CreateGuardDir { source, .. }
            | Self::Io { source, .. }
            | Self::CanonicalizeShimDir { source, .. } => Some(source),
            Self::JoinPaths(source) => Some(source),
            Self::InvalidGuardDir(_)
            | Self::EmptyWorktreePath
            | Self::NonUtf8Path(_)
            | Self::NonUtf8CanonicalPath(_)
            | Self::FilesystemRootWorktree
            | Self::WorktreeSnapshot(_)
            | Self::AllocateGuardDir(_)
            | Self::PathTooLong { .. }
            | Self::UnsafeRulePath { .. }
            | Self::PathUnset { .. }
            | Self::ProgramNotFound { .. }
            | Self::NonUtf8Argument { .. }
            | Self::TooManyArguments { .. }
            | Self::GitRefused(_)
            | Self::GhRefused(_) => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuardDir(PathBuf);

impl GuardDir {
    pub fn parse(path: PathBuf) -> Result<Self, ReviewGuardError> {
        if path.as_os_str().is_empty() || !path.is_absolute() {
            return Err(ReviewGuardError::InvalidGuardDir(path));
        }
        Ok(Self(path))
    }

    pub fn parse_str(raw: &str) -> Result<Self, ReviewGuardError> {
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
    fn resolve(worktree: &Path) -> Result<Self, ReviewGuardError> {
        if worktree.as_os_str().is_empty() {
            return Err(ReviewGuardError::EmptyWorktreePath);
        }
        let absolute = if worktree.is_absolute() {
            worktree.to_path_buf()
        } else {
            std::env::current_dir()
                .map_err(ReviewGuardError::CurrentDir)?
                .join(worktree)
        };
        let primary = absolute
            .to_str()
            .ok_or_else(|| ReviewGuardError::NonUtf8Path(absolute.clone()))?
            .to_owned();
        let canonical_buf =
            fs::canonicalize(&absolute).map_err(|source| ReviewGuardError::Canonicalize {
                path: absolute,
                source,
            })?;
        let canonical_str = canonical_buf
            .to_str()
            .ok_or_else(|| ReviewGuardError::NonUtf8CanonicalPath(canonical_buf.clone()))?;
        for root in [primary.as_str(), canonical_str] {
            if root.trim_end_matches('/').is_empty() {
                return Err(ReviewGuardError::FilesystemRootWorktree);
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

#[derive(Debug)]
pub struct ReviewGuard {
    guard_dir: GuardDir,
    shim_path: OsString,
    snapshot: Option<Box<ReviewWorktreeSnapshot>>,
    harness: HarnessGuard,
}

#[derive(Debug)]
enum HarnessGuard {
    Claude { disallowed_tools: String },
    Agy { settings_json: String },
    Pi { extension_path: PathBuf },
    Codex,
}

impl Drop for ReviewGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(self.guard_dir.as_path());
    }
}

impl ReviewGuard {
    pub fn prepare(harness: StepHarness, worktree: &Path) -> Result<Self, ReviewGuardError> {
        let roots = WorktreeRoots::resolve(worktree)?;
        let snapshot = ReviewWorktreeSnapshot::capture(worktree)
            .map_err(ReviewGuardError::WorktreeSnapshot)?
            .map(Box::new);
        let executable = std::env::current_exe().map_err(ReviewGuardError::CurrentExe)?;
        let executable_path = executable
            .to_str()
            .ok_or_else(|| ReviewGuardError::NonUtf8Path(executable.clone()))?;
        let guard_dir = make_guard_dir()?;

        let setup = (|| -> Result<(OsString, HarnessGuard), ReviewGuardError> {
            let shim_path = build_shim_path(&guard_dir)?;
            write_tool_shim(&guard_dir, GuardedTool::Git, executable_path)?;
            write_tool_shim(&guard_dir, GuardedTool::Gh, executable_path)?;
            let harness_guard = match harness {
                StepHarness::Claude => HarnessGuard::Claude {
                    disallowed_tools: claude_disallowed_tools_for_roots(&roots)?,
                },
                StepHarness::Agy => HarnessGuard::Agy {
                    settings_json: agy_review_settings_for_roots(&roots)?,
                },
                StepHarness::Pi => {
                    let source = pi_review_extension_source_for_roots(&roots);
                    let extension_path = guard_dir.as_path().join("review-guard.ts");
                    fs::write(&extension_path, source).map_err(|source| ReviewGuardError::Io {
                        path: extension_path.clone(),
                        source,
                    })?;
                    HarnessGuard::Pi { extension_path }
                }
                StepHarness::Codex => HarnessGuard::Codex,
            };
            Ok((shim_path, harness_guard))
        })();

        match setup {
            Ok((shim_path, harness_guard)) => {
                let guard = Self {
                    guard_dir,
                    shim_path,
                    snapshot,
                    harness: harness_guard,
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
            HarnessGuard::Codex => StepHarness::Codex,
        }
    }

    #[must_use]
    pub fn shim_dir(&self) -> &Path {
        self.guard_dir.as_path()
    }

    pub fn apply_harness_args(&self, command: &mut Command) {
        match &self.harness {
            HarnessGuard::Claude { disallowed_tools } => {
                assert_ne!(disallowed_tools, "");
                command.args([
                    "--disallowedTools",
                    disallowed_tools.as_str(),
                    "--strict-mcp-config",
                    "--setting-sources",
                    "user",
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
            HarnessGuard::Codex => {
                command.args(["--sandbox", "read-only"]);
            }
        }
    }

    pub fn apply_env(&self, command: &mut Command) {
        assert!(!self.shim_path.is_empty());
        command.env("PATH", &self.shim_path);
        command.env(GUARD_DIR_ENV, self.guard_dir.as_path());
        command.env("GIT_TERMINAL_PROMPT", "0");
        for var in REVIEW_SCRUBBED_ENV_VARS {
            command.env_remove(var);
        }
        scrub_dangerous_env(command, policy());
    }

    pub fn verify_worktree_unchanged(&self) -> Result<(), ReviewGuardError> {
        match &self.snapshot {
            Some(snapshot) => snapshot
                .verify_unchanged()
                .map_err(ReviewGuardError::WorktreeSnapshot),
            None => Ok(()),
        }
    }
}

pub fn claude_disallowed_tools(worktree: &Path) -> Result<String, ReviewGuardError> {
    let roots = WorktreeRoots::resolve(worktree)?;
    claude_disallowed_tools_for_roots(&roots)
}

pub fn agy_review_settings(worktree: &Path) -> Result<String, ReviewGuardError> {
    let roots = WorktreeRoots::resolve(worktree)?;
    agy_review_settings_for_roots(&roots)
}

pub fn pi_review_extension_source(worktree: &Path) -> Result<String, ReviewGuardError> {
    let roots = WorktreeRoots::resolve(worktree)?;
    Ok(pi_review_extension_source_for_roots(&roots))
}

fn build_shim_path(guard_dir: &GuardDir) -> Result<OsString, ReviewGuardError> {
    let mut entries = vec![guard_dir.as_path().to_path_buf()];
    if let Some(existing) = std::env::var_os("PATH") {
        for entry in std::env::split_paths(&existing) {
            if entries.len() >= PATH_ENTRIES_MAX {
                return Err(ReviewGuardError::PathTooLong {
                    max: PATH_ENTRIES_MAX,
                    program: None,
                });
            }
            entries.push(entry);
        }
    }
    let joined = std::env::join_paths(&entries).map_err(ReviewGuardError::JoinPaths)?;
    assert!(!joined.is_empty());
    Ok(joined)
}

#[derive(Clone, Copy)]
enum RulePathHarness {
    Claude,
    Agy,
}

fn validate_rule_path(path: &str, harness: RulePathHarness) -> Result<(), ReviewGuardError> {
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
        return Err(ReviewGuardError::UnsafeRulePath {
            harness: label,
            path: path.to_owned(),
        });
    }
    Ok(())
}

fn claude_disallowed_tools_for_roots(roots: &WorktreeRoots) -> Result<String, ReviewGuardError> {
    let root_list = roots.as_vec();
    let expected_count =
        CLAUDE_BASE_DISALLOWED_TOOLS.len() + CLAUDE_EXTRA_GH_API_DISALLOWED.len() + root_list.len();
    let mut rules = Vec::with_capacity(expected_count);
    rules.extend(
        CLAUDE_BASE_DISALLOWED_TOOLS
            .iter()
            .map(|rule| (*rule).to_owned()),
    );
    for root in root_list {
        validate_rule_path(root, RulePathHarness::Claude)?;
        let trimmed = root.trim_end_matches('/');
        let without_leading = trimmed.trim_start_matches('/');
        assert_ne!(without_leading, "");
        rules.push(format!("Write(//{without_leading}/**)"));
    }
    rules.extend(
        CLAUDE_EXTRA_GH_API_DISALLOWED
            .iter()
            .map(|rule| (*rule).to_owned()),
    );
    assert_eq!(rules.len(), expected_count);
    Ok(rules.join(","))
}

fn agy_review_settings_for_roots(roots: &WorktreeRoots) -> Result<String, ReviewGuardError> {
    let root_list = roots.as_vec();
    let expected_count = root_list.len() + AGY_DENIED_COMMANDS.len();
    let mut deny = Vec::with_capacity(expected_count);
    for root in root_list {
        validate_rule_path(root, RulePathHarness::Agy)?;
        let trimmed = root.trim_end_matches('/');
        assert_ne!(trimmed, "");
        deny.push(format!("write_file({trimmed})"));
    }
    deny.extend(AGY_DENIED_COMMANDS.iter().map(|rule| (*rule).to_owned()));
    assert_eq!(deny.len(), expected_count);
    let settings = json!({
        "permissions": {
            "deny": deny,
        }
    });
    Ok(serde_json::to_string(&settings).expect("agy deny settings JSON serializes"))
}

fn pi_review_extension_source_for_roots(roots: &WorktreeRoots) -> String {
    assert!(
        PI_REVIEW_GUARD_TEMPLATE.contains(PI_WORKTREE_ROOTS_PLACEHOLDER),
        "pi review guard template contains worktree roots placeholder"
    );
    assert!(
        PI_REVIEW_GUARD_TEMPLATE.contains(PI_POLICY_PLACEHOLDER),
        "pi review guard template contains policy placeholder"
    );
    let roots_json =
        serde_json::to_string(&roots.as_vec()).expect("UTF-8 worktree roots serialize to JSON");
    let roots_literal = serde_json::to_string(&roots_json).expect("JSON string literal serializes");
    let policy_literal = serde_json::to_string(REVIEW_GUARD_POLICY_JSON)
        .expect("embedded policy JSON string literal serializes");
    let with_roots =
        PI_REVIEW_GUARD_TEMPLATE.replacen(PI_WORKTREE_ROOTS_PLACEHOLDER, &roots_literal, 1);
    let rendered = with_roots.replacen(PI_POLICY_PLACEHOLDER, &policy_literal, 1);
    assert!(
        !rendered.contains(PI_WORKTREE_ROOTS_PLACEHOLDER),
        "pi review guard template must not retain unreplaced worktree roots placeholder"
    );
    assert!(
        !rendered.contains(PI_POLICY_PLACEHOLDER),
        "pi review guard template must not retain unreplaced policy placeholder"
    );
    rendered
}

fn make_guard_dir() -> Result<GuardDir, ReviewGuardError> {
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
            Err(source) => {
                return Err(ReviewGuardError::CreateGuardDir {
                    path: candidate,
                    source,
                });
            }
        }
    }
    Err(ReviewGuardError::AllocateGuardDir(base))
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
) -> Result<(), ReviewGuardError> {
    assert_ne!(executable_path, "");
    assert!(!executable_path.contains('\0'));
    let guard_dir_str = guard_dir
        .as_path()
        .to_str()
        .ok_or_else(|| ReviewGuardError::NonUtf8Path(guard_dir.as_path().to_path_buf()))?;
    let path = guard_dir.as_path().join(tool.program());
    let script = format!(
        "#!/bin/sh\nexec {} _review-guard --shim-dir {} {} -- \"$@\"\n",
        shell_single_quote(executable_path),
        shell_single_quote(guard_dir_str),
        tool.program()
    );
    fs::write(&path, script).map_err(|source| ReviewGuardError::Io {
        path: path.clone(),
        source,
    })?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).map_err(|source| {
        ReviewGuardError::Io {
            path: path.clone(),
            source,
        }
    })?;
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
    scrub_dangerous_env(&mut command, policy());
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

fn scrub_dangerous_env(command: &mut Command, rules: &ReviewGuardPolicy) {
    for var in &rules.git_dangerous_env_vars {
        command.env_remove(var);
    }
    for (key, _) in std::env::vars_os() {
        let Some(name) = key.to_str() else {
            command.env_remove(&key);
            continue;
        };
        if is_dangerous_env_name(name, rules) {
            command.env_remove(&key);
        }
    }
}

fn find_real_program(program: &str, shim_dir: &GuardDir) -> Result<PathBuf, ReviewGuardError> {
    assert_ne!(program, "");
    assert!(!program.contains('/'));
    assert!(!program.contains('\0'));

    let guard_dir = shim_dir.as_path();
    let guard_canonical =
        fs::canonicalize(guard_dir).map_err(|source| ReviewGuardError::CanonicalizeShimDir {
            path: guard_dir.to_path_buf(),
            source,
        })?;

    let path_var = std::env::var_os("PATH").ok_or_else(|| ReviewGuardError::PathUnset {
        program: program.to_owned(),
    })?;
    for (entries_scanned, path_entry) in std::env::split_paths(&path_var).enumerate() {
        if entries_scanned >= PATH_ENTRIES_MAX {
            return Err(ReviewGuardError::PathTooLong {
                max: PATH_ENTRIES_MAX,
                program: Some(program.to_owned()),
            });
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
    Err(ReviewGuardError::ProgramNotFound {
        program: program.to_owned(),
    })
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

fn require_utf8<'a>(arg: &'a OsStr, context: &'static str) -> Result<&'a str, ReviewGuardError> {
    arg.to_str()
        .ok_or(ReviewGuardError::NonUtf8Argument { context })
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

pub fn check_git(args: &[OsString]) -> Result<(), ReviewGuardError> {
    if args.len() > SHIM_ARGS_MAX {
        return Err(ReviewGuardError::TooManyArguments {
            tool: GuardedTool::Git,
            max: SHIM_ARGS_MAX,
        });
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
                return Err(ReviewGuardError::GitRefused(format!(
                    "malformed git {arg} option"
                )));
            };
            let value = require_utf8(next, "git config option")?;
            if !is_safe_git_config(value, rules) {
                return Err(ReviewGuardError::GitRefused(format!(
                    "git {arg} {value} is not allowed"
                )));
            }
            arg_index += 2;
            assert!(arg_index > prev_index);
            continue;
        }
        if let Some(config_spec) = arg.strip_prefix("--config-env=") {
            if !is_safe_git_config(config_spec, rules) {
                return Err(ReviewGuardError::GitRefused(format!(
                    "git {arg} is not allowed"
                )));
            }
            arg_index += 1;
            assert!(arg_index > prev_index);
            continue;
        }
        if let Some(config_spec) = arg.strip_prefix("-c")
            && !config_spec.is_empty()
        {
            if !is_safe_git_config(config_spec, rules) {
                return Err(ReviewGuardError::GitRefused(format!(
                    "git {arg} is not allowed"
                )));
            }
            arg_index += 1;
            assert!(arg_index > prev_index);
            continue;
        }
        if rules.git_safe_global_value_flags.contains(arg) {
            let Some(next) = args.get(arg_index + 1) else {
                return Err(ReviewGuardError::GitRefused(format!(
                    "malformed git {arg} option"
                )));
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
            return Err(ReviewGuardError::GitRefused(format!(
                "git global flag {arg} is not allowed"
            )));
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
        _ => Err(ReviewGuardError::GitRefused(format!(
            "git {subcommand} is not allowed"
        ))),
    }
}

fn check_git_readonly_args(subcommand: &str, rest: &[OsString]) -> Result<(), ReviewGuardError> {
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
                return Err(ReviewGuardError::GitRefused(format!(
                    "git {subcommand} --output is not allowed"
                )));
            }
            if text == "--ext-diff" {
                return Err(ReviewGuardError::GitRefused(format!(
                    "git {subcommand} --ext-diff is not allowed"
                )));
            }
            if subcommand == "grep" {
                if text == "-e" {
                    let Some(next) = rest.get(arg_index + 1) else {
                        return Err(ReviewGuardError::GitRefused(
                            "malformed git grep -e option".to_owned(),
                        ));
                    };
                    let _ = require_utf8(next, "git grep pattern")?;
                    arg_index += 2;
                    assert!(arg_index > prev_index);
                    continue;
                }
                if text.starts_with("--open-")
                    || (text.starts_with('-') && !text.starts_with("--") && text[1..].contains('O'))
                {
                    return Err(ReviewGuardError::GitRefused(format!(
                        "git grep {text} is not allowed"
                    )));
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
                return Err(ReviewGuardError::GitRefused(format!(
                    "git ls-remote {text} is not allowed"
                )));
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
    label: &'static str,
) -> Result<(), ReviewGuardError> {
    for token in rest {
        let _ = require_utf8(token, label)?;
    }
    match rest.first().and_then(|item| item.to_str()) {
        None if allow_empty => Ok(()),
        Some(sub) if allowed.contains(&sub) => Ok(()),
        _ => Err(ReviewGuardError::GitRefused(format!(
            "modifying {label} is not allowed"
        ))),
    }
}

fn check_git_branch(rest: &[OsString], rules: &ReviewGuardPolicy) -> Result<(), ReviewGuardError> {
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
        return Err(ReviewGuardError::GitRefused(format!(
            "git branch {token} is not allowed"
        )));
    }
    assert!(positional_count <= rest.len());
    if positional_count > 0 && !explicit_list {
        return Err(ReviewGuardError::GitRefused(
            "creating a git branch is not allowed".to_owned(),
        ));
    }
    Ok(())
}

fn check_git_tag(rest: &[OsString]) -> Result<(), ReviewGuardError> {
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
            return Err(ReviewGuardError::GitRefused(format!(
                "git tag {token} is not allowed"
            )));
        }
    }
    if has_read_flag {
        Ok(())
    } else {
        Err(ReviewGuardError::GitRefused(
            "creating a git tag is not allowed".to_owned(),
        ))
    }
}

fn check_git_remote(rest: &[OsString]) -> Result<(), ReviewGuardError> {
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
        Some(subcommand) => Err(ReviewGuardError::GitRefused(format!(
            "git remote {subcommand} is not allowed"
        ))),
    }
}

fn check_git_config(rest: &[OsString], rules: &ReviewGuardPolicy) -> Result<(), ReviewGuardError> {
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
                return Err(ReviewGuardError::GitRefused(
                    "modifying git config is not allowed".to_owned(),
                ));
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
                return Err(ReviewGuardError::GitRefused(format!(
                    "malformed git config {token} option"
                )));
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
        return Err(ReviewGuardError::GitRefused(format!(
            "git config {token} is not allowed"
        )));
    }
    assert!(positional_count <= rest.len());
    if !has_read {
        return Err(ReviewGuardError::GitRefused(
            "modifying git config is not allowed".to_owned(),
        ));
    }
    if list_mode && positional_count > 0 {
        return Err(ReviewGuardError::GitRefused(
            "git config list does not accept positional arguments".to_owned(),
        ));
    }
    Ok(())
}

fn check_git_hash_object(
    rest: &[OsString],
    rules: &ReviewGuardPolicy,
) -> Result<(), ReviewGuardError> {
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
                return Err(ReviewGuardError::GitRefused(format!(
                    "malformed git hash-object {token} option"
                )));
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
        return Err(ReviewGuardError::GitRefused(format!(
            "git hash-object {token} is not allowed"
        )));
    }
    Ok(())
}

pub fn check_gh(args: &[OsString]) -> Result<(), ReviewGuardError> {
    if args.len() > SHIM_ARGS_MAX {
        return Err(ReviewGuardError::TooManyArguments {
            tool: GuardedTool::Gh,
            max: SHIM_ARGS_MAX,
        });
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
        return Err(ReviewGuardError::GhRefused(format!(
            "gh {first} with extra arguments is not allowed"
        )));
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
            Some(subcommand) => Err(ReviewGuardError::GhRefused(format!(
                "gh {first} {subcommand} is not allowed"
            ))),
            None => Err(ReviewGuardError::GhRefused(format!(
                "gh {first} is not allowed"
            ))),
        }
    }
}

fn check_gh_api(args: &[OsString], rules: &ReviewGuardPolicy) -> Result<(), ReviewGuardError> {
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
                return Err(ReviewGuardError::GhRefused(
                    "gh api graphql is not allowed".to_owned(),
                ));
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
            return Err(ReviewGuardError::GhRefused(format!(
                "gh api --method {method} is not allowed"
            )));
        }
        if let Some(method) = token.strip_prefix("--method=") {
            if ReadOnlyHttpMethod::parse(method).is_some() {
                arg_index += 1;
                assert!(arg_index > prev_index);
                continue;
            }
            return Err(ReviewGuardError::GhRefused(format!(
                "gh api {token} is not allowed"
            )));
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
            return Err(ReviewGuardError::GhRefused(format!(
                "gh api {token} is not allowed"
            )));
        }
        if rules.gh_api_readonly_value_flags.contains(token) {
            let Some(next) = args.get(arg_index + 1) else {
                return Err(ReviewGuardError::GhRefused(format!(
                    "malformed gh api {token} option"
                )));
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
        return Err(ReviewGuardError::GhRefused(format!(
            "gh api {token} is not allowed"
        )));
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
            assert_eq!(
                check_git(&os(allowed)).map_err(|err| err.to_string()),
                Ok(()),
                "should allow {allowed:?}"
            );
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
            assert_eq!(
                check_gh(&os(allowed)).map_err(|err| err.to_string()),
                Ok(()),
                "should allow {allowed:?}"
            );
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
        let claude = claude_disallowed_tools(dir.path()).unwrap();
        assert!(claude.contains("Edit"), "{claude}");
        assert!(claude.contains("NotebookEdit"), "{claude}");
        assert!(claude.contains("Write(./**)"), "{claude}");
        let trimmed = dir.path().to_str().unwrap().trim_start_matches('/');
        assert!(
            claude.contains(&format!("Write(//{trimmed}/**)")),
            "{claude}"
        );
        assert!(claude.contains("Bash(gh auth*)"), "{claude}");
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
                .any(|rule| rule.as_str() == Some("command(gh auth)")),
            "{agy_raw}"
        );
        assert!(
            deny.iter()
                .any(|rule| rule.as_str() == Some("command(gh api graphql)")),
            "{agy_raw}"
        );
        assert!(
            !deny
                .iter()
                .any(|rule| rule.as_str() == Some("command(gh api)")),
            "{agy_raw}"
        );

        let pi_source = pi_review_extension_source(dir.path()).unwrap();
        assert!(!pi_source.contains(PI_WORKTREE_ROOTS_PLACEHOLDER));
        assert!(!pi_source.contains(PI_POLICY_PLACEHOLDER));

        for bad_name in ["bad,path", "bad)path", "bad*path", "bad?path", "bad[a]path"] {
            let bad_dir = dir.path().join(bad_name);
            fs::create_dir_all(&bad_dir).unwrap();
            assert!(
                claude_disallowed_tools(&bad_dir).is_err(),
                "claude should refuse {bad_name}"
            );
        }
        let agy_bad = dir.path().join("agy)bad");
        fs::create_dir_all(&agy_bad).unwrap();
        assert!(agy_review_settings(&agy_bad).is_err());

        assert!(claude_disallowed_tools(Path::new("/")).is_err());
        assert!(agy_review_settings(Path::new("/")).is_err());
        assert!(pi_review_extension_source(Path::new("/")).is_err());
        assert!(ReviewGuard::prepare(StepHarness::Claude, &dir.path().join("missing")).is_err());
    }

    #[test]
    fn apply_env_scrubs_credentials_and_sets_non_interactive_git() {
        let dir = tempfile::tempdir().unwrap();
        let guard = ReviewGuard::prepare(StepHarness::Pi, dir.path()).unwrap();
        let mut command = Command::new("pi");
        guard.apply_env(&mut command);

        let envs: BTreeMap<&OsStr, Option<&OsStr>> = command.get_envs().collect();
        assert_eq!(
            envs.get(OsStr::new("GIT_TERMINAL_PROMPT")),
            Some(&Some(OsStr::new("0")))
        );
        for scrubbed in REVIEW_SCRUBBED_ENV_VARS {
            assert_eq!(
                envs.get(OsStr::new(scrubbed)),
                Some(&None),
                "{scrubbed} must be removed by ReviewGuard::apply_env"
            );
        }
        for dangerous in &policy().git_dangerous_env_vars {
            assert_eq!(
                envs.get(OsStr::new(dangerous)),
                Some(&None),
                "{dangerous} must be removed by ReviewGuard::apply_env"
            );
        }
    }

    #[test]
    fn review_guard_error_implements_error_send_sync_and_preserves_variants_and_display() {
        fn assert_error_traits<T: std::error::Error + Send + Sync + 'static>() {}
        assert_error_traits::<ReviewGuardError>();

        let invalid_guard = GuardDir::parse_str("relative/dir").unwrap_err();
        assert!(matches!(
            invalid_guard,
            ReviewGuardError::InvalidGuardDir(ref path) if path == Path::new("relative/dir")
        ));
        assert_eq!(
            invalid_guard.to_string(),
            "review-only guard: shim directory relative/dir must be a non-empty absolute path"
        );
        assert!(std::error::Error::source(&invalid_guard).is_none());

        let empty_worktree = claude_disallowed_tools(Path::new("")).unwrap_err();
        assert!(matches!(
            empty_worktree,
            ReviewGuardError::EmptyWorktreePath
        ));
        assert_eq!(
            empty_worktree.to_string(),
            "review-only guard requires a non-empty worktree path"
        );

        let root_worktree = claude_disallowed_tools(Path::new("/")).unwrap_err();
        assert!(matches!(
            root_worktree,
            ReviewGuardError::FilesystemRootWorktree
        ));
        assert_eq!(
            root_worktree.to_string(),
            "review-only step refused: worktree path cannot be filesystem root"
        );

        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing");
        let missing_err = ReviewGuard::prepare(StepHarness::Claude, &missing).unwrap_err();
        assert!(matches!(
            missing_err,
            ReviewGuardError::Canonicalize { ref path, .. } if path == &missing
        ));
        assert!(std::error::Error::source(&missing_err).is_some());
        assert!(
            missing_err.to_string().starts_with(&format!(
                "review-only guard could not canonicalize {}:",
                missing.display()
            )),
            "{missing_err}"
        );

        let claude_bad = dir.path().join("bad,path");
        fs::create_dir_all(&claude_bad).unwrap();
        let claude_bad_err = claude_disallowed_tools(&claude_bad).unwrap_err();
        assert!(matches!(
            claude_bad_err,
            ReviewGuardError::UnsafeRulePath {
                harness: "claude",
                ref path,
            } if path.ends_with("bad,path")
        ));
        assert_eq!(
            claude_bad_err.to_string(),
            format!(
                "review-only step refused on claude: worktree path {:?} cannot be safely encoded in deny rules",
                claude_bad.to_str().unwrap()
            )
        );

        let agy_bad = dir.path().join("agy)bad");
        fs::create_dir_all(&agy_bad).unwrap();
        let agy_bad_err = agy_review_settings(&agy_bad).unwrap_err();
        assert!(matches!(
            agy_bad_err,
            ReviewGuardError::UnsafeRulePath {
                harness: "agy",
                ref path,
            } if path.ends_with("agy)bad")
        ));
        assert_eq!(
            agy_bad_err.to_string(),
            format!(
                "review-only step refused on agy: worktree path {:?} cannot be safely encoded in deny rules",
                agy_bad.to_str().unwrap()
            )
        );

        let git_refused = check_git(&os(&["commit", "-m", "nope"])).unwrap_err();
        assert!(matches!(
            git_refused,
            ReviewGuardError::GitRefused(ref reason) if reason == "git commit is not allowed"
        ));
        assert_eq!(
            git_refused.to_string(),
            "review-only step: git commit is not allowed"
        );

        let non_utf8_git = check_git(&[
            OsString::from("hash-object"),
            OsString::from_vec(vec![0xff]),
        ])
        .unwrap_err();
        assert!(matches!(
            non_utf8_git,
            ReviewGuardError::NonUtf8Argument {
                context: "git hash-object argument"
            }
        ));
        assert_eq!(
            non_utf8_git.to_string(),
            "review-only step: non-UTF-8 git hash-object argument is not allowed"
        );

        let gh_refused = check_gh(&os(&["pr", "merge", "42"])).unwrap_err();
        assert!(matches!(
            gh_refused,
            ReviewGuardError::GhRefused(ref reason) if reason == "gh pr merge is not allowed"
        ));
        assert_eq!(
            gh_refused.to_string(),
            "review-only step: gh pr merge is not allowed"
        );

        let oversized = vec![OsString::from("status"); SHIM_ARGS_MAX + 1];
        let git_oversized = check_git(&oversized).unwrap_err();
        assert!(matches!(
            git_oversized,
            ReviewGuardError::TooManyArguments {
                tool: GuardedTool::Git,
                max: SHIM_ARGS_MAX,
            }
        ));
        assert_eq!(
            git_oversized.to_string(),
            format!("review-only step: git invocation exceeds {SHIM_ARGS_MAX} arguments")
        );

        let gh_oversized = check_gh(&oversized).unwrap_err();
        assert!(matches!(
            gh_oversized,
            ReviewGuardError::TooManyArguments {
                tool: GuardedTool::Gh,
                max: SHIM_ARGS_MAX,
            }
        ));
        assert_eq!(
            gh_oversized.to_string(),
            format!("review-only step: gh invocation exceeds {SHIM_ARGS_MAX} arguments")
        );
    }
}

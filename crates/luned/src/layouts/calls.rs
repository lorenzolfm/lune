use std::io;
use std::path::{Path, PathBuf};
use std::slice;
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError};
use std::thread;
use std::time::Instant;

use lune_domain::agent::Harness;
use lune_domain::mux::TerminalKey;
use lune_domain::projects::{Dir, Size, TerminalViewId, VIEWS_MAX, ViewId};
use lune_protocol::env::MuxEnv;
use lune_protocol::program_resume::{ResumeArgv, ShellKind};
use lune_protocol::tag::Tag;

use super::{Command, tag, tagged};
use crate::config_file::ConfigStamp;
use crate::log;
use crate::mcp::{LoadedMcp, ProjectName};
use crate::mux::Runs;
use crate::mux::own::server::Terminals;
use crate::shells::Shell;

pub const CALLS_MAX: usize = 64;

pub const UNCALLED: &str = "lune-mux has yet to answer what luned asked of it before";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct CallId(u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct MakeCall(CallId);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct CloseCall(CallId);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ShutCall(CallId);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ReapCall(CallId);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct SleepCall(CallId);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct TagsCall(CallId);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum McpMode {
    Launch,
    Resume,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum McpContext {
    Disabled,
    Enabled {
        project: Option<String>,
        mode: McpMode,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct McpWarnings {
    pub launch: Vec<String>,
    pub troubles: Vec<String>,
}

enum Call {
    Make {
        terminal: TerminalViewId,
        cwd: Dir,
        runs: RunsOwned,
        codex_worktree: Option<Dir>,
        size: Size,
        mcp: McpContext,
    },
    Close(Shut),
    Shut(Vec<Shut>),
    Reap(TerminalKey),
    Sleep(TerminalKey),
    Tags,
}

pub enum RunsOwned {
    Shell(Shell),
    Command {
        program: String,
        args: Vec<String>,
        env: MuxEnv,
    },
    ResumeInShell {
        shell: Shell,
        kind: ShellKind,
        argv: ResumeArgv,
    },
}

impl RunsOwned {
    fn runs(&self) -> Runs<'_> {
        match self {
            RunsOwned::Shell(shell) => Runs::Shell(shell),
            RunsOwned::Command { program, args, env } => Runs::Command { program, args, env },
            RunsOwned::ResumeInShell { shell, kind, argv } => Runs::ResumeInShell {
                shell,
                kind: *kind,
                argv,
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shut {
    Key(TerminalKey),
    Tagged(ViewId),
}

pub enum Answer {
    Made {
        call: MakeCall,
        terminal: TerminalViewId,
        key: Result<TerminalKey, String>,
        at: Instant,
        mcp_artifact: Option<PathBuf>,
        mcp_warnings: McpWarnings,
    },
    Closed(CloseCall, Result<bool, Unclosed>),
    Shut(ShutCall, Closed),
    Reaped(ReapCall, Result<(), String>),
    Slept(SleepCall, Result<(), String>),
    Tags(TagsCall, Result<Vec<(Tag, TerminalKey)>, String>),
}

pub enum Unclosed {
    Unlooked(String),
    Unshut(String),
}

pub enum Closed {
    All(Vec<bool>),
    Unlooked(String),
    Unshut { found: Vec<bool>, why: String },
}

pub struct Calls {
    sent: SyncSender<(CallId, Call)>,
    answers: Receiver<(CallId, Answer)>,
    called: u64,
    answered: u64,
}

impl Calls {
    pub fn start(wake: SyncSender<Command>) -> io::Result<Calls> {
        let (sent, calls) = mpsc::sync_channel(CALLS_MAX);
        let (answered, answers) = mpsc::sync_channel(CALLS_MAX);
        let thread = thread::Builder::new().name("layouts mux".to_owned());
        thread.spawn(move || run(&calls, &answered, &wake))?;
        Ok(Calls {
            sent,
            answers,
            called: 0,
            answered: 0,
        })
    }

    #[cfg(test)]
    #[must_use]
    pub fn dry() -> (Calls, Box<dyn std::any::Any>) {
        let (sent, calls) = mpsc::sync_channel(CALLS_MAX);
        let (answered, answers) = mpsc::sync_channel(CALLS_MAX);
        (
            Calls {
                sent,
                answers,
                called: 0,
                answered: 0,
            },
            Box::new((calls, answered)),
        )
    }

    pub fn out(&self) -> usize {
        assert!(
            self.answered <= self.called,
            "no call is answered before it is made"
        );
        let out = usize::try_from(self.called - self.answered).expect("calls out fit in usize");
        assert!(out <= CALLS_MAX, "at most {CALLS_MAX} calls are out");
        out
    }

    pub fn room(&self) -> bool {
        self.out() < CALLS_MAX
    }

    pub fn make(
        &mut self,
        terminal: TerminalViewId,
        cwd: Dir,
        runs: RunsOwned,
        codex_worktree: Option<Dir>,
        size: Size,
        mcp: McpContext,
    ) -> Option<MakeCall> {
        let call = Call::Make {
            terminal,
            cwd,
            runs,
            codex_worktree,
            size,
            mcp,
        };
        self.call(call).map(MakeCall)
    }

    pub fn close(&mut self, shut: Shut) -> Option<CloseCall> {
        self.call(Call::Close(shut)).map(CloseCall)
    }

    pub fn shut(&mut self, shuts: Vec<Shut>) -> Option<ShutCall> {
        assert!(
            shuts.len() <= VIEWS_MAX,
            "at most {VIEWS_MAX} views are kept"
        );
        self.call(Call::Shut(shuts)).map(ShutCall)
    }

    pub fn reap(&mut self, key: TerminalKey) -> Option<ReapCall> {
        self.call(Call::Reap(key)).map(ReapCall)
    }

    pub fn sleep(&mut self, key: TerminalKey) -> Option<SleepCall> {
        self.call(Call::Sleep(key)).map(SleepCall)
    }

    pub fn tags(&mut self) -> Option<TagsCall> {
        self.call(Call::Tags).map(TagsCall)
    }

    fn call(&mut self, call: Call) -> Option<CallId> {
        if !self.room() {
            return None;
        }
        let id = CallId(self.called.checked_add(1).expect("calls fit in u64"));
        let sent = self.sent.try_send((id, call));
        assert!(
            !matches!(sent, Err(TrySendError::Disconnected(_))),
            "lune-mux is called as long as layouts hand calls over"
        );
        assert!(
            sent.is_ok(),
            "no more calls wait than are out, and fewer are out than fit"
        );
        self.called = id.0;
        assert!(self.out() > 0, "a call just made is out");
        Some(id)
    }

    pub fn answered(&mut self) -> Option<Answer> {
        let answered = self.answers.try_recv();
        assert!(
            !matches!(answered, Err(TryRecvError::Disconnected)),
            "lune-mux is called as long as layouts await an answer"
        );
        let (id, answer) = answered.ok()?;
        assert!(self.out() > 0, "an answer is to a call that is out");
        assert_eq!(
            id.0,
            self.answered + 1,
            "lune-mux answers each call once, in the order asked"
        );
        self.answered = id.0;
        Some(answer)
    }
}

#[derive(Default)]
struct PreparedMake {
    artifact: Option<PathBuf>,
    warnings: McpWarnings,
}

#[derive(Default)]
struct McpCache {
    loaded_once: bool,
    config_path: Option<PathBuf>,
    config_stamp: Option<ConfigStamp>,
    loaded: LoadedMcp,
    canonical_mcp_dir: Option<(PathBuf, PathBuf)>,
}

impl McpCache {
    fn reload_config_from(&mut self, path: Option<&Path>) -> bool {
        let Some(path) = path else {
            if self.loaded_once && self.config_path.is_none() {
                return false;
            }
            self.loaded_once = true;
            self.config_path = None;
            self.config_stamp = None;
            self.loaded = LoadedMcp::default();
            return true;
        };
        let stamp = crate::mcp::stamp_of(path);
        if self.loaded_once
            && self.config_path.as_deref() == Some(path)
            && self.config_stamp == stamp
        {
            return false;
        }
        let stamped = crate::mcp::load_from_with_stamp(path);
        for warning in &stamped.loaded.warnings {
            log::say(&format!("config.toml: {warning}"));
        }
        self.loaded_once = true;
        self.config_path = Some(path.to_path_buf());
        self.config_stamp = stamped.stamp;
        self.loaded = stamped.loaded;
        true
    }

    fn canonical_mcp_dir(&mut self, runtime_dir: &Path) -> Option<PathBuf> {
        if let Some((cached_root, cached_dir)) = &self.canonical_mcp_dir
            && cached_root == runtime_dir
        {
            return Some(cached_dir.clone());
        }
        let canonical = crate::mcp::canonical_mcp_dir(runtime_dir)?;
        self.canonical_mcp_dir = Some((runtime_dir.to_path_buf(), canonical.clone()));
        Some(canonical)
    }

    fn prepare(
        &mut self,
        terminal: TerminalViewId,
        runs: &mut RunsOwned,
        context: &McpContext,
    ) -> PreparedMake {
        let McpContext::Enabled { project, mode } = context else {
            return PreparedMake::default();
        };
        let config_path = crate::mcp::default_config_path();
        self.prepare_with_paths(
            terminal,
            runs,
            project.as_deref(),
            *mode,
            config_path.as_deref(),
            || crate::folder::find().map_err(|error| error.to_string()),
        )
    }

    fn prepare_with_paths(
        &mut self,
        terminal: TerminalViewId,
        runs: &mut RunsOwned,
        project: Option<&str>,
        mode: McpMode,
        config_path: Option<&Path>,
        find_runtime: impl FnOnce() -> Result<PathBuf, String>,
    ) -> PreparedMake {
        let mut warnings = McpWarnings::default();
        match mode {
            McpMode::Launch => {
                let RunsOwned::Command { program, args, .. } = runs else {
                    return PreparedMake::default();
                };
                let Some(harness) = crate::mcp::harness_from_program(program) else {
                    return PreparedMake::default();
                };
                if crate::mcp::should_skip_injection(harness, args) {
                    return PreparedMake::default();
                }
                let runtime_dir = match find_runtime() {
                    Ok(dir) => dir,
                    Err(error) => {
                        warnings.launch.push(format!(
                            "{} opens without its MCP servers: {error}",
                            harness.program()
                        ));
                        return PreparedMake {
                            artifact: None,
                            warnings,
                        };
                    }
                };
                self.reload_config_from(config_path);
                let (_, artifact) = self.inject_into_args(
                    terminal,
                    harness,
                    args,
                    project,
                    &runtime_dir,
                    &mut warnings,
                );
                PreparedMake { artifact, warnings }
            }
            McpMode::Resume => {
                if matches!(runs, RunsOwned::Shell(_)) {
                    return PreparedMake::default();
                }
                let runtime_dir = match find_runtime() {
                    Ok(dir) => dir,
                    Err(error) => {
                        warnings
                            .troubles
                            .push(format!("mcp runtime dir on resume of {terminal}: {error}"));
                        return PreparedMake {
                            artifact: None,
                            warnings,
                        };
                    }
                };
                match runs {
                    RunsOwned::Shell(_) => PreparedMake::default(),
                    RunsOwned::Command { program, args, .. } => {
                        let Some(harness) = crate::mcp::harness_from_program(program) else {
                            return PreparedMake {
                                artifact: None,
                                warnings,
                            };
                        };
                        let canonical = self.canonical_mcp_dir(&runtime_dir);
                        let _ = crate::mcp::strip_ephemeral_mcp_args_with_canonical(
                            harness,
                            args,
                            &runtime_dir,
                            canonical.as_deref(),
                        );
                        if crate::mcp::should_skip_injection(harness, args) {
                            return PreparedMake {
                                artifact: None,
                                warnings,
                            };
                        }
                        self.reload_config_from(config_path);
                        let (_, artifact) = self.inject_into_args(
                            terminal,
                            harness,
                            args,
                            project,
                            &runtime_dir,
                            &mut warnings,
                        );
                        PreparedMake { artifact, warnings }
                    }
                    RunsOwned::ResumeInShell { argv, .. } => {
                        let program = argv.program().to_owned();
                        let Some(harness) = crate::mcp::harness_from_program(&program) else {
                            return PreparedMake {
                                artifact: None,
                                warnings,
                            };
                        };
                        let mut args = argv.args().to_vec();
                        let canonical = self.canonical_mcp_dir(&runtime_dir);
                        let stripped = crate::mcp::strip_ephemeral_mcp_args_with_canonical(
                            harness,
                            &mut args,
                            &runtime_dir,
                            canonical.as_deref(),
                        );
                        let (injected, mut artifact) =
                            if crate::mcp::should_skip_injection(harness, &args) {
                                (false, None)
                            } else {
                                self.reload_config_from(config_path);
                                self.inject_into_args(
                                    terminal,
                                    harness,
                                    &mut args,
                                    project,
                                    &runtime_dir,
                                    &mut warnings,
                                )
                            };
                        if stripped || injected {
                            let mut words = Vec::with_capacity(1 + args.len());
                            words.push(program);
                            words.extend(args);
                            match ResumeArgv::parse(words) {
                                Ok(updated) => *argv = updated,
                                Err(error) => {
                                    if let Some(path) = artifact.take() {
                                        crate::mcp::remove_ephemeral_file(&path);
                                    }
                                    warnings
                                        .troubles
                                        .push(format!("mcp argv on resume of {terminal}: {error}"));
                                }
                            }
                        }
                        PreparedMake { artifact, warnings }
                    }
                }
            }
        }
    }

    fn inject_into_args(
        &self,
        terminal: TerminalViewId,
        harness: Harness,
        args: &mut Vec<String>,
        project: Option<&str>,
        runtime_dir: &Path,
        warnings: &mut McpWarnings,
    ) -> (bool, Option<PathBuf>) {
        let project_name = project.and_then(|raw| ProjectName::parse(raw).ok());
        let lookup = |name: &str| std::env::var(name).ok();
        let prepared = match crate::mcp::prepare_from_registry(
            &self.loaded.registry,
            harness,
            project_name.as_ref(),
            runtime_dir,
            terminal.view().get(),
            &lookup,
        ) {
            Ok(prepared) => prepared,
            Err(error) => {
                warnings.launch.push(format!(
                    "{} opens without its MCP servers: {error}",
                    harness.program()
                ));
                return (false, None);
            }
        };
        if let Some(unsupported) = prepared.unsupported {
            log::say(&unsupported);
        }
        if let Some(skipped) = crate::mcp::skipped_warning(harness, &prepared.skipped) {
            warnings.launch.push(skipped);
        }
        if prepared.args.is_empty() {
            assert!(prepared.artifact.is_none());
            return (false, None);
        }
        lune_domain::projects::insert_harness_args(harness, args, &prepared.args);
        (true, prepared.artifact)
    }
}

fn run(
    calls: &Receiver<(CallId, Call)>,
    answered: &SyncSender<(CallId, Answer)>,
    wake: &SyncSender<Command>,
) {
    let mut mcp_cache = McpCache::default();
    for (id, call) in calls {
        if answered
            .send((id, answer(id, call, &mut mcp_cache)))
            .is_err()
        {
            return;
        }
        match wake.try_send(Command::Answered) {
            Ok(()) | Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {}
        }
    }
}

fn answer(id: CallId, call: Call, mcp_cache: &mut McpCache) -> Answer {
    match call {
        Call::Make {
            terminal,
            cwd,
            mut runs,
            codex_worktree,
            size,
            mcp,
        } => {
            let prepared = mcp_cache.prepare(terminal, &mut runs, &mcp);
            let key = Terminals::made_in_worktree(
                &cwd,
                runs.runs(),
                codex_worktree.as_ref(),
                tag(terminal.view()),
                size,
            );
            let mcp_artifact = if key.is_ok() {
                prepared.artifact
            } else {
                if let Some(path) = prepared.artifact {
                    crate::mcp::remove_ephemeral_file(&path);
                }
                None
            };
            Answer::Made {
                call: MakeCall(id),
                terminal,
                key: key.map_err(|failure| failure.to_string()),
                at: Instant::now(),
                mcp_artifact,
                mcp_warnings: prepared.warnings,
            }
        }
        Call::Close(shut) => Answer::Closed(CloseCall(id), closed(shut)),
        Call::Shut(shuts) => Answer::Shut(ShutCall(id), shut(&shuts)),
        Call::Reap(key) => {
            let reaped = Terminals.closed(key).map_err(|failure| failure.to_string());
            Answer::Reaped(ReapCall(id), reaped)
        }
        Call::Sleep(key) => {
            let slept = Terminals.closed(key).map_err(|failure| failure.to_string());
            Answer::Slept(SleepCall(id), slept)
        }
        Call::Tags => {
            let tags = Terminals.tags().map_err(|failure| failure.to_string());
            Answer::Tags(TagsCall(id), tags)
        }
    }
}

fn looked(shuts: &[Shut]) -> Result<Vec<(Tag, TerminalKey)>, String> {
    if shuts.iter().any(|shut| matches!(shut, Shut::Tagged(_))) {
        Terminals.tags().map_err(|failure| failure.to_string())
    } else {
        Ok(Vec::new())
    }
}

fn key_of(shut: Shut, tags: &[(Tag, TerminalKey)]) -> Option<TerminalKey> {
    match shut {
        Shut::Key(key) => Some(key),
        Shut::Tagged(view) => tags
            .iter()
            .find(|(tag, _)| tagged(tag) == Some(view))
            .map(|(_, key)| *key),
    }
}

fn closed(shut: Shut) -> Result<bool, Unclosed> {
    let tags = looked(slice::from_ref(&shut)).map_err(Unclosed::Unlooked)?;
    let Some(key) = key_of(shut, &tags) else {
        return Ok(false);
    };
    let closed = Terminals.closed(key);
    closed.map_err(|failure| Unclosed::Unshut(failure.to_string()))?;
    Ok(true)
}

fn shut(shuts: &[Shut]) -> Closed {
    assert!(
        shuts.len() <= VIEWS_MAX,
        "at most {VIEWS_MAX} views are kept"
    );
    let tags = match looked(shuts) {
        Ok(tags) => tags,
        Err(why) => return Closed::Unlooked(why),
    };
    let mut found = Vec::with_capacity(shuts.len());
    for &shut in shuts {
        let key = key_of(shut, &tags);
        if let Some(key) = key
            && let Err(failure) = Terminals.closed(key)
        {
            let why = failure.to_string();
            return Closed::Unshut { found, why };
        }
        found.push(key.is_some());
    }
    assert_eq!(
        found.len(),
        shuts.len(),
        "each terminal is closed, in order"
    );
    Closed::All(found)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    use lune_domain::projects::{Id, Projects};

    use super::*;

    fn test_terminal(n: u64) -> TerminalViewId {
        let projects = Projects::default();
        projects
            .fresh_terminal(&mut || Ok(Id::of(n).unwrap()))
            .unwrap()
    }

    fn write_private_config(path: &Path, content: &str) {
        fs::write(path, content).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }

    #[test]
    fn mcp_cache_parses_config_once_when_unchanged_and_reloads_on_change() {
        let scratch = tempfile::tempdir().unwrap();
        let config_path = scratch.path().join("config.toml");
        let runtime_dir = scratch.path().join("runtime");
        write_private_config(
            &config_path,
            r#"
[mcp.servers.alpha]
command = "npx"
args = ["-y", "alpha-server"]
"#,
        );

        let mut cache = McpCache::default();
        assert!(cache.reload_config_from(Some(&config_path)));

        for index in 1..=100u64 {
            assert!(
                !cache.reload_config_from(Some(&config_path)),
                "unchanged config.toml must not re-parse on launch {index}"
            );
            let mut runs = RunsOwned::Command {
                program: "claude".to_owned(),
                args: vec!["--model".to_owned(), "opus".to_owned()],
                env: MuxEnv::new(),
            };
            let prepared = cache.prepare_with_paths(
                test_terminal(index),
                &mut runs,
                None,
                McpMode::Launch,
                Some(&config_path),
                || Ok(runtime_dir.clone()),
            );
            assert_eq!(prepared.warnings, McpWarnings::default());
            let artifact = prepared.artifact.expect("claude launch writes artifact");
            let mode = fs::metadata(&artifact).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
            let json = fs::read_to_string(&artifact).unwrap();
            assert!(json.contains("\"alpha\""));
            assert!(!json.contains("\"beta\""));
            crate::mcp::remove_ephemeral_file(&artifact);
        }

        write_private_config(
            &config_path,
            r#"
[mcp.servers.alpha]
command = "npx"
args = ["-y", "alpha-server"]

[mcp.servers.beta]
url = "https://beta.example.com/mcp"
"#,
        );

        assert!(
            cache.reload_config_from(Some(&config_path)),
            "modified config.toml must trigger reload"
        );
        assert!(
            !cache.reload_config_from(Some(&config_path)),
            "second check after reload must hit cache"
        );

        let mut runs = RunsOwned::Command {
            program: "claude".to_owned(),
            args: Vec::new(),
            env: MuxEnv::new(),
        };
        let prepared = cache.prepare_with_paths(
            test_terminal(101),
            &mut runs,
            None,
            McpMode::Launch,
            Some(&config_path),
            || Ok(runtime_dir.clone()),
        );
        let artifact = prepared.artifact.expect("updated claude artifact");
        let json = fs::read_to_string(&artifact).unwrap();
        assert!(json.contains("\"alpha\""));
        assert!(json.contains("\"beta\""));
        crate::mcp::remove_ephemeral_file(&artifact);
    }

    #[test]
    fn mcp_cache_resume_strips_stale_ephemeral_args_with_cached_canonical_dir() {
        let scratch = tempfile::tempdir().unwrap();
        let config_path = scratch.path().join("config.toml");
        let real_parent = scratch.path().join("real-parent");
        let link_parent = scratch.path().join("link-parent");
        fs::create_dir_all(&real_parent).unwrap();
        symlink(&real_parent, &link_parent).unwrap();
        let real_runtime = real_parent.join("runtime");
        let link_runtime = link_parent.join("runtime");
        fs::create_dir_all(&real_runtime).unwrap();
        fs::set_permissions(&real_runtime, fs::Permissions::from_mode(0o700)).unwrap();
        write_private_config(
            &config_path,
            r#"
[mcp.servers.github]
command = "npx"
args = ["-y", "@modelcontextprotocol/server-github"]
"#,
        );

        let stale_canonical = fs::canonicalize(&real_runtime)
            .unwrap()
            .join("mcp")
            .join("claude-7-1-1.json");
        let mut cache = McpCache::default();

        for index in 1..=8u64 {
            let mut runs = RunsOwned::ResumeInShell {
                shell: crate::shells::your_shell(),
                kind: ShellKind::Posix,
                argv: ResumeArgv::parse(vec![
                    "claude".to_owned(),
                    "--mcp-config".to_owned(),
                    stale_canonical.display().to_string(),
                    "--resume".to_owned(),
                    format!("sess-{index}"),
                ])
                .unwrap(),
            };
            let prepared = cache.prepare_with_paths(
                test_terminal(index),
                &mut runs,
                None,
                McpMode::Resume,
                Some(&config_path),
                || Ok(link_runtime.clone()),
            );
            assert_eq!(prepared.warnings, McpWarnings::default());
            let artifact = prepared
                .artifact
                .expect("resumed claude writes fresh artifact");
            let RunsOwned::ResumeInShell { argv, .. } = runs else {
                panic!("resume stays ResumeInShell");
            };
            assert!(
                !argv
                    .args()
                    .iter()
                    .any(|arg| arg == &stale_canonical.display().to_string()),
                "stale ephemeral path must be stripped"
            );
            assert!(
                argv.args()
                    .iter()
                    .any(|arg| arg == &artifact.display().to_string()),
                "fresh ephemeral path must be injected"
            );
            crate::mcp::remove_ephemeral_file(&artifact);
        }
        assert!(cache.canonical_mcp_dir.is_some());

        let mut runs = RunsOwned::Command {
            program: "claude".to_owned(),
            args: vec!["--resume".to_owned(), "s".to_owned()],
            env: MuxEnv::new(),
        };
        let failed = cache.prepare_with_paths(
            test_terminal(9),
            &mut runs,
            None,
            McpMode::Resume,
            Some(&config_path),
            || Err("missing runtime dir".to_owned()),
        );
        assert!(failed.artifact.is_none());
        assert_eq!(failed.warnings.troubles.len(), 1);
        assert!(failed.warnings.troubles[0].contains("missing runtime dir"));
    }

    #[test]
    fn mcp_cache_disabled_performs_no_filesystem_access() {
        let mut cache = McpCache::default();
        let mut runs = RunsOwned::Command {
            program: "claude".to_owned(),
            args: vec!["--model".to_owned(), "opus".to_owned()],
            env: MuxEnv::new(),
        };
        let prepared = cache.prepare(test_terminal(1), &mut runs, &McpContext::Disabled);
        assert!(prepared.artifact.is_none());
        assert_eq!(prepared.warnings, McpWarnings::default());
        assert!(!cache.loaded_once);
        assert!(cache.canonical_mcp_dir.is_none());
    }
}

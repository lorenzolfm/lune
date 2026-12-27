use std::borrow::Borrow;
use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::env;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs::{self, File};
use std::hash::Hasher as _;
use std::io::{self, ErrorKind, Read as _};
use std::mem;
use std::num::{NonZeroU32, NonZeroUsize};
use std::ops::Bound;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError, TrySendError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use lune_domain::flows::GitOid;
use lune_domain::projects::{Dir, PATH_BYTES_MAX};
pub use lune_protocol::PATCH_BYTES_MAX;
use lune_protocol::diff::{ReadDiff, RelativePath, UntrackedFile};
use lune_protocol::git::{self, Changed, GitStatus, Head};
use lune_protocol::github::PullNumber;
use lune_protocol::said::Said;
use lune_protocol::watch::LocalVersion;
use lune_protocol::{UNTRACKED_BYTES_MAX, UNTRACKED_FILES_MAX, UNTRACKED_TOTAL_BYTES_MAX};
use notify::event::{CreateKind, ModifyKind, RemoveKind};
use notify::{Event, EventKind, PathsMut, RecommendedWatcher, RecursiveMode, Watcher};
use rustix::fs::{Mode, OFlags};
use rustix::io::Errno;

use crate::core::{self, FOLLOW_DIRS_MAX, FollowDirs, GitStatusStored};
use crate::log;
use crate::program::{self, Ran, Wanted};
use crate::watch::{self, Troubles};

const LIMIT: Duration = Duration::from_mins(1);

const PUSH_LIMIT: Duration = Duration::from_mins(3);

const REFLOG_TIPS_MAX: usize = 256;

const REFLOG_TIPS_MAX_ARG: &str = "-n256";

const TREE_DIRS_MAX: usize = 4096;

const UNTRACKED_PATHS_INSPECTED_MAX: usize = 1024;

const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

const GIT_FOLDERS_MAX: usize = 5;

const TREE_PATHS_MAX: usize = TREE_DIRS_MAX * 2 + GIT_FOLDERS_MAX;

const DIR_EVENTS_MAX: usize = 256;

const EVENT_PATHS_MAX: usize = 256;

const WATCHES_MAX: usize = FOLLOW_DIRS_MAX;

const PATH_ANCESTORS_MAX: usize = PATH_BYTES_MAX / 2 + 2;

const RECURSIVE_ADD_RETRIES: usize = 4;

const EDITS_RESTART_THE_STREAM: bool = cfg!(target_os = "macos");

const RELIST_ATTEMPTS_MAX: u8 = 4;

const REFRESHES_MAX: usize = 16;

const STATUS_WORKERS_MIN: usize = 4;

const STATUS_WORKERS_MAX: usize = 16;

const STATUS_CACHE_MAX: usize = 4096;

const SWEEP_REF_TTL: Duration = Duration::from_secs(5);

const WATCH_AGAIN: Duration = Duration::from_secs(30);

const BRANCH_REFS_MAX: usize = 3;

const DEFAULTS_CONSULTED_MAX: usize = DEFAULTS_COUNT + 1;

const WANTED_REFS_MAX: usize = BRANCH_REFS_MAX + DEFAULTS_CONSULTED_MAX;

pub(crate) const REFRESH_WAIT_MAX: Duration = Duration::from_secs(5);

const _: () = assert!(program::SAID_MAX <= u32::MAX as u64);
const _: () = assert!(UNTRACKED_PATHS_INSPECTED_MAX >= UNTRACKED_FILES_MAX);
const _: () =
    assert!(PATCH_BYTES_MAX + UNTRACKED_TOTAL_BYTES_MAX < lune_protocol::RPC_MESSAGE_BYTES_MAX);
const _: () = assert!(TREE_DIRS_MAX > 0);
const _: () = assert!(GIT_FOLDERS_MAX == 5);
const _: () = assert!(TREE_PATHS_MAX > TREE_DIRS_MAX);
const _: () = assert!(DIR_EVENTS_MAX > 0);
const _: () = assert!(EVENT_PATHS_MAX > 0);
const _: () = assert!(WATCHES_MAX == FOLLOW_DIRS_MAX);
const _: () = assert!(WATCHES_MAX <= u32::MAX as usize);
const _: () = assert!(PATH_ANCESTORS_MAX > 0);
const _: () = assert!(RECURSIVE_ADD_RETRIES > 0);
const _: () = assert!(RELIST_ATTEMPTS_MAX > 0);
const _: () = assert!(WATCH_AGAIN.as_millis() > crate::GIT_STATUS_SWEEP.as_millis());
const _: () = assert!(REFRESHES_MAX > 0);
const _: () = assert!(STATUS_WORKERS_MIN >= 2);
const _: () = assert!(STATUS_WORKERS_MIN <= STATUS_WORKERS_MAX);
const _: () = assert!(STATUS_WORKERS_MAX <= FOLLOW_DIRS_MAX);
const _: () = assert!(STATUS_CACHE_MAX > 0);
const _: () = assert!(!REFRESH_WAIT_MAX.is_zero());
const _: () = assert!(REFRESH_WAIT_MAX.as_nanos() <= LIMIT.as_nanos());
const _: () = assert!(REFLOG_TIPS_MAX > 0);

pub const REPOSITORY_VARS: [&str; 13] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_IMPLICIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_CONFIG",
    "GIT_GRAFT_FILE",
    "GIT_NO_REPLACE_OBJECTS",
    "GIT_REPLACE_REF_BASE",
    "GIT_SHALLOW_FILE",
    "GIT_PREFIX",
];

pub fn local(command: &mut Command) -> &mut Command {
    for repository in REPOSITORY_VARS {
        command.env_remove(repository);
    }
    command
}

const HARDENED: [&str; 4] = [
    "-c",
    "core.fsmonitor=false",
    "-c",
    "safe.bareRepository=explicit",
];

fn hardened() -> Command {
    let mut git = Command::new("git");
    local(git.args(HARDENED)).env("GIT_TERMINAL_PROMPT", "0");
    git
}

fn read_by_luned(git: &mut Command) -> &mut Command {
    git.env("GIT_OPTIONAL_LOCKS", "0").env("LC_ALL", "C")
}

pub use lune_domain::git::{OsDir, ShortBranch};

pub struct Git {
    command: Command,
    words: Vec<OsString>,
}

impl Git {
    #[must_use]
    pub fn at(dir: impl AsRef<OsStr>, command: &'static str) -> Git {
        let mut git = hardened();
        git.arg("-C").arg(dir);
        Git {
            command: git,
            words: vec![command.into()],
        }
    }

    #[must_use]
    pub fn of(common: &OsDir, command: &'static str) -> Git {
        let mut git = hardened();
        let mut git_dir = OsString::from("--git-dir=");
        git_dir.push(common.as_str());
        git.arg(git_dir).current_dir("/");
        Git {
            command: git,
            words: vec![command.into()],
        }
    }

    pub fn arg(&mut self, word: &'static str) -> &mut Git {
        self.words.push(word.into());
        self
    }

    pub fn args(&mut self, words: impl IntoIterator<Item = &'static str>) -> &mut Git {
        self.words.extend(words.into_iter().map(OsString::from));
        self
    }

    pub fn branch_ref(&mut self, branch: &str) -> &mut Git {
        self.words.push(format!("refs/heads/{branch}").into());
        self
    }

    pub fn orphan_branch(&mut self, branch: &NamedBranch) -> &mut Git {
        assert!(
            !branch.as_str().starts_with('-'),
            "an orphan branch name never starts with a dash"
        );
        self.words.push("--orphan".into());
        self.words.push("-b".into());
        self.words.push(branch.as_str().into());
        self
    }

    pub fn create_branch(&mut self, branch: &NamedBranch) -> &mut Git {
        self.words.push("-b".into());
        self.words.push(branch.as_str().into());
        self
    }

    pub fn upstream(&mut self, tracked: &str) -> &mut Git {
        self.words
            .push(format!("--set-upstream-to={tracked}").into());
        self
    }

    pub fn leased(&mut self, branch: &ShortBranch, lease: Lease<'_>) -> &mut Git {
        let expect = match lease {
            Lease::At(oid) => oid.as_str(),
            Lease::Absent => "",
        };
        self.words
            .push(format!("--force-with-lease=refs/heads/{branch}:{expect}").into());
        self
    }

    fn leased_claim(&mut self, claim: &ClaimRef, lease: Lease<'_>) -> &mut Git {
        let expect = match lease {
            Lease::At(oid) => oid.as_str(),
            Lease::Absent => "",
        };
        self.words
            .push(format!("--force-with-lease={claim}:{expect}").into());
        self
    }

    fn root_commit_args(&mut self, tree: &GitOid, message: &str) -> &mut Git {
        assert!(
            !message.contains('\0'),
            "commit message contains no NUL bytes"
        );
        self.words.push("-m".into());
        self.words.push(message.into());
        self.words.push(tree.as_str().into());
        self
    }

    fn written_by_lune(&mut self) -> &mut Git {
        for (name, email) in [
            ("GIT_AUTHOR_NAME", "GIT_AUTHOR_EMAIL"),
            ("GIT_COMMITTER_NAME", "GIT_COMMITTER_EMAIL"),
        ] {
            self.command.env(name, "lune").env(email, "lune@localhost");
        }
        self
    }

    fn merge_base_oid(&mut self, oid: &GitOid) -> &mut Git {
        self.words.push(format!("--merge-base={oid}").into());
        self
    }

    fn commit_tree_args(&mut self, tree: &GitOid, parent: &GitOid, message: &str) -> &mut Git {
        assert!(
            !message.contains('\0'),
            "commit message contains no NUL bytes"
        );
        self.words.push("-p".into());
        self.words.push(parent.as_str().into());
        self.words.push("-m".into());
        self.words.push(message.into());
        self.words.push(tree.as_str().into());
        self
    }

    fn set_upstream_to(&mut self, tracking_ref: &str) -> &mut Git {
        assert!(
            !tracking_ref.is_empty() && !tracking_ref.contains('\0'),
            "upstream tracking ref is non-empty and has no NUL"
        );
        self.words
            .push(format!("--set-upstream-to={tracking_ref}").into());
        self
    }

    pub fn editing_nothing(&mut self) -> &mut Git {
        self.command
            .env("GIT_EDITOR", ":")
            .env("GIT_SEQUENCE_EDITOR", ":");
        self
    }

    pub fn saying_in_english(&mut self) -> &mut Git {
        self.command.env("LC_ALL", "C");
        self
    }

    fn fetching_nothing_lazily(&mut self) -> &mut Git {
        self.command.env("GIT_NO_LAZY_FETCH", "1");
        self
    }

    pub fn configured(&mut self, pairs: &[(&'static str, &'static str)]) -> &mut Git {
        for (key, value) in pairs {
            self.command.arg("-c").arg(format!("{key}={value}"));
        }
        self
    }

    #[must_use]
    pub fn named<I, S>(mut self, names: I) -> Named
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.command.args(&self.words);
        let mut names = names.into_iter().peekable();
        if names.peek().is_some() {
            self.command.arg("--end-of-options").args(names);
        }
        Named(self.command)
    }

    #[must_use]
    pub fn paths<I, S>(mut self, paths: I) -> Named
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.command.args(&self.words);
        let mut paths = paths.into_iter().peekable();
        if paths.peek().is_some() {
            self.command
                .env("GIT_LITERAL_PATHSPECS", "1")
                .arg("--")
                .args(paths);
        }
        Named(self.command)
    }

    pub fn run(self, limit: Duration) -> io::Result<Ran> {
        self.named(std::iter::empty::<&str>()).run(limit)
    }
}

pub struct Named(Command);

impl Named {
    pub fn run(mut self, limit: Duration) -> io::Result<Ran> {
        #[cfg(test)]
        record_git_spawn(&self.0);
        program::run(read_by_luned(&mut self.0), limit)
    }

    pub fn run_while(mut self, limit: Duration, wanted: &Wanted) -> io::Result<Option<Ran>> {
        #[cfg(test)]
        record_git_spawn(&self.0);
        program::run_while(read_by_luned(&mut self.0), limit, wanted)
    }

    pub fn run_prefix(mut self, limit: Duration, most: u64) -> io::Result<(Ran, u64)> {
        program::run_prefix(read_by_luned(&mut self.0), limit, most)
    }

    pub fn run_alone(mut self, limit: Duration) -> io::Result<Ran> {
        program::run_alone(&mut self.0, limit)
    }

    pub fn run_reading(mut self, limit: Duration, stdin: Stdio) -> io::Result<Ran> {
        program::run_reading(read_by_luned(&mut self.0), limit, stdin)
    }

    pub fn run_alone_reading(mut self, limit: Duration, stdin: Stdio) -> io::Result<Ran> {
        program::run_alone_reading(&mut self.0, limit, stdin)
    }
}

#[cfg(test)]
pub struct ScratchPeers {
    folder: tempfile::TempDir,
    work: PathBuf,
    bot: PathBuf,
    bare: PathBuf,
}

#[cfg(test)]
impl ScratchPeers {
    pub fn with_feat_behind_main() -> Self {
        let folder = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(folder.path()).unwrap();
        let peers = Self {
            work: root.join("work"),
            bot: root.join("bot"),
            bare: root.join("origin.git"),
            folder,
        };
        let bare = peers.bare.to_str().unwrap();
        scratch(&root, &["init", "--bare", "-q", "-b", "main", bare]).unwrap();
        scratch(&root, &["clone", "-q", bare, peers.work.to_str().unwrap()]).unwrap();
        for (key, value) in [
            ("user.name", "t"),
            ("user.email", "t@t"),
            ("commit.gpgsign", "false"),
            ("core.hooksPath", "/dev/null"),
            ("core.fsmonitor", "false"),
        ] {
            scratch(&peers.work, &["config", key, value]).unwrap();
        }
        Self::commits(&peers.work, "README", "v1\n");
        scratch(&peers.work, &["push", "-q", "-u", "origin", "main"]).unwrap();
        scratch(&peers.work, &["switch", "-q", "-c", "feat"]).unwrap();
        Self::commits(&peers.work, "feat.txt", "one\n");
        scratch(&peers.work, &["push", "-q", "-u", "origin", "feat"]).unwrap();
        scratch(&root, &["clone", "-q", bare, peers.bot.to_str().unwrap()]).unwrap();
        Self::commits(&peers.bot, "README", "v2\n");
        scratch(&peers.bot, &["push", "-q", "origin", "main"]).unwrap();
        scratch(&peers.bot, &["switch", "-q", "feat"]).unwrap();
        peers
    }

    fn commits(at: &Path, file: &str, text: &str) -> GitOid {
        fs::write(at.join(file), text).unwrap();
        scratch(at, &["add", file]).unwrap();
        scratch(at, &["commit", "-q", "-m", file]).unwrap();
        head_oid(&Dir::parse(at.to_str().unwrap()).unwrap()).unwrap()
    }

    pub fn work_dir(&self) -> Dir {
        Dir::parse(self.work.to_str().unwrap()).unwrap()
    }

    pub fn work_commits(&self, file: &str, text: &str) -> GitOid {
        Self::commits(&self.work, file, text)
    }

    pub fn bot_commits(&self, file: &str, text: &str) -> GitOid {
        let head = Self::commits(&self.bot, file, text);
        scratch(&self.bot, &["push", "-q", "origin", "feat"]).unwrap();
        head
    }

    pub fn bot_merges_main(&self) -> GitOid {
        scratch(&self.bot, &["merge", "-q", "--no-edit", "main"]).unwrap();
        scratch(&self.bot, &["push", "-q", "origin", "feat"]).unwrap();
        self.remote_feat()
    }

    pub fn remote_feat(&self) -> GitOid {
        let said = scratch(
            self.folder.path(),
            &[
                "--git-dir",
                self.bare.to_str().unwrap(),
                "rev-parse",
                "refs/heads/feat",
            ],
        )
        .unwrap();
        GitOid::parse(String::from_utf8(said).unwrap().trim()).unwrap()
    }
}

#[cfg(test)]
pub(crate) fn scratch(dir: impl AsRef<OsStr>, args: &[&str]) -> Result<Vec<u8>, String> {
    let dir = dir.as_ref();
    assert!(!dir.is_empty(), "git scratch requires a working directory");
    assert!(
        !args.is_empty(),
        "git scratch requires at least one argument"
    );
    let mut git = hardened();
    read_by_luned(&mut git)
        .arg("-C")
        .arg(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(["-c", "maintenance.auto=false", "-c", "core.fsync=none"])
        .args(args);
    let ran = program::run(&mut git, LIMIT).map_err(|error| format!("git {args:?}: {error}"))?;
    ran.answer().map_err(|why| format!("git {args:?}: {why}"))
}

pub fn configured<'a>(command: &'a mut Command, pairs: &[(&str, &str)]) -> &'a mut Command {
    let Some(first) = config_count(env::var_os("GIT_CONFIG_COUNT").as_deref()) else {
        return command;
    };
    for (at, (key, value)) in pairs.iter().enumerate() {
        command.env(format!("GIT_CONFIG_KEY_{}", first + at), key);
        command.env(format!("GIT_CONFIG_VALUE_{}", first + at), value);
    }
    command.env("GIT_CONFIG_COUNT", (first + pairs.len()).to_string())
}

fn config_count(inherited: Option<&OsStr>) -> Option<usize> {
    match inherited {
        None => Some(0),
        Some(count) if count.is_empty() => Some(0),
        Some(count) => count.to_str()?.parse().ok(),
    }
}

struct Stands {
    status: GitStatus,
    uncounted: Option<String>,
    refs: WantedRefs,
}

impl Stands {
    fn uncounted(status: GitStatus) -> Stands {
        Stands {
            status,
            uncounted: None,
            refs: WantedRefs::All,
        }
    }
}

type Stood = Result<Stands, String>;

struct OwnedListed {
    oid: String,
    symref: Option<String>,
    upstream: Option<String>,
}

struct RefSnapshot {
    sweep_gen: u64,
    refs: Arc<HashMap<String, OwnedListed>>,
}

struct RefSlot {
    snapshot: Option<RefSnapshot>,
    loading_gen: Option<u64>,
}

enum Cached<T> {
    Miss,
    Hit(T),
}

#[derive(Default)]
struct StatusCache {
    merge_bases: Mutex<HashMap<(AbsPath, String, String), Option<String>>>,
    clean_changed: Mutex<HashMap<(AbsPath, String, String), Option<Changed>>>,
    ref_snapshots: Mutex<HashMap<AbsPath, RefSlot>>,
    ref_ready: Condvar,
}

impl StatusCache {
    fn merge_base(&self, common: &AbsPath, head: &str, base: &str) -> Cached<Option<String>> {
        let guard = locked(&self.merge_bases);
        match guard.get(&(common.clone(), head.to_owned(), base.to_owned())) {
            Some(fork) => Cached::Hit(fork.clone()),
            None => Cached::Miss,
        }
    }

    fn remember_merge_base(&self, common: &AbsPath, head: &str, base: &str, fork: Option<String>) {
        let mut guard = locked(&self.merge_bases);
        if guard.len() >= STATUS_CACHE_MAX {
            guard.clear();
        }
        guard.insert((common.clone(), head.to_owned(), base.to_owned()), fork);
    }

    fn clean_changed(&self, common: &AbsPath, head: &str, fork: &str) -> Cached<Option<Changed>> {
        let guard = locked(&self.clean_changed);
        match guard.get(&(common.clone(), head.to_owned(), fork.to_owned())) {
            Some(changed) => Cached::Hit(*changed),
            None => Cached::Miss,
        }
    }

    fn remember_clean_changed(
        &self,
        common: &AbsPath,
        head: &str,
        fork: &str,
        changed: Option<Changed>,
    ) {
        let mut guard = locked(&self.clean_changed);
        if guard.len() >= STATUS_CACHE_MAX {
            guard.clear();
        }
        guard.insert((common.clone(), head.to_owned(), fork.to_owned()), changed);
    }

    fn sweep_refs(
        &self,
        common: &AbsPath,
        sweep_gen: u64,
        bases: &[String],
    ) -> Result<Arc<HashMap<String, OwnedListed>>, String> {
        let mut guard = locked(&self.ref_snapshots);
        loop {
            if let Some(slot) = guard.get(common) {
                if let Some(snapshot) = &slot.snapshot
                    && snapshot.sweep_gen == sweep_gen
                {
                    return Ok(Arc::clone(&snapshot.refs));
                }
                if slot.loading_gen == Some(sweep_gen) {
                    guard = self
                        .ref_ready
                        .wait(guard)
                        .expect("git status ref snapshot mutex poisoned");
                    continue;
                }
            }
            if guard.len() >= STATUS_CACHE_MAX && !guard.contains_key(common) {
                guard.clear();
            }
            let slot = guard.entry(common.clone()).or_insert(RefSlot {
                snapshot: None,
                loading_gen: None,
            });
            slot.loading_gen = Some(sweep_gen);
            break;
        }
        drop(guard);

        let fetched = fetch_common_refs(common, bases);

        let mut guard = locked(&self.ref_snapshots);
        if let Some(slot) = guard.get_mut(common) {
            if slot.loading_gen == Some(sweep_gen) {
                slot.loading_gen = None;
            }
            if let Ok(ref refs) = fetched {
                slot.snapshot = Some(RefSnapshot {
                    sweep_gen,
                    refs: Arc::clone(refs),
                });
            }
        }
        self.ref_ready.notify_all();
        fetched
    }
}

fn fetch_common_refs(
    common: &AbsPath,
    bases: &[String],
) -> Result<Arc<HashMap<String, OwnedListed>>, String> {
    let common_dir = common
        .to_str()
        .ok_or_else(|| format!("{} is not valid utf-8", common.display()))
        .and_then(OsDir::parse)?;
    let mut listing = vec!["refs/heads"];
    listing.extend(
        bases
            .iter()
            .map(String::as_str)
            .filter(|name| !name.starts_with("refs/heads/")),
    );
    let mut git = Git::of(&common_dir, "for-each-ref");
    git.arg(LISTING).fetching_nothing_lazily();
    let listed = git
        .named(&listing)
        .run(LIMIT)
        .map_err(|error| format!("git could not be run: {error}"))?;
    let listed = listed
        .answer()
        .map_err(|why| format!("git for-each-ref said {why}"))?;
    let listed = String::from_utf8_lossy(&listed);
    let parsed = refs(&listed)
        .into_iter()
        .map(|(name, item)| {
            (
                name.to_owned(),
                OwnedListed {
                    oid: item.oid.to_owned(),
                    symref: item.symref.map(str::to_owned),
                    upstream: item.upstream.map(str::to_owned),
                },
            )
        })
        .collect();
    Ok(Arc::new(parsed))
}

struct StatusHints<'a> {
    head_oid: Option<&'a str>,
    clean: bool,
}

fn parse_status_hints(stdout: &str) -> StatusHints<'_> {
    let mut head_oid = None;
    let mut clean = true;
    for line in stdout.lines() {
        if let Some(oid) = line.strip_prefix("# branch.oid ") {
            if oid != "(initial)" && !oid.is_empty() {
                head_oid = Some(oid);
            }
        } else if !line.starts_with("# ") && !line.starts_with("? ") {
            clean = false;
        }
    }
    StatusHints { head_oid, clean }
}

#[derive(Clone, Copy, Default)]
struct CountContext<'a> {
    common: Option<&'a AbsPath>,
    own: Option<&'a AbsPath>,
    cache: Option<&'a StatusCache>,
    refs_gen: Option<u64>,
    head_oid: Option<&'a str>,
    clean: bool,
    is_rebasing: bool,
}

#[cfg(test)]
fn status(dir: &Dir, kind: PlacedKind, common: Option<&AbsPath>) -> Stood {
    status_with_cache(dir, kind, common, None, None, None)
}

fn status_with_cache(
    dir: &Dir,
    kind: PlacedKind,
    common: Option<&AbsPath>,
    own: Option<&AbsPath>,
    cache: Option<&StatusCache>,
    refs_gen: Option<u64>,
) -> Stood {
    let mut git = Git::at(dir, "status");
    git.args(git::STATUS);
    let ran = git
        .run(LIMIT)
        .map_err(|error| format!("git status in {dir} could not be run: {error}"))?;
    let said = match ran {
        Ran::Stuck => return Err(format!("git status in {dir} did not answer in time")),
        ended @ Ran::Ended { .. } => ended.answer(),
    };
    let told = common.and_then(AbsPath::to_str).filter(|_| said.is_ok());
    let repository = match told {
        Some(common) => Some(holder_said(common)?),
        None => holder_of(dir)?,
    };
    let Some(repository) = repository else {
        return Ok(Stands::uncounted(GitStatus::Outside));
    };
    match (said, kind) {
        (Ok(stdout), _) => {
            let text = String::from_utf8_lossy(&stdout);
            let hints = parse_status_hints(&text);
            GitStatus::parse(&text, repository)
                .map(|mut status| {
                    let base_ctx = CountContext {
                        common,
                        own,
                        cache,
                        refs_gen,
                        head_oid: hints.head_oid,
                        clean: hints.clean,
                        is_rebasing: false,
                    };
                    let (uncounted, refs) = match &mut status {
                        GitStatus::Checkout { head, .. } => match head {
                            Head::Branch { name, changed, .. } => {
                                counted_with_cache(dir, name.as_str(), changed, base_ctx)
                            }
                            Head::Rebasing { name, changed } => counted_with_cache(
                                dir,
                                name.as_str(),
                                changed,
                                CountContext {
                                    is_rebasing: true,
                                    ..base_ctx
                                },
                            ),
                            Head::Detached => match rebasing(dir) {
                                Ok(None) => (None, WantedRefs::Only(ReadRefs::detached())),
                                Ok(Some(name)) => {
                                    let mut changed = None;
                                    let counted = counted_with_cache(
                                        dir,
                                        name.as_str(),
                                        &mut changed,
                                        CountContext {
                                            is_rebasing: true,
                                            ..base_ctx
                                        },
                                    );
                                    *head = Head::Rebasing { name, changed };
                                    counted
                                }
                                Err(why) => (
                                    Some(format!(
                                        "git in {dir} did not say which branch is being rebased: {why}"
                                    )),
                                    WantedRefs::All,
                                ),
                            },
                        },
                        GitStatus::Outside | GitStatus::NoCheckout { .. } => {
                            (None, WantedRefs::All)
                        }
                    };
                    Stands {
                        status,
                        uncounted,
                        refs,
                    }
                })
                .map_err(|why| format!("git status in {dir} said {why}"))
        }
        (Err(_), PlacedKind::Outside) => {
            Ok(Stands::uncounted(GitStatus::NoCheckout { repository }))
        }
        (Err(why), PlacedKind::In | PlacedKind::Unsaid) => {
            Err(format!("git status in {dir} said {why}"))
        }
    }
}

const HEAD_NAMES: [&str; 2] = ["rebase-merge/head-name", "rebase-apply/head-name"];

pub(crate) const HEAD_NAME_BYTES_MAX: u64 = 4096;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum WorktreeBranch {
    CheckedOut(Said),
    Rebasing(Said),
}

impl WorktreeBranch {
    pub(crate) fn name(&self) -> &Said {
        match self {
            WorktreeBranch::CheckedOut(branch) | WorktreeBranch::Rebasing(branch) => branch,
        }
    }
}

pub(crate) fn branch_or_rebasing(dir: &Dir) -> Result<Option<WorktreeBranch>, String> {
    if let Some(branch) = branch(dir)? {
        return Ok(Some(WorktreeBranch::CheckedOut(branch)));
    }
    if let Some(branch) = rebasing(dir)? {
        return Ok(Some(WorktreeBranch::Rebasing(branch)));
    }
    Ok(branch(dir)?.map(WorktreeBranch::CheckedOut))
}

pub(crate) fn rebasing(dir: &Dir) -> Result<Option<Said>, String> {
    let asked = ["--git-path", HEAD_NAMES[0], "--git-path", HEAD_NAMES[1]];
    let said = says(dir, "rev-parse", &asked, &[] as &[&str])?;
    let paths: Vec<&str> = said.lines().collect();
    if paths.len() != HEAD_NAMES.len() {
        return Err(format!(
            "git rev-parse --git-path said {} paths of {}",
            paths.len(),
            HEAD_NAMES.len()
        ));
    }
    for path in paths {
        let path = dir.as_path().join(path);
        let file = match File::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(format!("{} does not open: {error}", path.display())),
        };
        let mut named = String::new();
        file.take(HEAD_NAME_BYTES_MAX + 1)
            .read_to_string(&mut named)
            .map_err(|error| format!("{} does not read: {error}", path.display()))?;
        let named_bytes = u64::try_from(named.len()).expect("a file's length fits u64");
        if named_bytes > HEAD_NAME_BYTES_MAX {
            return Err(format!(
                "{} holds more than {HEAD_NAME_BYTES_MAX} bytes",
                path.display()
            ));
        }
        let branch = named.trim_end().strip_prefix("refs/heads/");
        return Ok(branch.and_then(|branch| Said::new(branch.to_owned())));
    }
    Ok(None)
}

const REFS: &str = "refs/";

const STASH_REF: &str = "refs/stash";

fn counted_with_cache(
    dir: &Dir,
    branch: &str,
    count: &mut Option<Changed>,
    ctx: CountContext<'_>,
) -> (Option<String>, WantedRefs) {
    match head_changed_with_cache(dir, branch, ctx) {
        Ok(Counted { lines, refs }) => {
            *count = lines;
            (None, refs)
        }
        Err(why) => {
            *count = None;
            let why = format!("git in {dir} did not count {branch}'s lines: {why}");
            (Some(why), WantedRefs::All)
        }
    }
}

fn holder_of(dir: &Dir) -> Result<Option<Said>, String> {
    match common(dir) {
        Common::Of(common) => holder_said(common.as_str()).map(Some),
        Common::NoRepository | Common::Gone => Ok(None),
        Common::BareUnread(bare) => Err(format!("{dir} is in {}", Common::bare_unread(&bare))),
        Common::Unsaid(why) => Err(format!(
            "git did not say what repository {dir} is in: {why}"
        )),
    }
}

fn holder_said(common: &str) -> Result<Said, String> {
    holder(common)
        .and_then(Said::new)
        .ok_or_else(|| format!("no directory holds the repository {common}"))
}

const IN_NO_REPOSITORY: &str = "fatal: not a git repository (or any ";

pub const BARE_UNREAD: &str = "fatal: cannot use bare repository ";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Common {
    Of(OsDir),
    NoRepository,
    BareUnread(OsDir),
    Gone,
    Unsaid(String),
}

impl Common {
    #[must_use]
    pub fn of(answer: Result<Vec<u8>, String>) -> Common {
        match answer.map(one_line) {
            Ok(Some(common)) => OsDir::parse(&common).map_or_else(Common::Unsaid, Common::Of),
            Ok(None) => Common::Unsaid("it named no directory".to_owned()),
            Err(why) if why.starts_with(IN_NO_REPOSITORY) => Common::NoRepository,
            Err(why) if directory_gone(why.as_bytes()) => Common::Gone,
            Err(why) => bare_unread(&why).map_or(Common::Unsaid(why), Common::BareUnread),
        }
    }

    #[must_use]
    pub fn bare_unread(bare: &OsDir) -> String {
        format!("the bare repository {bare}, which git opens only when named")
    }
}

fn bare_unread(why: &str) -> Option<OsDir> {
    let named = why.strip_prefix(BARE_UNREAD)?.strip_prefix('\'')?;
    let (bare, _) = named.rsplit_once("' (")?;
    OsDir::parse(bare).ok()
}

#[must_use]
pub fn common(dir: &Dir) -> Common {
    common_within(dir, LIMIT)
}

pub(crate) fn common_dir(dir: &Dir) -> Result<OsDir, String> {
    match common(dir) {
        Common::Of(common) => Ok(common),
        Common::NoRepository => Err(format!("{dir} is in no repository")),
        Common::BareUnread(bare) => Err(format!("{dir} is in {}", Common::bare_unread(&bare))),
        Common::Gone => Err(format!("{dir} is gone")),
        Common::Unsaid(why) => Err(format!(
            "git did not say what repository {dir} is in: {why}"
        )),
    }
}

#[must_use]
pub fn common_within(dir: &Dir, limit: Duration) -> Common {
    let mut git = Git::at(dir, "rev-parse");
    git.args(["--path-format=absolute", "--git-common-dir"]);
    let ran = git.run(limit);
    Common::of(
        ran.map_err(|error| format!("it could not be run: {error}"))
            .and_then(Ran::answer),
    )
}

#[must_use]
pub fn directory_gone(stderr: &[u8]) -> bool {
    stderr.starts_with(b"fatal: cannot change to ")
        && stderr
            .trim_ascii_end()
            .ends_with(b": No such file or directory")
}

#[must_use]
pub fn one_line(said: Vec<u8>) -> Option<String> {
    let said = String::from_utf8(said).ok()?;
    Some(said.strip_suffix('\n')?.to_owned()).filter(|said| !said.is_empty())
}

pub fn holder(common: &str) -> Option<String> {
    let common = Path::new(common);
    let hidden = common.file_name()?.to_str()?.starts_with('.');
    let holder = if hidden { common.parent()? } else { common };
    holder.to_str().map(str::to_owned)
}

pub fn branch(dir: &Dir) -> Result<Option<Said>, String> {
    branch_within(dir, LIMIT)
}

pub fn branch_within(dir: &Dir, limit: Duration) -> Result<Option<Said>, String> {
    pointed(|command| Git::at(dir, command), Symbolic::Head, limit)
        .map_err(|why| format!("in {dir}: {why}"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Symbolic<'a> {
    Head,
    RemoteHead(&'a str),
}

impl Symbolic<'_> {
    fn name(self) -> String {
        match self {
            Symbolic::Head => "HEAD".to_owned(),
            Symbolic::RemoteHead(remote) => format!("refs/remotes/{remote}/HEAD"),
        }
    }

    fn folder(self) -> String {
        match self {
            Symbolic::Head => "refs/heads/".to_owned(),
            Symbolic::RemoteHead(remote) => format!("refs/remotes/{remote}/"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RemoteName(String);

impl RemoteName {
    pub fn parse(raw: &str) -> Result<Self, String> {
        if raw.is_empty() {
            return Err("remote name is empty".to_owned());
        }
        if raw == "." || raw.chars().any(char::is_control) {
            return Err(format!("{raw:?} is no remote name"));
        }
        Ok(Self(raw.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for RemoteName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<RemoteName> for String {
    fn from(remote: RemoteName) -> Self {
        remote.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lease<'a> {
    At(&'a GitOid),
    Absent,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NamedBranch(String);

impl NamedBranch {
    pub fn parse(dir: &Dir, name: &str, limit: Duration) -> Result<Option<NamedBranch>, String> {
        Self::check(Git::at(dir, "check-ref-format"), name, limit)
    }

    pub fn parse_of(
        common: &OsDir,
        name: &str,
        limit: Duration,
    ) -> Result<Option<NamedBranch>, String> {
        Self::check(Git::of(common, "check-ref-format"), name, limit)
    }

    fn check(mut git: Git, name: &str, limit: Duration) -> Result<Option<NamedBranch>, String> {
        if name == "HEAD" || name.starts_with('-') {
            return Ok(None);
        }
        git.branch_ref(name);
        let ran = git
            .run(limit)
            .map_err(|error| format!("git check-ref-format could not be run: {error}"))?;
        match ran {
            Ran::Ended { status, .. } => {
                if status.success() {
                    assert!(
                        !name.starts_with('-'),
                        "a named branch never starts with a dash"
                    );
                    Ok(Some(NamedBranch(name.to_owned())))
                } else {
                    Ok(None)
                }
            }
            Ran::Stuck => Err("git check-ref-format did not end in time".to_owned()),
        }
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for NamedBranch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

pub fn point(
    git: impl FnOnce(&'static str) -> Git,
    symbolic: Symbolic<'_>,
    branch: &NamedBranch,
    limit: Duration,
) -> Result<(), String> {
    let name = symbolic.name();
    let at = format!("{}{branch}", symbolic.folder());
    let asked = format!("git symbolic-ref {name} {at}");
    let ran = git("symbolic-ref")
        .named([&name, &at])
        .run(limit)
        .map_err(|error| format!("{asked} could not be run: {error}"))?;
    ran.answer()
        .map(drop)
        .map_err(|why| format!("{asked}: {why}"))
}

pub fn pointed(
    git: impl FnOnce(&'static str) -> Git,
    symbolic: Symbolic<'_>,
    limit: Duration,
) -> Result<Option<Said>, String> {
    let name = symbolic.name();
    let mut git = git("symbolic-ref");
    git.arg("--quiet");
    let asked = format!("git symbolic-ref {name}");
    let ran = git
        .named([&name])
        .run(limit)
        .map_err(|error| format!("{asked} could not be run: {error}"))?;
    let said = match ran {
        Ran::Ended { status, .. } if status.code() == Some(1) => return Ok(None),
        ran => ran.answer().map_err(|why| format!("{asked}: {why}"))?,
    };
    let said = one_line(said).ok_or_else(|| format!("{asked} said no one line"))?;
    let pointed = said
        .strip_prefix(&symbolic.folder())
        .and_then(|pointed| Said::new(pointed.to_owned()));
    Ok(pointed)
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Counted {
    pub(crate) lines: Option<Changed>,
    refs: WantedRefs,
}

#[cfg(test)]
pub(crate) fn head_changed(dir: &Dir, branch: &str) -> Result<Counted, String> {
    head_changed_with_cache(dir, branch, CountContext::default())
}

fn head_changed_with_cache(
    dir: &Dir,
    branch: &str,
    ctx: CountContext<'_>,
) -> Result<Counted, String> {
    let git = |command: &'static str, args: &[&'static str], names: &[&str]| {
        let mut git = Git::at(dir, command);
        git.args(args.iter().copied()).fetching_nothing_lazily();
        git.named(names)
            .run(LIMIT)
            .map_err(|error| format!("git could not be run: {error}"))
    };
    let tip = format!("refs/heads/{branch}");
    let bases = defaults();

    let snapshot = if let (Some(common), Some(cache), Some(sweep_gen)) =
        (ctx.common, ctx.cache, ctx.refs_gen)
        && ctx
            .own
            .is_none_or(|own| !own.join("config.worktree").as_path().exists())
    {
        match cache.sweep_refs(common, sweep_gen, &bases) {
            Ok(snap) => {
                let stale = !ctx.is_rebasing
                    && ctx
                        .head_oid
                        .is_some_and(|head| snap.get(&tip).map(|l| l.oid.as_str()) != Some(head));
                (!stale).then_some(snap)
            }
            Err(_) => None,
        }
    } else {
        None
    };

    let raw_listed;
    let listed: HashMap<&str, Listed<'_>> = if let Some(snap) = &snapshot {
        std::iter::once(&tip)
            .chain(&bases)
            .filter_map(|name| snap.get_key_value(name.as_str()))
            .map(|(name, item)| {
                (
                    name.as_str(),
                    Listed {
                        oid: item.oid.as_str(),
                        symref: item.symref.as_deref(),
                        upstream: item.upstream.as_deref(),
                    },
                )
            })
            .collect()
    } else {
        let mut listing = vec![tip.as_str()];
        listing.extend(bases.iter().map(String::as_str));
        let listed = git("for-each-ref", &[LISTING], &listing)?;
        let listed = listed
            .answer()
            .map_err(|why| format!("git for-each-ref said {why}"))?;
        raw_listed = String::from_utf8_lossy(&listed).into_owned();
        refs(&raw_listed)
    };

    let found = first_default(&bases, &listed);
    let refs = ReadRefs::counting(
        branch,
        listed.get(tip.as_str()).and_then(|tip| tip.upstream),
        consulted(&bases, found.as_ref()),
    );
    if !listed.contains_key(tip.as_str()) {
        return Ok(Counted { lines: None, refs });
    }
    let Some(Found { base, target, .. }) = found else {
        return Ok(Counted { lines: None, refs });
    };
    if DefaultBranch::of(target).is_some_and(|default| default.branch() == branch) {
        return Ok(Counted { lines: None, refs });
    }

    let keyed = match (ctx.common, ctx.cache, ctx.head_oid) {
        (Some(common), Some(cache), Some(head)) => Some((common, cache, head)),
        _ => None,
    };
    let fork = match keyed.map(|(common, cache, head)| cache.merge_base(common, head, base)) {
        Some(Cached::Hit(Some(fork))) => fork,
        Some(Cached::Hit(None)) => return Ok(Counted { lines: None, refs }),
        Some(Cached::Miss) | None => {
            let head = keyed.map_or("HEAD", |(_, _, head)| head);
            let forked = match git("merge-base", &[], &[head, base])? {
                Ran::Ended { status, .. } if status.code() == Some(1) => None,
                ran => {
                    let said = ran
                        .answer()
                        .map_err(|why| format!("git merge-base said {why}"))?;
                    Some(one_line(said).ok_or("git merge-base named no commit")?)
                }
            };
            if let Some((common, cache, head)) = keyed {
                cache.remember_merge_base(common, head, base, forked.clone());
            }
            let Some(fork) = forked else {
                return Ok(Counted { lines: None, refs });
            };
            fork
        }
    };

    let clean = keyed.filter(|_| ctx.clean);
    if let Some((common, cache, head)) = clean
        && let Cached::Hit(lines) = cache.clean_changed(common, head, &fork)
    {
        return Ok(Counted { lines, refs });
    }

    let said = match clean {
        Some((_, _, head)) => git(
            "diff-tree",
            &["-r", "-M", "--numstat", "--no-textconv"],
            &[&fork, head],
        )?
        .answer()
        .map_err(|why| format!("git diff-tree said {why}"))?,
        None => git(
            "diff-index",
            &["-M", "--numstat", "--no-textconv"],
            &[&fork],
        )?
        .answer()
        .map_err(|why| format!("git diff-index said {why}"))?,
    };
    let (mut added, mut deleted) = (0u32, 0u32);
    for line in String::from_utf8_lossy(&said).lines() {
        let mut fields = line.split('\t');
        let Some(more) = fields.next().and_then(|count| count.parse::<u32>().ok()) else {
            continue;
        };
        let Some(fewer) = fields.next().and_then(|count| count.parse::<u32>().ok()) else {
            continue;
        };
        let room = "git said more changed lines than there is room to count";
        added = added.checked_add(more).ok_or(room)?;
        deleted = deleted.checked_add(fewer).ok_or(room)?;
    }
    let lines = Changed::new(added, deleted);
    if let Some((common, cache, head)) = clean {
        cache.remember_clean_changed(common, head, &fork, lines);
    }
    Ok(Counted { lines, refs })
}

pub fn patch(dir: &Dir) -> Result<ReadDiff, String> {
    let oid_before = match head_oid(dir) {
        Ok(oid) => Some(oid),
        Err(why) => {
            log::say(&format!(
                "git in {dir} did not report HEAD OID for diff: {why}"
            ));
            None
        }
    };
    let git = |command: &'static str, args: &[&'static str], names: &[&str]| {
        let mut git = Git::at(dir, command);
        git.args(args.iter().copied()).fetching_nothing_lazily();
        git.named(names)
            .run(LIMIT)
            .map_err(|error| format!("git could not be run: {error}"))
    };
    let head_branch = match branch(dir)? {
        Some(branch) => Some(branch),
        None => rebasing(dir).unwrap_or_else(|why| {
            log::say(&format!(
                "git in {dir} did not say which branch is being rebased, so the view compares with HEAD: {why}"
            ));
            None
        }),
    };
    let head = head_branch
        .clone()
        .unwrap_or_else(|| Said::new("HEAD".to_owned()).expect("HEAD is non-empty"));
    let (fork, base) = patch_base(dir, head_branch.as_deref(), &git)?;
    let patch_limit = u64::try_from(PATCH_BYTES_MAX).expect("PATCH_BYTES_MAX fits u64");
    let mut diff_index = Git::at(dir, "diff-index");
    diff_index
        .args(["-p", "-M", "--no-textconv", "--no-color", "-U3"])
        .fetching_nothing_lazily();
    let (ran, extra_bytes) = diff_index
        .named([fork.as_str()])
        .run_prefix(LIMIT, patch_limit)
        .map_err(|error| format!("git could not be run: {error}"))?;
    let mut raw = ran
        .answer()
        .map_err(|why| format!("git diff-index said {why}"))?;
    let mut truncated = extra_bytes > 0 || raw.len() > PATCH_BYTES_MAX;
    if truncated {
        raw.truncate(PATCH_BYTES_MAX);
        if let Some(newline) = raw.iter().rposition(|&byte| byte == b'\n') {
            raw.truncate(newline + 1);
        }
    }
    let (untracked, untracked_truncated) = read_untracked(dir, &git)?;
    truncated |= untracked_truncated;
    let oid = match (oid_before, head_oid(dir)) {
        (Some(before), Ok(after)) if before == after => Some(before),
        (Some(_) | None, Ok(_) | Err(_)) => None,
    };
    Ok(ReadDiff::new(base, head, raw, truncated, untracked)?.with_head_oid(oid))
}

fn patch_base(
    dir: &Dir,
    head_branch: Option<&str>,
    git: &impl Fn(&'static str, &[&'static str], &[&str]) -> Result<Ran, String>,
) -> Result<(String, Said), String> {
    if let Some(branch) = head_branch {
        let tip = format!("refs/heads/{branch}");
        let bases = defaults();
        let mut listing = vec![tip.as_str()];
        listing.extend(bases.iter().map(String::as_str));
        let listed = git("for-each-ref", &[LISTING], &listing)?;
        let listed = listed
            .answer()
            .map_err(|why| format!("git for-each-ref said {why}"))?;
        let listed = String::from_utf8_lossy(&listed);
        let listed = refs(&listed);
        if listed.contains_key(tip.as_str())
            && let Some(found) = first_default(&bases, &listed)
            && let Some(default) = DefaultBranch::of(found.target)
            && default.branch() != branch
        {
            match git("merge-base", &[], &["HEAD", found.base])? {
                Ran::Ended { status, .. } if status.code() == Some(1) => {}
                ran => {
                    let fork = ran
                        .answer()
                        .map_err(|why| format!("git merge-base said {why}"))?;
                    if let Some(fork) = one_line(fork)
                        && let Some(label) = Said::new(default.to_string())
                    {
                        return Ok((fork, label));
                    }
                }
            }
        }
    }
    match git("rev-parse", &["--verify", "--quiet"], &["HEAD"])? {
        Ran::Ended { status, stdout, .. } if status.success() => {
            if let Some(head_oid) = one_line(stdout) {
                return Ok((
                    head_oid,
                    Said::new("HEAD".to_owned()).expect("HEAD is non-empty"),
                ));
            }
        }
        Ran::Ended { .. } => {}
        Ran::Stuck => return Err(format!("git rev-parse in {dir} did not answer in time")),
    }
    Ok((
        EMPTY_TREE.to_owned(),
        Said::new("empty".to_owned()).expect("empty is non-empty"),
    ))
}

fn open_untracked_at(root: &OwnedFd, rel_path: &RelativePath) -> Result<OwnedFd, Errno> {
    let mut parts = rel_path.as_str().split('/');
    let Some(mut current_name) = parts.next() else {
        return Err(Errno::INVAL);
    };
    let mut held: Option<OwnedFd> = None;
    for next_name in parts {
        let parent = held.as_ref().unwrap_or(root);
        let dir = rustix::fs::openat(
            parent,
            current_name,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        held = Some(dir);
        current_name = next_name;
    }
    let parent = held.as_ref().unwrap_or(root);
    rustix::fs::openat(
        parent,
        current_name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
}

fn read_untracked(
    dir: &Dir,
    git: &impl Fn(&'static str, &[&'static str], &[&str]) -> Result<Ran, String>,
) -> Result<(Vec<UntrackedFile>, bool), String> {
    let listed = git("ls-files", &["--others", "--exclude-standard", "-z"], &[])?
        .answer()
        .map_err(|why| format!("git ls-files said {why}"))?;
    let root = rustix::fs::open(
        dir.as_path(),
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|error| format!("worktree {dir} could not be opened: {error}"))?;
    let file_limit = u64::try_from(UNTRACKED_BYTES_MAX).expect("UNTRACKED_BYTES_MAX fits u64");
    let mut files = Vec::new();
    let mut total_bytes = 0usize;
    let mut inspected = 0usize;
    let mut truncated = false;
    for raw_path in listed.split(|&byte| byte == 0) {
        if raw_path.is_empty() {
            continue;
        }
        if inspected >= UNTRACKED_PATHS_INSPECTED_MAX {
            truncated = true;
            break;
        }
        inspected += 1;
        if files.len() >= UNTRACKED_FILES_MAX {
            truncated = true;
            break;
        }
        let Ok(rel) = std::str::from_utf8(raw_path) else {
            continue;
        };
        let Ok(rel_path) = RelativePath::parse(rel.to_owned()) else {
            truncated = true;
            continue;
        };
        let fd = match open_untracked_at(&root, &rel_path) {
            Ok(fd) => fd,
            Err(Errno::NOENT | Errno::LOOP | Errno::NOTDIR | Errno::ISDIR | Errno::NXIO) => {
                continue;
            }
            Err(_) => {
                truncated = true;
                continue;
            }
        };
        let file = File::from(fd);
        let Ok(meta) = file.metadata() else {
            truncated = true;
            continue;
        };
        if !meta.file_type().is_file() {
            continue;
        }
        if meta.len() > file_limit {
            truncated = true;
            continue;
        }
        let mut bytes = Vec::new();
        if file.take(file_limit + 1).read_to_end(&mut bytes).is_err() {
            truncated = true;
            continue;
        }
        if bytes.len() > UNTRACKED_BYTES_MAX {
            truncated = true;
            continue;
        }
        if bytes.contains(&0) {
            continue;
        }
        if total_bytes.saturating_add(bytes.len()) > UNTRACKED_TOTAL_BYTES_MAX {
            truncated = true;
            break;
        }
        let Ok(content) = String::from_utf8(bytes) else {
            continue;
        };
        let Ok(untracked) = UntrackedFile::new(rel_path, content) else {
            truncated = true;
            continue;
        };
        total_bytes += untracked.content().len();
        files.push(untracked);
    }
    assert!(
        inspected <= UNTRACKED_PATHS_INSPECTED_MAX,
        "inspected untracked paths stay bounded"
    );
    Ok((files, truncated))
}

const DEFAULT_REMOTES: [&str; 3] = ["upstream", "github", "origin"];

const DEFAULT_NAMES: [&str; 2] = ["main", "master"];

const DEFAULTS_COUNT: usize =
    DEFAULT_REMOTES.len() + DEFAULT_NAMES.len() * (DEFAULT_REMOTES.len() + 1);

const LISTING: &str = "--format=%(refname) %(objectname) %(symref) %(upstream)";

fn defaults() -> Vec<String> {
    let mut named = DEFAULT_REMOTES
        .map(|remote| format!("refs/remotes/{remote}/HEAD"))
        .to_vec();
    for name in DEFAULT_NAMES {
        named.extend(DEFAULT_REMOTES.map(|remote| format!("refs/remotes/{remote}/{name}")));
        named.push(format!("refs/heads/{name}"));
    }
    assert_eq!(named.len(), DEFAULTS_COUNT);
    named
}

struct Listed<'a> {
    oid: &'a str,
    symref: Option<&'a str>,
    upstream: Option<&'a str>,
}

fn refs(listed: &str) -> HashMap<&str, Listed<'_>> {
    listed
        .lines()
        .filter_map(|line| {
            let mut fields = line.splitn(4, ' ');
            let name = fields.next()?;
            let listed = Listed {
                oid: fields.next()?,
                symref: fields.next().filter(|symref| !symref.is_empty()),
                upstream: fields.next().filter(|upstream| !upstream.is_empty()),
            };
            Some((name, listed))
        })
        .collect()
}

struct Found<'a> {
    at: usize,
    base: &'a str,
    target: &'a str,
}

fn first_default<'a>(
    named: &'a [String],
    listed: &HashMap<&'a str, Listed<'a>>,
) -> Option<Found<'a>> {
    named.iter().enumerate().find_map(|(at, name)| {
        let listed = listed.get(name.as_str())?;
        Some(Found {
            at,
            base: listed.oid,
            target: listed.symref.unwrap_or(name.as_str()),
        })
    })
}

fn consulted(named: &[String], found: Option<&Found<'_>>) -> Vec<String> {
    let Some(found) = found else {
        return named.to_vec();
    };
    let walked = named.iter().take(found.at + 1);
    let pointed = (found.target != named[found.at]).then_some(found.target);
    let consulted: Vec<String> = walked
        .map(String::as_str)
        .chain(pointed)
        .map(str::to_owned)
        .collect();
    assert!(consulted.len() <= named.len() + 1);
    consulted
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DefaultBranch {
    Remote {
        remote: &'static str,
        branch: String,
    },
    Local {
        branch: String,
    },
}

impl DefaultBranch {
    fn of(target: &str) -> Option<DefaultBranch> {
        let named = |branch: &&str| !branch.is_empty();
        if let Some(branch) = target.strip_prefix("refs/heads/").filter(named) {
            return Some(DefaultBranch::Local {
                branch: branch.to_owned(),
            });
        }
        let remote = target.strip_prefix("refs/remotes/")?;
        DEFAULT_REMOTES.into_iter().find_map(|name| {
            let branch = remote.strip_prefix(name)?.strip_prefix('/').filter(named)?;
            Some(DefaultBranch::Remote {
                remote: name,
                branch: branch.to_owned(),
            })
        })
    }

    #[must_use]
    pub fn branch(&self) -> &str {
        match self {
            DefaultBranch::Remote { branch, .. } | DefaultBranch::Local { branch } => branch,
        }
    }

    #[must_use]
    pub fn reference(&self) -> String {
        match self {
            DefaultBranch::Remote { remote, branch } => format!("refs/remotes/{remote}/{branch}"),
            DefaultBranch::Local { branch } => format!("refs/heads/{branch}"),
        }
    }
}

impl fmt::Display for DefaultBranch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DefaultBranch::Remote { remote, branch } => write!(f, "{remote}/{branch}"),
            DefaultBranch::Local { branch } => f.write_str(branch),
        }
    }
}

pub fn default_branch(dir: &Dir, limit: Duration) -> Result<DefaultBranch, String> {
    read_default_branch(Git::at(dir, "for-each-ref"), limit)
}

pub(crate) fn default_branch_in(common: &OsDir, limit: Duration) -> Result<DefaultBranch, String> {
    read_default_branch(Git::of(common, "for-each-ref"), limit)
}

fn read_default_branch(mut git: Git, limit: Duration) -> Result<DefaultBranch, String> {
    let named = defaults();
    git.arg(LISTING);
    let listed = git
        .named(&named)
        .run(limit)
        .map_err(|why| format!("git for-each-ref: {why}"))?
        .answer()?;
    let listed = String::from_utf8_lossy(&listed);
    let listed = refs(&listed);
    let remotes = DEFAULT_REMOTES.join(", ");
    let Some(Found { target, .. }) = first_default(&named, &listed) else {
        let none = "and no main or master of its own";
        return Err(format!("no HEAD, main or master of {remotes}, {none}"));
    };
    let unknown = || format!("git says {target} is the default branch, of none of {remotes}");
    DefaultBranch::of(target).ok_or_else(unknown)
}

pub enum NamedHead {
    OnRemote,
    PullRef { remote_url: String },
}

pub fn named_head(dir: &Dir, branch: &str) -> Result<Option<NamedHead>, String> {
    let head = format!("refs/heads/{branch}");
    let push = says(
        dir,
        "for-each-ref",
        &["--format=%(push:remotename)"],
        &[&head],
    )?;
    if push.is_empty() {
        return Ok(None);
    }
    let config = |name: &str| {
        says(
            dir,
            "config",
            &["--default", "", "--get"],
            &[format!("branch.{branch}.{name}")],
        )
    };
    let (merge, remote) = (config("merge")?, config("remote")?);
    if merge.starts_with("refs/pull/") {
        if remote.is_empty() {
            return Ok(None);
        }
        let remote_url = says(dir, "ls-remote", &["--get-url"], &[&remote])?;
        return Ok(Some(NamedHead::PullRef { remote_url }));
    }
    Ok((push != remote || merge == head).then_some(NamedHead::OnRemote))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum BranchPush {
    PullRef {
        number: PullNumber,
        remote_url: String,
    },
    Branch {
        remote_branch: Said,
        remote_url: Option<String>,
    },
}

fn pull_ref_number(merge: &str) -> Option<PullNumber> {
    let digits = merge.strip_prefix("refs/pull/")?.strip_suffix("/head")?;
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let number = digits.parse::<NonZeroU32>().ok()?;
    Some(PullNumber::new(number))
}

fn remote_url_for(dir: &Dir, remote: &str) -> Result<String, String> {
    let configured = says(
        dir,
        "config",
        &["--default", "", "--get"],
        &[format!("remote.{remote}.url")],
    )?;
    if !configured.is_empty() {
        return Ok(configured);
    }
    Ok(remote.to_owned())
}

pub(crate) fn branch_push(dir: &Dir, branch: &Said) -> Result<BranchPush, String> {
    let config = |name: &str| says(dir, "config", &["--default", "", "--get"], &[name]);
    let merge = config(&format!("branch.{branch}.merge"))?;
    let branch_remote = config(&format!("branch.{branch}.remote"))?;
    if let Some(number) = pull_ref_number(&merge)
        && !branch_remote.is_empty()
    {
        let remote_url = remote_url_for(dir, &branch_remote)?;
        return Ok(BranchPush::PullRef { number, remote_url });
    }
    let head = format!("refs/heads/{branch}");
    let push = says(
        dir,
        "for-each-ref",
        &["--format=%(push:remotename)\t%(push:lstrip=3)"],
        &[&head],
    )?;
    let (push_remote, push_branch) = push.split_once('\t').unwrap_or((push.as_str(), ""));
    let remote_branch = if push_branch.is_empty() {
        let push_default = config("push.default")?;
        if matches!(push_default.as_str(), "upstream" | "tracking")
            && let Some(upstream_branch) = merge.strip_prefix("refs/heads/")
            && let Some(said) = Said::new(upstream_branch.to_owned())
        {
            said
        } else {
            branch.clone()
        }
    } else {
        Said::new(push_branch.to_owned()).unwrap_or_else(|| branch.clone())
    };
    let remote = if push_remote.is_empty() {
        let branch_push_remote = config(&format!("branch.{branch}.pushRemote"))?;
        if branch_push_remote.is_empty() {
            let push_default_remote = config("remote.pushDefault")?;
            if push_default_remote.is_empty() {
                branch_remote
            } else {
                push_default_remote
            }
        } else {
            branch_push_remote
        }
    } else {
        push_remote.to_owned()
    };
    let remote_url = if remote.is_empty() {
        None
    } else {
        Some(remote_url_for(dir, &remote)?)
    };
    Ok(BranchPush::Branch {
        remote_branch,
        remote_url,
    })
}

pub(crate) fn says<S: AsRef<OsStr>>(
    dir: &Dir,
    command: &'static str,
    args: &[&'static str],
    names: &[S],
) -> Result<String, String> {
    says_within(dir, command, args, names, LIMIT)
}

pub(crate) fn says_within<S: AsRef<OsStr>>(
    dir: &Dir,
    command: &'static str,
    args: &[&'static str],
    names: &[S],
    limit: Duration,
) -> Result<String, String> {
    let asked = [command]
        .iter()
        .chain(args)
        .copied()
        .collect::<Vec<_>>()
        .join(" ");
    let mut git = Git::at(dir, command);
    git.args(args.iter().copied());
    let ran = git
        .named(names)
        .run(limit)
        .map_err(|error| format!("git {asked} in {dir} could not be run: {error}"))?;
    let said = ran
        .answer()
        .map_err(|why| format!("git {asked} in {dir}: {why}"))?;
    Ok(String::from_utf8_lossy(&said).trim_end().to_owned())
}

pub fn is_clean(dir: &Dir) -> Result<bool, String> {
    let asked = [
        "--porcelain",
        "--untracked-files=normal",
        "--ignore-submodules",
    ];
    let said = says(dir, "status", &asked, &[] as &[&str])?;
    Ok(said.is_empty())
}

pub fn head_oid(dir: &Dir) -> Result<GitOid, String> {
    let said = says(dir, "rev-parse", &["--verify"], &["HEAD"])?;
    GitOid::parse(&said).map_err(|why| format!("git rev-parse HEAD in {dir}: {why}"))
}

pub fn verify_commit(dir: &Dir, oid: &GitOid) -> Result<(), String> {
    let spec = format!("{oid}^{{commit}}");
    let said = says(dir, "rev-parse", &["--verify", "--quiet"], &[spec.as_str()])
        .map_err(|why| format!("commit {oid} not found in {dir}: {why}"))?;
    let resolved =
        GitOid::parse(&said).map_err(|why| format!("git rev-parse {oid} in {dir}: {why}"))?;
    if resolved != *oid {
        return Err(format!("commit {oid} resolved to {resolved} in {dir}"));
    }
    Ok(())
}

pub fn verify_commit_on_head(dir: &Dir, oid: &GitOid) -> Result<(), String> {
    verify_commit(dir, oid)?;
    if !is_ancestor(dir, oid.as_str(), "HEAD")? {
        return Err(format!("commit {oid} is not reachable from HEAD in {dir}"));
    }
    Ok(())
}

const REVIEW_SNAPSHOT_UNTRACKED_MAX: usize = 4096;
const REVIEW_SNAPSHOT_HOOKS_MAX: usize = 256;
const REVIEW_SNAPSHOT_READ_CHUNK_BYTES: usize = 8192;

#[derive(Clone, Debug, PartialEq, Eq)]
enum FileFingerprint {
    File { len: u64, hash: u64 },
    Symlink(Vec<u8>),
    Dir,
    Other,
}

fn hash_bytes(bytes: &[u8]) -> (u64, u64) {
    let mut hasher = DefaultHasher::new();
    hasher.write(bytes);
    (bytes.len() as u64, hasher.finish())
}

fn fingerprint_path(path: &Path) -> Result<FileFingerprint, String> {
    let meta = fs::symlink_metadata(path).map_err(|error| {
        format!(
            "review-only step could not inspect {}: {error}",
            path.display()
        )
    })?;
    let file_type = meta.file_type();
    if file_type.is_symlink() {
        let target = fs::read_link(path).map_err(|error| {
            format!(
                "review-only step could not read symlink {}: {error}",
                path.display()
            )
        })?;
        return Ok(FileFingerprint::Symlink(
            target.as_os_str().as_bytes().to_vec(),
        ));
    }
    if file_type.is_dir() {
        return Ok(FileFingerprint::Dir);
    }
    if !file_type.is_file() {
        return Ok(FileFingerprint::Other);
    }
    let mut file = File::open(path).map_err(|error| {
        format!(
            "review-only step could not read {}: {error}",
            path.display()
        )
    })?;
    let mut hasher = DefaultHasher::new();
    let mut buffer = [0u8; REVIEW_SNAPSHOT_READ_CHUNK_BYTES];
    let mut len: u64 = 0;
    loop {
        let count = file.read(&mut buffer).map_err(|error| {
            format!(
                "review-only step could not read {}: {error}",
                path.display()
            )
        })?;
        if count == 0 {
            break;
        }
        hasher.write(&buffer[..count]);
        len = len.saturating_add(count as u64);
    }
    Ok(FileFingerprint::File {
        len,
        hash: hasher.finish(),
    })
}

fn read_optional_file(path: &Path) -> Result<Option<Vec<u8>>, String> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!(
            "review-only step could not read {}: {error}",
            path.display()
        )),
    }
}

fn capture_hooks(hooks_dir: &Path) -> Result<Vec<(OsString, FileFingerprint)>, String> {
    let entries = match fs::read_dir(hooks_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(format!(
                "review-only step could not inspect {}: {error}",
                hooks_dir.display()
            ));
        }
    };
    let mut result = Vec::new();
    for entry in entries {
        if result.len() >= REVIEW_SNAPSHOT_HOOKS_MAX {
            return Err(format!(
                "review-only step refused: {} exceeds {REVIEW_SNAPSHOT_HOOKS_MAX} entries",
                hooks_dir.display()
            ));
        }
        let entry = entry.map_err(|error| {
            format!(
                "review-only step could not read {}: {error}",
                hooks_dir.display()
            )
        })?;
        let fingerprint = fingerprint_path(&entry.path())?;
        result.push((entry.file_name(), fingerprint));
    }
    result.sort_by(|left, right| left.0.cmp(&right.0));
    Ok(result)
}

fn capture_untracked_fingerprints(
    top: &Path,
    status_z: &[u8],
) -> Result<Vec<(Vec<u8>, FileFingerprint)>, String> {
    let mut fingerprints = Vec::new();
    let mut parts = status_z.split(|byte| *byte == 0);
    while let Some(record) = parts.next() {
        if record.is_empty() {
            continue;
        }
        if record.len() < 4 {
            continue;
        }
        let x = record[0];
        let y = record[1];
        if matches!(x, b'R' | b'C') || matches!(y, b'R' | b'C') {
            let _ = parts.next();
            continue;
        }
        if x == b'?' && y == b'?' && record[2] == b' ' {
            if fingerprints.len() >= REVIEW_SNAPSHOT_UNTRACKED_MAX {
                return Err(format!(
                    "review-only step refused: untracked files in {} exceed {REVIEW_SNAPSHOT_UNTRACKED_MAX}",
                    top.display()
                ));
            }
            let rel_bytes = &record[3..];
            let rel_path = Path::new(OsStr::from_bytes(rel_bytes));
            let fingerprint = fingerprint_path(&top.join(rel_path))?;
            fingerprints.push((rel_bytes.to_vec(), fingerprint));
        }
    }
    Ok(fingerprints)
}

fn capture_optional_head_oid(top: &AbsPath) -> Result<Option<Vec<u8>>, String> {
    let mut head_git = Git::at(top, "rev-parse");
    head_git.args(["--verify", "--quiet", "HEAD"]);
    let ran = head_git.run(LIMIT).map_err(|error| {
        format!(
            "git rev-parse HEAD in {} could not be run: {error}",
            top.display()
        )
    })?;
    match ran {
        Ran::Ended { status, stdout, .. } if status.code() == Some(0) => Ok(Some(stdout)),
        Ran::Ended { status, .. } if status.code() == Some(1) => Ok(None),
        other => match other.answer() {
            Ok(stdout) => Ok(Some(stdout)),
            Err(why) => Err(format!("git rev-parse HEAD in {}: {why}", top.display())),
        },
    }
}

fn capture_diff_index_hash(
    top: &AbsPath,
    tree_ref: &'static str,
    cached: bool,
) -> Result<(u64, u64), String> {
    let mut diff_git = Git::at(top, "diff-index");
    diff_git.fetching_nothing_lazily();
    if cached {
        diff_git.arg("--cached");
    }
    diff_git.args(["-p", tree_ref]);
    let patch = diff_git
        .run(LIMIT)
        .map_err(|error| {
            format!(
                "git diff-index in {} could not be run: {error}",
                top.display()
            )
        })?
        .answer()
        .map_err(|why| format!("git diff-index in {}: {why}", top.display()))?;
    Ok(hash_bytes(&patch))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewWorktreeSnapshot {
    top: PathBuf,
    head_file: Vec<u8>,
    head_oid: Option<Vec<u8>>,
    status: Vec<u8>,
    worktree_diff: (u64, u64),
    cached_diff: (u64, u64),
    untracked: Vec<(Vec<u8>, FileFingerprint)>,
    worktree_config: Option<Vec<u8>>,
    info_exclude: Option<Vec<u8>>,
    hooks: Vec<(OsString, FileFingerprint)>,
}

impl ReviewWorktreeSnapshot {
    pub fn capture(dir: &Path) -> Result<Option<Self>, String> {
        match place_within(dir, LIMIT) {
            PlaceOutcome::Outside => Ok(None),
            PlaceOutcome::Unanswered => Err(format!(
                "review-only step could not inspect git worktree at {}",
                dir.display()
            )),
            PlaceOutcome::In(found) => {
                let canonical = AbsPath::canonical(dir).map_err(|error| {
                    format!(
                        "review-only step could not canonicalize {}: {error}",
                        dir.display()
                    )
                })?;
                if canonical != found.top {
                    return Err(format!(
                        "review-only step refused: {} is not the git worktree root {}",
                        canonical.display(),
                        found.top.display()
                    ));
                }
                Self::capture_place(&found).map(Some)
            }
        }
    }

    pub fn verify_unchanged(&self) -> Result<(), String> {
        let Some(after) = Self::capture(&self.top)? else {
            return Err(format!(
                "review-only step invalidated git worktree at {}",
                self.top.display()
            ));
        };
        if after.head_file != self.head_file || after.head_oid != self.head_oid {
            return Err("review-only step modified git HEAD".to_owned());
        }
        if after.worktree_config != self.worktree_config
            || after.info_exclude != self.info_exclude
            || after.hooks != self.hooks
        {
            return Err("review-only step modified git metadata".to_owned());
        }
        if after.status != self.status
            || after.worktree_diff != self.worktree_diff
            || after.cached_diff != self.cached_diff
            || after.untracked != self.untracked
        {
            return Err("review-only step modified files in the repository worktree".to_owned());
        }
        Ok(())
    }

    fn capture_place(found: &Place) -> Result<Self, String> {
        let head_path = found.own.join("HEAD");
        let head_file = fs::read(head_path.as_path()).map_err(|error| {
            format!(
                "review-only step could not read {}: {error}",
                head_path.display()
            )
        })?;
        let head_oid = capture_optional_head_oid(&found.top)?;
        let tree_ref = if head_oid.is_some() {
            "HEAD"
        } else {
            EMPTY_TREE
        };
        let mut status_git = Git::at(&found.top, "status");
        status_git.args(["--porcelain", "-z", "--untracked-files=all"]);
        let status = status_git
            .run(LIMIT)
            .map_err(|error| {
                format!(
                    "git status in {} could not be run: {error}",
                    found.top.display()
                )
            })?
            .answer()
            .map_err(|why| format!("git status in {}: {why}", found.top.display()))?;
        let worktree_diff = capture_diff_index_hash(&found.top, tree_ref, false)?;
        let cached_diff = capture_diff_index_hash(&found.top, tree_ref, true)?;
        let untracked = capture_untracked_fingerprints(found.top.as_path(), &status)?;
        let worktree_config = read_optional_file(found.own.join("config.worktree").as_path())?;
        let info_exclude = read_optional_file(found.common.join("info").join("exclude").as_path())?;
        let hooks = capture_hooks(found.common.join("hooks").as_path())?;
        Ok(Self {
            top: found.top.as_path().to_path_buf(),
            head_file,
            head_oid,
            status,
            worktree_diff,
            cached_diff,
            untracked,
            worktree_config,
            info_exclude,
            hooks,
        })
    }
}

pub fn is_ancestor(dir: &Dir, ancestor: &str, descendant: &str) -> Result<bool, String> {
    assert!(!ancestor.is_empty(), "ancestor ref is non-empty");
    assert!(!descendant.is_empty(), "descendant ref is non-empty");
    let mut git = Git::at(dir, "merge-base");
    git.arg("--is-ancestor");
    let ran = git
        .named([ancestor, descendant])
        .run(LIMIT)
        .map_err(|error| {
            format!("git merge-base --is-ancestor in {dir} could not be run: {error}")
        })?;
    match ran {
        Ran::Ended { status, .. } if status.code() == Some(0) => Ok(true),
        Ran::Ended { status, .. } if status.code() == Some(1) => Ok(false),
        other => match other.answer() {
            Ok(_) => unreachable!("git merge-base --is-ancestor succeeded with an exit code not 0"),
            Err(why) => Err(format!("git merge-base --is-ancestor in {dir}: {why}")),
        },
    }
}

pub fn rebase_in_progress(dir: &Dir) -> Result<bool, String> {
    let said = says(
        dir,
        "rev-parse",
        &["--git-path", "rebase-merge", "--git-path", "rebase-apply"],
        &[] as &[&str],
    )?;
    let paths: Vec<&str> = said.lines().collect();
    if paths.len() != 2 {
        return Err(format!(
            "git rev-parse --git-path in {dir} returned {} paths of 2",
            paths.len()
        ));
    }
    for rel in paths {
        let full = dir.as_path().join(rel);
        if full
            .try_exists()
            .map_err(|error| format!("{}: {error}", full.display()))?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    Rebase,
    Merge,
    CherryPick,
    Revert,
}

impl fmt::Display for Operation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Operation::Rebase => "rebase",
            Operation::Merge => "merge",
            Operation::CherryPick => "cherry-pick",
            Operation::Revert => "revert",
        })
    }
}

const IN_PROGRESS_MARKERS: [(&str, Operation); 5] = [
    ("rebase-merge", Operation::Rebase),
    ("rebase-apply", Operation::Rebase),
    ("MERGE_HEAD", Operation::Merge),
    ("CHERRY_PICK_HEAD", Operation::CherryPick),
    ("REVERT_HEAD", Operation::Revert),
];

pub fn in_progress_operation(dir: &Dir) -> Result<Option<Operation>, String> {
    let mut args = Vec::with_capacity(IN_PROGRESS_MARKERS.len() * 2);
    for (marker, _) in IN_PROGRESS_MARKERS {
        args.push("--git-path");
        args.push(marker);
    }
    let said = says(dir, "rev-parse", &args, &[] as &[&str])?;
    let paths: Vec<&str> = said.lines().collect();
    if paths.len() != IN_PROGRESS_MARKERS.len() {
        return Err(format!(
            "git rev-parse --git-path in {dir} returned {} paths of {}",
            paths.len(),
            IN_PROGRESS_MARKERS.len()
        ));
    }
    for (rel, (_, operation)) in paths.into_iter().zip(IN_PROGRESS_MARKERS) {
        let full = dir.as_path().join(rel);
        if full
            .try_exists()
            .map_err(|error| format!("{}: {error}", full.display()))?
        {
            return Ok(Some(operation));
        }
    }
    Ok(None)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileState {
    Untracked,
    Unstaged,
    Staged,
    PartlyStaged,
}

impl FileState {
    #[must_use]
    pub const fn is_staged(self) -> bool {
        match self {
            FileState::Staged | FileState::PartlyStaged => true,
            FileState::Untracked | FileState::Unstaged => false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorktreeFile {
    pub path: String,
    pub state: FileState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TrackedChange {
    Unstaged,
    Staged,
    PartlyStaged,
}

impl TrackedChange {
    const fn state(self) -> FileState {
        match self {
            TrackedChange::Unstaged => FileState::Unstaged,
            TrackedChange::Staged => FileState::Staged,
            TrackedChange::PartlyStaged => FileState::PartlyStaged,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorktreePresence {
    RegularFile,
    NotRegularFile,
    NeedsStat,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WorktreeListingEntry {
    Untracked,
    StagedRegular,
    NotRegularFile(TrackedChange),
    NeedsStat(TrackedChange),
}

impl WorktreeListingEntry {
    const fn state(self) -> FileState {
        match self {
            WorktreeListingEntry::Untracked => FileState::Untracked,
            WorktreeListingEntry::StagedRegular => FileState::Staged,
            WorktreeListingEntry::NotRegularFile(change)
            | WorktreeListingEntry::NeedsStat(change) => change.state(),
        }
    }

    const fn presence(self) -> WorktreePresence {
        match self {
            WorktreeListingEntry::StagedRegular => WorktreePresence::RegularFile,
            WorktreeListingEntry::NotRegularFile(_) => WorktreePresence::NotRegularFile,
            WorktreeListingEntry::Untracked | WorktreeListingEntry::NeedsStat(_) => {
                WorktreePresence::NeedsStat
            }
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorktreeListingStatus {
    entries: HashMap<String, WorktreeListingEntry>,
}

impl WorktreeListingStatus {
    #[must_use]
    pub fn state(&self, path: &str) -> Option<FileState> {
        self.entries
            .get(path)
            .copied()
            .map(WorktreeListingEntry::state)
    }

    #[must_use]
    pub fn presence(&self, path: &str) -> Option<WorktreePresence> {
        self.entries
            .get(path)
            .copied()
            .map(WorktreeListingEntry::presence)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Divergence {
    pub ahead: u32,
    pub behind: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorktreeStatus {
    pub branch: Option<String>,
    pub base_branch: Option<String>,
    pub upstream: Option<Divergence>,
    pub files: Vec<WorktreeFile>,
    pub in_progress: Option<Operation>,
    pub head_message: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Committed {
    pub oid: GitOid,
    pub summary: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Uncommitted {
    Rejected(String),
    Other(String),
}

impl fmt::Display for Uncommitted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Uncommitted::Rejected(why) | Uncommitted::Other(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for Uncommitted {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ManualPush {
    FastForward,
    ForceWithLease { confirmed_head: Option<GitOid> },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PushOutcome {
    Pushed {
        branch: ShortBranch,
        oid: GitOid,
        forced_with_lease: bool,
    },
    NeedsForceWithLease {
        branch: ShortBranch,
        local_head: GitOid,
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StagePaths(Vec<String>);

impl StagePaths {
    pub fn parse(paths: Vec<String>) -> Result<StagePaths, String> {
        if paths.is_empty() {
            return Err("no paths to stage or unstage".to_owned());
        }
        for path in &paths {
            if path.is_empty() {
                return Err("a path to stage or unstage is empty".to_owned());
            }
            if path.contains('\0') {
                return Err(format!("{path:?} holds a NUL byte"));
            }
        }
        Ok(StagePaths(paths))
    }

    #[must_use]
    pub fn into_vec(self) -> Vec<String> {
        self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StageTarget {
    All,
    Paths(StagePaths),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StageChange {
    Stage,
    Unstage,
}

const HEADS_WITH_NO_BRANCH: [&[u8]; 3] = [b"(detached)", b"(unknown)", b"(null)"];

#[derive(Debug, PartialEq, Eq)]
struct BranchStatus {
    name: String,
    upstream: Option<Divergence>,
}

fn status_records(raw: &[u8]) -> impl Iterator<Item = &[u8]> {
    raw.split(|&byte| byte == 0)
        .filter(|record| !record.is_empty())
}

fn unread_record(record: &[u8]) -> String {
    format!("{:?} is no status record", String::from_utf8_lossy(record))
}

struct ChangedRecord<'a> {
    entry: WorktreeListingEntry,
    path: &'a [u8],
}

fn parse_changed_record(record: &[u8]) -> Option<ChangedRecord<'_>> {
    let (ordinary, worktree_mode_field, path_field, changed) = match record {
        [b'1', b' ', changed @ ..] => (true, 3, 6, changed),
        [b'u', b' ', changed @ ..] => (false, 4, 8, changed),
        _ => return None,
    };
    let [index, worktree, b' ', rest @ ..] = changed else {
        return None;
    };
    let change = match (index, worktree) {
        (b'.', b'.') => return None,
        (b'.', _) => TrackedChange::Unstaged,
        (_, b'.') => TrackedChange::Staged,
        _ => TrackedChange::PartlyStaged,
    };
    let mut fields = rest.splitn(path_field + 1, |&byte| byte == b' ');
    let worktree_mode = fields.nth(worktree_mode_field)?;
    let path = fields.nth(path_field - worktree_mode_field - 1)?;
    let entry = match (ordinary, index, worktree, worktree_mode) {
        (true, b'D', b'.', _) => WorktreeListingEntry::NeedsStat(TrackedChange::Staged),
        (_, _, _, b"000000" | b"160000") => WorktreeListingEntry::NotRegularFile(change),
        (true, _, b'.', b"100644" | b"100755") => WorktreeListingEntry::StagedRegular,
        _ => WorktreeListingEntry::NeedsStat(change),
    };
    Some(ChangedRecord { entry, path })
}

fn parse_file_record(record: &[u8]) -> Result<WorktreeFile, String> {
    let (state, path) = if let Some(path) = record.strip_prefix(b"? ") {
        (FileState::Untracked, path)
    } else {
        let changed = parse_changed_record(record).ok_or_else(|| unread_record(record))?;
        (changed.entry.state(), changed.path)
    };
    if path.is_empty() {
        return Err("a status record names no path".to_owned());
    }
    Ok(WorktreeFile {
        path: String::from_utf8_lossy(path).into_owned(),
        state,
    })
}

fn parse_worktree_listing_status(raw: &[u8]) -> Result<WorktreeListingStatus, String> {
    let mut listing = WorktreeListingStatus::default();
    for record in status_records(raw).filter(|record| !record.starts_with(b"# ")) {
        let (path, entry) = if let Some(path) = record.strip_prefix(b"? ") {
            (path, WorktreeListingEntry::Untracked)
        } else {
            let changed = parse_changed_record(record).ok_or_else(|| unread_record(record))?;
            (changed.path, changed.entry)
        };
        if path.is_empty() {
            return Err("a status record names no path".to_owned());
        }
        let Ok(path) = std::str::from_utf8(path) else {
            continue;
        };
        listing.entries.insert(path.to_owned(), entry);
    }
    Ok(listing)
}

fn parse_files(raw: &[u8]) -> Result<Vec<WorktreeFile>, String> {
    let mut files = status_records(raw)
        .filter(|record| !record.starts_with(b"# "))
        .map(parse_file_record)
        .collect::<Result<Vec<_>, _>>()?;
    let untracked = |file: &WorktreeFile| file.state == FileState::Untracked;
    files.sort_by(|a, b| (untracked(a), &a.path).cmp(&(untracked(b), &b.path)));
    Ok(files)
}

fn parse_divergence(ab: &[u8]) -> Option<Divergence> {
    let (ahead, behind) = std::str::from_utf8(ab).ok()?.split_once(' ')?;
    Some(Divergence {
        ahead: ahead.strip_prefix('+')?.parse().ok()?,
        behind: behind.strip_prefix('-')?.parse().ok()?,
    })
}

fn status_header<'a>(raw: &'a [u8], name: &[u8]) -> Option<&'a [u8]> {
    status_records(raw).find_map(|record| record.strip_prefix(name))
}

fn parse_head_oid(raw: &[u8]) -> Result<Option<GitOid>, String> {
    let oid =
        status_header(raw, b"# branch.oid ").ok_or_else(|| "it named no head commit".to_owned())?;
    if oid == b"(initial)" {
        return Ok(None);
    }
    GitOid::parse(&String::from_utf8_lossy(oid)).map(Some)
}

fn parse_branch(raw: &[u8]) -> Result<Option<BranchStatus>, String> {
    let head = status_header(raw, b"# branch.head ")
        .filter(|head| !head.is_empty())
        .ok_or_else(|| "it named no branch head".to_owned())?;
    if HEADS_WITH_NO_BRANCH.contains(&head) {
        return Ok(None);
    }
    let upstream = status_header(raw, b"# branch.ab ")
        .map(|ab| parse_divergence(ab).ok_or_else(|| unread_record(ab)))
        .transpose()?;
    Ok(Some(BranchStatus {
        name: String::from_utf8_lossy(head).into_owned(),
        upstream,
    }))
}

struct HeadAndFiles {
    commit: Option<GitOid>,
    branch: Option<BranchStatus>,
    files: Vec<WorktreeFile>,
}

fn parse_head_and_files(raw: &[u8]) -> Result<HeadAndFiles, String> {
    Ok(HeadAndFiles {
        commit: parse_head_oid(raw)?,
        branch: parse_branch(raw)?,
        files: parse_files(raw)?,
    })
}

fn status_command(dir: &Dir, words: &[&'static str]) -> Git {
    let mut git = Git::at(dir, "status");
    git.args(["--porcelain=v2", "-z", "--no-renames"])
        .args(words.iter().copied());
    git
}

fn read_status<T>(
    dir: &Dir,
    words: &[&'static str],
    parse: impl FnOnce(&[u8]) -> Result<T, String>,
) -> Result<T, String> {
    let ran = status_command(dir, words)
        .run(LIMIT)
        .map_err(|error| format!("git status in {dir} could not be run: {error}"))?;
    ran.answer()
        .and_then(|stdout| parse(&stdout))
        .map_err(|why| format!("git status in {dir}: {why}"))
}

pub fn worktree_files(dir: &Dir) -> Result<Vec<WorktreeFile>, String> {
    status_files(dir, "-unormal")
}

pub fn worktree_listing_status(
    dir: &Dir,
    wanted: &Wanted,
) -> Result<WorktreeListingStatus, String> {
    let ran = status_command(dir, &["-unormal"])
        .named(std::iter::empty::<&str>())
        .run_while(LIMIT, wanted)
        .map_err(|error| format!("git status in {dir} could not be run: {error}"))?
        .ok_or_else(|| format!("git status in {dir}: cancelled"))?;
    ran.answer()
        .and_then(|stdout| parse_worktree_listing_status(&stdout))
        .map_err(|why| format!("git status in {dir}: {why}"))
}

fn has_staged(dir: &Dir) -> Result<bool, String> {
    let tracked = status_files(dir, "-uno")?;
    Ok(tracked.iter().any(|file| file.state.is_staged()))
}

fn status_files(dir: &Dir, untracked: &'static str) -> Result<Vec<WorktreeFile>, String> {
    read_status(dir, &[untracked], parse_files)
}

const HEAD_MESSAGE_BYTES_MAX: u64 = 64 * 1024;

fn whole_commit_message(dir: &Dir, commit: &GitOid) -> Result<Option<String>, String> {
    let mut git = Git::at(dir, "log");
    git.args([
        "-1",
        "--no-show-signature",
        "--encoding=UTF-8",
        "--format=%B",
    ]);
    let (ran, cut_bytes) = git
        .named([commit.as_str()])
        .run_prefix(LIMIT, HEAD_MESSAGE_BYTES_MAX)
        .map_err(|error| format!("git log in {dir} could not be run: {error}"))?;
    let stdout = ran
        .answer()
        .map_err(|why| format!("git log in {dir}: {why}"))?;
    if cut_bytes > 0 {
        return Ok(None);
    }
    Ok(String::from_utf8(stdout)
        .ok()
        .map(|message| message.trim_end_matches(['\r', '\n']).to_owned())
        .filter(|message| !message.is_empty()))
}

pub fn worktree_status(dir: &Dir) -> Result<WorktreeStatus, String> {
    let HeadAndFiles {
        commit,
        branch,
        files,
    } = read_status(dir, &["--branch", "-unormal"], parse_head_and_files)?;
    let (branch, upstream) = match branch {
        Some(BranchStatus { name, upstream }) => (Some(name), upstream),
        None => (None, None),
    };
    let head_message = match commit {
        Some(commit) => whole_commit_message(dir, &commit)?,
        None => None,
    };
    Ok(WorktreeStatus {
        branch,
        base_branch: default_branch(dir, LIMIT)
            .ok()
            .map(|base| base.branch().to_owned()),
        upstream,
        files,
        in_progress: in_progress_operation(dir)?,
        head_message,
    })
}

pub fn change_stage(dir: &Dir, target: &StageTarget, change: StageChange) -> Result<(), String> {
    let (command, words): (&'static str, &[&'static str]) = match (change, target) {
        (StageChange::Stage, StageTarget::All) => ("add", &["-A"]),
        (StageChange::Stage, StageTarget::Paths(_)) => ("add", &[]),
        (StageChange::Unstage, _) if commit_oid(dir, "HEAD")?.is_some() => {
            ("reset", &["-q", "HEAD"])
        }
        (StageChange::Unstage, StageTarget::All) => ("rm", &["--cached", "-q", "-r", "--", "."]),
        (StageChange::Unstage, StageTarget::Paths(_)) => ("rm", &["--cached", "-q"]),
    };
    let mut git = Git::at(dir, command);
    git.saying_in_english().args(words.iter().copied());
    let paths: &[String] = match target {
        StageTarget::All => &[],
        StageTarget::Paths(StagePaths(paths)) => paths,
    };
    git.paths(paths)
        .run_alone(LIMIT)
        .map_err(|error| format!("git {command} in {dir} could not be run: {error}"))?
        .answer()
        .map(|_| ())
        .map_err(|why| format!("git {command} in {dir}: {why}"))
}

const COMMIT_FAILURE_BYTES_MAX: usize = 4 * 1024;

fn last_bytes(text: &str, bytes_max: usize) -> &str {
    let start = text.ceil_char_boundary(text.len().saturating_sub(bytes_max));
    let kept = &text[start..];
    assert!(kept.len() <= bytes_max, "the kept end is within its bound");
    kept
}

pub fn commit_changes(dir: &Dir, message: &str, amend: bool) -> Result<Committed, Uncommitted> {
    if let Some(operation) = in_progress_operation(dir).map_err(Uncommitted::Other)? {
        return Err(Uncommitted::Other(format!(
            "cannot commit while a git {operation} is in progress in {dir}; finish or abort it \
             first"
        )));
    }
    if message.trim().is_empty() {
        return Err(Uncommitted::Other(
            "commit message must not be empty".to_owned(),
        ));
    }
    if message.contains('\0') {
        return Err(Uncommitted::Other(
            "commit message must not contain NUL bytes".to_owned(),
        ));
    }
    if !amend && !has_staged(dir).map_err(Uncommitted::Other)? {
        return Err(Uncommitted::Other(format!(
            "nothing is staged to commit in {dir}; stage files first"
        )));
    }
    let stdin = program::saying(message).map_err(|error| {
        Uncommitted::Other(format!("git commit message could not be piped: {error}"))
    })?;
    let mut git = Git::at(dir, "commit");
    git.saying_in_english().editing_nothing();
    if amend {
        git.arg("--amend");
    }
    git.args(["-F", "-"]);
    let ran = git
        .named(std::iter::empty::<&str>())
        .run_alone_reading(PUSH_LIMIT, stdin)
        .map_err(|error| {
            Uncommitted::Other(format!("git commit in {dir} could not be run: {error}"))
        })?;
    match ran {
        Ran::Ended { status, .. } if status.success() => {}
        Ran::Ended {
            status,
            stdout,
            stderr,
        } => {
            let said = [stderr, stdout]
                .iter()
                .map(|bytes| String::from_utf8_lossy(bytes).trim().to_owned())
                .find(|text| !text.is_empty())
                .unwrap_or_else(|| format!("exited with {status}"));
            return Err(Uncommitted::Rejected(format!(
                "git commit failed: {}",
                last_bytes(&said, COMMIT_FAILURE_BYTES_MAX)
            )));
        }
        Ran::Stuck => {
            return Err(Uncommitted::Rejected(format!(
                "git commit in {dir}: it did not answer in time"
            )));
        }
    }
    let oid = commit_oid(dir, "HEAD")
        .and_then(|head| {
            head.ok_or_else(|| format!("git commit succeeded in {dir} but HEAD has no commit"))
        })
        .map_err(Uncommitted::Other)?;
    let summary = message
        .trim()
        .lines()
        .next()
        .expect("a message that is not blank has a first line")
        .to_owned();
    Ok(Committed { oid, summary })
}

const PATCH_WORDS: [&str; 5] = ["-p", "-M", "--no-textconv", "--no-color", "--no-ext-diff"];

fn draft_patch(
    dir: &Dir,
    command: &'static str,
    words: &[&'static str],
    trees: &[&str],
    bytes_max: u64,
) -> Result<String, String> {
    let mut git = Git::at(dir, command);
    git.args(words.iter().copied())
        .args(PATCH_WORDS)
        .fetching_nothing_lazily();
    let (ran, _) = git
        .named(trees)
        .run_prefix(LIMIT, bytes_max)
        .map_err(|error| format!("git {command} in {dir} could not be run: {error}"))?;
    let patch = ran
        .answer()
        .map_err(|why| format!("git {command} in {dir}: {why}"))?;
    Ok(String::from_utf8_lossy(&patch).into_owned())
}

fn staged_or_changed_since(
    dir: &Dir,
    base: Option<&GitOid>,
    bytes_max: u64,
) -> Result<String, String> {
    let tree = [base.map_or(EMPTY_TREE, GitOid::as_str)];
    let staged = draft_patch(dir, "diff-index", &["--cached"], &tree, bytes_max)?;
    if !staged.is_empty() {
        return Ok(staged);
    }
    draft_patch(dir, "diff-index", &[], &tree, bytes_max)
}

pub fn diff_for_commit_draft(dir: &Dir, bytes_max: u64) -> Result<String, String> {
    staged_or_changed_since(dir, commit_oid(dir, "HEAD")?.as_ref(), bytes_max)
}

pub fn diff_for_amend_draft(dir: &Dir, bytes_max: u64) -> Result<String, String> {
    let head =
        commit_oid(dir, "HEAD")?.ok_or_else(|| format!("HEAD in {dir} has no commit to amend"))?;
    let parent = commit_oid(dir, &format!("{head}~1"))?;
    staged_or_changed_since(dir, parent.as_ref(), bytes_max)
}

pub fn diff_for_pr_draft(dir: &Dir, bytes_max: u64) -> Result<String, String> {
    let base = default_branch(dir, LIMIT)?.reference();
    let missing = |name: &str| format!("{name} in {dir} has no commit");
    let base_oid = commit_oid(dir, &base)?.ok_or_else(|| missing(&base))?;
    let head_oid = commit_oid(dir, "HEAD")?.ok_or_else(|| missing("HEAD"))?;
    let fork_oid = merge_base(dir, &base_oid, &head_oid)?;
    let range = format!("{base_oid}..{head_oid}");
    let mut log = Git::at(dir, "log");
    log.args(["--oneline", "--no-decorate", "--no-color", "-n", "30"]);
    let commits = log
        .named([range.as_str()])
        .run(LIMIT)
        .map_err(|error| format!("git log {range} in {dir} could not be run: {error}"))?
        .answer()
        .map_err(|why| format!("git log {range} in {dir}: {why}"))?;
    if commits.is_empty() {
        return Ok(String::new());
    }
    let patch = draft_patch(
        dir,
        "diff-tree",
        &["-r", "--no-commit-id"],
        &[fork_oid.as_str(), head_oid.as_str()],
        bytes_max,
    )?;
    Ok(format!(
        "Commits:\n{}\nDiff:\n{patch}",
        String::from_utf8_lossy(&commits)
    ))
}

pub(crate) fn commit_oid(dir: &Dir, rev: &str) -> Result<Option<GitOid>, String> {
    assert!(!rev.is_empty(), "revision to resolve is non-empty");
    assert!(!rev.contains('\0'), "revision to resolve has no NUL");
    let commit = format!("{rev}^{{commit}}");
    let mut git = Git::at(dir, "rev-parse");
    git.args(["--verify", "--quiet"]);
    let ran = git
        .named([commit.as_str()])
        .run(LIMIT)
        .map_err(|error| format!("git rev-parse {rev} in {dir} could not be run: {error}"))?;
    match ran {
        Ran::Ended { status, stdout, .. } if status.success() => match one_line(stdout) {
            Some(oid) => GitOid::parse(&oid)
                .map(Some)
                .map_err(|why| format!("git rev-parse {rev} in {dir}: {why}")),
            None => Err(format!("git rev-parse {rev} in {dir} said no oid")),
        },
        Ran::Ended { status, .. } if status.code() == Some(1) => Ok(None),
        other => match other.answer() {
            Ok(_) => unreachable!("git rev-parse --verify succeeded with an exit code not 0"),
            Err(why) => Err(format!("git rev-parse {rev} in {dir}: {why}")),
        },
    }
}

pub(crate) fn upstream_oid(dir: &Dir, branch: &str) -> Result<Option<GitOid>, String> {
    assert!(!branch.is_empty(), "branch name is non-empty");
    let local = format!("refs/heads/{branch}");
    let upstream = says(dir, "for-each-ref", &["--format=%(upstream)"], &[local])?;
    let upstream = upstream.trim();
    if upstream.is_empty() {
        return Ok(None);
    }
    commit_oid(dir, upstream)
}

pub(crate) fn push_remote(dir: &Dir, branch: &ShortBranch) -> Result<RemoteName, String> {
    for key in [
        format!("branch.{branch}.pushRemote"),
        "remote.pushDefault".to_owned(),
    ] {
        let value = says(dir, "config", &["--default", "", "--get"], &[key.as_str()])?;
        if !value.is_empty() {
            return RemoteName::parse(&value)
                .map_err(|why| format!("git config {key} in {dir}: {why}"));
        }
    }
    let branch_remote_key = format!("branch.{branch}.remote");
    let branch_remote = says(
        dir,
        "config",
        &["--default", "", "--get"],
        &[branch_remote_key.as_str()],
    )?;
    if !branch_remote.is_empty() && branch_remote != "." {
        return RemoteName::parse(&branch_remote)
            .map_err(|why| format!("git config {branch_remote_key} in {dir}: {why}"));
    }
    let listed = says(dir, "remote", &[], &[] as &[&str])?;
    if let Some(first) = listed.lines().map(str::trim).find(|line| !line.is_empty()) {
        return RemoteName::parse(first).map_err(|why| format!("git remote in {dir}: {why}"));
    }
    Err(format!("no git remote is configured in {dir}"))
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PushTarget {
    remote: RemoteName,
    branch: ShortBranch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UpstreamConfig {
    None,
    Configured,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum TargetTracking {
    Mapped {
        tracking_ref: String,
        remote_head: Option<GitOid>,
    },
    Unmapped,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PushTracking {
    upstream: UpstreamConfig,
    target: TargetTracking,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RemoteTip<'a> {
    Absent,
    SeenOnBranch(&'a GitOid),
    UnseenByBranch(&'a GitOid),
}

fn match_refspec_pattern<'a>(pattern: &str, refname: &'a str) -> Option<&'a str> {
    if let Some((prefix, suffix)) = pattern.split_once('*') {
        if suffix.contains('*') {
            return None;
        }
        let rest = refname.strip_prefix(prefix)?;
        rest.strip_suffix(suffix)
    } else if pattern == refname {
        Some("")
    } else {
        None
    }
}

fn map_fetch_refspec<'a, I>(refspecs: I, local_ref: &str) -> Option<String>
where
    I: IntoIterator<Item = &'a str>,
{
    let mut mapped = None;
    for raw in refspecs {
        let spec = raw.trim();
        if spec.is_empty() {
            continue;
        }
        if let Some(negative) = spec.strip_prefix('^') {
            if match_refspec_pattern(negative, local_ref).is_some() {
                return None;
            }
            continue;
        }
        let spec = spec.strip_prefix('+').unwrap_or(spec);
        let Some((src, dst)) = spec.split_once(':') else {
            continue;
        };
        if dst.is_empty() {
            continue;
        }
        if let Some((src_prefix, src_suffix)) = src.split_once('*') {
            if src_suffix.contains('*') {
                continue;
            }
            let Some((dst_prefix, dst_suffix)) = dst.split_once('*') else {
                continue;
            };
            if dst_suffix.contains('*') {
                continue;
            }
            if let Some(mid) = local_ref
                .strip_prefix(src_prefix)
                .and_then(|rest| rest.strip_suffix(src_suffix))
                && mapped.is_none()
            {
                mapped = Some(format!("{dst_prefix}{mid}{dst_suffix}"));
            }
        } else if src == local_ref && mapped.is_none() {
            mapped = Some(dst.to_owned());
        }
    }
    mapped
}

fn fetch_refspecs(dir: &Dir, remote: &RemoteName) -> Result<Vec<String>, String> {
    let key = format!("remote.{remote}.fetch");
    let mut git = Git::at(dir, "config");
    git.arg("--get-all");
    let ran = git.named([key.as_str()]).run(LIMIT).map_err(|error| {
        format!("git config --get-all {key} in {dir} could not be run: {error}")
    })?;
    match ran {
        Ran::Ended { status, stdout, .. } if status.success() => {
            Ok(String::from_utf8_lossy(&stdout)
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(str::to_owned)
                .collect())
        }
        Ran::Ended { status, .. } if status.code() == Some(1) => Ok(Vec::new()),
        other => match other.answer() {
            Ok(_) => unreachable!("git config --get-all succeeded with an exit code not 0"),
            Err(why) => Err(format!("git config --get-all {key} in {dir}: {why}")),
        },
    }
}

fn upstream_config(dir: &Dir, branch: &ShortBranch) -> Result<UpstreamConfig, String> {
    let remote = says(
        dir,
        "config",
        &["--default", "", "--get"],
        &[format!("branch.{branch}.remote")],
    )?;
    let merge = says(
        dir,
        "config",
        &["--default", "", "--get"],
        &[format!("branch.{branch}.merge")],
    )?;
    if !remote.is_empty() && !merge.is_empty() {
        Ok(UpstreamConfig::Configured)
    } else {
        Ok(UpstreamConfig::None)
    }
}

fn branch_upstream_fields(dir: &Dir, local_ref: &str) -> Result<(String, String, String), String> {
    let mut git = Git::at(dir, "for-each-ref");
    git.arg("--format=%(upstream)%09%(upstream:remotename)%09%(upstream:remoteref)");
    let ran = git
        .named([local_ref])
        .run(LIMIT)
        .map_err(|error| format!("git for-each-ref in {dir} could not be run: {error}"))?;
    let said = ran
        .answer()
        .map_err(|why| format!("git for-each-ref in {dir}: {why}"))?;
    let text = String::from_utf8_lossy(&said);
    let trimmed = text.trim_end_matches(['\r', '\n']);
    if trimmed.is_empty() {
        return Err(format!("branch ref {local_ref} does not exist in {dir}"));
    }
    if trimmed.contains('\n') {
        return Err(format!(
            "git for-each-ref in {dir} returned multiple lines for {local_ref}"
        ));
    }
    let mut fields = trimmed.split('\t');
    let (Some(upstream_ref), Some(upstream_remote), Some(upstream_merge), None) =
        (fields.next(), fields.next(), fields.next(), fields.next())
    else {
        return Err(format!(
            "git for-each-ref in {dir} returned malformed fields for {local_ref}"
        ));
    };
    Ok((
        upstream_ref.to_owned(),
        upstream_remote.to_owned(),
        upstream_merge.to_owned(),
    ))
}

fn push_tracking(dir: &Dir, target: &PushTarget) -> Result<PushTracking, String> {
    let local = format!("refs/heads/{}", target.branch);
    let (upstream_ref, upstream_remote, upstream_merge) = branch_upstream_fields(dir, &local)?;
    let upstream = upstream_config(dir, &target.branch)?;
    let matches_target = !upstream_ref.is_empty()
        && upstream_remote == target.remote.as_str()
        && upstream_merge == local;
    let tracking_ref = if matches_target {
        Some(upstream_ref)
    } else {
        let refspecs = fetch_refspecs(dir, &target.remote)?;
        map_fetch_refspec(refspecs.iter().map(String::as_str), &local)
    };
    let target = match tracking_ref {
        Some(tracking_ref) => {
            let remote_head = commit_oid(dir, &tracking_ref)?;
            TargetTracking::Mapped {
                tracking_ref,
                remote_head,
            }
        }
        None => TargetTracking::Unmapped,
    };
    Ok(PushTracking { upstream, target })
}

fn reflog_prior_tip(dir: &Dir, local: &str, count: usize) -> Result<Option<GitOid>, String> {
    assert!(count > 0, "prior reflog tip requires at least one entry");
    let spec = format!("{local}@{{{count}}}");
    let mut git = Git::at(dir, "rev-parse");
    git.args(["--verify"]);
    let ran = git
        .named([spec.as_str()])
        .run(LIMIT)
        .map_err(|error| format!("git rev-parse {spec} in {dir} could not be run: {error}"))?;
    match ran {
        Ran::Ended { status, stdout, .. } if status.success() => match one_line(stdout) {
            Some(raw) => {
                let oid = GitOid::parse(&raw)
                    .map_err(|why| format!("git rev-parse {spec} in {dir}: {why}"))?;
                commit_oid(dir, oid.as_str())
            }
            None => Err(format!("git rev-parse {spec} in {dir} said no oid")),
        },
        Ran::Ended { status, .. } if status.code() == Some(1) => Ok(None),
        Ran::Ended { status, stderr, .. }
            if status.code() == Some(128)
                && String::from_utf8_lossy(&stderr).contains("only has ") =>
        {
            Ok(None)
        }
        other => match other.answer() {
            Ok(_) => unreachable!("git rev-parse --verify succeeded with an exit code not 0"),
            Err(why) => Err(format!("git rev-parse {spec} in {dir}: {why}")),
        },
    }
}

fn remote_head_seen_by_branch(
    dir: &Dir,
    branch: &ShortBranch,
    head: &GitOid,
    remote_head: &GitOid,
) -> Result<bool, String> {
    let local = format!("refs/heads/{branch}");
    let mut walk = Git::at(dir, "rev-list");
    walk.args(["-g", REFLOG_TIPS_MAX_ARG]);
    let ran = walk
        .named([local.as_str()])
        .run(LIMIT)
        .map_err(|error| format!("git rev-list -g {local} in {dir} could not be run: {error}"))?;
    let said = ran
        .answer()
        .map_err(|why| format!("git rev-list -g {local} in {dir}: {why}"))?;
    let text = String::from_utf8_lossy(&said);
    let tips: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    assert!(
        tips.len() <= REFLOG_TIPS_MAX,
        "bounded reflog walk never exceeds REFLOG_TIPS_MAX"
    );
    let prior = if tips.is_empty() {
        None
    } else {
        reflog_prior_tip(dir, &local, tips.len())?
    };
    let mut input = String::with_capacity((tips.len() + 3) * 42);
    input.push_str(remote_head.as_str());
    input.push('\n');
    input.push('^');
    input.push_str(head.as_str());
    input.push('\n');
    for tip in &tips {
        let oid = GitOid::parse(tip).map_err(|why| {
            format!("git rev-list -g {local} in {dir} returned invalid oid: {why}")
        })?;
        input.push('^');
        input.push_str(oid.as_str());
        input.push('\n');
    }
    if let Some(prior) = &prior {
        input.push('^');
        input.push_str(prior.as_str());
        input.push('\n');
    }
    let stdin = program::saying(&input).map_err(|error| {
        format!("git rev-list stdin pipe in {dir} could not be created: {error}")
    })?;
    let mut rev_list = Git::at(dir, "rev-list");
    rev_list.args(["-n", "1", "--stdin"]);
    let ran = rev_list
        .named(std::iter::empty::<&str>())
        .run_reading(LIMIT, stdin)
        .map_err(|error| format!("git rev-list in {dir} could not be run: {error}"))?;
    let said = ran
        .answer()
        .map_err(|why| format!("git rev-list in {dir}: {why}"))?;
    Ok(String::from_utf8_lossy(&said).trim().is_empty())
}

pub fn tip_seen_by_branch(
    dir: &Dir,
    branch: &ShortBranch,
    head: &GitOid,
    remote_head: &GitOid,
) -> Result<bool, String> {
    if head == remote_head {
        return Ok(true);
    }
    remote_head_seen_by_branch(dir, branch, head, remote_head)
}

fn classify_remote_tip<'a>(
    dir: &Dir,
    branch: &ShortBranch,
    head: &GitOid,
    remote_head: Option<&'a GitOid>,
) -> Result<RemoteTip<'a>, String> {
    let Some(remote_head) = remote_head else {
        return Ok(RemoteTip::Absent);
    };
    if remote_head_seen_by_branch(dir, branch, head, remote_head)? {
        Ok(RemoteTip::SeenOnBranch(remote_head))
    } else {
        Ok(RemoteTip::UnseenByBranch(remote_head))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PushRejection {
    Stale { local_head: GitOid, why: String },
    Other(String),
}

impl fmt::Display for PushRejection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PushRejection::Stale { why, .. } | PushRejection::Other(why) => f.write_str(why),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteHeadCheck {
    SameAsLocal(GitOid),
    FastForwarded(GitOid),
    Adopted(GitOid),
    Diverged {
        local_head: GitOid,
        remote_head: GitOid,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteStanding {
    NothingNew,
    Ahead(GitOid),
    Diverged,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RebaseStart {
    From(GitOid),
    Diverged {
        local_head: GitOid,
        remote_head: GitOid,
    },
}

struct FetchedHead {
    target: PushTarget,
    tracking: PushTracking,
    oid: GitOid,
}

const NO_WORKTREE_SIDE_EFFECTS: [(&str, &str); 2] =
    [("core.hooksPath", "/dev/null"), ("core.fsmonitor", "false")];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PushMode<'a> {
    FastForward,
    ForceWithLease(Lease<'a>),
}

fn is_stale_push_rejection(reason: &str) -> bool {
    assert!(!reason.is_empty(), "push rejection reason is non-empty");
    if !reason.starts_with("! [rejected]") {
        return false;
    }
    reason.contains("(stale info)")
        || reason.contains("(fetch first)")
        || reason.contains("(non-fast-forward)")
}

fn is_could_not_read_remote(line: &str) -> bool {
    line.to_ascii_lowercase()
        .contains("could not read from remote repository")
}

fn is_remote_cause_line(line: &str) -> bool {
    !line.starts_with("To ") && !line.starts_with("remote:") && !line.starts_with("Warning:")
}

pub(crate) fn remote_failure(stderr: &[u8], status: ExitStatus) -> String {
    push_failure(stderr, status)
}

fn push_failure(stderr: &[u8], status: ExitStatus) -> String {
    assert!(
        !status.success(),
        "push_failure only formats a failed exit status"
    );
    let stderr_bytes = u64::try_from(stderr.len()).expect("stderr byte length fits u64");
    assert!(
        stderr_bytes <= program::SAID_MAX,
        "git push stderr never exceeds SAID_MAX"
    );
    let text = String::from_utf8_lossy(stderr);
    let mut first = None;
    let mut cause = None;
    let mut rejected = None;
    for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
        if first.is_none() {
            first = Some(line);
        }
        if line.starts_with('!') || line.starts_with("fatal:") || line.starts_with("error:") {
            rejected = Some(line);
            break;
        }
        if is_remote_cause_line(line) {
            cause = Some(line);
        }
    }
    let reason = match (rejected, cause) {
        (Some(fatal), Some(cause)) if is_could_not_read_remote(fatal) => {
            format!("{cause}; {fatal}")
        }
        _ => rejected
            .or(first)
            .map_or_else(|| status.to_string(), str::to_owned),
    };
    assert!(
        !reason.is_empty(),
        "push_failure always explains why git push failed"
    );
    reason
}

fn remote_branch_head(
    dir: &Dir,
    remote: &RemoteName,
    branch: &ShortBranch,
) -> Result<Option<GitOid>, String> {
    let remote_ref = format!("refs/heads/{branch}");
    assert!(
        remote_ref.starts_with("refs/heads/"),
        "ls-remote queries a branch ref"
    );
    let mut git = Git::at(dir, "ls-remote");
    git.configured(&NO_WORKTREE_SIDE_EFFECTS)
        .saying_in_english()
        .arg("--heads");
    let ran = git
        .named([remote.as_str(), remote_ref.as_str()])
        .run_alone(PUSH_LIMIT)
        .map_err(|error| format!("git ls-remote in {dir} could not be run: {error}"))?;
    let stdout = match ran {
        Ran::Ended { status, stdout, .. } if status.success() => stdout,
        Ran::Ended { status, stderr, .. } => {
            return Err(format!(
                "git ls-remote in {dir}: {}",
                push_failure(&stderr, status)
            ));
        }
        Ran::Stuck => {
            return Err(format!("git ls-remote in {dir}: it did not answer in time"));
        }
    };
    let stdout_bytes = u64::try_from(stdout.len()).expect("stdout byte length fits u64");
    assert!(
        stdout_bytes <= program::SAID_MAX,
        "git ls-remote stdout never exceeds SAID_MAX"
    );
    let text = String::from_utf8_lossy(&stdout);
    for line in text.lines() {
        let mut parts = line.split('\t');
        let (Some(oid), Some(refname)) = (parts.next(), parts.next()) else {
            continue;
        };
        if refname.trim() == remote_ref {
            let parsed = GitOid::parse(oid.trim())
                .map_err(|why| format!("git ls-remote in {dir} returned invalid oid: {why}"))?;
            return Ok(Some(parsed));
        }
    }
    Ok(None)
}

fn update_tracking_ref(
    dir: &Dir,
    tracking: &TargetTracking,
    target: &GitOid,
) -> Result<(), String> {
    let TargetTracking::Mapped { tracking_ref, .. } = tracking else {
        return Ok(());
    };
    assert!(
        tracking_ref.starts_with("refs/remotes/"),
        "tracking ref update stays under refs/remotes/"
    );
    let mut git = Git::at(dir, "update-ref");
    git.configured(&NO_WORKTREE_SIDE_EFFECTS)
        .saying_in_english()
        .args(["-m", "luned: record arrived remote head"]);
    let ran = git
        .named([tracking_ref.as_str(), target.as_str()])
        .run_alone(LIMIT)
        .map_err(|error| format!("git update-ref in {dir} could not be run: {error}"))?;
    ran.answer()
        .map(|_| ())
        .map_err(|why| format!("git update-ref {tracking_ref} {target} in {dir}: {why}"))
}

fn push_answer(ran: Ran) -> Result<(), String> {
    let result = match ran {
        Ran::Ended { status, .. } if status.success() => Ok(()),
        Ran::Ended { status, stderr, .. } => Err(push_failure(&stderr, status)),
        Ran::Stuck => Err("it did not answer in time".to_owned()),
    };
    if let Err(why) = &result {
        assert!(!why.is_empty(), "push_answer error message is non-empty");
    }
    result
}

fn push_branch(
    dir: &Dir,
    target: &PushTarget,
    head: &GitOid,
    mode: PushMode<'_>,
) -> Result<(), PushRejection> {
    let refspec = pushed_refspec(head, &target.branch);
    let mut git = Git::at(dir, "push");
    git.configured(&[("color.ui", "false"), ("color.push", "false")])
        .saying_in_english();
    let label = match mode {
        PushMode::FastForward => "git push",
        PushMode::ForceWithLease(lease) => {
            git.leased(&target.branch, lease);
            "git push --force-with-lease"
        }
    };
    let ran = git
        .named([target.remote.as_str(), refspec.as_str()])
        .run_alone(PUSH_LIMIT)
        .map_err(|error| {
            PushRejection::Other(format!("{label} in {dir} could not be run: {error}"))
        })?;
    push_answer(ran).map_err(|why| {
        let formatted = format!("{label} in {dir}: {why}");
        if is_stale_push_rejection(&why) {
            PushRejection::Stale {
                local_head: head.clone(),
                why: formatted,
            }
        } else {
            PushRejection::Other(formatted)
        }
    })
}

const CLAIMS: &str = "refs/lune/landing/";

const CLAIM_LIMIT: Duration = Duration::from_secs(20);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaimRef(String);

fn valid_claim_branch(branch: &str) -> bool {
    if branch.is_empty()
        || branch == "@"
        || branch.starts_with('/')
        || branch.ends_with('/')
        || branch.ends_with('.')
        || branch.contains("..")
        || branch.contains("@{")
        || branch.contains("//")
        || branch
            .chars()
            .any(|c| matches!(c, '~' | '^' | '?' | '*' | '[' | '\\' | ':') || c.is_control())
    {
        return false;
    }
    branch.split('/').all(|part| {
        !part.is_empty()
            && !part.starts_with('.')
            && !std::path::Path::new(part)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("lock"))
    })
}

impl ClaimRef {
    pub fn landing_on(base: &ShortBranch) -> Result<ClaimRef, String> {
        let name = base.as_str();
        if !valid_claim_branch(name) {
            return Err(format!(
                "{name:?} is not a valid base branch for a shared turn"
            ));
        }
        let full = format!("{CLAIMS}{name}");
        assert!(full.starts_with(CLAIMS));
        assert!(!full.contains('\0'));
        Ok(ClaimRef(full))
    }
}

impl fmt::Display for ClaimRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[must_use]
pub fn is_claim_race(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    lower.contains("(stale info)")
        || lower.contains("(fetch first)")
        || lower.contains("(non-fast-forward)")
        || lower.contains("(already exists)")
        || lower.contains("cannot lock ref")
}

fn claim_oid(ran: Ran, what: &str) -> Result<GitOid, String> {
    let said = ran.answer().map_err(|why| format!("{what}: {why}"))?;
    let said = String::from_utf8_lossy(&said);
    GitOid::parse(said.trim()).map_err(|why| format!("{what}: {why}"))
}

pub fn make_claim(common: &OsDir, message: &str) -> Result<GitOid, String> {
    assert!(!message.contains('\0'));
    let unrun = |error: io::Error| format!("git could not be run in {common}: {error}");
    let mut tree_git = Git::of(common, "mktree");
    tree_git.configured(&NO_WORKTREE_SIDE_EFFECTS);
    let tree = tree_git
        .named(std::iter::empty::<&str>())
        .run_reading(LIMIT, Stdio::null())
        .map_err(unrun)?;
    let tree = claim_oid(tree, "git mktree")?;
    let mut git = Git::of(common, "commit-tree");
    git.configured(&NO_WORKTREE_SIDE_EFFECTS)
        .written_by_lune()
        .root_commit_args(&tree, message);
    claim_oid(git.run(LIMIT).map_err(unrun)?, "git commit-tree")
}

pub fn claim_at(
    common: &OsDir,
    remote: &RemoteName,
    claim: &ClaimRef,
) -> Result<Option<GitOid>, String> {
    let name = claim.to_string();
    assert!(name.starts_with(CLAIMS));
    let mut git = Git::of(common, "ls-remote");
    git.configured(&NO_WORKTREE_SIDE_EFFECTS)
        .saying_in_english()
        .arg("--refs");
    let ran = git
        .named([remote.as_str(), name.as_str()])
        .run_alone(CLAIM_LIMIT)
        .map_err(|error| format!("git ls-remote could not be run: {error}"))?;
    let said = remote_answer(ran).map_err(|why| format!("git ls-remote {remote}: {why}"))?;
    let said_bytes = u64::try_from(said.len()).expect("stdout byte length fits u64");
    assert!(said_bytes <= program::SAID_MAX);
    let said = String::from_utf8_lossy(&said);
    let of = |line: &str| {
        let (oid, listed) = line.split_once('\t')?;
        (listed.trim() == name).then(|| oid.trim().to_owned())
    };
    said.lines()
        .find_map(of)
        .map(|oid| GitOid::parse(&oid))
        .transpose()
        .map_err(|why| format!("git ls-remote {remote}: {why}"))
}

pub fn read_claim(
    common: &OsDir,
    remote: &RemoteName,
    claim: &ClaimRef,
    oid: &GitOid,
) -> Result<String, String> {
    let name = claim.to_string();
    assert!(name.starts_with(CLAIMS));
    let mut git = Git::of(common, "fetch");
    git.configured(&NO_WORKTREE_SIDE_EFFECTS)
        .saying_in_english()
        .args([
            "--no-tags",
            "--no-write-fetch-head",
            "--no-auto-maintenance",
            "--no-recurse-submodules",
            "--refmap=",
        ]);
    let ran = git
        .named([remote.as_str(), name.as_str()])
        .run_alone(CLAIM_LIMIT)
        .map_err(|error| format!("git fetch could not be run: {error}"))?;
    remote_answer(ran).map_err(|why| format!("git fetch {remote}: {why}"))?;
    let mut git = Git::of(common, "cat-file");
    git.configured(&NO_WORKTREE_SIDE_EFFECTS)
        .fetching_nothing_lazily()
        .arg("commit");
    let said = git
        .named([oid.as_str()])
        .run(LIMIT)
        .map_err(|error| format!("git cat-file could not be run: {error}"))?
        .answer()
        .map_err(|why| format!("git cat-file: {why}"))?;
    let said = String::from_utf8_lossy(&said);
    let message = said.split_once("\n\n").map(|(_, message)| message);
    Ok(message.unwrap_or_default().to_owned())
}

pub fn swap_claim(
    common: &OsDir,
    remote: &RemoteName,
    claim: &ClaimRef,
    expected: Lease<'_>,
    next: Option<&GitOid>,
) -> Result<(), String> {
    let refspec = format!("{}:{claim}", next.map_or("", GitOid::as_str));
    assert!(!refspec.contains('\0'));
    let mut git = Git::of(common, "push");
    git.configured(&[("color.ui", "false"), ("color.push", "false")])
        .configured(&NO_WORKTREE_SIDE_EFFECTS)
        .saying_in_english()
        .args([
            "--no-verify",
            "--no-signed",
            "--no-follow-tags",
            "--no-recurse-submodules",
        ])
        .leased_claim(claim, expected);
    let ran = git
        .named([remote.as_str(), refspec.as_str()])
        .run_alone(CLAIM_LIMIT)
        .map_err(|error| format!("git push could not be run: {error}"))?;
    push_answer(ran).map_err(|why| format!("git push {remote}: {why}"))
}

fn remote_answer(ran: Ran) -> Result<Vec<u8>, String> {
    match ran {
        Ran::Ended { status, stdout, .. } if status.success() => Ok(stdout),
        Ran::Ended { status, stderr, .. } => Err(push_failure(&stderr, status)),
        Ran::Stuck => Err("it did not answer in time".to_owned()),
    }
}

fn checked_out_branch(dir: &Dir) -> Result<Option<ShortBranch>, String> {
    let Some(name) = branch(dir)? else {
        return Ok(None);
    };
    ShortBranch::parse(&name)
        .map(Some)
        .map_err(|why| format!("git symbolic-ref HEAD in {dir}: {why}"))
}

fn verify_checked_out_branch(dir: &Dir, expected: &ShortBranch) -> Result<(), String> {
    match checked_out_branch(dir)? {
        Some(current) if current == *expected => Ok(()),
        Some(other) => Err(format!(
            "HEAD moved from {expected} to {other} in {dir}; not pushing"
        )),
        None => Err(format!(
            "{dir} is no longer on branch {expected}; not pushing"
        )),
    }
}

fn branch_commit_oid(dir: &Dir, branch: &ShortBranch) -> Result<GitOid, String> {
    let local = format!("refs/heads/{branch}");
    commit_oid(dir, &local)?.ok_or_else(|| format!("branch {branch} in {dir} has no commit"))
}

#[cfg(test)]
pub fn push_if_ahead(dir: &Dir, branch: &ShortBranch) -> Result<GitOid, PushRejection> {
    push_if_ahead_replacing(dir, branch, None, false)
}

enum PushPlan<'t> {
    Arrived,
    Contained,
    Send(PushMode<'t>),
    Rewritten { remote_head: &'t GitOid },
}

fn unseen_remote(target: &PushTarget, local_head: &GitOid, unseen: &GitOid) -> PushRejection {
    PushRejection::Stale {
        local_head: local_head.clone(),
        why: format!(
            "remote tracking ref for {} on {} is at {unseen}, which was never integrated into {}; \
             integrate remote changes before pushing",
            target.branch, target.remote, target.branch
        ),
    }
}

fn plan_push<'t>(
    dir: &Dir,
    target: &PushTarget,
    tracking: &'t PushTracking,
    head: &GitOid,
    replacing_head: Option<&GitOid>,
) -> Result<PushPlan<'t>, PushRejection> {
    let TargetTracking::Mapped {
        remote_head: Some(remote_head),
        ..
    } = &tracking.target
    else {
        return Ok(PushPlan::Send(PushMode::FastForward));
    };
    if head == remote_head {
        return Ok(PushPlan::Arrived);
    }
    if replacing_head == Some(remote_head) {
        return Ok(PushPlan::Send(PushMode::ForceWithLease(Lease::At(
            remote_head,
        ))));
    }
    if is_ancestor(dir, head.as_str(), remote_head.as_str()).map_err(PushRejection::Other)? {
        return Ok(PushPlan::Contained);
    }
    if is_ancestor(dir, remote_head.as_str(), head.as_str()).map_err(PushRejection::Other)? {
        return Ok(PushPlan::Send(PushMode::FastForward));
    }
    if remote_head_seen_by_branch(dir, &target.branch, head, remote_head)
        .map_err(PushRejection::Other)?
    {
        Ok(PushPlan::Rewritten { remote_head })
    } else {
        Err(unseen_remote(target, head, remote_head))
    }
}

fn push_target(dir: &Dir, branch: &ShortBranch) -> Result<(PushTarget, PushTracking), String> {
    let target = PushTarget {
        remote: push_remote(dir, branch)?,
        branch: branch.clone(),
    };
    let tracking = push_tracking(dir, &target)?;
    Ok((target, tracking))
}

fn track_if_untracked(
    dir: &Dir,
    target: &PushTarget,
    tracking: &PushTracking,
) -> Result<(), PushRejection> {
    match tracking.upstream {
        UpstreamConfig::None => track(dir, target, &tracking.target).map_err(PushRejection::Other),
        UpstreamConfig::Configured => Ok(()),
    }
}

pub fn push_if_ahead_replacing(
    dir: &Dir,
    branch: &ShortBranch,
    replacing_head: Option<&GitOid>,
    check_arrived: bool,
) -> Result<GitOid, PushRejection> {
    if !is_clean(dir).map_err(PushRejection::Other)? {
        return Err(PushRejection::Other(
            "working tree is not clean; commit or discard changes before pushing".to_owned(),
        ));
    }
    verify_checked_out_branch(dir, branch).map_err(PushRejection::Other)?;
    let head = branch_commit_oid(dir, branch).map_err(PushRejection::Other)?;
    let (target, tracking) = push_target(dir, branch).map_err(PushRejection::Other)?;
    let mode = match plan_push(dir, &target, &tracking, &head, replacing_head)? {
        PushPlan::Arrived => {
            track_if_untracked(dir, &target, &tracking)?;
            return Ok(head);
        }
        PushPlan::Contained => return Ok(head),
        PushPlan::Send(mode) => mode,
        PushPlan::Rewritten { remote_head } => PushMode::ForceWithLease(Lease::At(remote_head)),
    };
    if check_arrived
        && remote_branch_head(dir, &target.remote, &target.branch)
            .map_err(PushRejection::Other)?
            .as_ref()
            == Some(&head)
    {
        update_tracking_ref(dir, &tracking.target, &head).map_err(PushRejection::Other)?;
        track_if_untracked(dir, &target, &tracking)?;
        return Ok(head);
    }
    push_branch(dir, &target, &head, mode)?;
    track_if_untracked(dir, &target, &tracking)?;
    Ok(head)
}

#[cfg(test)]
pub fn push_force_with_lease(
    dir: &Dir,
    branch: &ShortBranch,
    expected_head: &GitOid,
) -> Result<GitOid, PushRejection> {
    push_force_with_lease_replacing(dir, branch, expected_head, None, false)
}

pub fn push_force_with_lease_replacing(
    dir: &Dir,
    branch: &ShortBranch,
    expected_head: &GitOid,
    replacing_head: Option<&GitOid>,
    check_arrived: bool,
) -> Result<GitOid, PushRejection> {
    if !is_clean(dir).map_err(PushRejection::Other)? {
        return Err(PushRejection::Other(
            "working tree is not clean; commit or discard changes before pushing".to_owned(),
        ));
    }
    verify_checked_out_branch(dir, branch).map_err(PushRejection::Other)?;
    let head = branch_commit_oid(dir, branch).map_err(PushRejection::Other)?;
    if head != *expected_head {
        return Err(PushRejection::Other(format!(
            "HEAD moved to {head} after the rebase was checked at {expected_head}; not pushing"
        )));
    }
    push_oid_force_with_lease_checked(
        dir,
        branch,
        &head,
        expected_head,
        replacing_head,
        check_arrived,
    )?;
    Ok(expected_head.clone())
}

pub fn push_manually(dir: &Dir, push: &ManualPush) -> Result<PushOutcome, PushRejection> {
    if let Some(operation) = in_progress_operation(dir).map_err(PushRejection::Other)? {
        return Err(PushRejection::Other(format!(
            "cannot push while a git {operation} is in progress in {dir}; finish or abort it first"
        )));
    }
    let branch = checked_out_branch(dir)
        .map_err(PushRejection::Other)?
        .ok_or_else(|| PushRejection::Other(format!("{dir} has a detached HEAD; cannot push")))?;
    let head = branch_commit_oid(dir, &branch).map_err(PushRejection::Other)?;
    match push {
        ManualPush::FastForward => push_fast_forward(dir, branch, head),
        ManualPush::ForceWithLease { confirmed_head } => {
            if let Some(confirmed) = confirmed_head
                && head != *confirmed
            {
                return Err(PushRejection::Other(format!(
                    "{branch} moved to {head} after a push of {confirmed} was confirmed; not \
                     pushing"
                )));
            }
            push_oid_force_with_lease_checked(dir, &branch, &head, &head, None, false)?;
            Ok(PushOutcome::Pushed {
                branch,
                oid: head,
                forced_with_lease: true,
            })
        }
    }
}

fn push_fast_forward(
    dir: &Dir,
    branch: ShortBranch,
    head: GitOid,
) -> Result<PushOutcome, PushRejection> {
    let (target, tracking) = push_target(dir, &branch).map_err(PushRejection::Other)?;
    match plan_push(dir, &target, &tracking, &head, None)? {
        PushPlan::Arrived => {}
        PushPlan::Send(mode) => {
            assert_eq!(
                mode,
                PushMode::FastForward,
                "a push that replaces no head never forces"
            );
            push_branch(dir, &target, &head, mode)?;
        }
        PushPlan::Contained => {
            return Err(PushRejection::Other(format!(
                "{} on {} already has {head} and newer commits; nothing was pushed",
                target.branch, target.remote
            )));
        }
        PushPlan::Rewritten { .. } => {
            return Ok(PushOutcome::NeedsForceWithLease {
                reason: format!(
                    "branch {branch} diverged from {}/{branch} after local history rewrite; \
                     confirm --force-with-lease to push",
                    target.remote
                ),
                branch,
                local_head: head,
            });
        }
    }
    track_if_untracked(dir, &target, &tracking)?;
    Ok(PushOutcome::Pushed {
        branch,
        oid: head,
        forced_with_lease: false,
    })
}

pub fn push_oid_force_with_lease(
    dir: &Dir,
    branch: &ShortBranch,
    expected_local_head: &GitOid,
    target_oid: &GitOid,
    replacing_head: Option<&GitOid>,
) -> Result<(), String> {
    if !is_clean(dir)? {
        return Err(
            "working tree is not clean; commit or discard changes before pushing".to_owned(),
        );
    }
    verify_checked_out_branch(dir, branch)?;
    let local_head = branch_commit_oid(dir, branch)?;
    if local_head != *expected_local_head {
        return Err(format!(
            "HEAD moved to {local_head} after the batch was stacked at {expected_local_head}; \
             not pushing"
        ));
    }
    push_oid_force_with_lease_checked(dir, branch, &local_head, target_oid, replacing_head, false)
        .map_err(|err| err.to_string())
}

fn push_oid_force_with_lease_checked(
    dir: &Dir,
    branch: &ShortBranch,
    local_head: &GitOid,
    target_oid: &GitOid,
    replacing_head: Option<&GitOid>,
    check_arrived: bool,
) -> Result<(), PushRejection> {
    let remote = push_remote(dir, branch).map_err(PushRejection::Other)?;
    let target = PushTarget {
        remote,
        branch: branch.clone(),
    };
    let tracking = push_tracking(dir, &target).map_err(PushRejection::Other)?;
    let lease = match &tracking.target {
        TargetTracking::Unmapped => {
            return Err(PushRejection::Other(format!(
                "remote {} has no fetch refspec mapping refs/heads/{}; cannot compute a safe \
                 force-with-lease expectation",
                target.remote, target.branch
            )));
        }
        TargetTracking::Mapped { remote_head, .. } => {
            if let Some(expected) = remote_head.as_ref()
                && replacing_head == Some(expected)
            {
                Lease::At(expected)
            } else {
                match classify_remote_tip(dir, &target.branch, local_head, remote_head.as_ref())
                    .map_err(PushRejection::Other)?
                {
                    RemoteTip::Absent => Lease::Absent,
                    RemoteTip::SeenOnBranch(expected) => Lease::At(expected),
                    RemoteTip::UnseenByBranch(unseen) => {
                        return Err(unseen_remote(&target, local_head, unseen));
                    }
                }
            }
        }
    };
    if check_arrived
        && remote_branch_head(dir, &target.remote, &target.branch)
            .map_err(PushRejection::Other)?
            .as_ref()
            == Some(target_oid)
    {
        update_tracking_ref(dir, &tracking.target, target_oid).map_err(PushRejection::Other)?;
        if tracking.upstream == UpstreamConfig::None {
            track(dir, &target, &tracking.target).map_err(PushRejection::Other)?;
        }
        return Ok(());
    }
    push_branch(dir, &target, target_oid, PushMode::ForceWithLease(lease))?;
    if tracking.upstream == UpstreamConfig::None {
        track(dir, &target, &tracking.target).map_err(PushRejection::Other)?;
    }
    Ok(())
}

fn tree_oid(dir: &Dir, commit: &GitOid) -> Result<GitOid, String> {
    let spec = format!("{commit}^{{tree}}");
    let mut git = Git::at(dir, "rev-parse");
    git.args(["--verify", "--quiet"]);
    let ran = git
        .named([spec.as_str()])
        .run(LIMIT)
        .map_err(|error| format!("git rev-parse {spec} in {dir} could not be run: {error}"))?;
    let said = ran
        .answer()
        .map_err(|why| format!("git rev-parse {spec} in {dir}: {why}"))?;
    match one_line(said) {
        Some(oid) => {
            GitOid::parse(&oid).map_err(|why| format!("git rev-parse {spec} in {dir}: {why}"))
        }
        None => Err(format!("git rev-parse {spec} in {dir} said no oid")),
    }
}

fn fetch_remote_branch(
    dir: &Dir,
    remote: &RemoteName,
    branch: &ShortBranch,
    tracking_ref: Option<&str>,
) -> Result<GitOid, String> {
    let remote_tracking_ref = tracking_ref.filter(|refname| refname.starts_with("refs/remotes/"));
    let refspec = match remote_tracking_ref {
        Some(tracking_ref) => {
            assert!(
                tracking_ref.starts_with("refs/remotes/"),
                "fetch destination stays under refs/remotes/"
            );
            assert!(!tracking_ref.contains('\0'), "tracking ref has no NUL");
            format!("+refs/heads/{branch}:{tracking_ref}")
        }
        None => format!("refs/heads/{branch}"),
    };
    let mut git = Git::at(dir, "fetch");
    git.configured(&NO_WORKTREE_SIDE_EFFECTS)
        .saying_in_english()
        .args(["--no-tags", "--refmap="]);
    let ran = git
        .named([remote.as_str(), refspec.as_str()])
        .run_alone(PUSH_LIMIT)
        .map_err(|error| format!("git fetch in {dir} could not be run: {error}"))?;
    match ran {
        Ran::Ended { status, .. } if status.success() => {}
        Ran::Ended { status, stderr, .. } => {
            return Err(format!(
                "git fetch {remote} {branch} in {dir}: {}",
                push_failure(&stderr, status)
            ));
        }
        Ran::Stuck => {
            return Err(format!(
                "git fetch {remote} {branch} in {dir}: it did not answer in time"
            ));
        }
    }
    let resolved_ref = remote_tracking_ref.unwrap_or("FETCH_HEAD");
    commit_oid(dir, resolved_ref)?.ok_or_else(|| {
        format!("fetched {branch} from {remote} in {dir}, but {resolved_ref} has no commit")
    })
}

fn base_remote_and_branch(
    dir: &Dir,
    push_remote: &RemoteName,
    base_branch: Option<&ShortBranch>,
) -> Result<(RemoteName, ShortBranch), String> {
    match base_branch {
        Some(base) => {
            let remote = match default_branch(dir, LIMIT) {
                Ok(DefaultBranch::Remote { remote, .. }) => {
                    RemoteName::parse(remote).expect("DEFAULT_REMOTES entries are valid remotes")
                }
                Ok(DefaultBranch::Local { .. }) | Err(_) => push_remote.clone(),
            };
            Ok((remote, base.clone()))
        }
        None => match default_branch(dir, LIMIT)? {
            DefaultBranch::Remote { remote, branch } => {
                let remote =
                    RemoteName::parse(remote).expect("DEFAULT_REMOTES entries are valid remotes");
                let branch = ShortBranch::parse(&branch)
                    .map_err(|why| format!("default branch {branch} in {dir}: {why}"))?;
                Ok((remote, branch))
            }
            DefaultBranch::Local { branch } => {
                let branch = ShortBranch::parse(&branch)
                    .map_err(|why| format!("default branch {branch} in {dir}: {why}"))?;
                Ok((push_remote.clone(), branch))
            }
        },
    }
}

fn fetch_base_oid(
    dir: &Dir,
    push_remote: &RemoteName,
    base_branch: Option<&ShortBranch>,
) -> Result<GitOid, String> {
    let (remote, branch) = base_remote_and_branch(dir, push_remote, base_branch)?;
    let local_ref = format!("refs/heads/{branch}");
    let refspecs = fetch_refspecs(dir, &remote)?;
    let tracking_ref = map_fetch_refspec(refspecs.iter().map(String::as_str), &local_ref);
    fetch_remote_branch(dir, &remote, &branch, tracking_ref.as_deref())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CaughtUp {
    Already,
    Forward { base: GitOid },
    OwnCommits,
}

pub fn catch_up_to_base(dir: &Dir, branch: &ShortBranch) -> Result<CaughtUp, String> {
    let remote = push_remote(dir, branch)?;
    let base = fetch_base_oid(dir, &remote, None)?;
    let head = branch_commit_oid(dir, branch)?;
    if is_ancestor(dir, base.as_str(), head.as_str())? {
        return Ok(CaughtUp::Already);
    }
    if !is_ancestor(dir, head.as_str(), base.as_str())? {
        return Ok(CaughtUp::OwnCommits);
    }
    fast_forward_to(dir, &base)?;
    let updated = branch_commit_oid(dir, branch)?;
    if updated != base {
        return Err(format!(
            "{branch} in {dir} is at {updated} after moving up to its base, expected {base}"
        ));
    }
    Ok(CaughtUp::Forward { base })
}

fn verify_clean_branch_at(
    dir: &Dir,
    branch: &ShortBranch,
    expected_head: &GitOid,
) -> Result<(), String> {
    if !is_clean(dir)? {
        return Err("working tree is not clean; commit or discard changes first".to_owned());
    }
    if rebase_in_progress(dir)? {
        return Err("a rebase is in progress; finish or abort it first".to_owned());
    }
    verify_checked_out_branch(dir, branch)?;
    let head = branch_commit_oid(dir, branch)?;
    if head != *expected_head {
        return Err(format!("HEAD moved to {head} (expected {expected_head})"));
    }
    Ok(())
}

fn fast_forward_to(dir: &Dir, target: &GitOid) -> Result<(), String> {
    let mut git = Git::at(dir, "merge");
    git.configured(&NO_WORKTREE_SIDE_EFFECTS)
        .saying_in_english()
        .arg("--ff-only");
    let ran = git
        .named([target.as_str()])
        .run_alone(LIMIT)
        .map_err(|error| format!("git merge --ff-only in {dir} could not be run: {error}"))?;
    ran.answer()
        .map(|_| ())
        .map_err(|why| format!("git merge --ff-only {target} in {dir}: {why}"))
}

fn adopt_same_tree_ref(
    dir: &Dir,
    branch: &ShortBranch,
    expected_head: &GitOid,
    target: &GitOid,
) -> Result<(), String> {
    assert_ne!(
        target, expected_head,
        "adopting a remote head moves to a distinct commit"
    );
    let local_ref = format!("refs/heads/{branch}");
    let mut git = Git::at(dir, "update-ref");
    git.configured(&NO_WORKTREE_SIDE_EFFECTS)
        .saying_in_english()
        .args(["-m", "luned: adopt matching remote head"]);
    let ran = git
        .named([local_ref.as_str(), target.as_str(), expected_head.as_str()])
        .run_alone(LIMIT)
        .map_err(|error| format!("git update-ref in {dir} could not be run: {error}"))?;
    ran.answer().map(|_| ()).map_err(|why| {
        if let Ok(Some(current)) = commit_oid(dir, &local_ref)
            && current != *expected_head
        {
            return format!("HEAD moved to {current} (expected {expected_head})");
        }
        format!("git update-ref {local_ref} {target} in {dir}: {why}")
    })
}

fn fetch_pushed_head(dir: &Dir, branch: &ShortBranch) -> Result<FetchedHead, String> {
    let remote = push_remote(dir, branch)?;
    let target = PushTarget {
        remote,
        branch: branch.clone(),
    };
    let tracking = push_tracking(dir, &target)?;
    let tracking_ref = match &tracking.target {
        TargetTracking::Mapped { tracking_ref, .. } => Some(tracking_ref.as_str()),
        TargetTracking::Unmapped => None,
    };
    let oid = fetch_remote_branch(dir, &target.remote, &target.branch, tracking_ref)?;
    Ok(FetchedHead {
        target,
        tracking,
        oid,
    })
}

fn standing_of(
    dir: &Dir,
    branch: &ShortBranch,
    local_head: &GitOid,
    remote_head: &GitOid,
    replacing_head: Option<&GitOid>,
) -> Result<RemoteStanding, String> {
    if remote_head == local_head || replacing_head == Some(remote_head) {
        return Ok(RemoteStanding::NothingNew);
    }
    if is_ancestor(dir, local_head.as_str(), remote_head.as_str())? {
        return Ok(RemoteStanding::Ahead(remote_head.clone()));
    }
    if remote_head_seen_by_branch(dir, branch, local_head, remote_head)? {
        return Ok(RemoteStanding::NothingNew);
    }
    Ok(RemoteStanding::Diverged)
}

pub fn fetched_remote_standing(
    dir: &Dir,
    branch: &ShortBranch,
    local_head: &GitOid,
) -> Result<RemoteStanding, String> {
    let fetched = fetch_pushed_head(dir, branch)?;
    standing_of(dir, branch, local_head, &fetched.oid, None)
}

pub fn reconcile_before_rebase(
    dir: &Dir,
    branch: &ShortBranch,
    local_head: &GitOid,
    base_branch: Option<&ShortBranch>,
    replacing_head: Option<&GitOid>,
) -> Result<RebaseStart, String> {
    verify_clean_branch_at(dir, branch, local_head)?;
    let fetched = fetch_pushed_head(dir, branch)?;
    match standing_of(dir, branch, local_head, &fetched.oid, replacing_head)? {
        RemoteStanding::NothingNew => Ok(RebaseStart::From(local_head.clone())),
        RemoteStanding::Ahead(_) | RemoteStanding::Diverged => {
            match reconcile_fetched_head(dir, branch, local_head, base_branch, fetched)? {
                RemoteHeadCheck::SameAsLocal(head)
                | RemoteHeadCheck::FastForwarded(head)
                | RemoteHeadCheck::Adopted(head) => Ok(RebaseStart::From(head)),
                RemoteHeadCheck::Diverged {
                    local_head,
                    remote_head,
                } => Ok(RebaseStart::Diverged {
                    local_head,
                    remote_head,
                }),
            }
        }
    }
}

pub fn reconcile_remote_head(
    dir: &Dir,
    branch: &ShortBranch,
    local_head: &GitOid,
    base_branch: Option<&ShortBranch>,
) -> Result<RemoteHeadCheck, String> {
    verify_clean_branch_at(dir, branch, local_head)?;
    let fetched = fetch_pushed_head(dir, branch)?;
    reconcile_fetched_head(dir, branch, local_head, base_branch, fetched)
}

fn reconcile_fetched_head(
    dir: &Dir,
    branch: &ShortBranch,
    local_head: &GitOid,
    base_branch: Option<&ShortBranch>,
    fetched: FetchedHead,
) -> Result<RemoteHeadCheck, String> {
    let FetchedHead {
        target,
        tracking,
        oid: remote_head,
    } = fetched;
    if remote_head == *local_head {
        if tracking.upstream == UpstreamConfig::None {
            track(dir, &target, &tracking.target)?;
        }
        return Ok(RemoteHeadCheck::SameAsLocal(remote_head));
    }
    assert_ne!(
        remote_head, *local_head,
        "reconcile_remote_head only compares distinct local and remote heads"
    );
    if is_ancestor(dir, local_head.as_str(), remote_head.as_str())? {
        verify_clean_branch_at(dir, branch, local_head)?;
        fast_forward_to(dir, &remote_head)?;
        let updated = branch_commit_oid(dir, branch)?;
        if updated != remote_head {
            return Err(format!(
                "{dir} is at {updated} after fast-forwarding, expected {remote_head}"
            ));
        }
        if tracking.upstream == UpstreamConfig::None {
            track(dir, &target, &tracking.target)?;
        }
        return Ok(RemoteHeadCheck::FastForwarded(remote_head));
    }
    let local_tree = tree_oid(dir, local_head)?;
    let remote_tree = tree_oid(dir, &remote_head)?;
    if local_tree == remote_tree {
        let base_oid = fetch_base_oid(dir, &target.remote, base_branch)?;
        if is_ancestor(dir, base_oid.as_str(), remote_head.as_str())? {
            assert_eq!(
                local_tree, remote_tree,
                "same-tree adoption only updates refs when trees match"
            );
            verify_clean_branch_at(dir, branch, local_head)?;
            adopt_same_tree_ref(dir, branch, local_head, &remote_head)?;
            let updated = branch_commit_oid(dir, branch)?;
            if updated != remote_head {
                return Err(format!(
                    "{dir} is at {updated} after adopting remote head, expected {remote_head}"
                ));
            }
            if tracking.upstream == UpstreamConfig::None {
                track(dir, &target, &tracking.target)?;
            }
            return Ok(RemoteHeadCheck::Adopted(remote_head));
        }
    }
    Ok(RemoteHeadCheck::Diverged {
        local_head: local_head.clone(),
        remote_head,
    })
}

pub fn merge_base(dir: &Dir, a: &GitOid, b: &GitOid) -> Result<GitOid, String> {
    let ran = Git::at(dir, "merge-base")
        .named([a.as_str(), b.as_str()])
        .run(LIMIT)
        .map_err(|error| format!("git merge-base in {dir} could not be run: {error}"))?;
    let stdout = ran
        .answer()
        .map_err(|why| format!("git merge-base in {dir}: {why}"))?;
    let raw = String::from_utf8(stdout)
        .map_err(|_| format!("git merge-base in {dir} returned non-UTF-8 output"))?;
    let trimmed = raw.trim();
    GitOid::parse(trimmed)
        .map_err(|why| format!("git merge-base in {dir} returned invalid oid {trimmed:?}: {why}"))
}

pub fn merge_tree(
    dir: &Dir,
    base: &GitOid,
    ours: &GitOid,
    theirs: &GitOid,
) -> Result<Option<GitOid>, String> {
    let mut git = Git::at(dir, "merge-tree");
    git.args(["--write-tree", "--no-messages"])
        .merge_base_oid(base);
    let ran = git
        .named([ours.as_str(), theirs.as_str()])
        .run(LIMIT)
        .map_err(|error| format!("git merge-tree in {dir} could not be run: {error}"))?;
    match ran {
        Ran::Ended { status, stdout, .. } if status.success() => {
            let raw = String::from_utf8(stdout)
                .map_err(|_| format!("git merge-tree in {dir} returned non-UTF-8 output"))?;
            let line = raw
                .lines()
                .next()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .ok_or_else(|| format!("git merge-tree in {dir} returned no tree oid"))?;
            let tree = GitOid::parse(line).map_err(|why| {
                format!("git merge-tree in {dir} returned invalid tree oid {line:?}: {why}")
            })?;
            Ok(Some(tree))
        }
        Ran::Ended { status, .. } if status.code() == Some(1) => Ok(None),
        Ran::Ended { status, stderr, .. } => {
            let why = String::from_utf8_lossy(&stderr);
            let line = why.lines().next().map_or("", str::trim);
            if line.is_empty() {
                Err(format!("git merge-tree in {dir}: {status}"))
            } else {
                Err(format!("git merge-tree in {dir}: {line}"))
            }
        }
        Ran::Stuck => Err(format!(
            "git merge-tree in {dir}: it did not answer in time"
        )),
    }
}

pub fn commit_tree(
    dir: &Dir,
    tree: &GitOid,
    parent: &GitOid,
    message: &str,
) -> Result<GitOid, String> {
    let mut git = Git::at(dir, "commit-tree");
    git.commit_tree_args(tree, parent, message);
    let ran = git
        .run(LIMIT)
        .map_err(|error| format!("git commit-tree in {dir} could not be run: {error}"))?;
    let stdout = ran
        .answer()
        .map_err(|why| format!("git commit-tree in {dir}: {why}"))?;
    let raw = String::from_utf8(stdout)
        .map_err(|_| format!("git commit-tree in {dir} returned non-UTF-8 output"))?;
    let trimmed = raw.trim();
    GitOid::parse(trimmed)
        .map_err(|why| format!("git commit-tree in {dir} returned invalid oid {trimmed:?}: {why}"))
}

pub fn commit_subject(dir: &Dir, oid: &GitOid) -> Result<String, String> {
    let mut git = Git::at(dir, "show");
    git.args(["-s", "--format=%s"]);
    let ran = git
        .named([oid.as_str()])
        .run(LIMIT)
        .map_err(|error| format!("git show in {dir} could not be run: {error}"))?;
    let stdout = ran
        .answer()
        .map_err(|why| format!("git show in {dir}: {why}"))?;
    let raw = String::from_utf8(stdout)
        .map_err(|_| format!("git show in {dir} returned non-UTF-8 output"))?;
    Ok(raw.trim().to_owned())
}

fn pushed_refspec(head: &GitOid, branch: &ShortBranch) -> String {
    format!("{head}:refs/heads/{branch}")
}

fn track(dir: &Dir, target: &PushTarget, tracking: &TargetTracking) -> Result<(), String> {
    if let TargetTracking::Mapped { tracking_ref, .. } = tracking
        && commit_oid(dir, tracking_ref)?.is_some()
    {
        let mut git = Git::at(dir, "branch");
        git.set_upstream_to(tracking_ref);
        let ran = git
            .named([target.branch.as_str()])
            .run(LIMIT)
            .map_err(|error| {
                format!("git branch --set-upstream-to in {dir} could not be run: {error}")
            })?;
        ran.answer()
            .map_err(|why| format!("git branch --set-upstream-to in {dir}: {why}"))?;
        return Ok(());
    }
    let merge = format!("refs/heads/{}", target.branch);
    for (key, value) in [
        (
            format!("branch.{}.remote", target.branch),
            target.remote.as_str(),
        ),
        (format!("branch.{}.merge", target.branch), merge.as_str()),
    ] {
        says(dir, "config", &[], &[key.as_str(), value])?;
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct AbsPath(PathBuf);

impl AbsPath {
    fn canonical(path: &Path) -> io::Result<Self> {
        let real = fs::canonicalize(path)?;
        assert!(real.is_absolute() && !real.as_os_str().is_empty());
        Ok(AbsPath(real))
    }

    #[cfg(test)]
    fn from_absolute(path: PathBuf) -> Option<Self> {
        path.is_absolute().then_some(AbsPath(path))
    }

    fn join(&self, part: impl AsRef<Path>) -> Self {
        let joined = self.0.join(part);
        assert!(joined.is_absolute() && !joined.as_os_str().is_empty());
        AbsPath(joined)
    }

    fn as_path(&self) -> &Path {
        &self.0
    }

    fn to_str(&self) -> Option<&str> {
        self.0.to_str()
    }

    fn is_dir(&self) -> bool {
        self.0.is_dir()
    }

    fn starts_with(&self, base: &Path) -> bool {
        self.0.starts_with(base)
    }

    fn ends_with(&self, child: impl AsRef<Path>) -> bool {
        self.0.ends_with(child)
    }

    fn display(&self) -> std::path::Display<'_> {
        self.0.display()
    }
}

impl Borrow<Path> for AbsPath {
    fn borrow(&self) -> &Path {
        &self.0
    }
}

impl AsRef<OsStr> for AbsPath {
    fn as_ref(&self) -> &OsStr {
        self.0.as_os_str()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct NonEmptyPathBuf(PathBuf);

impl NonEmptyPathBuf {
    fn new(path: PathBuf) -> Option<Self> {
        (!path.as_os_str().is_empty()).then_some(NonEmptyPathBuf(path))
    }

    fn as_path(&self) -> &Path {
        &self.0
    }

    fn starts_with(&self, base: &Path) -> bool {
        self.0.starts_with(base)
    }

    fn parent(&self) -> Option<&Path> {
        self.0.parent()
    }
}

impl Borrow<Path> for NonEmptyPathBuf {
    fn borrow(&self) -> &Path {
        &self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DirIdentity {
    dev: u64,
    ino: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum DotGitStamp {
    Dir(DirIdentity),
    File(u64, u64, SystemTime),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PlaceStamp {
    dot_git: DotGitStamp,
    own: DirIdentity,
    common: DirIdentity,
}

#[derive(Clone, PartialEq, Eq)]
struct Place {
    top: AbsPath,
    own: AbsPath,
    common: AbsPath,
}

impl Place {
    fn stamp(&self) -> Option<PlaceStamp> {
        let dot_git_meta = fs::symlink_metadata(self.top.join(".git").as_path()).ok()?;
        let dot_git = if dot_git_meta.file_type().is_dir() {
            DotGitStamp::Dir(DirIdentity {
                dev: dot_git_meta.dev(),
                ino: dot_git_meta.ino(),
            })
        } else if dot_git_meta.file_type().is_file() {
            DotGitStamp::File(
                dot_git_meta.len(),
                dot_git_meta.ino(),
                dot_git_meta.modified().ok()?,
            )
        } else {
            return None;
        };
        let own_meta = fs::metadata(self.own.as_path()).ok()?;
        if !own_meta.file_type().is_dir() {
            return None;
        }
        let common_meta = fs::metadata(self.common.as_path()).ok()?;
        if !common_meta.file_type().is_dir() {
            return None;
        }
        Some(PlaceStamp {
            dot_git,
            own: DirIdentity {
                dev: own_meta.dev(),
                ino: own_meta.ino(),
            },
            common: DirIdentity {
                dev: common_meta.dev(),
                ino: common_meta.ino(),
            },
        })
    }
}

fn hint_top(dir: &Dir) -> Option<AbsPath> {
    let canonical = AbsPath::canonical(dir.as_path()).ok()?;
    let mut current = canonical.as_path();
    let mut depth = 0usize;
    loop {
        if current.file_name() == Some(OsStr::new(".git")) {
            return None;
        }
        if let Ok(meta) = fs::metadata(current.join(".git"))
            && (meta.file_type().is_dir() || meta.file_type().is_file())
        {
            return AbsPath::canonical(current).ok();
        }
        if depth == PATH_ANCESTORS_MAX {
            return None;
        }
        depth += 1;
        current = current.parent()?;
    }
}

#[derive(Clone, PartialEq, Eq)]
enum PlaceOutcome {
    In(Place),
    Outside,
    Unanswered,
}

#[cfg(test)]
impl PlaceOutcome {
    fn unwrap_in(self) -> Place {
        match self {
            PlaceOutcome::In(place) => place,
            PlaceOutcome::Outside => panic!("expected git worktree place, got Outside"),
            PlaceOutcome::Unanswered => panic!("expected git worktree place, got Unanswered"),
        }
    }
}

fn place(dir: impl AsRef<OsStr>) -> PlaceOutcome {
    place_within(dir, LIMIT)
}

const NOT_IN_WORK_TREE: &str = "fatal: this operation must be run in a work tree";

fn not_a_directory(stderr: &[u8]) -> bool {
    stderr.starts_with(b"fatal: cannot change to ")
        && stderr.trim_ascii_end().ends_with(b": Not a directory")
}

pub(crate) fn outside_place(stderr: &[u8]) -> bool {
    stderr.starts_with(IN_NO_REPOSITORY.as_bytes())
        || stderr.starts_with(NOT_IN_WORK_TREE.as_bytes())
        || stderr.starts_with(BARE_UNREAD.as_bytes())
        || directory_gone(stderr)
        || not_a_directory(stderr)
}

fn place_within(dir: impl AsRef<OsStr>, limit: Duration) -> PlaceOutcome {
    assert!(!limit.is_zero() && limit <= LIMIT);
    let mut git = Git::at(dir, "rev-parse");
    git.args([
        "--path-format=absolute",
        "--show-toplevel",
        "--git-dir",
        "--git-common-dir",
    ]);
    match git.run(limit) {
        Ok(Ran::Ended { status, stdout, .. }) if status.success() => match Place::parse(&stdout) {
            Some(place) => PlaceOutcome::In(place),
            None => PlaceOutcome::Unanswered,
        },
        Ok(Ran::Ended { status, stderr, .. })
            if status.code().is_some() && outside_place(&stderr) =>
        {
            PlaceOutcome::Outside
        }
        Ok(Ran::Ended { .. } | Ran::Stuck) | Err(_) => PlaceOutcome::Unanswered,
    }
}

impl Place {
    fn parse(said: &[u8]) -> Option<Place> {
        let lines = said.strip_suffix(b"\n")?.split(|byte| *byte == b'\n');
        let [top, own, common]: [&[u8]; 3] = lines.collect::<Vec<_>>().try_into().ok()?;
        let real = |path: &[u8]| AbsPath::canonical(Path::new(OsStr::from_bytes(path))).ok();
        Some(Place {
            top: real(top)?,
            own: real(own)?,
            common: real(common)?,
        })
    }
}

fn listed(top: &AbsPath) -> Result<Vec<u8>, String> {
    let mut git = Git::at(top, "ls-files");
    git.arg("-z");
    let ran = git.run(LIMIT).map_err(|error| {
        format!(
            "git ls-files in {} could not be run: {error}",
            top.display()
        )
    })?;
    ran.answer()
        .map_err(|why| format!("git ls-files in {}: {why}", top.display()))
}

#[derive(Clone, PartialEq, Eq)]
struct TrackedDirs(BTreeSet<AbsPath>);

impl TrackedDirs {
    #[cfg(test)]
    fn from_paths(dirs: BTreeSet<AbsPath>) -> Self {
        assert!(!dirs.is_empty() && dirs.len() <= TREE_DIRS_MAX);
        TrackedDirs(dirs)
    }

    fn get(&self, path: &Path) -> Option<&AbsPath> {
        self.0.get(path)
    }

    fn iter(&self) -> impl Iterator<Item = &AbsPath> {
        self.0.iter()
    }

    fn difference<'a>(&'a self, other: &'a TrackedDirs) -> impl Iterator<Item = &'a AbsPath> {
        self.0.difference(&other.0)
    }

    fn range_under<'a>(&'a self, root: &'a Path) -> impl Iterator<Item = &'a AbsPath> {
        self.0
            .range::<Path, _>((Bound::Included(root), Bound::Unbounded))
            .take_while(move |dir| dir.starts_with(root))
    }
}

fn tracked(top: &AbsPath, listed: &[u8]) -> Option<TrackedDirs> {
    let mut dirs = BTreeSet::from([top.clone()]);
    for path in listed.split(|byte| *byte == 0) {
        let path = Path::new(OsStr::from_bytes(path));
        for dir in path
            .ancestors()
            .skip(1)
            .take_while(|dir| !dir.as_os_str().is_empty())
        {
            if !dirs.insert(top.join(dir)) {
                break;
            }
        }
        if dirs.len() > TREE_DIRS_MAX {
            return None;
        }
    }
    Some(TrackedDirs(dirs))
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().expect("git watch routing mutex poisoned")
}

fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_dir())
}

fn resolve_tracked_path(path: &AbsPath) -> Option<AbsPath> {
    if !is_real_dir(path.as_path()) {
        return None;
    }
    #[cfg(target_os = "macos")]
    {
        AbsPath::canonical(path.as_path()).ok()
    }
    #[cfg(not(target_os = "macos"))]
    {
        Some(path.clone())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct WatchAliases(BTreeMap<AbsPath, AbsPath>);

impl WatchAliases {
    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn get(&self, logical: &AbsPath) -> Option<&AbsPath> {
        self.0.get(logical)
    }

    fn watched_for<'a>(&'a self, logical: &'a AbsPath) -> &'a AbsPath {
        self.0.get(logical).unwrap_or(logical)
    }

    fn set(&mut self, logical: AbsPath, actual: AbsPath) {
        if actual == logical {
            self.0.remove(&logical);
        } else {
            self.0.insert(logical, actual);
        }
    }

    fn remove(&mut self, logical: &AbsPath) -> Option<AbsPath> {
        self.0.remove(logical)
    }

    fn contains_actual(&self, actual: &Path) -> bool {
        self.0.values().any(|path| path.as_path() == actual)
    }

    fn iter(&self) -> impl Iterator<Item = (&AbsPath, &AbsPath)> {
        self.0.iter()
    }

    fn clear(&mut self) {
        self.0.clear();
    }
}

fn git_folders(place: &Place) -> BTreeMap<AbsPath, RecursiveMode> {
    use RecursiveMode::{NonRecursive, Recursive};
    let folders = [&place.own, &place.common].map(|folder| (folder.clone(), NonRecursive));
    let refs = [
        (refs_folder(place), Recursive),
        (place.common.join("reftable"), NonRecursive),
        (place.own.join("reftable"), NonRecursive),
    ];
    let paths: BTreeMap<AbsPath, RecursiveMode> = folders
        .into_iter()
        .chain(refs)
        .filter(|(path, _)| path.is_dir())
        .collect();
    assert!(paths.len() <= GIT_FOLDERS_MAX);
    paths
}

fn refs_folder(place: &Place) -> AbsPath {
    let refs = place.common.join("refs");
    AbsPath::canonical(refs.as_path()).unwrap_or(refs)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ReadRefs(BTreeSet<String>);

impl ReadRefs {
    fn counting(branch: &str, upstream: Option<&str>, consulted: Vec<String>) -> WantedRefs {
        let mut read = BTreeSet::from([format!("refs/heads/{branch}"), STASH_REF.to_owned()]);
        read.extend(upstream.map(str::to_owned));
        assert!(read.len() <= BRANCH_REFS_MAX);
        assert!(consulted.len() <= DEFAULTS_CONSULTED_MAX);
        read.extend(consulted);
        if read.iter().all(|name| name.starts_with(REFS)) {
            WantedRefs::Only(ReadRefs::of(read))
        } else {
            WantedRefs::All
        }
    }

    fn detached() -> ReadRefs {
        ReadRefs::of(BTreeSet::from([STASH_REF.to_owned()]))
    }

    fn of(read: BTreeSet<String>) -> ReadRefs {
        assert!(read.len() <= WANTED_REFS_MAX);
        assert!(read.iter().all(|name| name.starts_with(REFS)));
        ReadRefs(read)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum WantedRefs {
    All,
    Only(ReadRefs),
}

impl WantedRefs {
    fn has(&self, under_refs: &Path) -> bool {
        let WantedRefs::Only(ReadRefs(wanted)) = self else {
            return true;
        };
        let Some(under_refs) = under_refs.to_str().filter(|under| !under.is_empty()) else {
            return true;
        };
        if under_refs.ends_with(LOCK) {
            return false;
        }
        let name = format!("refs/{under_refs}");
        wanted.iter().any(|wanted| {
            wanted
                .strip_prefix(name.as_str())
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        })
    }
}

const OTHER_WORKTREES_UNREAD: [&str; 12] = [
    "HEAD",
    "index",
    "COMMIT_EDITMSG",
    "MERGE_MSG",
    "MERGE_MODE",
    "SQUASH_MSG",
    "AUTO_MERGE",
    "rebase-merge",
    "rebase-apply",
    "sequencer",
    "logs",
    "objects",
];

const LOCK: &str = ".lock";

fn unread_in_common(name: &OsStr, linked: bool) -> bool {
    let Some(name) = name.to_str() else {
        return false;
    };
    let unread_by_linked = OTHER_WORKTREES_UNREAD.contains(&name) || name.ends_with("_HEAD");
    name.ends_with(LOCK) || (linked && unread_by_linked)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RefFilter {
    refs: AbsPath,
    common: AbsPath,
    linked: bool,
    wanted: WantedRefs,
}

impl RefFilter {
    fn of(place: &Place, wanted: WantedRefs) -> RefFilter {
        RefFilter {
            refs: refs_folder(place),
            common: place.common.clone(),
            linked: place.own != place.common,
            wanted,
        }
    }

    fn hears(&self, path: &Path) -> bool {
        if let Ok(under_refs) = path.strip_prefix(self.refs.as_path()) {
            return self.wanted.has(under_refs);
        }
        match (path.parent(), path.file_name()) {
            (Some(parent), Some(name)) if parent == self.common.as_path() => {
                !unread_in_common(name, self.linked)
            }
            _ => true,
        }
    }
}

fn watched_with(
    place: &Place,
    tracked: Option<&TrackedDirs>,
    resolve: impl Fn(&AbsPath) -> Option<AbsPath>,
) -> (BTreeMap<AbsPath, RecursiveMode>, WatchAliases) {
    let mut paths = BTreeMap::new();
    let mut aliases = WatchAliases::default();
    if let Some(tracked) = tracked {
        for dir in tracked.iter() {
            for candidate in [dir.clone(), dir.join(".git")] {
                if let Some(actual) = resolve(&candidate) {
                    aliases.set(candidate, actual.clone());
                    paths.insert(actual, RecursiveMode::NonRecursive);
                }
            }
        }
    }
    paths.extend(git_folders(place));
    assert!(paths.len() <= TREE_PATHS_MAX);
    (paths, aliases)
}

fn watched(
    place: &Place,
    tracked: Option<&TrackedDirs>,
) -> (BTreeMap<AbsPath, RecursiveMode>, WatchAliases) {
    watched_with(place, tracked, resolve_tracked_path)
}

fn stamp(path: &Path) -> Option<(u64, u64, SystemTime)> {
    let index = fs::metadata(path).ok()?;
    Some((index.ino(), index.len(), index.modified().ok()?))
}

fn denied(error: &notify::Error) -> bool {
    match &error.kind {
        notify::ErrorKind::Io(error) => error.kind() == io::ErrorKind::PermissionDenied,
        _ => false,
    }
}

fn wake_up(wake: &SyncSender<()>) {
    match wake.try_send(()) {
        Ok(()) | Err(TrySendError::Full(()) | TrySendError::Disconnected(())) => {}
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct TreeId(u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct OutsideId(u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum WatchKey {
    Tree(TreeId),
    Outside(OutsideId),
}

#[derive(Debug)]
struct TreeWatch {
    id: TreeId,
    paths: BTreeMap<AbsPath, RecursiveMode>,
    #[cfg(debug_assertions)]
    armed: bool,
}

impl TreeWatch {
    fn new(id: TreeId, paths: BTreeMap<AbsPath, RecursiveMode>) -> Self {
        TreeWatch {
            id,
            paths,
            #[cfg(debug_assertions)]
            armed: true,
        }
    }

    fn id(&self) -> TreeId {
        self.id
    }

    fn paths(&self) -> &BTreeMap<AbsPath, RecursiveMode> {
        &self.paths
    }

    fn disarm(mut self) -> (TreeId, BTreeMap<AbsPath, RecursiveMode>) {
        #[cfg(debug_assertions)]
        {
            self.armed = false;
        }
        (self.id, mem::take(&mut self.paths))
    }
}

#[cfg(debug_assertions)]
impl Drop for TreeWatch {
    fn drop(&mut self) {
        assert!(
            !self.armed || thread::panicking(),
            "tree watch dropped without being removed from Watches"
        );
    }
}

#[derive(Debug)]
struct OutsideWatch {
    id: OutsideId,
    paths: BTreeMap<AbsPath, RecursiveMode>,
    #[cfg(debug_assertions)]
    armed: bool,
}

impl OutsideWatch {
    fn new(id: OutsideId, paths: BTreeMap<AbsPath, RecursiveMode>) -> Self {
        OutsideWatch {
            id,
            paths,
            #[cfg(debug_assertions)]
            armed: true,
        }
    }

    fn id(&self) -> OutsideId {
        self.id
    }

    fn disarm(mut self) -> (OutsideId, BTreeMap<AbsPath, RecursiveMode>) {
        #[cfg(debug_assertions)]
        {
            self.armed = false;
        }
        (self.id, mem::take(&mut self.paths))
    }
}

#[cfg(debug_assertions)]
impl Drop for OutsideWatch {
    fn drop(&mut self) {
        assert!(
            !self.armed || thread::panicking(),
            "outside watch dropped without being removed from Watches"
        );
    }
}

struct DirEvents(BTreeSet<NonEmptyPathBuf>);

impl DirEvents {
    fn single(path: NonEmptyPathBuf) -> Self {
        DirEvents(BTreeSet::from([path]))
    }

    fn insert(&mut self, path: &NonEmptyPathBuf) -> bool {
        if self.0.contains(path) {
            return true;
        }
        if self.0.len() < DIR_EVENTS_MAX {
            self.0.insert(path.clone());
            true
        } else {
            false
        }
    }

    fn iter(&self) -> impl Iterator<Item = &NonEmptyPathBuf> {
        self.0.iter()
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.0.len()
    }

    #[cfg(test)]
    fn paths(&self) -> &BTreeSet<NonEmptyPathBuf> {
        &self.0
    }
}

enum Dirs {
    None,
    Under(DirEvents),
    All,
}

impl Dirs {
    fn record(&mut self, path: &NonEmptyPathBuf) {
        match self {
            Dirs::All => {}
            Dirs::None => *self = Dirs::Under(DirEvents::single(path.clone())),
            Dirs::Under(events) => {
                if !events.insert(path) {
                    *self = Dirs::All;
                }
            }
        }
    }

    fn all(&mut self) {
        *self = Dirs::All;
    }

    fn take(&mut self) -> Dirs {
        mem::replace(self, Dirs::None)
    }
}

#[derive(Default)]
struct PathIndex(BTreeMap<AbsPath, BTreeSet<WatchKey>>);

impl PathIndex {
    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn len(&self) -> usize {
        self.0.len()
    }

    fn contains_path(&self, path: &Path) -> bool {
        self.0.contains_key(path)
    }

    fn contains(&self, path: &Path, key: WatchKey) -> bool {
        self.0.get(path).is_some_and(|keys| keys.contains(&key))
    }

    fn get(&self, path: &Path) -> Option<&BTreeSet<WatchKey>> {
        self.0.get(path)
    }

    fn keys(&self) -> impl Iterator<Item = &AbsPath> {
        self.0.keys()
    }

    fn range_under<'a>(
        &'a self,
        root: &'a Path,
    ) -> impl Iterator<Item = (&'a AbsPath, &'a BTreeSet<WatchKey>)> {
        self.0
            .range::<Path, _>((Bound::Included(root), Bound::Unbounded))
            .take_while(move |(path, _)| path.starts_with(root))
    }

    fn strict_descendants<'a>(
        &'a self,
        root: &'a Path,
    ) -> impl Iterator<Item = (&'a AbsPath, &'a BTreeSet<WatchKey>)> {
        self.0
            .range::<Path, _>((Bound::Excluded(root), Bound::Unbounded))
            .take_while(move |(path, _)| path.starts_with(root))
    }

    fn insert(&mut self, key: WatchKey, path: &AbsPath) {
        let inserted = self.0.entry(path.clone()).or_default().insert(key);
        assert!(inserted);
    }

    fn remove(&mut self, key: WatchKey, path: &AbsPath) {
        let keys = self
            .0
            .get_mut(path)
            .expect("removed watch path must be indexed");
        assert!(keys.remove(&key));
        if keys.is_empty() {
            self.0.remove(path);
        }
    }

    fn clear(&mut self) {
        self.0.clear();
    }
}

struct TreeTarget {
    heard: bool,
    dirs: Dirs,
    dirs_unheard: bool,
    refs: Option<RefFilter>,
}

struct OutsideTarget {
    real: AbsPath,
    git: AbsPath,
    heard: bool,
    went: bool,
}

#[derive(Default)]
struct Routing {
    trees: HashMap<TreeId, TreeTarget>,
    outsides: HashMap<OutsideId, OutsideTarget>,
    direct: PathIndex,
    recursive: PathIndex,
    matched: Vec<WatchKey>,
    descendants: Vec<WatchKey>,
}

fn rescan_target(
    trees: &mut HashMap<TreeId, TreeTarget>,
    outsides: &mut HashMap<OutsideId, OutsideTarget>,
    key: WatchKey,
) {
    match key {
        WatchKey::Tree(id) => {
            let target = trees
                .get_mut(&id)
                .expect("indexed tree id must have a target");
            target.heard = true;
            target.dirs.all();
        }
        WatchKey::Outside(id) => {
            let target = outsides
                .get_mut(&id)
                .expect("indexed outside id must have a target");
            target.heard = true;
            target.went = true;
        }
    }
}

impl Routing {
    fn target_count(&self) -> usize {
        self.trees.len() + self.outsides.len()
    }

    fn is_empty(&self) -> bool {
        self.trees.is_empty() && self.outsides.is_empty()
    }

    fn mode(&self, path: &Path) -> Option<RecursiveMode> {
        if self.recursive.contains_path(path) {
            Some(RecursiveMode::Recursive)
        } else if self.direct.contains_path(path) {
            Some(RecursiveMode::NonRecursive)
        } else {
            None
        }
    }

    fn has_recursive_ancestor(&self, path: &Path) -> bool {
        if self.recursive.is_empty() {
            return false;
        }
        for ancestor in path.ancestors().skip(1) {
            if self.recursive.contains_path(ancestor) {
                return true;
            }
        }
        false
    }

    fn effective_mode(&self, path: &Path) -> Option<RecursiveMode> {
        if self.has_recursive_ancestor(path) {
            return None;
        }
        self.mode(path)
    }

    fn desired_paths(&self) -> BTreeMap<AbsPath, RecursiveMode> {
        let mut desired = BTreeMap::new();
        for path in self.recursive.keys() {
            if !self.has_recursive_ancestor(path.as_path()) {
                desired.insert(path.clone(), RecursiveMode::Recursive);
            }
        }
        for path in self.direct.keys() {
            if !desired.contains_key(path) && !self.has_recursive_ancestor(path.as_path()) {
                desired.insert(path.clone(), RecursiveMode::NonRecursive);
            }
        }
        desired
    }

    fn watches_exact(&self, key: WatchKey, path: &Path) -> bool {
        self.direct.contains(path, key) || self.recursive.contains(path, key)
    }

    fn add_path(&mut self, key: WatchKey, path: &AbsPath, mode: RecursiveMode) {
        match key {
            WatchKey::Tree(id) => assert!(self.trees.contains_key(&id)),
            WatchKey::Outside(id) => assert!(self.outsides.contains_key(&id)),
        }
        match mode {
            RecursiveMode::NonRecursive => self.direct.insert(key, path),
            RecursiveMode::Recursive => self.recursive.insert(key, path),
        }
    }

    fn remove_path(&mut self, key: WatchKey, path: &AbsPath, mode: RecursiveMode) {
        match mode {
            RecursiveMode::NonRecursive => self.direct.remove(key, path),
            RecursiveMode::Recursive => self.recursive.remove(key, path),
        }
    }

    fn rescan_subscribers(&mut self, path: &Path) -> bool {
        self.matched.clear();
        if let Some(keys) = self.direct.get(path) {
            self.matched.extend(keys.iter().copied());
        }
        if let Some(keys) = self.recursive.get(path) {
            self.matched.extend(keys.iter().copied());
        }
        if self.matched.is_empty() {
            return false;
        }
        self.matched.sort_unstable();
        self.matched.dedup();
        let Routing {
            trees,
            outsides,
            matched,
            ..
        } = self;
        for &key in &*matched {
            rescan_target(trees, outsides, key);
        }
        true
    }

    fn rescan_subtree(&mut self, root: &Path) -> bool {
        self.matched.clear();
        for (_, keys) in self.direct.range_under(root) {
            self.matched.extend(keys.iter().copied());
        }
        for (_, keys) in self.recursive.range_under(root) {
            self.matched.extend(keys.iter().copied());
        }
        if self.matched.is_empty() {
            return false;
        }
        self.matched.sort_unstable();
        self.matched.dedup();
        let Routing {
            trees,
            outsides,
            matched,
            ..
        } = self;
        for &key in &*matched {
            rescan_target(trees, outsides, key);
        }
        true
    }

    fn rescan_all(&mut self) -> bool {
        assert!(self.target_count() <= WATCHES_MAX);
        for target in self.trees.values_mut() {
            target.heard = true;
            target.dirs.all();
        }
        for target in self.outsides.values_mut() {
            target.heard = true;
            target.went = true;
        }
        !self.is_empty()
    }

    fn hear_all(&mut self, dir_changed: bool) -> bool {
        assert!(self.target_count() <= WATCHES_MAX);
        for target in self.trees.values_mut() {
            target.heard = true;
            if dir_changed {
                target.dirs.all();
            }
        }
        for target in self.outsides.values_mut() {
            target.heard = true;
        }
        !self.is_empty()
    }

    fn hear_restart(&mut self, caller: Option<WatchKey>) -> bool {
        assert!(self.target_count() <= WATCHES_MAX);
        let mut notified = false;
        for (&id, target) in &mut self.trees {
            target.dirs_unheard = true;
            if caller != Some(WatchKey::Tree(id)) {
                target.heard = true;
                notified = true;
            }
        }
        for (&id, target) in &mut self.outsides {
            if caller != Some(WatchKey::Outside(id)) {
                target.heard = true;
                notified = true;
            }
        }
        notified
    }

    fn clear(&mut self) {
        self.trees.clear();
        self.outsides.clear();
        self.direct.clear();
        self.recursive.clear();
        self.matched.clear();
        self.descendants.clear();
    }
}

fn collect_matches(
    direct: &PathIndex,
    recursive: &PathIndex,
    path: &NonEmptyPathBuf,
    matched: &mut Vec<WatchKey>,
) -> bool {
    matched.clear();
    if let Some(keys) = direct.get(path.as_path()) {
        matched.extend(keys.iter().copied());
    }
    if let Some(parent) = path.parent()
        && let Some(keys) = direct.get(parent)
    {
        matched.extend(keys.iter().copied());
    }
    if !recursive.is_empty() {
        let mut depth = 0usize;
        for ancestor in path.as_path().ancestors() {
            if depth == PATH_ANCESTORS_MAX {
                matched.clear();
                return false;
            }
            depth += 1;
            if let Some(keys) = recursive.get(ancestor) {
                matched.extend(keys.iter().copied());
            }
        }
        assert!(depth <= PATH_ANCESTORS_MAX);
    }
    matched.sort_unstable();
    matched.dedup();
    true
}

struct EventPath {
    path: NonEmptyPathBuf,
    renamed_dir: bool,
}

enum ParsedEvent {
    Ignore,
    RescanAll,
    HearAll {
        dir_changed: bool,
    },
    Paths {
        folder_event: bool,
        rename: bool,
        removal: bool,
        paths: Vec<EventPath>,
    },
}

impl ParsedEvent {
    fn of(event: notify::Result<Event>) -> ParsedEvent {
        let Ok(event) = event else {
            return ParsedEvent::RescanAll;
        };
        if event.need_rescan() {
            return ParsedEvent::RescanAll;
        }
        if event.kind.is_access() {
            return ParsedEvent::Ignore;
        }
        if event.paths.len() > EVENT_PATHS_MAX {
            return ParsedEvent::RescanAll;
        }
        if event.paths.is_empty() {
            let dir_changed = matches!(
                event.kind,
                EventKind::Create(CreateKind::Folder)
                    | EventKind::Remove(RemoveKind::Folder)
                    | EventKind::Modify(ModifyKind::Name(_))
            );
            return ParsedEvent::HearAll { dir_changed };
        }
        let folder_event = matches!(
            event.kind,
            EventKind::Create(CreateKind::Folder) | EventKind::Remove(RemoveKind::Folder)
        );
        let rename = matches!(event.kind, EventKind::Modify(ModifyKind::Name(_)));
        let removal = matches!(event.kind, EventKind::Remove(_));
        let paths: Vec<EventPath> = event
            .paths
            .into_iter()
            .filter_map(NonEmptyPathBuf::new)
            .map(|path| EventPath {
                renamed_dir: rename && path.as_path().is_dir(),
                path,
            })
            .collect();
        if paths.is_empty() {
            return ParsedEvent::Ignore;
        }
        assert!(paths.len() <= EVENT_PATHS_MAX);
        ParsedEvent::Paths {
            folder_event,
            rename,
            removal,
            paths,
        }
    }
}

fn handle_event(event: notify::Result<Event>, routing: &Mutex<Routing>, wake: &SyncSender<()>) {
    let (folder_event, rename, removal, paths) = match ParsedEvent::of(event) {
        ParsedEvent::Ignore => return,
        ParsedEvent::RescanAll => {
            if locked(routing).rescan_all() {
                wake_up(wake);
            }
            return;
        }
        ParsedEvent::HearAll { dir_changed } => {
            if locked(routing).hear_all(dir_changed) {
                wake_up(wake);
            }
            return;
        }
        ParsedEvent::Paths {
            folder_event,
            rename,
            removal,
            paths,
        } => (folder_event, rename, removal, paths),
    };
    let outside_left = removal || rename;
    let mut notified = false;
    {
        let mut routing = locked(routing);
        assert!(routing.target_count() <= WATCHES_MAX);
        for EventPath { path, renamed_dir } in paths {
            let too_deep = {
                let Routing {
                    direct,
                    recursive,
                    matched,
                    ..
                } = &mut *routing;
                !collect_matches(direct, recursive, &path, matched)
            };
            if too_deep {
                if routing.rescan_all() {
                    notified = true;
                }
                break;
            }
            let Routing {
                trees,
                outsides,
                direct,
                recursive,
                matched,
                descendants,
            } = &mut *routing;
            for &key in &*matched {
                match key {
                    WatchKey::Tree(id) => {
                        let target = trees
                            .get_mut(&id)
                            .expect("indexed tree id must have a target");
                        let exact = direct.contains(path.as_path(), key)
                            || recursive.contains(path.as_path(), key);
                        let record_dir =
                            folder_event || renamed_dir || ((rename || removal) && exact);
                        let unread = target
                            .refs
                            .as_ref()
                            .is_some_and(|refs| !refs.hears(path.as_path()));
                        if unread && !record_dir {
                            continue;
                        }
                        target.heard = true;
                        if record_dir {
                            target.dirs.record(&path);
                        }
                        notified = true;
                    }
                    WatchKey::Outside(id) => {
                        let target = outsides
                            .get_mut(&id)
                            .expect("indexed outside id must have a target");
                        if outside_left && path.as_path() == target.real.as_path() {
                            target.went = true;
                            target.heard = true;
                            notified = true;
                        } else if path.as_path() == target.git.as_path()
                            || path.parent() == Some(target.git.as_path())
                        {
                            target.heard = true;
                            notified = true;
                        }
                    }
                }
            }
            if removal || rename {
                descendants.clear();
                for (_, keys) in direct.strict_descendants(path.as_path()) {
                    descendants.extend(keys.iter().copied());
                }
                for (_, keys) in recursive.strict_descendants(path.as_path()) {
                    descendants.extend(keys.iter().copied());
                }
                if !descendants.is_empty() {
                    descendants.sort_unstable();
                    descendants.dedup();
                    for &key in &*descendants {
                        match key {
                            WatchKey::Tree(id) => {
                                let target = trees
                                    .get_mut(&id)
                                    .expect("indexed tree id must have a target");
                                target.heard = true;
                                target.dirs.record(&path);
                                notified = true;
                            }
                            WatchKey::Outside(id) => {
                                let target = outsides
                                    .get_mut(&id)
                                    .expect("indexed outside id must have a target");
                                target.went = true;
                                target.heard = true;
                                notified = true;
                            }
                        }
                    }
                }
            }
        }
    }
    if notified {
        wake_up(wake);
    }
}

type Stream = Box<dyn Watcher + Send>;

type MakeStream =
    Box<dyn Fn(&Arc<Mutex<Routing>>, &SyncSender<()>) -> notify::Result<Stream> + Send>;

fn make_stream(routing: &Arc<Mutex<Routing>>, wake: &SyncSender<()>) -> notify::Result<Stream> {
    let routing = routing.clone();
    let wake = wake.clone();
    let handler = move |event: notify::Result<Event>| {
        handle_event(event, &routing, &wake);
    };
    let config = notify::Config::default().with_follow_symlinks(false);
    Ok(Box::new(RecommendedWatcher::new(handler, config)?))
}

enum AddOutcome {
    Watched,
    Skipped,
    Failed {
        error: notify::Error,
        needs_reset: bool,
    },
}

fn active_has_descendant(active: &BTreeMap<AbsPath, RecursiveMode>, root: &AbsPath) -> bool {
    active
        .range::<Path, _>((Bound::Excluded(root.as_path()), Bound::Unbounded))
        .next()
        .is_some_and(|(path, _)| path.starts_with(root.as_path()))
}

fn error_is_root_only(error: &notify::Error, root: &AbsPath) -> bool {
    error.paths.is_empty() || error.paths.iter().all(|path| path == root.as_path())
}

fn add_one(
    edits: &mut dyn PathsMut,
    active: &mut BTreeMap<AbsPath, RecursiveMode>,
    path: &AbsPath,
    mode: RecursiveMode,
) -> AddOutcome {
    match mode {
        RecursiveMode::NonRecursive => match edits.add(path.as_path(), mode) {
            Ok(()) => {
                active.insert(path.clone(), mode);
                assert_eq!(active.get(path), Some(&mode));
                AddOutcome::Watched
            }
            Err(error) if watch::missing(&error) => AddOutcome::Skipped,
            Err(error) if path.ends_with(".git") && denied(&error) => AddOutcome::Skipped,
            Err(error) => AddOutcome::Failed {
                error,
                needs_reset: false,
            },
        },
        RecursiveMode::Recursive => {
            for attempt in 0..RECURSIVE_ADD_RETRIES {
                match edits.add(path.as_path(), mode) {
                    Ok(()) => {
                        active.insert(path.clone(), mode);
                        assert_eq!(active.get(path), Some(&mode));
                        return AddOutcome::Watched;
                    }
                    Err(error) => {
                        let needs_reset = if active_has_descendant(active, path) {
                            true
                        } else {
                            remove_one(edits, path).is_err()
                        };
                        let root_only = error_is_root_only(&error, path);
                        if watch::missing(&error) && root_only && !path.is_dir() && !needs_reset {
                            return AddOutcome::Skipped;
                        }
                        if path.ends_with(".git") && denied(&error) && root_only && !needs_reset {
                            return AddOutcome::Skipped;
                        }
                        if watch::missing(&error)
                            && !needs_reset
                            && attempt + 1 < RECURSIVE_ADD_RETRIES
                        {
                            continue;
                        }
                        return AddOutcome::Failed { error, needs_reset };
                    }
                }
            }
            unreachable!("RECURSIVE_ADD_RETRIES is non-zero")
        }
    }
}

fn remove_one(edits: &mut dyn PathsMut, path: &AbsPath) -> notify::Result<()> {
    match edits.remove(path.as_path()) {
        Ok(()) => Ok(()),
        Err(error)
            if matches!(error.kind, notify::ErrorKind::WatchNotFound) || watch::missing(&error) =>
        {
            Ok(())
        }
        Err(error) => Err(error),
    }
}

#[derive(Clone, Copy)]
struct SyncRequest<'a> {
    caller: Option<WatchKey>,
    touched: &'a BTreeSet<AbsPath>,
    refresh: &'a BTreeSet<AbsPath>,
}

#[derive(Clone, Copy)]
struct Readd {
    mode: RecursiveMode,
    caller_owns: bool,
}

#[must_use]
struct RemovedOutside {
    went: bool,
    heard: bool,
    synced: notify::Result<()>,
}

struct Heard {
    trees: HashSet<TreeId>,
    outsides: HashSet<OutsideId>,
}

impl Heard {
    fn is_empty(&self) -> bool {
        self.trees.is_empty() && self.outsides.is_empty()
    }

    fn contains_tree(&self, watch: &TreeWatch) -> bool {
        self.trees.contains(&watch.id())
    }

    fn contains_outside(&self, watch: &OutsideWatch) -> bool {
        self.outsides.contains(&watch.id())
    }
}

enum WatchEngine {
    Idle,
    Running {
        watcher: Stream,
        active: BTreeMap<AbsPath, RecursiveMode>,
    },
    NeedsRebuild,
}

struct Watches {
    engine: WatchEngine,
    make: MakeStream,
    routing: Arc<Mutex<Routing>>,
    wake: SyncSender<()>,
    next_id: u64,
}

impl Watches {
    fn new(wake: SyncSender<()>) -> Self {
        Watches::made_by(Box::new(make_stream), wake)
    }

    fn made_by(make: MakeStream, wake: SyncSender<()>) -> Self {
        Watches {
            engine: WatchEngine::Idle,
            make,
            routing: Arc::new(Mutex::new(Routing::default())),
            wake,
            next_id: 0,
        }
    }

    fn next_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id = self
            .next_id
            .checked_add(1)
            .expect("watch id space exhausted");
        id
    }

    fn ensure_running(&mut self) -> notify::Result<()> {
        if matches!(self.engine, WatchEngine::Idle) {
            let watcher = (self.make)(&self.routing, &self.wake)?;
            self.engine = WatchEngine::Running {
                watcher,
                active: BTreeMap::new(),
            };
        }
        Ok(())
    }

    fn active_len(&self) -> usize {
        match &self.engine {
            WatchEngine::Running { active, .. } => active.len(),
            WatchEngine::Idle | WatchEngine::NeedsRebuild => 0,
        }
    }

    #[cfg(test)]
    fn active(&self) -> Option<&BTreeMap<AbsPath, RecursiveMode>> {
        match &self.engine {
            WatchEngine::Running { active, .. } => Some(active),
            WatchEngine::Idle | WatchEngine::NeedsRebuild => None,
        }
    }

    fn tree_count(&self) -> usize {
        locked(&self.routing).trees.len()
    }

    fn outside_count(&self) -> usize {
        locked(&self.routing).outsides.len()
    }

    fn rescan_all(&self) {
        if locked(&self.routing).rescan_all() {
            wake_up(&self.wake);
        }
    }

    fn shutdown(&mut self) {
        self.engine = WatchEngine::Idle;
        locked(&self.routing).clear();
    }

    fn take_heard(&self) -> Heard {
        let mut routing = locked(&self.routing);
        assert!(routing.target_count() <= WATCHES_MAX);
        let mut trees = HashSet::new();
        for (&id, target) in &mut routing.trees {
            if mem::take(&mut target.heard) {
                trees.insert(id);
            }
        }
        let mut outsides = HashSet::new();
        for (&id, target) in &mut routing.outsides {
            if mem::take(&mut target.heard) {
                outsides.insert(id);
            }
        }
        Heard { trees, outsides }
    }

    fn take_dirs(&self, watch: &TreeWatch) -> Dirs {
        let mut routing = locked(&self.routing);
        let target = routing
            .trees
            .get_mut(&watch.id())
            .expect("tree watch id must have a target");
        target.dirs.take()
    }

    fn take_dirs_unheard(&self, watch: &TreeWatch) -> bool {
        let mut routing = locked(&self.routing);
        let target = routing
            .trees
            .get_mut(&watch.id())
            .expect("tree watch id must have a target");
        mem::take(&mut target.dirs_unheard)
    }

    fn hear_restart(&self, caller: Option<WatchKey>) {
        if locked(&self.routing).hear_restart(caller) {
            wake_up(&self.wake);
        }
    }

    fn needs_relist(&self, watch: &TreeWatch) -> bool {
        let routing = locked(&self.routing);
        let target = routing
            .trees
            .get(&watch.id())
            .expect("tree watch id must have a target");
        matches!(target.dirs, Dirs::All)
    }

    fn filter_refs(&self, watch: &TreeWatch, refs: RefFilter) {
        let mut routing = locked(&self.routing);
        let target = routing
            .trees
            .get_mut(&watch.id())
            .expect("tree watch id must have a target");
        target.refs = Some(refs);
    }

    fn went(&self, watch: &OutsideWatch) -> bool {
        let routing = locked(&self.routing);
        routing
            .outsides
            .get(&watch.id())
            .expect("outside watch id must have a target")
            .went
    }

    fn add_tree(&mut self, paths: BTreeMap<AbsPath, RecursiveMode>) -> notify::Result<TreeWatch> {
        assert!(paths.len() <= TREE_PATHS_MAX);
        self.ensure_running()?;
        let id = TreeId(self.next_id());
        let key = WatchKey::Tree(id);
        {
            let mut routing = locked(&self.routing);
            assert!(routing.target_count() < WATCHES_MAX);
            let replaced = routing.trees.insert(
                id,
                TreeTarget {
                    heard: false,
                    dirs: Dirs::None,
                    dirs_unheard: false,
                    refs: None,
                },
            );
            assert!(replaced.is_none());
            for (path, &mode) in &paths {
                routing.add_path(key, path, mode);
            }
        }
        let touched: BTreeSet<AbsPath> = paths.keys().cloned().collect();
        let watch = TreeWatch::new(id, paths);
        let request = SyncRequest {
            caller: Some(key),
            touched: &touched,
            refresh: &BTreeSet::new(),
        };
        if let Err(error) = self.sync(request) {
            if self.remove_tree(watch).is_err() {
                self.rescan_all();
            }
            return Err(error);
        }
        Ok(watch)
    }

    fn add_outside(&mut self, ground: &Ground, refresh: bool) -> notify::Result<OutsideWatch> {
        self.ensure_running()?;
        let id = OutsideId(self.next_id());
        let key = WatchKey::Outside(id);
        let git = ground.real.join(".git");
        let mut paths = BTreeMap::from([(ground.real.clone(), RecursiveMode::NonRecursive)]);
        if ground.git {
            paths.insert(git.clone(), RecursiveMode::NonRecursive);
        }
        assert!(paths.len() <= 2);
        let refreshed = if refresh {
            paths.keys().cloned().collect()
        } else {
            BTreeSet::new()
        };
        {
            let mut routing = locked(&self.routing);
            assert!(routing.target_count() < WATCHES_MAX);
            let target = OutsideTarget {
                real: ground.real.clone(),
                git,
                heard: false,
                went: false,
            };
            let replaced = routing.outsides.insert(id, target);
            assert!(replaced.is_none());
            for (path, &mode) in &paths {
                routing.add_path(key, path, mode);
            }
        }
        let touched: BTreeSet<AbsPath> = paths.keys().cloned().collect();
        let watch = OutsideWatch::new(id, paths);
        let request = SyncRequest {
            caller: Some(key),
            touched: &touched,
            refresh: &refreshed,
        };
        if let Err(error) = self.sync(request) {
            let RemovedOutside { synced, .. } = self.remove_outside(watch);
            if synced.is_err() {
                self.rescan_all();
            }
            return Err(error);
        }
        Ok(watch)
    }

    fn update_tree(
        &mut self,
        mut watch: TreeWatch,
        new_paths: BTreeMap<AbsPath, RecursiveMode>,
        refresh: &BTreeSet<AbsPath>,
    ) -> notify::Result<TreeWatch> {
        assert!(new_paths.len() <= TREE_PATHS_MAX);
        let id = watch.id();
        let key = WatchKey::Tree(id);
        let old_paths = mem::replace(&mut watch.paths, new_paths);
        let mut removed = Vec::new();
        let mut added = Vec::new();
        for (path, &old_mode) in &old_paths {
            if watch.paths.get(path) != Some(&old_mode) {
                removed.push((path.clone(), old_mode));
            }
        }
        for (path, &new_mode) in &watch.paths {
            if old_paths.get(path) != Some(&new_mode) {
                added.push((path.clone(), new_mode));
            }
        }
        if !removed.is_empty() || !added.is_empty() {
            let mut routing = locked(&self.routing);
            assert!(routing.trees.contains_key(&id));
            for (path, mode) in &removed {
                routing.remove_path(key, path, *mode);
            }
            for (path, mode) in &added {
                routing.add_path(key, path, *mode);
            }
        }
        let mut touched = BTreeSet::new();
        for (path, _) in removed {
            touched.insert(path);
        }
        for (path, _) in added {
            touched.insert(path);
        }
        for path in refresh {
            touched.insert(path.clone());
        }
        let request = SyncRequest {
            caller: Some(key),
            touched: &touched,
            refresh,
        };
        if let Err(error) = self.sync(request) {
            if self.remove_tree(watch).is_err() {
                self.rescan_all();
            }
            return Err(error);
        }
        Ok(watch)
    }

    fn remove_tree(&mut self, watch: TreeWatch) -> notify::Result<()> {
        let (id, paths) = watch.disarm();
        let key = WatchKey::Tree(id);
        {
            let mut routing = locked(&self.routing);
            for (path, &mode) in &paths {
                routing.remove_path(key, path, mode);
            }
            let removed = routing.trees.remove(&id);
            assert!(removed.is_some());
        }
        let touched: BTreeSet<AbsPath> = paths.into_keys().collect();
        self.sync(SyncRequest {
            caller: None,
            touched: &touched,
            refresh: &BTreeSet::new(),
        })
    }

    fn remove_outside(&mut self, watch: OutsideWatch) -> RemovedOutside {
        let (id, paths) = watch.disarm();
        let key = WatchKey::Outside(id);
        let (went, heard) = {
            let mut routing = locked(&self.routing);
            for (path, &mode) in &paths {
                routing.remove_path(key, path, mode);
            }
            let target = routing
                .outsides
                .remove(&id)
                .expect("outside watch id must have a target");
            (target.went, target.heard)
        };
        let touched: BTreeSet<AbsPath> = paths.into_keys().collect();
        let synced = self.sync(SyncRequest {
            caller: None,
            touched: &touched,
            refresh: &BTreeSet::new(),
        });
        RemovedOutside {
            went,
            heard,
            synced,
        }
    }

    fn rebuild(&mut self, caller: Option<WatchKey>) -> notify::Result<()> {
        let desired = {
            let routing = locked(&self.routing);
            if routing.is_empty() {
                self.engine = WatchEngine::Idle;
                return Ok(());
            }
            routing.desired_paths()
        };
        let mut watcher = (self.make)(&self.routing, &self.wake)?;
        let mut active = BTreeMap::new();
        let mut failed_paths = Vec::new();
        let mut reset_error = None;
        let committed = {
            let mut edits = watcher.paths_mut();
            for (path, mode) in desired {
                match add_one(&mut *edits, &mut active, &path, mode) {
                    AddOutcome::Watched | AddOutcome::Skipped => {}
                    AddOutcome::Failed {
                        error,
                        needs_reset: true,
                    } => {
                        reset_error = Some(error);
                        break;
                    }
                    AddOutcome::Failed {
                        error,
                        needs_reset: false,
                    } => {
                        failed_paths.push((path, mode, error));
                    }
                }
            }
            if reset_error.is_none() {
                edits.commit()
            } else {
                Ok(())
            }
        };
        if let Some(error) = reset_error.or_else(|| committed.err()) {
            self.engine = WatchEngine::NeedsRebuild;
            self.rescan_all();
            return Err(error);
        }
        self.engine = WatchEngine::Running { watcher, active };
        let mut caller_error = None;
        let mut rescanned = false;
        if !failed_paths.is_empty() {
            let mut routing = locked(&self.routing);
            for (path, mode, error) in failed_paths {
                let notified = match mode {
                    RecursiveMode::Recursive => routing.rescan_subtree(path.as_path()),
                    RecursiveMode::NonRecursive => routing.rescan_subscribers(path.as_path()),
                };
                if notified {
                    rescanned = true;
                }
                let blames_caller =
                    caller.is_none_or(|key| routing.watches_exact(key, path.as_path()));
                if blames_caller {
                    caller_error.get_or_insert(error);
                }
            }
        }
        if rescanned {
            wake_up(&self.wake);
        }
        if let Some(error) = caller_error {
            return Err(error);
        }
        Ok(())
    }

    fn sync(&mut self, request: SyncRequest<'_>) -> notify::Result<()> {
        if matches!(self.engine, WatchEngine::NeedsRebuild) {
            return self.rebuild(request.caller);
        }
        let mut to_remove = BTreeMap::new();
        let mut readd = BTreeMap::new();
        let mut fresh_add = BTreeMap::new();
        let mut wiped = BTreeSet::new();
        let active_bound = {
            let routing = locked(&self.routing);
            let indexed = routing.direct.len() + routing.recursive.len();
            assert!(self.active_len() <= indexed + request.touched.len());
            let active = match &self.engine {
                WatchEngine::Running { active, .. } => Some(active),
                WatchEngine::Idle | WatchEngine::NeedsRebuild => None,
            };
            let mut recursive_added = Vec::new();
            let mut uncover_roots = BTreeSet::new();
            for path in request.touched {
                let was = active.and_then(|active| active.get(path).copied());
                let want = routing.effective_mode(path.as_path());
                match (was, want) {
                    (Some(old_mode), None) => {
                        to_remove.insert(path.clone(), old_mode);
                    }
                    (Some(old_mode), Some(new_mode)) => {
                        if old_mode != new_mode || request.refresh.contains(path) {
                            to_remove.insert(path.clone(), old_mode);
                            let caller_owns = request
                                .caller
                                .is_none_or(|key| routing.watches_exact(key, path.as_path()));
                            readd.insert(
                                path.clone(),
                                Readd {
                                    mode: new_mode,
                                    caller_owns,
                                },
                            );
                            if new_mode == RecursiveMode::Recursive {
                                recursive_added.push(path.clone());
                            }
                        }
                    }
                    (None, Some(new_mode)) => {
                        fresh_add.insert(path.clone(), new_mode);
                        if new_mode == RecursiveMode::Recursive {
                            recursive_added.push(path.clone());
                        }
                    }
                    (None, None) => {}
                }
                if want != Some(RecursiveMode::Recursive)
                    && !routing.has_recursive_ancestor(path.as_path())
                {
                    uncover_roots.insert(path.clone());
                }
            }
            if let Some(active) = active {
                for root in &recursive_added {
                    for (descendant, &old_mode) in active
                        .range::<Path, _>((Bound::Excluded(root.as_path()), Bound::Unbounded))
                        .take_while(|(path, _)| path.starts_with(root.as_path()))
                    {
                        to_remove.insert(descendant.clone(), old_mode);
                        readd.remove(descendant);
                        fresh_add.remove(descendant);
                    }
                }
                for (root, &old_mode) in &to_remove {
                    if old_mode != RecursiveMode::Recursive {
                        continue;
                    }
                    uncover_roots.insert(root.clone());
                    for (descendant, _) in active
                        .range::<Path, _>((Bound::Excluded(root.as_path()), Bound::Unbounded))
                        .take_while(|(path, _)| path.starts_with(root.as_path()))
                    {
                        wiped.insert(descendant.clone());
                    }
                }
            }
            for root in &uncover_roots {
                let direct_desc = routing
                    .direct
                    .strict_descendants(root.as_path())
                    .map(|(path, _)| path);
                let recursive_desc = routing
                    .recursive
                    .strict_descendants(root.as_path())
                    .map(|(path, _)| path);
                for descendant in direct_desc.chain(recursive_desc) {
                    let Some(mode) = routing.effective_mode(descendant.as_path()) else {
                        continue;
                    };
                    let was = active.and_then(|active| active.get(descendant).copied());
                    if wiped.contains(descendant) || was != Some(mode) {
                        if let Some(old_mode) = was
                            && !wiped.contains(descendant)
                        {
                            to_remove.insert(descendant.clone(), old_mode);
                        }
                        fresh_add.remove(descendant);
                        let caller_owns = request
                            .caller
                            .is_none_or(|key| routing.watches_exact(key, descendant.as_path()));
                        readd.insert(descendant.clone(), Readd { mode, caller_owns });
                    }
                }
            }
            indexed
        };
        if to_remove.is_empty() && readd.is_empty() && fresh_add.is_empty() {
            assert!(self.active_len() <= active_bound);
            return Ok(());
        }
        self.ensure_running()?;
        let mut needs_reset = false;
        let mut failed = None;
        let mut readd_failed_paths = Vec::new();
        {
            let WatchEngine::Running { watcher, active } = &mut self.engine else {
                unreachable!("ensure_running guarantees WatchEngine::Running");
            };
            let mut edits = watcher.paths_mut();
            for path in to_remove.keys() {
                match remove_one(&mut *edits, path) {
                    Ok(()) => {
                        active.remove(path);
                    }
                    Err(error) => {
                        needs_reset = true;
                        failed.get_or_insert(error);
                    }
                }
            }
            for path in &wiped {
                active.remove(path);
            }
            if !needs_reset {
                for (path, &Readd { mode, caller_owns }) in &readd {
                    match add_one(&mut *edits, active, path, mode) {
                        AddOutcome::Watched | AddOutcome::Skipped => {}
                        AddOutcome::Failed {
                            error,
                            needs_reset: true,
                        } => {
                            needs_reset = true;
                            failed.get_or_insert(error);
                            break;
                        }
                        AddOutcome::Failed {
                            error,
                            needs_reset: false,
                        } => {
                            readd_failed_paths.push((path.clone(), mode));
                            if caller_owns {
                                failed.get_or_insert(error);
                            }
                        }
                    }
                }
                if !needs_reset && failed.is_none() {
                    for (path, &mode) in &fresh_add {
                        match add_one(&mut *edits, active, path, mode) {
                            AddOutcome::Watched | AddOutcome::Skipped => {}
                            AddOutcome::Failed {
                                error,
                                needs_reset: reset,
                            } => {
                                if reset {
                                    needs_reset = true;
                                }
                                failed = Some(error);
                                break;
                            }
                        }
                    }
                }
            }
            if !needs_reset && let Err(error) = edits.commit() {
                needs_reset = true;
                failed.get_or_insert(error);
            }
        }
        if needs_reset {
            if locked(&self.routing).is_empty() {
                self.engine = WatchEngine::Idle;
            } else {
                self.engine = WatchEngine::NeedsRebuild;
                self.rescan_all();
            }
        } else if !readd_failed_paths.is_empty() {
            let mut rescanned = false;
            {
                let mut routing = locked(&self.routing);
                for (path, mode) in &readd_failed_paths {
                    let notified = match mode {
                        RecursiveMode::Recursive => routing.rescan_subtree(path.as_path()),
                        RecursiveMode::NonRecursive => routing.rescan_subscribers(path.as_path()),
                    };
                    if notified {
                        rescanned = true;
                    }
                }
            }
            if rescanned {
                wake_up(&self.wake);
            }
        }
        if EDITS_RESTART_THE_STREAM && !needs_reset {
            self.hear_restart(request.caller);
        }
        assert!(self.active_len() <= active_bound);
        if let Some(error) = failed {
            return Err(error);
        }
        Ok(())
    }
}

fn tracked_match(path: &Path, tracked: &TrackedDirs) -> Option<AbsPath> {
    if let Some(dir) = tracked.get(path) {
        return Some(dir.clone());
    }
    if path.file_name() == Some(OsStr::new(".git"))
        && let Some(parent) = path.parent().and_then(|parent| tracked.get(parent))
    {
        return Some(parent.join(".git"));
    }
    None
}

fn is_tracked(path: &Path, tracked: Option<&TrackedDirs>) -> bool {
    tracked.is_some_and(|tracked| tracked_match(path, tracked).is_some())
}

struct Reconcile<'a, F> {
    place: &'a Place,
    old_tracked: Option<&'a TrackedDirs>,
    new_tracked: Option<&'a TrackedDirs>,
    old_paths: &'a BTreeMap<AbsPath, RecursiveMode>,
    git_paths: BTreeMap<AbsPath, RecursiveMode>,
    new_paths: BTreeMap<AbsPath, RecursiveMode>,
    aliases: WatchAliases,
    refresh: BTreeSet<AbsPath>,
    resolve: F,
    scan_unwatched_aliases: bool,
}

impl<F: Fn(&AbsPath) -> Option<AbsPath>> Reconcile<'_, F> {
    fn is_tracked_actual(&self, actual: &Path) -> bool {
        is_tracked(actual, self.new_tracked) || self.aliases.contains_actual(actual)
    }

    fn remove_tracked_dir(&mut self, dir: &AbsPath) {
        for candidate in [dir.clone(), dir.join(".git")] {
            let watched = self.aliases.remove(&candidate).unwrap_or(candidate);
            if !self.git_paths.contains_key(&watched) && !self.is_tracked_actual(watched.as_path())
            {
                self.new_paths.remove(&watched);
            }
        }
    }

    fn add_tracked_dir(&mut self, dir: &AbsPath) {
        for candidate in [dir.clone(), dir.join(".git")] {
            if let Some(actual) = (self.resolve)(&candidate) {
                self.aliases.set(candidate, actual.clone());
                self.new_paths
                    .entry(actual)
                    .or_insert(RecursiveMode::NonRecursive);
            }
        }
    }

    fn reconcile_tracked(&mut self) {
        match (self.old_tracked, self.new_tracked) {
            (Some(old), Some(now)) if old == now => return,
            (None, None) => return,
            (Some(old), Some(now)) => {
                for removed in old.difference(now) {
                    self.remove_tracked_dir(removed);
                }
                for added in now.difference(old) {
                    self.add_tracked_dir(added);
                }
            }
            (Some(old), None) => {
                for removed in old.iter() {
                    self.remove_tracked_dir(removed);
                }
                self.aliases.clear();
            }
            (None, Some(now)) => {
                for added in now.iter() {
                    self.add_tracked_dir(added);
                }
            }
        }
        assert!(self.new_paths.len() <= TREE_PATHS_MAX);
    }

    fn reconcile_git_folders(&mut self, affected: Option<&DirEvents>) {
        assert!(self.git_paths.len() <= GIT_FOLDERS_MAX);
        let stale_recursive: Vec<AbsPath> = self
            .new_paths
            .iter()
            .filter(|(path, mode)| {
                **mode == RecursiveMode::Recursive && !self.git_paths.contains_key(*path)
            })
            .map(|(path, _)| path.clone())
            .collect();
        for path in stale_recursive {
            if self.is_tracked_actual(path.as_path()) && is_real_dir(path.as_path()) {
                self.new_paths.insert(path, RecursiveMode::NonRecursive);
            } else {
                self.new_paths.remove(&path);
            }
        }
        let known = [
            self.place.own.clone(),
            self.place.common.clone(),
            self.place.common.join("reftable"),
            self.place.own.join("reftable"),
        ];
        for path in known {
            if !self.git_paths.contains_key(&path) && !self.is_tracked_actual(path.as_path()) {
                self.new_paths.remove(&path);
            }
        }
        let refs_link = self.place.common.join("refs");
        let refs_touched = affected
            .is_some_and(|dirs| dirs.iter().any(|dir| refs_link.starts_with(dir.as_path())));
        for (path, &mode) in &self.git_paths {
            let was_present = self.old_paths.contains_key(path);
            self.new_paths.insert(path.clone(), mode);
            if !was_present {
                continue;
            }
            let Some(affected) = affected else {
                continue;
            };
            let touched = if affected.iter().any(|dir| path.starts_with(dir.as_path())) {
                true
            } else {
                mode == RecursiveMode::Recursive && refs_touched
            };
            if touched {
                self.refresh.insert(path.clone());
            }
        }
        assert!(self.new_paths.len() <= TREE_PATHS_MAX);
    }

    fn reconcile_dirs(&mut self, affected: &DirEvents) {
        let mut roots: Vec<&NonEmptyPathBuf> = Vec::new();
        for affected_path in affected.iter() {
            if roots
                .last()
                .is_some_and(|root| affected_path.starts_with(root.as_path()))
            {
                continue;
            }
            roots.push(affected_path);
        }
        let mut logical_candidates = BTreeSet::new();
        let mut existing_candidates = BTreeSet::new();
        for root in &roots {
            let root_path = root.as_path();
            for (path, &mode) in self
                .new_paths
                .range::<Path, _>((Bound::Included(root_path), Bound::Unbounded))
                .take_while(|(path, _)| path.starts_with(root_path))
            {
                if self.git_paths.contains_key(path) {
                    continue;
                }
                assert_eq!(mode, RecursiveMode::NonRecursive);
                existing_candidates.insert(path.clone());
            }
            if let Some(tracked) = self.new_tracked {
                for dir in tracked.range_under(root_path) {
                    for candidate in [dir.clone(), dir.join(".git")] {
                        if !self.git_paths.contains_key(&candidate) {
                            logical_candidates.insert(candidate);
                        }
                    }
                }
                if let Some(matched) = tracked_match(root_path, tracked)
                    && !self.git_paths.contains_key(&matched)
                {
                    logical_candidates.insert(matched);
                }
                if !self.aliases.is_empty() {
                    let alias_matches: Vec<(AbsPath, AbsPath)> = self
                        .aliases
                        .iter()
                        .filter(|(_, actual)| {
                            actual.starts_with(root_path) || root_path.starts_with(actual.as_path())
                        })
                        .map(|(logical, actual)| (logical.clone(), actual.clone()))
                        .collect();
                    for (logical, actual) in alias_matches {
                        if actual.starts_with(root_path) {
                            logical_candidates.insert(logical.clone());
                            for dir in tracked.range_under(logical.as_path()) {
                                logical_candidates.insert(dir.clone());
                                logical_candidates.insert(dir.join(".git"));
                            }
                        } else if let Ok(rel) = root_path.strip_prefix(actual.as_path()) {
                            let mapped = logical.join(rel);
                            for dir in tracked.range_under(mapped.as_path()) {
                                logical_candidates.insert(dir.clone());
                                logical_candidates.insert(dir.join(".git"));
                            }
                            if let Some(matched) = tracked_match(mapped.as_path(), tracked) {
                                logical_candidates.insert(matched);
                            }
                        }
                    }
                }
            }
        }
        if self.scan_unwatched_aliases
            && let Some(tracked) = self.new_tracked
            && roots
                .iter()
                .any(|root| root.starts_with(self.place.top.as_path()))
        {
            for dir in tracked.iter() {
                for candidate in [dir.clone(), dir.join(".git")] {
                    if self.git_paths.contains_key(&candidate)
                        || logical_candidates.contains(&candidate)
                    {
                        continue;
                    }
                    let watched = self.aliases.watched_for(&candidate);
                    if self.new_paths.contains_key(watched) {
                        continue;
                    }
                    if let Some(actual) = (self.resolve)(&candidate)
                        && roots.iter().any(|root| actual.starts_with(root.as_path()))
                    {
                        logical_candidates.insert(candidate);
                    }
                }
            }
        }
        let mut resolved_actuals = BTreeSet::new();
        for logical in logical_candidates {
            let previous = self.aliases.get(&logical).cloned();
            if let Some(actual) = (self.resolve)(&logical) {
                self.aliases.set(logical, actual.clone());
                if let Some(old_actual) = previous
                    && old_actual != actual
                    && !self.git_paths.contains_key(&old_actual)
                    && !self.is_tracked_actual(old_actual.as_path())
                {
                    self.new_paths.remove(&old_actual);
                }
                if !self.git_paths.contains_key(&actual) {
                    if self.old_paths.contains_key(&actual) {
                        self.refresh.insert(actual.clone());
                    }
                    self.new_paths
                        .insert(actual.clone(), RecursiveMode::NonRecursive);
                    resolved_actuals.insert(actual);
                }
            } else {
                let watched = self.aliases.remove(&logical).unwrap_or(logical);
                if !self.git_paths.contains_key(&watched)
                    && !self.is_tracked_actual(watched.as_path())
                {
                    self.new_paths.remove(&watched);
                }
            }
        }
        for existing in existing_candidates {
            if resolved_actuals.contains(&existing) || !self.new_paths.contains_key(&existing) {
                continue;
            }
            if is_real_dir(existing.as_path()) {
                if self.old_paths.contains_key(&existing) {
                    self.refresh.insert(existing.clone());
                }
                self.new_paths.insert(existing, RecursiveMode::NonRecursive);
            } else {
                self.new_paths.remove(&existing);
            }
        }
        assert!(self.new_paths.len() <= TREE_PATHS_MAX);
    }
}

struct Reconciled {
    paths: BTreeMap<AbsPath, RecursiveMode>,
    aliases: WatchAliases,
    refresh: BTreeSet<AbsPath>,
}

fn reconcile_with(
    place: &Place,
    old_tracked: Option<&TrackedDirs>,
    old_paths: &BTreeMap<AbsPath, RecursiveMode>,
    old_aliases: &WatchAliases,
    new_tracked: Option<&TrackedDirs>,
    dirs: Dirs,
    resolve: impl Fn(&AbsPath) -> Option<AbsPath>,
    scan_unwatched_aliases: bool,
) -> Option<Reconciled> {
    assert!(old_paths.len() <= TREE_PATHS_MAX);
    let result = match dirs {
        Dirs::None => {
            if old_tracked == new_tracked {
                return None;
            }
            let mut state = Reconcile {
                place,
                old_tracked,
                new_tracked,
                old_paths,
                git_paths: git_folders(place),
                new_paths: old_paths.clone(),
                aliases: old_aliases.clone(),
                refresh: BTreeSet::new(),
                resolve,
                scan_unwatched_aliases,
            };
            state.reconcile_git_folders(None);
            state.reconcile_tracked();
            if state.new_paths == *old_paths && state.aliases == *old_aliases {
                None
            } else {
                Some(Reconciled {
                    paths: state.new_paths,
                    aliases: state.aliases,
                    refresh: state.refresh,
                })
            }
        }
        Dirs::All => {
            let (paths, aliases) = watched_with(place, new_tracked, resolve);
            let refresh = paths
                .keys()
                .filter(|path| old_paths.contains_key(*path))
                .cloned()
                .collect();
            Some(Reconciled {
                paths,
                aliases,
                refresh,
            })
        }
        Dirs::Under(affected) => {
            let mut state = Reconcile {
                place,
                old_tracked,
                new_tracked,
                old_paths,
                git_paths: git_folders(place),
                new_paths: old_paths.clone(),
                aliases: old_aliases.clone(),
                refresh: BTreeSet::new(),
                resolve,
                scan_unwatched_aliases,
            };
            state.reconcile_git_folders(Some(&affected));
            state.reconcile_tracked();
            state.reconcile_dirs(&affected);
            if state.new_paths == *old_paths
                && state.aliases == *old_aliases
                && state.refresh.is_empty()
            {
                None
            } else {
                Some(Reconciled {
                    paths: state.new_paths,
                    aliases: state.aliases,
                    refresh: state.refresh,
                })
            }
        }
    };
    if let Some(ref reconciled) = result {
        assert!(reconciled.paths.len() <= TREE_PATHS_MAX);
    }
    result
}

fn reconcile(
    place: &Place,
    old_tracked: Option<&TrackedDirs>,
    old_paths: &BTreeMap<AbsPath, RecursiveMode>,
    old_aliases: &WatchAliases,
    new_tracked: Option<&TrackedDirs>,
    dirs: Dirs,
) -> Option<Reconciled> {
    reconcile_with(
        place,
        old_tracked,
        old_paths,
        old_aliases,
        new_tracked,
        dirs,
        resolve_tracked_path,
        cfg!(target_os = "macos"),
    )
}

struct Tree {
    place: Place,
    stamp: Option<PlaceStamp>,
    index: Option<(u64, u64, SystemTime)>,
    watching: Watching,
}

impl Tree {
    fn has_unwatched_dir(&self) -> bool {
        let Some(watch) = self.watching.id() else {
            return false;
        };
        let watched = watch.paths();
        if git_folders(&self.place)
            .keys()
            .any(|path| !watched.contains_key(path))
        {
            return true;
        }
        let Watching::Whole { tracked, .. } = &self.watching else {
            return false;
        };
        tracked
            .iter()
            .flat_map(|dir| [dir.clone(), dir.join(".git")])
            .filter(|dir| !watched.contains_key(dir))
            .filter_map(|dir| resolve_tracked_path(&dir))
            .any(|actual| !watched.contains_key(&actual))
    }

    fn needs_relist(&self, watches: &Watches) -> bool {
        if self.index != stamp(self.place.own.join("index").as_path()) {
            return true;
        }
        match &self.watching {
            Watching::Whole { id, .. }
            | Watching::Folders {
                id,
                why: FoldersOnly::TooManyDirs,
            } => watches.needs_relist(id),
            Watching::Folders {
                why: FoldersOnly::Unlisted(_),
                ..
            }
            | Watching::Sweep(_) => false,
        }
    }
}

fn placement_valid(dir: &Dir, cached_canonical: Option<&AbsPath>, tree: &Tree) -> bool {
    let Some(expected_canonical) = cached_canonical else {
        return false;
    };
    let Some(expected_stamp) = &tree.stamp else {
        return false;
    };
    let Ok(now_canonical) = AbsPath::canonical(dir.as_path()) else {
        return false;
    };
    if &now_canonical != expected_canonical || !in_same_worktree(&now_canonical, &tree.place.top) {
        return false;
    }
    tree.place.stamp().as_ref() == Some(expected_stamp)
}

#[derive(Clone, PartialEq, Eq)]
enum FoldersOnly {
    TooManyDirs,
    Unlisted(String),
}

impl FoldersOnly {
    fn trouble(&self, top: &AbsPath) -> String {
        match self {
            FoldersOnly::TooManyDirs => format!(
                "{} has more than {TREE_DIRS_MAX} directories that git tracks a path \
                 in, and only git's folders are watched",
                top.display(),
            ),
            FoldersOnly::Unlisted(why) => why.clone(),
        }
    }
}

#[derive(Clone)]
enum Tracked {
    Listed(TrackedDirs),
    FoldersOnly(FoldersOnly),
}

impl Tracked {
    fn dirs(&self) -> Option<&TrackedDirs> {
        match self {
            Tracked::Listed(dirs) => Some(dirs),
            Tracked::FoldersOnly(_) => None,
        }
    }
}

struct Unwatched {
    why: String,
    again: Instant,
}

impl Unwatched {
    fn now(place: impl fmt::Display, error: &dyn fmt::Display) -> Unwatched {
        Unwatched {
            why: format!("{place} is read on the sweep alone: {error}"),
            again: Instant::now() + WATCH_AGAIN,
        }
    }

    fn is_tried_again(&self) -> bool {
        self.again <= Instant::now()
    }
}

enum Watching {
    Whole {
        id: TreeWatch,
        tracked: TrackedDirs,
        aliases: WatchAliases,
    },
    Folders {
        id: TreeWatch,
        why: FoldersOnly,
    },
    Sweep(Unwatched),
}

impl Watching {
    fn id(&self) -> Option<&TreeWatch> {
        match self {
            Watching::Whole { id, .. } | Watching::Folders { id, .. } => Some(id),
            Watching::Sweep(_) => None,
        }
    }

    fn into_id(self) -> Option<TreeWatch> {
        match self {
            Watching::Whole { id, .. } | Watching::Folders { id, .. } => Some(id),
            Watching::Sweep(_) => None,
        }
    }

    fn trouble(&self, top: &AbsPath) -> Option<String> {
        match self {
            Watching::Whole { .. } => None,
            Watching::Folders { why, .. } => Some(why.trouble(top)),
            Watching::Sweep(unwatched) => Some(unwatched.why.clone()),
        }
    }

    fn is_tried_again(&self) -> bool {
        match self {
            Watching::Whole { .. } | Watching::Folders { .. } => false,
            Watching::Sweep(unwatched) => unwatched.is_tried_again(),
        }
    }
}

enum ReuseTrigger {
    DirsOnly(DirEvents),
    Relist(Dirs),
}

struct TreeReuse {
    watch: TreeWatch,
    previous: Tracked,
    aliases: WatchAliases,
    trigger: ReuseTrigger,
}

fn list_tracked(place: &Place) -> Tracked {
    let listed = match listed(&place.top) {
        Ok(listed) => listed,
        Err(why) => return Tracked::FoldersOnly(FoldersOnly::Unlisted(why)),
    };
    match tracked(&place.top, &listed) {
        Some(dirs) => Tracked::Listed(dirs),
        None => Tracked::FoldersOnly(FoldersOnly::TooManyDirs),
    }
}

fn note_watch_trouble(watches: &Watches, troubles: &mut Troubles, synced: notify::Result<()>) {
    if let Err(error) = synced {
        troubles.say(format!("git watch cleanup failed: {error}"));
        watches.rescan_all();
    }
}

struct WatchedTree {
    tree: Tree,
    anew: bool,
    needs_relist: bool,
}

impl Tree {
    fn watch(
        before: Option<Tree>,
        place: Place,
        place_stamp: Option<PlaceStamp>,
        listing: Option<Listing>,
        watches: &mut Watches,
        troubles: &mut Troubles,
    ) -> WatchedTree {
        let index = stamp(place.own.join("index").as_path());
        let reuse = match before {
            Some(tree) => {
                let mut dirs = tree
                    .watching
                    .id()
                    .map_or(Dirs::None, |id| watches.take_dirs(id));
                let dirs_unheard = tree
                    .watching
                    .id()
                    .is_some_and(|id| watches.take_dirs_unheard(id));
                if dirs_unheard && tree.has_unwatched_dir() {
                    dirs.all();
                }
                let same_place = tree.place == place;
                let same_index = tree.index == index;
                let trigger = if same_place && !tree.watching.is_tried_again() {
                    match (same_index, dirs) {
                        (true, Dirs::None) => {
                            return WatchedTree {
                                tree: Tree {
                                    stamp: place_stamp,
                                    ..tree
                                },
                                anew: false,
                                needs_relist: false,
                            };
                        }
                        (true, Dirs::Under(affected)) => Some(ReuseTrigger::DirsOnly(affected)),
                        (true, Dirs::All) => Some(ReuseTrigger::Relist(Dirs::All)),
                        (false, dirs) => Some(ReuseTrigger::Relist(dirs)),
                    }
                } else {
                    None
                };
                match (tree.watching, trigger) {
                    (
                        Watching::Whole {
                            id,
                            tracked,
                            aliases,
                        },
                        Some(trigger),
                    ) => Some(TreeReuse {
                        watch: id,
                        previous: Tracked::Listed(tracked),
                        aliases,
                        trigger,
                    }),
                    (Watching::Folders { id, why }, Some(trigger)) => Some(TreeReuse {
                        watch: id,
                        previous: Tracked::FoldersOnly(why),
                        aliases: WatchAliases::default(),
                        trigger,
                    }),
                    (Watching::Whole { id, .. } | Watching::Folders { id, .. }, None) => {
                        let synced = watches.remove_tree(id);
                        note_watch_trouble(watches, troubles, synced);
                        None
                    }
                    (Watching::Sweep(_), _) => None,
                }
            }
            None => None,
        };
        let (tracked, effective_index, needs_relist) = match (&reuse, listing) {
            (_, Some(listing)) => {
                let stale = listing.index != index;
                (listing.tracked, listing.index, stale)
            }
            (
                Some(TreeReuse {
                    previous: Tracked::Listed(old_tracked),
                    trigger: ReuseTrigger::DirsOnly(_),
                    ..
                }),
                None,
            ) => (Tracked::Listed(old_tracked.clone()), index, false),
            (
                Some(TreeReuse {
                    previous: Tracked::FoldersOnly(FoldersOnly::TooManyDirs),
                    trigger: ReuseTrigger::DirsOnly(_),
                    ..
                }),
                None,
            ) => (Tracked::FoldersOnly(FoldersOnly::TooManyDirs), index, false),
            (Some(reuse), None) => (reuse.previous.clone(), None, true),
            (None, None) => (
                Tracked::FoldersOnly(FoldersOnly::Unlisted(format!(
                    "tracked files in {} are pending worker listing",
                    place.top.display()
                ))),
                None,
                true,
            ),
        };
        let (watch, aliases, anew) = if let Some(reuse) = reuse {
            let dirs = match reuse.trigger {
                ReuseTrigger::DirsOnly(affected) => Dirs::Under(affected),
                ReuseTrigger::Relist(dirs) => dirs,
            };
            let update = reconcile(
                &place,
                reuse.previous.dirs(),
                reuse.watch.paths(),
                &reuse.aliases,
                tracked.dirs(),
                dirs,
            );
            match update {
                Some(Reconciled {
                    paths,
                    aliases,
                    refresh,
                }) => {
                    let changed = paths != *reuse.watch.paths() || !refresh.is_empty();
                    let updated = if changed {
                        watches.update_tree(reuse.watch, paths, &refresh)
                    } else {
                        Ok(reuse.watch)
                    };
                    (updated, aliases, changed)
                }
                None => (Ok(reuse.watch), reuse.aliases, false),
            }
        } else {
            let (paths, aliases) = watched(&place, tracked.dirs());
            (watches.add_tree(paths), aliases, true)
        };
        let watching = match (watch, tracked) {
            (Ok(id), Tracked::Listed(tracked)) => Watching::Whole {
                id,
                tracked,
                aliases,
            },
            (Ok(id), Tracked::FoldersOnly(why)) => Watching::Folders { id, why },
            (Err(error), _) => Watching::Sweep(Unwatched::now(place.top.display(), &error)),
        };
        if let Some(trouble) = watching.trouble(&place.top) {
            troubles.say(trouble);
        }
        let heard = watching.id().is_some();
        assert_eq!(heard, !matches!(watching, Watching::Sweep(_)));
        let (anew, needs_relist) = (heard && anew, heard && needs_relist);
        let index = if heard { effective_index } else { index };
        WatchedTree {
            tree: Tree {
                place,
                stamp: place_stamp,
                index,
                watching,
            },
            anew,
            needs_relist,
        }
    }
}

struct Outside {
    watching: Beginning,
}

#[derive(PartialEq, Eq)]
struct Ground {
    real: AbsPath,
    git: bool,
}

impl Ground {
    fn of(dir: &Path) -> io::Result<Option<Ground>> {
        let real = match AbsPath::canonical(dir) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            real => real?,
        };
        let git = real.join(".git").is_dir();
        Ok(Some(Ground { real, git }))
    }
}

enum Beginning {
    Watched {
        id: OutsideWatch,
        ground: Ground,
    },
    Gone,
    Sweep {
        ground: Option<Ground>,
        unwatched: Unwatched,
    },
}

impl Beginning {
    fn id(&self) -> Option<&OutsideWatch> {
        match self {
            Beginning::Watched { id, .. } => Some(id),
            Beginning::Gone | Beginning::Sweep { .. } => None,
        }
    }

    fn into_id(self) -> Option<OutsideWatch> {
        match self {
            Beginning::Watched { id, .. } => Some(id),
            Beginning::Gone | Beginning::Sweep { .. } => None,
        }
    }

    fn covers(&self, now: &io::Result<Option<Ground>>, watches: &Watches) -> bool {
        match (self, now) {
            (Beginning::Watched { id, ground }, Ok(Some(now))) => {
                if watches.went(id) {
                    false
                } else {
                    ground == now
                }
            }
            (
                Beginning::Sweep {
                    ground: Some(ground),
                    unwatched,
                },
                Ok(Some(now)),
            ) => ground == now && !unwatched.is_tried_again(),
            (Beginning::Gone, Ok(None)) => true,
            (Beginning::Watched { .. } | Beginning::Gone | Beginning::Sweep { .. }, _) => false,
        }
    }

    fn trouble(&self) -> Option<&String> {
        match self {
            Beginning::Watched { .. } | Beginning::Gone => None,
            Beginning::Sweep { unwatched, .. } => Some(&unwatched.why),
        }
    }
}

impl Outside {
    fn watch(
        dir: &Dir,
        before: Option<Outside>,
        watches: &mut Watches,
        troubles: &mut Troubles,
    ) -> (Outside, bool) {
        let now = Ground::of(Path::new(dir.as_str()));
        let went = match before {
            Some(outside) if outside.watching.covers(&now, watches) => return (outside, false),
            Some(outside) => match outside.watching.into_id() {
                Some(id) => {
                    let RemovedOutside { went, synced, .. } = watches.remove_outside(id);
                    note_watch_trouble(watches, troubles, synced);
                    went
                }
                None => false,
            },
            None => false,
        };
        let sweep = |ground: Option<Ground>, error: &dyn fmt::Display| Beginning::Sweep {
            ground,
            unwatched: Unwatched::now(dir, error),
        };
        let watching = match now {
            Ok(Some(ground)) => match watches.add_outside(&ground, went) {
                Ok(id) => Beginning::Watched { id, ground },
                Err(error) => sweep(Some(ground), &error),
            },
            Ok(None) => Beginning::Gone,
            Err(error) => sweep(None, &error),
        };
        if let Some(trouble) = watching.trouble() {
            troubles.say(trouble.clone());
        }
        let anew = matches!(watching, Beginning::Watched { .. });
        assert_eq!(watching.id().is_some(), anew);
        (Outside { watching }, anew)
    }
}

enum Placed {
    In(AbsPath),
    Outside(Outside),
    Unsaid,
}

impl Placed {
    fn top(&self) -> Option<&AbsPath> {
        match self {
            Placed::In(top) => Some(top),
            Placed::Outside(_) | Placed::Unsaid => None,
        }
    }

    fn kind(&self) -> PlacedKind {
        match self {
            Placed::In(_) => PlacedKind::In,
            Placed::Outside(_) => PlacedKind::Outside,
            Placed::Unsaid => PlacedKind::Unsaid,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PlacedKind {
    In,
    Outside,
    Unsaid,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    Heard,
    Swept,
}

impl Why {
    pub fn said(self, dir: &Dir) -> String {
        match self {
            Why::Heard => format!("the watch on {dir} heard it change"),
            Why::Swept => format!("the sweep found {dir} changed"),
        }
    }

    fn prefer_heard(self, other: Why) -> Why {
        match (self, other) {
            (Why::Heard, _) | (_, Why::Heard) => Why::Heard,
            (Why::Swept, Why::Swept) => Why::Swept,
        }
    }
}

pub fn heard_late(dir: &Dir) -> String {
    format!("{} after the sweep found it", Why::Heard.said(dir))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cause {
    Heard,
    Moved(Option<Why>),
    Forced,
}

impl Cause {
    fn then(self, now: Cause) -> Cause {
        match (self, now) {
            (_, Cause::Forced) => Cause::Forced,
            (Cause::Moved(None), Cause::Heard) => Cause::Moved(Some(Why::Heard)),
            (Cause::Moved(None), Cause::Moved(why)) => Cause::Moved(why),
            (was, Cause::Heard | Cause::Moved(_)) => was,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Next {
    Swept,
    After { cause: Cause, since: Instant },
}

struct Last {
    ended: Instant,
    took: Duration,
    trouble: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct FlightId(u64);

#[derive(Clone, Debug, PartialEq, Eq)]
struct InFlight {
    id: FlightId,
    target: Target,
}

struct Asked {
    placed: Placed,
    canonical: Option<AbsPath>,
    placement_stale: bool,
    next: Next,
    last: Option<Last>,
    flight: Option<InFlight>,
}

impl Asked {
    fn new() -> Asked {
        Asked {
            placed: Placed::Unsaid,
            canonical: None,
            placement_stale: false,
            next: Next::After {
                cause: Cause::Forced,
                since: Instant::now(),
            },
            last: None,
            flight: None,
        }
    }

    fn rerun(&mut self, cause: Cause, since: Instant) {
        self.next = match self.next {
            Next::Swept => Next::After { cause, since },
            Next::After {
                cause: was,
                since: was_since,
            } => Next::After {
                cause: was.then(cause),
                since: was_since.max(since),
            },
        };
    }

    fn fly(&mut self, id: FlightId, target: Target) {
        assert!(self.flight.is_none());
        self.flight = Some(InFlight { id, target });
        self.next = Next::Swept;
    }

    fn due(&self, sweep: Duration) -> Option<Instant> {
        let last = self.last.as_ref()?;
        let wait = match self.next {
            Next::After {
                cause: Cause::Forced,
                ..
            } => return None,
            Next::After {
                cause: Cause::Heard | Cause::Moved(_),
                ..
            } => last.took,
            Next::Swept => last.took.max(sweep),
        };
        Some(last.ended + wait)
    }

    fn why(&self) -> Option<Why> {
        self.last.as_ref()?;
        match self.next {
            Next::Swept => Some(Why::Swept),
            Next::After { cause, .. } => match cause {
                Cause::Heard => Some(Why::Heard),
                Cause::Moved(why) => why,
                Cause::Forced => None,
            },
        }
    }

    fn has_heard_rerun(&self) -> bool {
        matches!(
            self.next,
            Next::After {
                cause: Cause::Heard | Cause::Moved(Some(Why::Heard)),
                ..
            }
        )
    }
}

fn prune_tree_if_unused(
    top: &AbsPath,
    asked: &BTreeMap<Dir, Asked>,
    trees: &mut HashMap<AbsPath, Tree>,
    watches: &mut Watches,
    troubles: &mut Troubles,
) {
    if asked.values().any(|was| was.placed.top() == Some(top)) {
        return;
    }
    if let Some(tree) = trees.remove(top)
        && let Some(id) = tree.watching.into_id()
    {
        let synced = watches.remove_tree(id);
        note_watch_trouble(watches, troubles, synced);
    }
}

fn prune_trees(
    asked: &BTreeMap<Dir, Asked>,
    trees: &mut HashMap<AbsPath, Tree>,
    watches: &mut Watches,
    troubles: &mut Troubles,
) {
    assert!(asked.len() <= FOLLOW_DIRS_MAX);
    assert!(trees.len() <= WATCHES_MAX);
    let live: HashSet<&AbsPath> = asked.values().filter_map(|was| was.placed.top()).collect();
    let stale: Vec<AbsPath> = trees
        .keys()
        .filter(|top| !live.contains(*top))
        .cloned()
        .collect();
    for top in stale {
        if let Some(tree) = trees.remove(&top)
            && let Some(id) = tree.watching.into_id()
        {
            let synced = watches.remove_tree(id);
            note_watch_trouble(watches, troubles, synced);
        }
    }
    assert!(trees.len() <= live.len());
}

fn assert_watches_consistent(
    asked: &BTreeMap<Dir, Asked>,
    trees: &HashMap<AbsPath, Tree>,
    watches: &Watches,
) {
    let live_tops: HashSet<&AbsPath> = asked.values().filter_map(|was| was.placed.top()).collect();
    assert_eq!(trees.len(), live_tops.len());
    for top in &live_tops {
        assert!(trees.contains_key(*top));
    }
    let live_trees = trees
        .values()
        .filter(|tree| tree.watching.id().is_some())
        .count();
    let live_outside = asked
        .values()
        .filter(|was| {
            matches!(&was.placed, Placed::Outside(outside) if outside.watching.id().is_some())
        })
        .count();
    assert!(live_trees + live_outside <= FOLLOW_DIRS_MAX);
    assert_eq!(watches.tree_count(), live_trees);
    assert_eq!(watches.outside_count(), live_outside);
}

struct Located {
    placed: Placed,
    anew: bool,
    needs_relist: bool,
    heard_outside: bool,
}

fn locate(
    dir: &Dir,
    before: Placed,
    placing: Placing,
    listing: Option<Listing>,
    asked: &BTreeMap<Dir, Asked>,
    trees: &mut HashMap<AbsPath, Tree>,
    watches: &mut Watches,
    troubles: &mut Troubles,
) -> Located {
    assert!(!asked.contains_key(dir));
    let located = match placing {
        Placing::In { place, stamp } => {
            let mut heard_outside = false;
            match before {
                Placed::Outside(outside) => {
                    if let Some(id) = outside.watching.into_id() {
                        let RemovedOutside { heard, synced, .. } = watches.remove_outside(id);
                        heard_outside = heard;
                        note_watch_trouble(watches, troubles, synced);
                    }
                }
                Placed::In(old_top) if old_top != place.top => {
                    prune_tree_if_unused(&old_top, asked, trees, watches, troubles);
                }
                Placed::In(_) | Placed::Unsaid => {}
            }
            let top = place.top.clone();
            let WatchedTree {
                tree,
                anew,
                needs_relist,
            } = Tree::watch(trees.remove(&top), place, stamp, listing, watches, troubles);
            trees.insert(top.clone(), tree);
            Located {
                placed: Placed::In(top),
                anew,
                needs_relist,
                heard_outside,
            }
        }
        Placing::Outside => {
            assert!(listing.is_none());
            let before = match before {
                Placed::Outside(outside) => Some(outside),
                Placed::In(old_top) => {
                    prune_tree_if_unused(&old_top, asked, trees, watches, troubles);
                    None
                }
                Placed::Unsaid => None,
            };
            let (outside, anew) = Outside::watch(dir, before, watches, troubles);
            Located {
                placed: Placed::Outside(outside),
                anew,
                needs_relist: false,
                heard_outside: false,
            }
        }
        Placing::Unanswered => Located {
            placed: before,
            anew: false,
            needs_relist: false,
            heard_outside: false,
        },
    };
    assert!(trees.len() <= WATCHES_MAX);
    located
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RefreshReply {
    Refreshed(LocalVersion),
    Untracked,
    Failed,
    TimedOut,
}

struct Refresh {
    dir: Dir,
    done: Option<SyncSender<RefreshReply>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RefreshOutcome {
    Refreshed(LocalVersion),
    Untracked,
    Failed,
    Full,
    TimedOut,
    Disconnected,
}

#[derive(Clone)]
pub(crate) struct Refresher {
    requests: SyncSender<Refresh>,
    wake: SyncSender<()>,
}

impl Refresher {
    fn pair(wake: SyncSender<()>) -> (Self, Receiver<Refresh>) {
        let (requests, refreshes) = mpsc::sync_channel(REFRESHES_MAX);
        (Refresher { requests, wake }, refreshes)
    }

    #[cfg(test)]
    pub(crate) fn disconnected() -> Self {
        let (refresher, _dropped) = Self::pair(mpsc::sync_channel(1).0);
        refresher
    }

    #[cfg(test)]
    pub(crate) fn stalled() -> (Self, PendingRefreshes) {
        let (wake, woken) = mpsc::sync_channel(1);
        let (refresher, requests) = Self::pair(wake);
        (refresher, PendingRefreshes { requests, woken })
    }

    #[must_use]
    pub(crate) fn refresh(&self, dir: &Dir) -> RefreshOutcome {
        self.refresh_within(dir, REFRESH_WAIT_MAX)
    }

    pub(crate) fn nudge(&self, dir: &Dir) {
        match self.requests.try_send(Refresh {
            dir: dir.clone(),
            done: None,
        }) {
            Ok(()) | Err(TrySendError::Full(_)) => wake_up(&self.wake),
            Err(TrySendError::Disconnected(_)) => {}
        }
    }

    fn refresh_within(&self, dir: &Dir, wait: Duration) -> RefreshOutcome {
        assert!(!wait.is_zero() && wait <= REFRESH_WAIT_MAX);
        let (done, waited) = mpsc::sync_channel(1);
        match self.requests.try_send(Refresh {
            dir: dir.clone(),
            done: Some(done),
        }) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                wake_up(&self.wake);
                return RefreshOutcome::Full;
            }
            Err(TrySendError::Disconnected(_)) => {
                return RefreshOutcome::Disconnected;
            }
        }
        wake_up(&self.wake);
        match waited.recv_timeout(wait) {
            Ok(RefreshReply::Refreshed(version)) => RefreshOutcome::Refreshed(version),
            Ok(RefreshReply::Untracked) => RefreshOutcome::Untracked,
            Ok(RefreshReply::Failed) => RefreshOutcome::Failed,
            Ok(RefreshReply::TimedOut) | Err(RecvTimeoutError::Timeout) => RefreshOutcome::TimedOut,
            Err(RecvTimeoutError::Disconnected) => RefreshOutcome::Disconnected,
        }
    }
}

#[cfg(test)]
pub(crate) struct PendingRefreshes {
    requests: Receiver<Refresh>,
    woken: Receiver<()>,
}

#[cfg(test)]
impl PendingRefreshes {
    pub(crate) fn recv_nudge(&self) -> Dir {
        let request = self
            .requests
            .try_recv()
            .expect("nudge request was enqueued before RPC returned");
        assert!(request.done.is_none());
        assert_eq!(self.woken.try_recv(), Ok(()));
        request.dir
    }
}

fn drain_refreshes(refreshes: &Receiver<Refresh>, pending: &mut Vec<Refresh>, room: usize) {
    assert!(pending.capacity() >= REFRESHES_MAX);
    assert!(pending.len() <= REFRESHES_MAX);
    assert!(room <= REFRESHES_MAX);
    while pending.len() < room {
        match refreshes.try_recv() {
            Ok(request) => pending.push(request),
            Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
        }
    }
    assert!(pending.len() <= REFRESHES_MAX);
}

fn settle_without_refreshes(
    woken: &Receiver<()>,
    refreshes: &Receiver<Refresh>,
    pending: &mut Vec<Refresh>,
    room: usize,
) {
    assert!(pending.capacity() >= REFRESHES_MAX);
    assert!(pending.is_empty());
    let deadline = Instant::now() + watch::SETTLE_MAX;
    while pending.is_empty() {
        let Some(left) = deadline.checked_duration_since(Instant::now()) else {
            return;
        };
        if left.is_zero() {
            return;
        }
        match woken.recv_timeout(left.min(watch::SETTLE)) {
            Ok(()) => drain_refreshes(refreshes, pending, room),
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => return,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum QueryResult {
    Published(LocalVersion),
    Untracked,
    Failed,
    CoreStopped,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum RefreshKey {
    Canonical(AbsPath),
    Raw(Dir),
}

impl RefreshKey {
    fn of(dir: &Dir) -> Self {
        match AbsPath::canonical(dir.as_path()) {
            Ok(path) => RefreshKey::Canonical(path),
            Err(_) => RefreshKey::Raw(dir.clone()),
        }
    }

    fn as_os_str(&self) -> &OsStr {
        match self {
            RefreshKey::Canonical(path) => path.as_ref(),
            RefreshKey::Raw(dir) => dir.as_ref(),
        }
    }

    fn display(&self) -> std::path::Display<'_> {
        Path::new(self.as_os_str()).display()
    }

    fn matches_dir(&self, dir: &Dir, dir_canonical: Option<&AbsPath>) -> bool {
        match self {
            RefreshKey::Canonical(requested) => dir_canonical == Some(requested),
            RefreshKey::Raw(raw) => dir.as_str() == raw.as_str(),
        }
    }
}

fn in_same_worktree(path: &AbsPath, top: &AbsPath) -> bool {
    if !path.starts_with(top.as_path()) {
        return false;
    }
    let mut current = path.as_path();
    let mut depth = 0usize;
    while current != top.as_path() {
        if depth == PATH_ANCESTORS_MAX {
            return false;
        }
        depth += 1;
        if current.file_name() == Some(OsStr::new(".git")) {
            return false;
        }
        match fs::symlink_metadata(current.join(".git")) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            _ => return false,
        }
        let Some(parent) = current.parent() else {
            return false;
        };
        current = parent;
    }
    assert!(depth <= PATH_ANCESTORS_MAX);
    true
}

enum ResolvedTarget {
    In(AbsPath),
    Outside,
    Failed,
}

enum RefreshPlan {
    Resolving(RefreshKey),
    Failed,
    Matched(Vec<Dir>),
}

fn refresh_reply(plan: &RefreshPlan, results: &BTreeMap<Dir, QueryResult>) -> RefreshReply {
    let RefreshPlan::Matched(dirs) = plan else {
        return RefreshReply::Failed;
    };
    let mut latest: Option<LocalVersion> = None;
    for dir in dirs {
        match results.get(dir) {
            Some(QueryResult::Published(version)) => {
                latest = Some(match latest {
                    Some(current) => {
                        assert_eq!(current.pid(), version.pid());
                        if version.seq() > current.seq() {
                            *version
                        } else {
                            current
                        }
                    }
                    None => *version,
                });
            }
            Some(QueryResult::Untracked) => {}
            Some(QueryResult::Failed | QueryResult::CoreStopped) | None => {
                return RefreshReply::Failed;
            }
        }
    }
    match latest {
        Some(version) => RefreshReply::Refreshed(version),
        None => RefreshReply::Untracked,
    }
}

fn match_refresh_target(
    key: &RefreshKey,
    target: &ResolvedTarget,
    tracked: &[(Dir, Option<AbsPath>, Option<AbsPath>)],
    forced: &mut BTreeSet<Dir>,
) -> RefreshPlan {
    match target {
        ResolvedTarget::Failed => RefreshPlan::Failed,
        ResolvedTarget::Outside => {
            let mut matched = Vec::new();
            for (dir, _, canonical) in tracked {
                if key.matches_dir(dir, canonical.as_ref()) {
                    matched.push(dir.clone());
                    forced.insert(dir.clone());
                }
            }
            RefreshPlan::Matched(matched)
        }
        ResolvedTarget::In(top) => {
            let mut matched = Vec::new();
            for (dir, placed_top, canonical) in tracked {
                let in_worktree = match placed_top {
                    Some(known_top) => known_top == top,
                    None => canonical
                        .as_ref()
                        .is_some_and(|path| in_same_worktree(path, top)),
                };
                if key.matches_dir(dir, canonical.as_ref()) || in_worktree {
                    matched.push(dir.clone());
                    forced.insert(dir.clone());
                }
            }
            RefreshPlan::Matched(matched)
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Target {
    Tree(AbsPath),
    Dir(Dir),
}

impl Target {
    fn read_in(&self, dir: &Dir) -> Dir {
        match self {
            Target::Tree(top) => top
                .to_str()
                .and_then(|top| Dir::parse(top).ok())
                .unwrap_or_else(|| dir.clone()),
            Target::Dir(own) => {
                assert_eq!(own, dir);
                own.clone()
            }
        }
    }
}

struct Member {
    why: Option<Why>,
}

struct Flight {
    id: FlightId,
    started: Instant,
    refs_gen: Option<u64>,
    members: BTreeMap<Dir, Member>,
}

impl Flight {
    fn joinable(&self, next: Next) -> bool {
        match next {
            Next::Swept => true,
            Next::After { since, .. } => self.refs_gen.is_none() && self.started >= since,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Recheck {
    InStatus,
    Apart(Why),
}

enum Siting {
    Relist {
        place: Place,
        stamp: Option<PlaceStamp>,
        armed: bool,
    },
    Discover {
        prev: Option<Place>,
    },
}

struct Listing {
    index: Option<(u64, u64, SystemTime)>,
    tracked: Tracked,
}

impl Listing {
    fn of(place: &Place) -> Listing {
        let index = stamp(place.own.join("index").as_path());
        let tracked = list_tracked(place);
        Listing { index, tracked }
    }
}

#[derive(Clone)]
enum Placing {
    In {
        place: Place,
        stamp: Option<PlaceStamp>,
    },
    Outside,
    Unanswered,
}

impl Placing {
    fn moved(&self, now: &PlaceOutcome) -> bool {
        match (self, now) {
            (_, PlaceOutcome::Unanswered)
            | (Placing::Unanswered, _)
            | (Placing::Outside, PlaceOutcome::Outside) => false,
            (Placing::In { place, .. }, PlaceOutcome::In(found)) => place.top != found.top,
            (Placing::In { .. }, PlaceOutcome::Outside)
            | (Placing::Outside, PlaceOutcome::In(_)) => true,
        }
    }
}

struct Ask {
    target: Target,
    id: FlightId,
    dir: Dir,
    kind: PlacedKind,
    refs_gen: Option<u64>,
    relist_attempts: u8,
}

struct Asking {
    ask: Ask,
    placing: Placing,
    fallback: Option<Place>,
    recheck: Vec<Dir>,
}

enum Read {
    Moved,
    Said(Stood),
}

struct Sited {
    asking: Asking,
    listing: Option<Listing>,
    armed: bool,
}

enum FlightJob {
    Site { ask: Ask, siting: Siting },
    Status(Asking),
}

struct Answered {
    ask: Ask,
    placing: Placing,
    read: Read,
    ended: Instant,
    took: Duration,
}

enum PoolJob {
    ResolveRefresh {
        key: RefreshKey,
    },
    Flight(Box<FlightJob>),
    VerifyPlace {
        dir: Dir,
        expected_top: Option<AbsPath>,
        why: Why,
    },
}

enum PoolAnswer {
    Sited(Box<Sited>),
    Status(Box<Answered>),
    Verified {
        dir: Dir,
        expected_top: Option<AbsPath>,
        now: PlaceOutcome,
        why: Why,
    },
    RefreshResolved {
        key: RefreshKey,
        outcome: PlaceOutcome,
    },
}

#[derive(Default)]
struct JobQueue {
    refreshes: VecDeque<RefreshKey>,
    flights: VecDeque<FlightJob>,
    verifies: VecDeque<(Dir, Option<AbsPath>, Why)>,
    closed: bool,
}

impl JobQueue {
    fn pop(&mut self) -> Option<PoolJob> {
        if let Some(key) = self.refreshes.pop_front() {
            return Some(PoolJob::ResolveRefresh { key });
        }
        if let Some(job) = self.flights.pop_front() {
            return Some(PoolJob::Flight(Box::new(job)));
        }
        if let Some((dir, expected_top, why)) = self.verifies.pop_front() {
            return Some(PoolJob::VerifyPlace {
                dir,
                expected_top,
                why,
            });
        }
        None
    }
}

fn status_worker_count() -> usize {
    thread::available_parallelism()
        .map_or(STATUS_WORKERS_MIN, NonZeroUsize::get)
        .saturating_mul(2)
        .clamp(STATUS_WORKERS_MIN, STATUS_WORKERS_MAX)
}

struct Pool {
    workers: usize,
    queue: Arc<(Mutex<JobQueue>, Condvar)>,
    answers: Receiver<PoolAnswer>,
}

impl Pool {
    fn start(wake: &SyncSender<()>) -> io::Result<Pool> {
        let workers = status_worker_count();
        let answer_cap = workers + REFRESHES_MAX + FOLLOW_DIRS_MAX;
        let (answer, answers) = mpsc::sync_channel(answer_cap);
        let queue = Arc::new((Mutex::new(JobQueue::default()), Condvar::new()));
        let cache = Arc::new(StatusCache::default());
        for _ in 0..workers {
            let (queue, answer, wake, cache) = (
                Arc::clone(&queue),
                answer.clone(),
                wake.clone(),
                Arc::clone(&cache),
            );
            thread::Builder::new()
                .name("git status".to_owned())
                .spawn(move || {
                    loop {
                        let job = {
                            let (lock, ready) = &*queue;
                            let mut guard = lock.lock().expect("git status queue mutex poisoned");
                            loop {
                                if let Some(job) = guard.pop() {
                                    break Some(job);
                                }
                                if guard.closed {
                                    break None;
                                }
                                guard = ready.wait(guard).expect("git status queue mutex poisoned");
                            }
                        };
                        let Some(job) = job else {
                            return;
                        };
                        let reply = match job {
                            PoolJob::Flight(job) => match *job {
                                FlightJob::Site { ask, siting } => {
                                    PoolAnswer::Sited(Box::new(site(ask, siting)))
                                }
                                FlightJob::Status(asking) => {
                                    PoolAnswer::Status(Box::new(answer_status(asking, &cache)))
                                }
                            },
                            PoolJob::VerifyPlace {
                                dir,
                                expected_top,
                                why,
                            } => {
                                let now = place(dir.as_str());
                                PoolAnswer::Verified {
                                    dir,
                                    expected_top,
                                    now,
                                    why,
                                }
                            }
                            PoolJob::ResolveRefresh { key } => {
                                let outcome = place_within(key.as_os_str(), REFRESH_WAIT_MAX);
                                PoolAnswer::RefreshResolved { key, outcome }
                            }
                        };
                        if answer.send(reply).is_err() {
                            return;
                        }
                        wake_up(&wake);
                    }
                })?;
        }
        Ok(Pool {
            workers,
            queue,
            answers,
        })
    }

    fn submit_flight(&self, job: FlightJob) {
        let (lock, ready) = &*self.queue;
        let mut guard = lock.lock().expect("git status queue mutex poisoned");
        assert!(guard.flights.len() < self.workers);
        guard.flights.push_back(job);
        ready.notify_one();
    }

    fn submit_verify(&self, dir: Dir, expected_top: Option<AbsPath>, why: Why) {
        let (lock, ready) = &*self.queue;
        let mut guard = lock.lock().expect("git status queue mutex poisoned");
        assert!(guard.verifies.len() < FOLLOW_DIRS_MAX);
        guard.verifies.push_back((dir, expected_top, why));
        ready.notify_one();
    }

    fn submit_refresh_resolve(&self, key: RefreshKey) {
        let (lock, ready) = &*self.queue;
        let mut guard = lock.lock().expect("git status queue mutex poisoned");
        assert!(guard.refreshes.len() < REFRESHES_MAX);
        guard.refreshes.push_back(key);
        ready.notify_one();
    }
}

fn site(ask: Ask, siting: Siting) -> Sited {
    assert!(ask.relist_attempts <= RELIST_ATTEMPTS_MAX);
    let (placing, fallback, armed) = match siting {
        Siting::Relist {
            place,
            stamp,
            armed,
        } => (Placing::In { place, stamp }, None, armed),
        Siting::Discover { prev } => match place(&ask.dir) {
            PlaceOutcome::In(found) => {
                let stamp = found.stamp();
                (
                    Placing::In {
                        place: found,
                        stamp,
                    },
                    None,
                    false,
                )
            }
            PlaceOutcome::Outside => (Placing::Outside, None, false),
            PlaceOutcome::Unanswered => (Placing::Unanswered, prev, false),
        },
    };
    let listing = match &placing {
        Placing::In { place, .. } => Some(Listing::of(place)),
        Placing::Outside | Placing::Unanswered => None,
    };
    Sited {
        asking: Asking {
            ask,
            placing,
            fallback,
            recheck: Vec::new(),
        },
        listing,
        armed,
    }
}

fn answer_status(asking: Asking, cache: &StatusCache) -> Answered {
    let started = Instant::now();
    let Asking {
        ask,
        placing,
        fallback,
        recheck,
    } = asking;
    assert!(ask.relist_attempts <= RELIST_ATTEMPTS_MAX);
    assert!(recheck.len() <= FOLLOW_DIRS_MAX);
    if recheck.iter().any(|dir| placing.moved(&place(dir))) {
        let ended = Instant::now();
        return Answered {
            ask,
            placing,
            read: Read::Moved,
            ended,
            took: ended.duration_since(started),
        };
    }
    let (status_place, kind) = match &placing {
        Placing::In { place, .. } => (Some(place), PlacedKind::In),
        Placing::Outside => (None, PlacedKind::Outside),
        Placing::Unanswered => (fallback.as_ref(), ask.kind),
    };
    let status_dir = status_place
        .and_then(|place| place.top.to_str())
        .and_then(|top| Dir::parse(top).ok())
        .unwrap_or_else(|| ask.dir.clone());
    let said = status_with_cache(
        &status_dir,
        kind,
        status_place.map(|place| &place.common),
        status_place.map(|place| &place.own),
        Some(cache),
        ask.refs_gen,
    );
    let ended = Instant::now();
    Answered {
        ask,
        placing,
        read: Read::Said(said),
        ended,
        took: ended.duration_since(started),
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        let (lock, ready) = &*self.queue;
        let mut guard = lock.lock().expect("git status queue mutex poisoned");
        guard.closed = true;
        ready.notify_all();
    }
}

struct Waiting {
    done: SyncSender<RefreshReply>,
    plan: RefreshPlan,
    begun: Instant,
    results: BTreeMap<Dir, QueryResult>,
}

impl Waiting {
    fn wants(&self, dir: &Dir) -> bool {
        match &self.plan {
            RefreshPlan::Resolving(_) | RefreshPlan::Failed => false,
            RefreshPlan::Matched(dirs) => dirs.contains(dir),
        }
    }

    fn answered(&self) -> bool {
        match &self.plan {
            RefreshPlan::Resolving(_) => false,
            RefreshPlan::Failed => true,
            RefreshPlan::Matched(dirs) => dirs.iter().all(|dir| self.results.contains_key(dir)),
        }
    }
}

fn publish(
    core: &SyncSender<core::Command>,
    dir: Dir,
    status: GitStatus,
    why: Option<Why>,
) -> QueryResult {
    let stored = |answer| core::Command::GitStatus {
        dir,
        status,
        why,
        answer,
    };
    match core::ask(core, stored) {
        Some(GitStatusStored::Published { version, log }) => {
            if let Some(line) = log {
                log::say(&line);
            }
            QueryResult::Published(version)
        }
        Some(GitStatusStored::Untracked) => QueryResult::Untracked,
        None => QueryResult::CoreStopped,
    }
}

struct LocatedMember {
    top: Option<AbsPath>,
    anew: bool,
    needs_relist: bool,
}

struct PendingVerify {
    expected_top: Option<AbsPath>,
    why: Why,
}

enum VerifyState {
    InFlight { queued: Option<PendingVerify> },
    Stale { queued: Option<PendingVerify> },
}

impl VerifyState {
    fn queue(&mut self, expected_top: Option<AbsPath>, why: Why) {
        let queued = match self {
            VerifyState::InFlight { queued } | VerifyState::Stale { queued } => queued,
        };
        let combined_why = match queued.as_ref() {
            Some(pending) => pending.why.prefer_heard(why),
            None => why,
        };
        *queued = Some(PendingVerify {
            expected_top,
            why: combined_why,
        });
    }
}

struct Follow {
    asked: BTreeMap<Dir, Asked>,
    trees: HashMap<AbsPath, Tree>,
    watches: Watches,
    troubles: Troubles,
    pool: Pool,
    flights: BTreeMap<Target, Flight>,
    waiting: Vec<Waiting>,
    verifying: BTreeMap<Dir, VerifyState>,
    resolving_refreshes: BTreeMap<RefreshKey, Option<Instant>>,
    flown: u64,
    sweep_gen: u64,
    sweep_gen_at: Instant,
    sweep_pending: bool,
}

impl Follow {
    fn new(wake: SyncSender<()>) -> io::Result<Self> {
        Ok(Follow {
            asked: BTreeMap::new(),
            trees: HashMap::new(),
            pool: Pool::start(&wake)?,
            watches: Watches::new(wake),
            troubles: Troubles::default(),
            flights: BTreeMap::new(),
            waiting: Vec::with_capacity(REFRESHES_MAX),
            verifying: BTreeMap::new(),
            resolving_refreshes: BTreeMap::new(),
            flown: 0,
            sweep_gen: 1,
            sweep_gen_at: Instant::now(),
            sweep_pending: false,
        })
    }

    fn forget_stale(&mut self, dirs: &FollowDirs) {
        assert!(dirs.len() <= FOLLOW_DIRS_MAX);
        let stale: Vec<Dir> = self
            .asked
            .keys()
            .filter(|dir| !dirs.contains(dir))
            .cloned()
            .collect();
        for dir in stale {
            if let Some(state) = self.verifying.get_mut(&dir) {
                *state = VerifyState::Stale { queued: None };
            }
            if let Some(was) = self.asked.remove(&dir)
                && let Placed::Outside(outside) = was.placed
                && let Some(id) = outside.watching.into_id()
            {
                let RemovedOutside { synced, .. } = self.watches.remove_outside(id);
                note_watch_trouble(&self.watches, &mut self.troubles, synced);
            }
            for waiting in &mut self.waiting {
                if waiting.wants(&dir) {
                    waiting
                        .results
                        .entry(dir.clone())
                        .or_insert(QueryResult::Untracked);
                }
            }
        }
        prune_trees(
            &self.asked,
            &mut self.trees,
            &mut self.watches,
            &mut self.troubles,
        );
        for dir in dirs.iter() {
            self.asked.entry(dir.clone()).or_insert_with(Asked::new);
        }
        assert_eq!(self.asked.len(), dirs.len());
        assert_watches_consistent(&self.asked, &self.trees, &self.watches);
    }

    fn hear(&mut self) {
        let heard = self.watches.take_heard();
        if heard.is_empty() {
            return;
        }
        let now = Instant::now();
        self.sweep_gen = self.sweep_gen.wrapping_add(1);
        self.sweep_gen_at = now;
        self.sweep_pending = false;
        for was in self.asked.values_mut() {
            let notified = match &was.placed {
                Placed::In(top) => {
                    let tree = self
                        .trees
                        .get(top)
                        .expect("placed worktree must exist in trees");
                    tree.watching.id().is_some_and(|id| heard.contains_tree(id))
                }
                Placed::Outside(outside) => outside
                    .watching
                    .id()
                    .is_some_and(|id| heard.contains_outside(id)),
                Placed::Unsaid => false,
            };
            if notified {
                was.rerun(Cause::Heard, now);
            }
        }
    }

    #[must_use]
    fn land(&mut self, core: &SyncSender<core::Command>) -> bool {
        assert!(self.flights.len() <= self.pool.workers);
        while let Ok(answer) = self.pool.answers.try_recv() {
            if !self.land_answer(answer, core) {
                return false;
            }
        }
        assert_watches_consistent(&self.asked, &self.trees, &self.watches);
        self.assert_flights_consistent();
        true
    }

    #[must_use]
    fn land_answer(&mut self, answer: PoolAnswer, core: &SyncSender<core::Command>) -> bool {
        if !self.land_answer_step(answer, core) {
            return false;
        }
        assert_watches_consistent(&self.asked, &self.trees, &self.watches);
        self.assert_flights_consistent();
        true
    }

    #[must_use]
    fn land_answer_step(&mut self, answer: PoolAnswer, core: &SyncSender<core::Command>) -> bool {
        match answer {
            PoolAnswer::Sited(sited) => {
                let Sited {
                    mut asking,
                    mut listing,
                    armed: sited_armed,
                } = *sited;
                assert!(asking.ask.relist_attempts <= RELIST_ATTEMPTS_MAX);
                let target = asking.ask.target.clone();
                let flight = self
                    .flights
                    .get(&target)
                    .expect("each sited answer has its flight");
                assert_eq!(flight.id, asking.ask.id);
                let members: Vec<Dir> = flight
                    .members
                    .keys()
                    .filter(|dir| self.flies_in(dir, asking.ask.id))
                    .cloned()
                    .collect();
                assert!(members.len() <= FOLLOW_DIRS_MAX);
                if members.is_empty() {
                    self.flights.remove(&target);
                    return true;
                }
                let sited_at = Instant::now();
                let mut armed = sited_armed;
                let mut needs_relist = false;
                for dir in &members {
                    let located = self.locate_member(
                        dir,
                        asking.placing.clone(),
                        listing.take(),
                        sited_at,
                        Recheck::InStatus,
                    );
                    armed |= located.anew;
                    needs_relist |= located.needs_relist;
                }
                assert!(listing.is_none());
                if needs_relist || asking.ask.relist_attempts > 0 {
                    self.promote_heard_swept_members(&target, &members);
                }
                if needs_relist
                    && asking.ask.relist_attempts < RELIST_ATTEMPTS_MAX
                    && let Placing::In { place, stamp } = asking.placing
                {
                    let mut ask = asking.ask;
                    ask.relist_attempts += 1;
                    ask.refs_gen = None;
                    let flight = self
                        .flights
                        .get_mut(&target)
                        .expect("each sited answer has its flight");
                    flight.refs_gen = None;
                    self.pool.submit_flight(FlightJob::Site {
                        ask,
                        siting: Siting::Relist {
                            place,
                            stamp,
                            armed,
                        },
                    });
                    return true;
                }
                if needs_relist {
                    for dir in &members {
                        let was = self.asked.get_mut(dir).expect("a member is asked");
                        was.rerun(Cause::Heard, sited_at);
                    }
                }
                if armed {
                    asking.recheck = members;
                }
                self.pool.submit_flight(FlightJob::Status(asking));
            }
            PoolAnswer::Status(answered) => {
                let answered = *answered;
                assert!(answered.ask.relist_attempts <= RELIST_ATTEMPTS_MAX);
                {
                    let flight = self
                        .flights
                        .get(&answered.ask.target)
                        .expect("each answer lands a flight");
                    assert_eq!(flight.id, answered.ask.id);
                    assert!(
                        answered.ended.duration_since(flight.started) >= answered.took,
                        "a flight's status began after the flight started"
                    );
                }
                let said = match answered.read {
                    Read::Said(said) => said,
                    Read::Moved => {
                        let flight = self
                            .flights
                            .remove(&answered.ask.target)
                            .expect("each answer lands a flight");
                        self.moved_under(flight, answered.ended);
                        return true;
                    }
                };
                let relist = match answered.placing {
                    Placing::In {
                        place,
                        stamp: place_stamp,
                    } if matches!(
                        &said,
                        Ok(stands) if matches!(stands.status, GitStatus::Checkout { .. })
                    ) && answered.ask.relist_attempts < RELIST_ATTEMPTS_MAX
                        && self.trees.get(&place.top).is_some_and(|tree| {
                            tree.place == place
                                && tree.index != stamp(place.own.join("index").as_path())
                        }) =>
                    {
                        Ok((place, place_stamp))
                    }
                    placing => Err(placing),
                };
                let placing = match relist {
                    Ok((place, place_stamp)) => {
                        let live: Vec<Dir> = {
                            let flight = self
                                .flights
                                .get(&answered.ask.target)
                                .expect("each answer lands a flight");
                            flight
                                .members
                                .keys()
                                .filter(|dir| self.flies_in(dir, answered.ask.id))
                                .cloned()
                                .collect()
                        };
                        assert!(live.len() <= FOLLOW_DIRS_MAX);
                        if live.is_empty() {
                            self.flights.remove(&answered.ask.target);
                            return true;
                        }
                        self.promote_heard_swept_members(&answered.ask.target, &live);
                        let flight = self
                            .flights
                            .get_mut(&answered.ask.target)
                            .expect("each answer lands a flight");
                        flight.refs_gen = None;
                        let mut ask = answered.ask;
                        ask.refs_gen = None;
                        ask.relist_attempts += 1;
                        self.pool.submit_flight(FlightJob::Site {
                            ask,
                            siting: Siting::Relist {
                                place,
                                stamp: place_stamp,
                                armed: false,
                            },
                        });
                        return true;
                    }
                    Err(placing) => placing,
                };
                let flight = self
                    .flights
                    .remove(&answered.ask.target)
                    .expect("each answer lands a flight");
                let (trouble, refs) = match &said {
                    Ok(stands) => (stands.uncounted.clone(), stands.refs.clone()),
                    Err(why) => (Some(why.clone()), WantedRefs::All),
                };
                if let Some(trouble) = &trouble {
                    self.troubles.say(trouble.clone());
                }
                let mut landed_top: Option<AbsPath> = None;
                let mut read_before_watched = false;
                let mut publish_members: Vec<(Dir, Option<Why>)> =
                    Vec::with_capacity(flight.members.len());
                for (dir, member) in flight.members {
                    if !self.flies_in(&dir, flight.id) {
                        continue;
                    }
                    let was = self.asked.get_mut(&dir).expect("a flying dir is asked");
                    was.flight = None;
                    was.placement_stale = false;
                    was.last = Some(Last {
                        ended: answered.ended,
                        took: answered.took,
                        trouble: trouble.clone(),
                    });
                    let why = if answered.ask.relist_attempts > 0
                        && member.why == Some(Why::Swept)
                        && was.has_heard_rerun()
                    {
                        Some(Why::Heard)
                    } else {
                        member.why
                    };
                    let located = self.locate_member(
                        &dir,
                        placing.clone(),
                        None,
                        answered.ended,
                        Recheck::Apart(why.unwrap_or(Why::Heard)),
                    );
                    let armed_tree = located.anew && located.top.is_some();
                    read_before_watched |= located.needs_relist || armed_tree;
                    if located.top.is_some() {
                        landed_top = located.top;
                    }
                    publish_members.push((dir, why));
                }
                if read_before_watched {
                    for (dir, _) in &publish_members {
                        let was = self.asked.get_mut(dir).expect("a member is asked");
                        was.rerun(Cause::Heard, answered.ended);
                    }
                }
                if let Some(top) = &landed_top
                    && let Some(tree) = self.trees.get(top)
                    && let Some(watch) = tree.watching.id()
                {
                    self.watches
                        .filter_refs(watch, RefFilter::of(&tree.place, refs));
                }
                for (dir, why) in publish_members {
                    let result = match &said {
                        Ok(stands) => publish(core, dir.clone(), stands.status.clone(), why),
                        Err(_) => QueryResult::Failed,
                    };
                    if result == QueryResult::CoreStopped {
                        return false;
                    }
                    for waiting in &mut self.waiting {
                        if waiting.begun <= flight.started && waiting.wants(&dir) {
                            waiting.results.entry(dir.clone()).or_insert(result);
                        }
                    }
                }
            }
            PoolAnswer::Verified {
                dir,
                expected_top,
                now,
                why,
            } => {
                let state = self
                    .verifying
                    .remove(&dir)
                    .expect("each verified answer has its verifying entry");
                let moved = match now {
                    PlaceOutcome::In(now) => expected_top.as_ref() != Some(&now.top),
                    PlaceOutcome::Outside => expected_top.is_some(),
                    PlaceOutcome::Unanswered => false,
                };
                match state {
                    VerifyState::InFlight { queued } if moved => {
                        let why = match queued {
                            Some(pending) => why.prefer_heard(pending.why),
                            None => why,
                        };
                        if let Some(was) = self.asked.get_mut(&dir) {
                            was.placement_stale = true;
                            was.rerun(Cause::Moved(Some(why)), Instant::now());
                        }
                    }
                    VerifyState::InFlight { queued } | VerifyState::Stale { queued } => {
                        if let Some(pending) = queued
                            && self.asked.contains_key(&dir)
                        {
                            self.verifying
                                .insert(dir.clone(), VerifyState::InFlight { queued: None });
                            self.pool
                                .submit_verify(dir, pending.expected_top, pending.why);
                        }
                    }
                }
            }
            PoolAnswer::RefreshResolved { key, outcome } => {
                let nudged = self
                    .resolving_refreshes
                    .remove(&key)
                    .expect("each resolved refresh was being placed");
                let target = match outcome {
                    PlaceOutcome::In(found) => ResolvedTarget::In(found.top),
                    PlaceOutcome::Outside => ResolvedTarget::Outside,
                    PlaceOutcome::Unanswered => {
                        self.troubles.say(format!(
                            "git rev-parse in {} did not answer during refresh",
                            key.display()
                        ));
                        ResolvedTarget::Failed
                    }
                };
                let tracked: Vec<(Dir, Option<AbsPath>, Option<AbsPath>)> = self
                    .asked
                    .iter()
                    .map(|(dir, was)| {
                        let canonical = was
                            .canonical
                            .clone()
                            .or_else(|| AbsPath::canonical(dir.as_path()).ok());
                        (dir.clone(), was.placed.top().cloned(), canonical)
                    })
                    .collect();
                let mut forced_begun: BTreeMap<Dir, Instant> = BTreeMap::new();
                if let Some(begun) = nudged {
                    let mut forced = BTreeSet::new();
                    match_refresh_target(&key, &target, &tracked, &mut forced);
                    forced_begun.extend(forced.into_iter().map(|dir| (dir, begun)));
                }
                for waiting in &mut self.waiting {
                    if let RefreshPlan::Resolving(pending_key) = &waiting.plan
                        && pending_key == &key
                    {
                        let mut forced = BTreeSet::new();
                        waiting.plan = match_refresh_target(&key, &target, &tracked, &mut forced);
                        for dir in forced {
                            forced_begun
                                .entry(dir)
                                .and_modify(|since| *since = (*since).max(waiting.begun))
                                .or_insert(waiting.begun);
                        }
                    }
                }
                for (dir, begun) in forced_begun {
                    if let Some(was) = self.asked.get_mut(&dir) {
                        was.rerun(Cause::Forced, begun);
                    }
                }
            }
        }
        true
    }

    fn flies_in(&self, dir: &Dir, id: FlightId) -> bool {
        self.asked
            .get(dir)
            .is_some_and(|was| was.flight.as_ref().map(|flight| flight.id) == Some(id))
    }

    fn promote_heard_swept_members(&mut self, target: &Target, live: &[Dir]) {
        assert!(live.len() <= FOLLOW_DIRS_MAX);
        let flight = self
            .flights
            .get_mut(target)
            .expect("each flying target has its flight");
        for dir in live {
            if let Some(member) = flight.members.get_mut(dir)
                && member.why == Some(Why::Swept)
                && self.asked.get(dir).is_some_and(Asked::has_heard_rerun)
            {
                member.why = Some(Why::Heard);
            }
        }
    }

    fn request_verify(&mut self, dir: &Dir, expected_top: Option<AbsPath>, why: Why) {
        assert!(self.asked.contains_key(dir));
        assert!(self.verifying.len() <= FOLLOW_DIRS_MAX);
        if let Some(state) = self.verifying.get_mut(dir) {
            state.queue(expected_top, why);
        } else if self.verifying.len() < FOLLOW_DIRS_MAX {
            self.verifying
                .insert(dir.clone(), VerifyState::InFlight { queued: None });
            self.pool.submit_verify(dir.clone(), expected_top, why);
        } else {
            let was = self.asked.get_mut(dir).expect("a verified dir is asked");
            was.placement_stale = true;
            was.rerun(Cause::Moved(Some(why)), Instant::now());
        }
        assert!(self.verifying.len() <= FOLLOW_DIRS_MAX);
    }

    fn locate_member(
        &mut self,
        dir: &Dir,
        placing: Placing,
        listing: Option<Listing>,
        at: Instant,
        recheck: Recheck,
    ) -> LocatedMember {
        let mut was = self.asked.remove(dir).expect("a member is asked");
        let Located {
            placed,
            anew,
            needs_relist,
            heard_outside,
        } = locate(
            dir,
            was.placed,
            placing,
            listing,
            &self.asked,
            &mut self.trees,
            &mut self.watches,
            &mut self.troubles,
        );
        was.placed = placed;
        was.canonical = AbsPath::canonical(dir.as_path()).ok();
        let top = was.placed.top().cloned();
        if heard_outside {
            was.rerun(Cause::Heard, at);
        }
        self.asked.insert(dir.clone(), was);
        if anew && let Recheck::Apart(why) = recheck {
            self.request_verify(dir, top.clone(), why);
        }
        LocatedMember {
            top,
            anew,
            needs_relist,
        }
    }

    fn moved_under(&mut self, flight: Flight, at: Instant) {
        for (dir, member) in flight.members {
            if !self.flies_in(&dir, flight.id) {
                continue;
            }
            let was = self.asked.get_mut(&dir).expect("a flying dir is asked");
            was.flight = None;
            was.placement_stale = true;
            was.rerun(Cause::Moved(member.why), at);
        }
    }

    fn assert_flights_consistent(&self) {
        assert!(self.flights.len() <= self.pool.workers);
        assert!(self.verifying.len() <= FOLLOW_DIRS_MAX);
        let mut ids = BTreeSet::new();
        for flight in self.flights.values() {
            assert!(flight.id.0 < self.flown);
            assert!(ids.insert(flight.id), "each flight has its own id");
            assert!(!flight.members.is_empty());
            assert!(flight.members.len() <= FOLLOW_DIRS_MAX);
        }
        for (dir, was) in &self.asked {
            let Some(in_flight) = &was.flight else {
                continue;
            };
            let flight = self
                .flights
                .get(&in_flight.target)
                .expect("a dir in flight has a flight for its target");
            assert_eq!(flight.id, in_flight.id);
            assert!(flight.members.contains_key(dir));
        }
    }

    fn wait_for(&mut self, dirs: &FollowDirs, pending: &mut Vec<Refresh>) {
        assert!(pending.len() + self.waiting.len() <= REFRESHES_MAX);
        if pending.is_empty() {
            return;
        }
        let begun = Instant::now();
        self.sweep_gen = self.sweep_gen.wrapping_add(1);
        self.sweep_gen_at = begun;
        self.sweep_pending = false;
        let (plans, forced) = self.plan_refreshes(dirs, pending);
        assert_eq!(plans.len(), pending.len());
        for dir in &forced {
            let was = self.asked.get_mut(dir).expect("each followed dir is asked");
            was.rerun(Cause::Forced, begun);
        }
        for (request, plan) in pending.drain(..).zip(plans) {
            match (request.done, plan) {
                (Some(done), plan) => self.waiting.push(Waiting {
                    done,
                    plan,
                    begun,
                    results: BTreeMap::new(),
                }),
                (None, RefreshPlan::Resolving(key)) => {
                    let nudged = self
                        .resolving_refreshes
                        .get_mut(&key)
                        .expect("a resolving nudge is being placed");
                    *nudged = Some(begun);
                }
                (None, RefreshPlan::Matched(_) | RefreshPlan::Failed) => {}
            }
        }
        assert!(pending.is_empty());
        assert!(self.waiting.len() <= REFRESHES_MAX);
    }

    fn answer_waiting(&mut self) {
        let now = Instant::now();
        let (done, left): (Vec<Waiting>, Vec<Waiting>) = mem::take(&mut self.waiting)
            .into_iter()
            .partition(|waiting| {
                waiting.answered() || now.duration_since(waiting.begun) >= REFRESH_WAIT_MAX
            });
        self.waiting = left;
        for waiting in done {
            let reply = if waiting.answered() {
                refresh_reply(&waiting.plan, &waiting.results)
            } else {
                RefreshReply::TimedOut
            };
            assert!(
                matches!(
                    waiting.done.try_send(reply),
                    Ok(()) | Err(TrySendError::Disconnected(_))
                ),
                "each refresh acknowledges its waiter once"
            );
        }
    }

    fn next_flight(&mut self) -> FlightId {
        let id = FlightId(self.flown);
        self.flown = self.flown.checked_add(1).expect("flight ids fit u64");
        id
    }

    fn dispatch(&mut self, woken: &Receiver<()>, sweep: Duration) -> Option<BTreeSet<Dir>> {
        let now = Instant::now();
        let mut due: Vec<(Option<Instant>, Dir)> = self
            .asked
            .iter()
            .filter(|(_, was)| was.flight.is_none())
            .filter_map(|(dir, was)| {
                let due = was.due(sweep);
                due.is_none_or(|at| at <= now).then(|| (due, dir.clone()))
            })
            .collect();
        due.sort();
        if !due.is_empty()
            && ((self.flights.is_empty() && !self.sweep_pending)
                || now.duration_since(self.sweep_gen_at) >= SWEEP_REF_TTL)
        {
            self.sweep_gen = self.sweep_gen.wrapping_add(1);
            self.sweep_gen_at = now;
        }
        let mut blocked = BTreeSet::new();
        for (_, dir) in due {
            let mut was = self.asked.remove(&dir).expect("a due dir is asked");
            let next = was.next;
            let cached_place = match &was.placed {
                Placed::In(top) if !was.placement_stale => self
                    .trees
                    .get(top)
                    .filter(|tree| placement_valid(&dir, was.canonical.as_ref(), tree))
                    .and_then(|tree| Some((tree.place.clone(), tree.stamp.clone()?))),
                _ => None,
            };
            let target = match &cached_place {
                Some((place, _)) => Target::Tree(place.top.clone()),
                None => hint_top(&dir).map_or_else(|| Target::Dir(dir.clone()), Target::Tree),
            };
            let room = self.flights.len() < self.pool.workers;
            let open = match self.flights.get(&target) {
                Some(flight) => flight.joinable(next),
                None => room,
            };
            if !open {
                self.asked.insert(dir.clone(), was);
                blocked.insert(dir);
                continue;
            }
            let why = was.why();
            let member = Member { why };
            if let Some(flight) = self.flights.get_mut(&target) {
                flight.members.insert(dir.clone(), member);
                was.fly(flight.id, target);
            } else {
                let (id, started) = (self.next_flight(), Instant::now());
                let listed = match &cached_place {
                    Some((place, _)) => self
                        .trees
                        .get(&place.top)
                        .is_some_and(|tree| !tree.needs_relist(&self.watches)),
                    None => false,
                };
                let refs_gen = match next {
                    Next::Swept => Some(self.sweep_gen),
                    Next::After { .. } => None,
                };
                let ask = Ask {
                    dir: target.read_in(&dir),
                    target: target.clone(),
                    id,
                    kind: was.placed.kind(),
                    refs_gen,
                    relist_attempts: 0,
                };
                let job = match cached_place {
                    Some((place, stamp)) if listed => FlightJob::Status(Asking {
                        ask,
                        placing: Placing::In {
                            place,
                            stamp: Some(stamp),
                        },
                        fallback: None,
                        recheck: Vec::new(),
                    }),
                    Some((place, stamp)) => FlightJob::Site {
                        ask,
                        siting: Siting::Relist {
                            place,
                            stamp: Some(stamp),
                            armed: false,
                        },
                    },
                    None => FlightJob::Site {
                        ask,
                        siting: Siting::Discover {
                            prev: was
                                .placed
                                .top()
                                .and_then(|top| self.trees.get(top))
                                .map(|tree| tree.place.clone()),
                        },
                    },
                };
                self.pool.submit_flight(job);
                let flight = Flight {
                    id,
                    started,
                    refs_gen,
                    members: BTreeMap::from([(dir.clone(), member)]),
                };
                assert!(self.flights.insert(target.clone(), flight).is_none());
                was.fly(id, target);
            }
            self.asked.insert(dir, was);
            assert!(self.flights.len() <= self.pool.workers);
            if woken.try_recv().is_ok() {
                self.sweep_pending = true;
                assert_watches_consistent(&self.asked, &self.trees, &self.watches);
                self.assert_flights_consistent();
                return None;
            }
        }
        self.sweep_pending = !blocked.is_empty();
        assert_watches_consistent(&self.asked, &self.trees, &self.watches);
        self.assert_flights_consistent();
        Some(blocked)
    }

    fn say_troubles(&mut self) {
        let asking = self
            .asked
            .values()
            .filter_map(|was| was.last.as_ref().and_then(|last| last.trouble.clone()));
        let outside = self.asked.values().filter_map(|was| match &was.placed {
            Placed::Outside(outside) => outside.watching.trouble().cloned(),
            Placed::In(_) | Placed::Unsaid => None,
        });
        let watching = self
            .trees
            .values()
            .filter_map(|tree| tree.watching.trouble(&tree.place.top));
        for trouble in asking.chain(outside).chain(watching) {
            self.troubles.say(trouble);
        }
        self.troubles.done();
    }

    fn rest(&self, sweep: Duration, blocked: &BTreeSet<Dir>) -> Duration {
        assert!(self.waiting.len() <= REFRESHES_MAX);
        let now = Instant::now();
        let dirs = self
            .asked
            .iter()
            .filter(|(dir, was)| was.flight.is_none() && !blocked.contains(*dir))
            .map(|(_, was)| {
                was.due(sweep)
                    .map_or(Duration::ZERO, |at| at.saturating_duration_since(now))
            });
        let refreshes = self
            .waiting
            .iter()
            .map(|waiting| (waiting.begun + REFRESH_WAIT_MAX).saturating_duration_since(now));
        let rest = dirs.chain(refreshes).min().unwrap_or(sweep);
        if !self.waiting.is_empty() {
            assert!(rest <= REFRESH_WAIT_MAX);
        }
        rest
    }

    fn resolve_cached_refresh_key(&self, key: &RefreshKey) -> Option<ResolvedTarget> {
        for (dir, was) in &self.asked {
            if !key.matches_dir(dir, was.canonical.as_ref()) {
                continue;
            }
            match &was.placed {
                Placed::In(top) if !was.placement_stale => {
                    if let Some(tree) = self.trees.get(top)
                        && placement_valid(dir, was.canonical.as_ref(), tree)
                    {
                        return Some(ResolvedTarget::In(top.clone()));
                    }
                }
                Placed::Outside(outside) => {
                    let now = Ground::of(dir.as_path());
                    if outside.watching.covers(&now, &self.watches) {
                        return Some(ResolvedTarget::Outside);
                    }
                }
                Placed::In(_) | Placed::Unsaid => {}
            }
        }
        if let RefreshKey::Canonical(path) = key {
            for tree in self.trees.values() {
                if tree.stamp.is_some()
                    && tree.place.stamp() == tree.stamp
                    && in_same_worktree(path, &tree.place.top)
                {
                    return Some(ResolvedTarget::In(tree.place.top.clone()));
                }
            }
        }
        None
    }

    fn plan_refreshes(
        &mut self,
        dirs: &FollowDirs,
        pending: &[Refresh],
    ) -> (Vec<RefreshPlan>, BTreeSet<Dir>) {
        assert!(pending.len() <= REFRESHES_MAX);
        assert!(dirs.len() <= FOLLOW_DIRS_MAX);
        if pending.is_empty() {
            return (Vec::new(), BTreeSet::new());
        }
        let keys: Vec<RefreshKey> = pending
            .iter()
            .map(|request| RefreshKey::of(&request.dir))
            .collect();
        let mut resolved: BTreeMap<RefreshKey, Option<ResolvedTarget>> = BTreeMap::new();
        for key in &keys {
            if resolved.contains_key(key) {
                continue;
            }
            let cached = match self.resolve_cached_refresh_key(key) {
                Some(target) => Some(target),
                None if self.resolving_refreshes.contains_key(key) => None,
                None if self.resolving_refreshes.len() < REFRESHES_MAX => {
                    self.resolving_refreshes.insert(key.clone(), None);
                    self.pool.submit_refresh_resolve(key.clone());
                    None
                }
                None => {
                    self.troubles.say(format!(
                        "git is placing {REFRESHES_MAX} folders already, so {} is not refreshed",
                        key.display()
                    ));
                    Some(ResolvedTarget::Failed)
                }
            };
            assert!(self.resolving_refreshes.len() <= REFRESHES_MAX);
            resolved.insert(key.clone(), cached);
        }
        assert!(resolved.len() <= REFRESHES_MAX);
        let needs_dirs = !dirs.is_empty()
            && resolved.values().any(|target| {
                matches!(
                    target,
                    Some(ResolvedTarget::In(_) | ResolvedTarget::Outside)
                )
            });
        let tracked: Vec<(Dir, Option<AbsPath>, Option<AbsPath>)> = if needs_dirs {
            dirs.iter()
                .map(|dir| {
                    let was = self.asked.get(dir);
                    let placed_top = was.and_then(|was| was.placed.top().cloned());
                    let canonical = was
                        .and_then(|was| was.canonical.clone())
                        .or_else(|| AbsPath::canonical(Path::new(dir.as_str())).ok());
                    (dir.clone(), placed_top, canonical)
                })
                .collect()
        } else {
            Vec::new()
        };
        let mut forced = BTreeSet::new();
        let mut plans = Vec::with_capacity(keys.len());
        for key in &keys {
            let plan = match &resolved[key] {
                Some(target) => match_refresh_target(key, target, &tracked, &mut forced),
                None => RefreshPlan::Resolving(key.clone()),
            };
            plans.push(plan);
        }
        assert_eq!(plans.len(), pending.len());
        assert!(forced.len() <= dirs.len());
        debug_assert!(forced.iter().all(|dir| dirs.contains(dir)));
        (plans, forced)
    }

    fn run(
        &mut self,
        core: &SyncSender<core::Command>,
        woken: &Receiver<()>,
        refreshes: &Receiver<Refresh>,
        sweep: Duration,
    ) {
        let mut pending = Vec::with_capacity(REFRESHES_MAX);
        'sweep: loop {
            self.answer_waiting();
            assert!(pending.len() + self.waiting.len() <= REFRESHES_MAX);
            drain_refreshes(refreshes, &mut pending, REFRESHES_MAX - self.waiting.len());
            let Some(dirs) = core::ask(core, core::Command::Dirs) else {
                return;
            };
            assert!(dirs.len() <= FOLLOW_DIRS_MAX);
            self.forget_stale(&dirs);
            self.hear();
            if !self.land(core) {
                return;
            }
            self.wait_for(&dirs, &mut pending);
            self.answer_waiting();
            let Some(blocked) = self.dispatch(woken, sweep) else {
                continue 'sweep;
            };
            self.say_troubles();
            match woken.recv_timeout(self.rest(sweep, &blocked)) {
                Ok(()) => {
                    let room = REFRESHES_MAX - self.waiting.len();
                    drain_refreshes(refreshes, &mut pending, room);
                    if pending.is_empty() {
                        settle_without_refreshes(woken, refreshes, &mut pending, room);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }
}

impl Drop for Follow {
    fn drop(&mut self) {
        self.watches.shutdown();
        for (_, tree) in self.trees.drain() {
            if let Some(watch) = tree.watching.into_id() {
                let _ = watch.disarm();
            }
        }
        for was in mem::take(&mut self.asked).into_values() {
            if let Placed::Outside(outside) = was.placed
                && let Some(watch) = outside.watching.into_id()
            {
                let _ = watch.disarm();
            }
        }
    }
}

pub(crate) fn follow(
    core: SyncSender<core::Command>,
    wake: SyncSender<()>,
    woken: Receiver<()>,
    sweep: Duration,
) -> io::Result<Refresher> {
    let (refresher, requests) = Refresher::pair(wake.clone());
    let mut state = Follow::new(wake)?;
    thread::Builder::new()
        .name("git".to_owned())
        .spawn(move || {
            state.run(&core, &woken, &requests, sweep);
        })?;
    Ok(refresher)
}

#[cfg(test)]
struct SpawnLog {
    scope: PathBuf,
    total: usize,
    coordinator: usize,
    by_command: BTreeMap<String, usize>,
}

#[cfg(test)]
static SPAWN_LOG: std::sync::LazyLock<Mutex<Option<SpawnLog>>> =
    std::sync::LazyLock::new(|| Mutex::new(None));

#[cfg(test)]
static SPAWN_TEST_LOCK: std::sync::LazyLock<Mutex<()>> =
    std::sync::LazyLock::new(|| Mutex::new(()));

#[cfg(test)]
fn command_in_scope(command: &Command, scope: &Path) -> bool {
    let scope_str = scope.to_string_lossy();
    command.get_args().any(|arg| {
        let text = arg.to_string_lossy();
        let path = text.strip_prefix("--git-dir=").unwrap_or(text.as_ref());
        path.starts_with(scope_str.as_ref())
    })
}

#[cfg(test)]
fn record_git_spawn(command: &Command) {
    let Ok(mut guard) = SPAWN_LOG.lock() else {
        return;
    };
    let Some(log) = guard.as_mut() else {
        return;
    };
    if !command_in_scope(command, &log.scope) {
        return;
    }
    log.total += 1;
    if thread::current().name() == Some("git") {
        log.coordinator += 1;
    }
    let subcommand = command
        .get_args()
        .map(|arg| arg.to_string_lossy())
        .find(|arg| !arg.starts_with('-') && !arg.starts_with('/') && !arg.contains('='))
        .map_or_else(|| "unknown".to_owned(), std::borrow::Cow::into_owned);
    *log.by_command.entry(subcommand).or_insert(0) += 1;
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet, HashMap};
    use std::ffi::OsStr;
    use std::fs::{self, File};
    use std::mem;
    use std::num::NonZeroU32;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::{Duration, SystemTime};

    use lune_domain::projects::Dir;
    use notify::event::{AccessKind, CreateKind, ModifyKind, RemoveKind, RenameMode};
    use notify::{
        ErrorKind, Event, EventKind, PathsMut, RecommendedWatcher, RecursiveMode, Watcher,
    };

    use super::{
        AbsPath, AddOutcome, BARE_UNREAD, Changed, Common, DIR_EVENTS_MAX, DefaultBranch,
        DirEvents, Dirs, EVENT_PATHS_MAX, FoldersOnly, Git, Ground, LIMIT, NonEmptyPathBuf,
        ParsedEvent, Placed, PlacedKind, RECURSIVE_ADD_RETRIES, REPOSITORY_VARS, RemoteName,
        Routing, ShortBranch, Symbolic, TrackedDirs, Tree, TreeId, TreeTarget, TreeWatch, Troubles,
        WatchEngine, WatchKey, Watches, Watching, add_one, assert_watches_consistent, branch,
        checked_out_branch, config_count, handle_event, head_changed, head_oid, is_ancestor,
        is_clean, locate, locked, map_fetch_refspec, place, pointed, push_answer, push_failure,
        push_force_with_lease as push_branch_force_with_lease,
        push_if_ahead as push_branch_if_ahead, rebase_in_progress, rebasing, reconcile,
        reconcile_with, scratch, stamp, status, upstream_oid, watched, watched_with,
    };

    fn push_if_ahead(dir: &Dir) -> Result<lune_domain::flows::GitOid, String> {
        let Some(branch) = checked_out_branch(dir)? else {
            return Err(format!("{dir} is not on a branch"));
        };
        push_branch_if_ahead(dir, &branch).map_err(|error| error.to_string())
    }

    fn push_force_with_lease(
        dir: &Dir,
        expected_head: &lune_domain::flows::GitOid,
    ) -> Result<(), String> {
        let Some(branch) = checked_out_branch(dir)? else {
            return Err(format!("{dir} is not on a branch"));
        };
        push_branch_force_with_lease(dir, &branch, expected_head)
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    fn refresh(refresher: &super::Refresher, dir: &Dir) -> super::RefreshOutcome {
        let what = format!("{dir} is read again");
        lune_waits::eventually(&what, || {
            let outcome = refresher.refresh(dir);
            (outcome != super::RefreshOutcome::TimedOut).then_some(outcome)
        })
    }

    fn refreshed(refresher: &super::Refresher, dir: &Dir) -> super::LocalVersion {
        match refresh(refresher, dir) {
            super::RefreshOutcome::Refreshed(version) => version,
            outcome => panic!("refresh failed for {dir}: {outcome:?}"),
        }
    }

    fn git(dir: &Path, args: &[&str]) -> bool {
        scratch(dir, args).is_ok()
    }

    fn lines(dir: &Dir, branch: &str) -> Result<Option<Changed>, String> {
        head_changed(dir, branch).map(|counted| counted.lines)
    }

    fn clear_heard(watches: &Watches, woken: &mpsc::Receiver<()>) {
        while woken.try_recv().is_ok() {}
        let _ = watches.take_heard();
    }

    fn make_until_heard_dir(
        what: &str,
        watches: &Watches,
        woken: &mpsc::Receiver<()>,
        tree: &TreeWatch,
        dir: &AbsPath,
    ) {
        let target = NonEmptyPathBuf::new(dir.as_path().to_path_buf()).unwrap();
        let saw = || match watches.take_dirs(tree) {
            Dirs::All => true,
            Dirs::Under(paths) => paths.paths().contains(&target),
            Dirs::None => false,
        };
        fs::create_dir(dir.as_path()).unwrap();
        let mut woke = false;
        let mut heard = false;
        lune_waits::eventually_told(
            what,
            || crate::watch::make_again(dir.as_path()),
            || {
                woke |= woken.try_recv().is_ok();
                heard |= saw();
                (woke && heard).then_some(())
            },
        );
        let _ = watches.take_heard();
    }

    fn write_heard_by_tree(
        what: &str,
        watches: &Watches,
        woken: &mpsc::Receiver<()>,
        tree: &TreeWatch,
        file: &AbsPath,
    ) {
        let write = || fs::write(file.as_path(), "written\n").unwrap();
        write();
        let mut woke = false;
        let mut heard = false;
        lune_waits::eventually_told(what, write, || {
            woke |= woken.try_recv().is_ok();
            heard |= watches.take_heard().contains_tree(tree);
            (woke && heard).then_some(())
        });
    }

    fn write_until_heard_tree(
        what: &str,
        watches: &Watches,
        woken: &mpsc::Receiver<()>,
        tree: &TreeWatch,
        file: &AbsPath,
    ) {
        enum Probe {
            Writing { attempt: NonZeroU32, woke: bool },
            WaitingWake,
        }

        assert!(!what.is_empty(), "wait description must be non-empty");
        assert!(
            file.as_path().parent().is_some_and(Path::is_dir),
            "target parent directory must exist before probing: {}",
            file.display()
        );
        let write_probe = |attempt: NonZeroU32| {
            fs::write(file.as_path(), format!("{attempt}\n")).unwrap();
        };
        write_probe(NonZeroU32::MIN);
        let mut state = Probe::Writing {
            attempt: NonZeroU32::MIN,
            woke: false,
        };
        lune_waits::eventually(what, || match state {
            Probe::Writing { attempt, woke } => {
                let woke = woke || woken.try_recv().is_ok();
                if watches.take_heard().contains_tree(tree) {
                    if woke {
                        return Some(());
                    }
                    state = Probe::WaitingWake;
                    return None;
                }
                let next = attempt.checked_add(1).expect("probe write count fits u32");
                write_probe(next);
                state = Probe::Writing {
                    attempt: next,
                    woke,
                };
                None
            }
            Probe::WaitingWake => woken.try_recv().is_ok().then_some(()),
        });
        assert!(
            file.as_path().is_file(),
            "probed file must exist: {}",
            file.display()
        );
    }

    #[test]
    fn a_default_branch_is_a_named_branch_of_a_known_remote_or_of_its_own() {
        let remote = |branch: &str| DefaultBranch::Remote {
            remote: "origin",
            branch: branch.to_owned(),
        };
        assert_eq!(
            DefaultBranch::of("refs/remotes/origin/main"),
            Some(remote("main"))
        );
        assert_eq!(
            DefaultBranch::of("refs/remotes/origin/team/main"),
            Some(remote("team/main"))
        );
        let local = DefaultBranch::Local {
            branch: "trunk".to_owned(),
        };
        assert_eq!(DefaultBranch::of("refs/heads/trunk"), Some(local));
        for unnamed in [
            "refs/remotes/origin/",
            "refs/heads/",
            "refs/remotes/originals/main",
        ] {
            assert_eq!(DefaultBranch::of(unnamed), None, "{unnamed}");
        }
    }

    #[test]
    fn a_branch_reads_as_its_whole_name_beside_a_tag_of_that_name_and_unborn() {
        let dir = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| git(dir.path(), args);
        let at = &Dir::parse(dir.path().to_str().unwrap()).unwrap();
        let named = |name: &str| Ok(lune_protocol::said::Said::new(name.to_owned()));
        assert!(git(&["init", "-q", "-b", "x"]));
        assert_eq!(branch(at), named("x"));
        assert!(git(&["commit", "-q", "--allow-empty", "-m", "x"]));
        assert!(git(&["tag", "x"]));
        assert_eq!(branch(at), named("x"));
        assert!(git(&["switch", "-q", "-c", "team/x"]));
        assert_eq!(branch(at), named("team/x"));
        assert!(git(&["switch", "-q", "--detach"]));
        assert_eq!(branch(at), Ok(None));
    }

    #[test]
    fn a_git_that_fails_says_why_where_a_ref_pointed_nowhere_reads_as_none() {
        let dir = tempfile::tempdir().unwrap();
        let at = dir.path().to_str().unwrap();
        let gone = Dir::parse(dir.path().join("gone").to_str().unwrap()).unwrap();
        let unmade = branch(&gone).expect_err("no repository is there");
        assert!(unmade.contains("git symbolic-ref HEAD"), "{unmade}");
        assert!(git(dir.path(), &["init", "-q", "-b", "x"]));
        let limit = Duration::from_secs(60);
        let origin = Symbolic::RemoteHead("origin");
        let remote = || pointed(|command| Git::at(at, command), origin, limit);
        assert_eq!(remote(), Ok(None), "an origin never heard of");
        assert!(git(
            dir.path(),
            &["symbolic-ref", "refs/remotes/origin/HEAD", "refs/heads/x"]
        ));
        assert_eq!(remote(), Ok(None), "it points outside the folder");
        let main = "refs/remotes/origin/main";
        assert!(git(
            dir.path(),
            &["symbolic-ref", "refs/remotes/origin/HEAD", main]
        ));
        assert_eq!(
            remote(),
            Ok(lune_protocol::said::Said::new("main".to_owned())),
            "it points at origin's main"
        );
    }

    #[test]
    fn git_counts_the_lines_changed_on_a_branch_against_the_default() {
        let dir = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| git(dir.path(), args);
        let commit = |file: &str, text: &str| {
            fs::write(dir.path().join(file), text).unwrap();
            assert!(git(&["add", file]));
            assert!(git(&["commit", "-q", "-m", file]));
        };
        assert!(git(&["init", "-q", "-b", "main"]));
        commit("base", "a\nb\nc\n");
        commit("same", "s\n");
        assert!(git(&["switch", "-q", "-c", "issue-299"]));
        commit("base", "a\nB\n\n");
        fs::write(dir.path().join("new"), "d\n").unwrap();
        assert!(git(&["add", "-N", "new"]));
        let at = &Dir::parse(dir.path().to_str().unwrap()).unwrap();
        let later = SystemTime::now() + Duration::from_secs(60);
        let same = File::options()
            .write(true)
            .open(dir.path().join("same"))
            .unwrap();
        same.set_modified(later).unwrap();
        let index = dir.path().join(".git").join("index");
        let before = stamp(&index);
        assert_eq!(lines(at, "issue-299"), Ok(Changed::new(3, 2)));
        assert_eq!(stamp(&index), before);

        assert!(git(&["switch", "-q", "main"]));
        assert_eq!(lines(at, "main"), Ok(None));
        let read = |names: &[&str]| {
            let names = names.iter().copied().map(str::to_owned);
            Ok(super::WantedRefs::Only(super::ReadRefs::of(
                names.collect(),
            )))
        };
        assert_eq!(
            head_changed(at, "main").map(|counted| counted.refs),
            read(&[
                "refs/remotes/upstream/HEAD",
                "refs/remotes/github/HEAD",
                "refs/remotes/origin/HEAD",
                "refs/remotes/upstream/main",
                "refs/remotes/github/main",
                "refs/remotes/origin/main",
                "refs/heads/main",
                "refs/stash",
            ]),
        );
        assert!(git(&["switch", "-q", "-c", "fresh"]));
        assert_eq!(lines(at, "fresh"), Ok(Changed::new(1, 0)));
        assert!(git(&["switch", "-q", "main"]));

        assert!(git(&["rm", "-q", "-f", "new"]));
        assert!(git(&["switch", "-q", "-c", "trunk"]));
        commit("trunk", "t\n");
        assert!(git(&["update-ref", "refs/remotes/origin/trunk", "HEAD"]));
        assert!(git(&[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/trunk"
        ]));
        assert!(git(&["switch", "-q", "-c", "fold"]));
        commit("fold", "f\n");
        assert_eq!(lines(at, "fold"), Ok(Changed::new(1, 0)));
        let fold = [
            "refs/remotes/upstream/HEAD",
            "refs/remotes/github/HEAD",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/trunk",
            "refs/heads/fold",
            "refs/stash",
        ];
        assert_eq!(
            head_changed(at, "fold").map(|counted| counted.refs),
            read(&fold),
            "the count reads the defaults up to the one it found, and where that one points"
        );
        assert!(git(&["config", "remote.origin.url", "."]));
        assert!(git(&[
            "config",
            "remote.origin.fetch",
            "+refs/heads/*:refs/remotes/origin/*"
        ]));
        assert!(git(&["config", "branch.fold.remote", "origin"]));
        assert!(git(&["config", "branch.fold.merge", "refs/heads/feature"]));
        assert!(git(&["branch", "origin/feature"]));
        let mut tracked = fold.to_vec();
        tracked.push("refs/remotes/origin/feature");
        assert_eq!(
            head_changed(at, "fold").map(|counted| counted.refs),
            read(&tracked),
            "the count reads the upstream by its whole name, beside a branch of its short one"
        );
        assert!(git(&["branch", "-q", "-D", "origin/feature"]));
        assert!(git(&[
            "config",
            "remote.origin.fetch",
            "+refs/heads/*:remotes/origin/*"
        ]));
        let outside = Ok(super::WantedRefs::All);
        assert_eq!(
            head_changed(at, "fold").map(|counted| counted.refs),
            outside,
            "an upstream git names outside refs/ widens the count to every ref"
        );
        assert!(git(&["config", "branch.fold.remote", "."]));
        assert!(git(&["config", "branch.fold.merge", "nosuch"]));
        assert_eq!(
            head_changed(at, "fold").map(|counted| counted.refs),
            outside,
            "a local upstream git cannot resolve is named as written"
        );
        assert_eq!(lines(at, "fold"), Ok(Changed::new(1, 0)));
        for key in [
            "remote.origin.url",
            "remote.origin.fetch",
            "branch.fold.remote",
            "branch.fold.merge",
        ] {
            assert!(git(&["config", "--unset", key]));
        }
        assert_eq!(lines(at, "trunk"), Ok(None));
        assert!(git(&["update-ref", "refs/remotes/upstream/next", "HEAD"]));
        assert!(git(&[
            "symbolic-ref",
            "refs/remotes/upstream/HEAD",
            "refs/remotes/upstream/next"
        ]));
        assert!(git(&["switch", "-q", "-c", "next"]));
        assert_eq!(lines(at, "next"), Ok(None));
        commit("next", "n\n");
        assert_eq!(lines(at, "next"), Ok(None));
        assert!(git(&["switch", "-q", "-c", "onto-next"]));
        commit("onto-next", "o\n");
        assert_eq!(lines(at, "onto-next"), Ok(Changed::new(2, 0)));

        assert!(git(&["switch", "-q", "--orphan", "lone"]));
        commit("lone", "l\n");
        assert_eq!(lines(at, "lone"), Ok(None));
        assert_eq!(lines(at, "unborn"), Ok(None));
    }

    #[test]
    fn a_branch_stopped_mid_rebase_stays_its_branch_and_counts_only_its_own_work() {
        use lune_protocol::git::{GitStatus, Head};
        use lune_protocol::said::Said;

        let dir = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| git(dir.path(), args);
        let commit = |file: &str, text: &str| {
            fs::write(dir.path().join(file), text).unwrap();
            assert!(git(&["add", file]));
            assert!(git(&["commit", "-q", "-m", file]));
        };
        let folder = Dir::parse(dir.path().to_str().unwrap()).unwrap();
        let at = &folder;
        let head = || match status(&folder, PlacedKind::Unsaid, None) {
            Ok(super::Stands {
                status: GitStatus::Checkout { head, .. },
                uncounted: None,
                ..
            }) => head,
            Ok(super::Stands {
                status, uncounted, ..
            }) => panic!("a checkout, counted: {status:?}, {uncounted:?}"),
            Err(why) => panic!("a checkout: {why}"),
        };
        let fix = || Said::new("fix".to_owned()).unwrap();
        assert!(git(&["init", "-q", "-b", "main"]));
        commit("base", "a\n");
        assert!(git(&["switch", "-q", "-c", "fix"]));
        commit("extra", "e\n");
        commit("base", "fix\n");
        assert!(git(&["switch", "-q", "main"]));
        commit("base", "main\n");
        commit("more", "m1\nm2\nm3\n");
        assert!(git(&["switch", "-q", "fix"]));
        assert_eq!(rebasing(at), Ok(None));
        let before = head();
        assert_eq!(
            before,
            Head::Branch {
                name: fix(),
                upstream: None,
                changed: Changed::new(2, 1),
            }
        );

        for backend in ["--merge", "--apply"] {
            assert!(!git(&["rebase", backend, "main"]), "{backend} stops");
            assert_eq!(rebasing(at), Ok(Some(fix())), "{backend}");
            assert_eq!(lines(at, "fix"), Ok(Changed::new(5, 0)), "{backend}");
            let rebasing = Head::Rebasing {
                name: fix(),
                changed: Changed::new(5, 0),
            };
            assert_eq!(head(), rebasing, "{backend}");
            let diff = super::patch(&folder).unwrap();
            let (base, named) = (diff.base().as_str(), diff.head().as_str());
            assert_eq!((base, named), ("main", "fix"), "{backend}");
            let patch = String::from_utf8_lossy(diff.patch());
            assert!(patch.contains("b/extra"), "{backend}: {patch}");
            assert!(!patch.contains("b/more"), "{backend}: {patch}");
            assert!(git(&["rebase", "--abort"]));
            assert_eq!(head(), before, "{backend}");
        }

        assert!(!git(&["rebase", "main"]));
        fs::write(dir.path().join("base"), "fix\n").unwrap();
        assert!(git(&["add", "base"]));
        assert!(git(&["-c", "core.editor=true", "rebase", "--continue"]));
        assert_eq!(
            head(),
            Head::Branch {
                name: fix(),
                upstream: None,
                changed: Changed::new(2, 1),
            }
        );

        assert!(git(&["switch", "-q", "--detach", "main~2"]));
        commit("base", "loose\n");
        assert!(!git(&["rebase", "main"]));
        assert_eq!(rebasing(at), Ok(None));
        assert_eq!(head(), Head::Detached);
        assert!(git(&["rebase", "--abort"]));
    }

    #[test]
    fn a_linked_worktree_stopped_mid_rebase_names_its_own_branch() {
        use lune_protocol::said::Said;

        let dir = tempfile::tempdir().unwrap();
        let (main, linked) = (dir.path().join("main"), dir.path().join("linked"));
        fs::create_dir(&main).unwrap();
        let commit = |at: &Path, file: &str, text: &str| {
            fs::write(at.join(file), text).unwrap();
            assert!(git(at, &["add", file]));
            assert!(git(at, &["commit", "-q", "-m", file]));
        };
        let (main_at, linked_at) = (
            Dir::parse(main.to_str().unwrap()).unwrap(),
            Dir::parse(linked.to_str().unwrap()).unwrap(),
        );
        assert!(git(&main, &["init", "-q", "-b", "main"]));
        commit(&main, "base", "a\n");
        assert!(git(
            &main,
            &["worktree", "add", "-q", "-b", "fix", linked_at.as_str()]
        ));
        commit(&linked, "base", "fix\n");
        commit(&main, "base", "main\n");

        assert!(!git(&linked, &["rebase", "main"]));
        let fix = Said::new("fix".to_owned()).unwrap();
        assert_eq!(rebasing(&linked_at), Ok(Some(fix)));
        assert_eq!(rebasing(&main_at), Ok(None));
        assert!(git(&linked, &["rebase", "--abort"]));
        assert_eq!(rebasing(&linked_at), Ok(None));
    }

    #[test]
    fn git_fetches_nothing_to_count_the_lines_changed_in_a_partial_clone() {
        let dir = tempfile::tempdir().unwrap();
        let (origin, clone) = (dir.path().join("origin"), dir.path().join("clone"));
        fs::create_dir(&origin).unwrap();
        let lines = |from: u32, to: u32| (from..=to).map(|line| line.to_string() + "\n").collect();
        let commit = |text: String| {
            fs::write(origin.join("lines"), text).unwrap();
            assert!(git(&origin, &["add", "lines"]));
            assert!(git(&origin, &["commit", "-q", "-m", "lines"]));
        };
        assert!(git(&origin, &["init", "-q", "-b", "main"]));
        assert!(git(&origin, &["config", "uploadpack.allowFilter", "true"]));
        commit(lines(1, 100));
        commit(lines(1, 50));
        assert!(git(&origin, &["switch", "-q", "-c", "fold"]));
        commit(lines(1, 70));
        assert!(git(&origin, &["switch", "-q", "main"]));
        let url = format!("file://{}", origin.display());
        let cloned = [
            "clone",
            "-q",
            "--filter=blob:none",
            "--no-checkout",
            &url,
            "clone",
        ];
        assert!(git(dir.path(), &cloned));
        assert!(git(
            &clone,
            &["checkout", "-q", "-b", "fold", "origin/fold"]
        ));

        let at = Dir::parse(clone.to_str().unwrap()).unwrap();
        let said = head_changed(&at, "fold");
        assert!(
            said.as_ref()
                .is_err_and(|why| why.starts_with("git diff-index said")),
            "{said:?}"
        );
    }

    #[test]
    fn only_git_s_own_words_say_a_directory_is_in_no_repository() {
        let said = |why: &str| Common::of(Err(why.to_owned()));
        for why in [
            "fatal: not a git repository (or any of the parent directories): .git",
            "fatal: not a git repository (or any parent up to mount point /run/user)",
        ] {
            assert_eq!(said(why), Common::NoRepository, "{why}");
        }
        for why in [
            "fatal: Expected git repo version <= 1, found 99",
            "fatal: unknown repository extension found:",
            "fatal: detected dubious ownership in repository at '/w'",
            "fatal: gitfile does not point to a valid repository: /w/.git",
            "fatal: not a git repository: /w/.bare/worktrees/gone",
            "fatal: cannot change to '/w': Stale file handle",
            "it did not answer in time",
        ] {
            assert_eq!(said(why), Common::Unsaid(why.to_owned()), "{why}");
        }
        assert_eq!(
            said("fatal: cannot change to '/w': No such file or directory"),
            Common::Gone
        );
        let dir = |path: &str| super::OsDir::parse(path).unwrap();
        assert_eq!(
            Common::of(Ok(b"/w/.bare\n".to_vec())),
            Common::Of(dir("/w/.bare"))
        );
        assert_eq!(
            Common::of(Ok(b"/w/a\tb/.bare\n".to_vec())),
            Common::Of(dir("/w/a\tb/.bare"))
        );
        assert!(matches!(
            Common::of(Ok(b".bare\n".to_vec())),
            Common::Unsaid(_)
        ));
        assert!(matches!(Common::of(Ok(Vec::new())), Common::Unsaid(_)));
    }

    #[test]
    fn a_bare_repository_git_will_not_open_unnamed_is_one_it_names_by_an_absolute_path() {
        let refused =
            |bare: &str| format!("{BARE_UNREAD}'{bare}' (safe.bareRepository is 'explicit')");
        let said = |why: &str| Common::of(Err(why.to_owned()));
        let bare = |path: &str| Common::BareUnread(super::OsDir::parse(path).unwrap());
        assert_eq!(said(&refused("/w/o/n.git")), bare("/w/o/n.git"));
        assert_eq!(said(&refused("/w/it' (s).git")), bare("/w/it' (s).git"));
        assert_eq!(said(&refused("/w/a\tb.git")), bare("/w/a\tb.git"));
        let relative = refused("n.git");
        assert_eq!(
            said(&relative),
            Common::Unsaid(relative.clone()),
            "it would be read from /"
        );
        assert_eq!(
            said(BARE_UNREAD),
            Common::Unsaid(BARE_UNREAD.to_owned()),
            "it named none"
        );
    }

    #[test]
    fn each_variable_git_keeps_to_a_repository_is_dropped_or_kept_on_purpose() {
        const CONFIG_VARS: [&str; 2] = ["GIT_CONFIG_PARAMETERS", "GIT_CONFIG_COUNT"];
        let mut git = Git::at("/", "rev-parse");
        git.arg("--local-env-vars");
        let said = git.run(LIMIT).unwrap().answer().unwrap();
        let said = String::from_utf8(said).unwrap();
        for name in said.lines() {
            let known = REPOSITORY_VARS.contains(&name) || CONFIG_VARS.contains(&name);
            assert!(
                known,
                "git keeps {name} to a repository; luned neither drops nor keeps it"
            );
        }
    }

    #[test]
    fn config_given_to_git_follows_what_was_inherited_and_leaves_a_bogus_count_to_git() {
        let count = |inherited: &str| config_count(Some(OsStr::new(inherited)));
        assert_eq!(config_count(None), Some(0));
        assert_eq!(count(""), Some(0));
        assert_eq!(count("2"), Some(2));
        assert_eq!(count("abc"), None);
        assert_eq!(count("-1"), None);
    }

    #[test]
    fn config_luned_gives_git_wins_over_config_a_parent_git_gave_it() {
        if std::env::var_os("GIT_CONFIG_PARAMETERS").is_some() {
            let mut git = Git::at("/", "config");
            git.configured(&[("status.showUntrackedFiles", "normal")]);
            git.args(["--get", "status.showUntrackedFiles"]);
            assert_eq!(git.run(LIMIT).unwrap().answer().unwrap(), b"normal\n");
            return;
        }
        let name = "git::tests::config_luned_gives_git_wins_over_config_a_parent_git_gave_it";
        let ran = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name])
            .env("GIT_CONFIG_PARAMETERS", "'status.showuntrackedfiles'='no'")
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&ran.stdout);
        assert!(ran.status.success() && said.contains("1 passed"), "{said}");
    }

    #[test]
    fn an_index_written_anew_is_stamped_anew() {
        let dir = tempfile::tempdir().unwrap();
        let (index, lock) = (dir.path().join("index"), dir.path().join("index.lock"));
        fs::write(&index, "before").unwrap();
        let modified = fs::metadata(&index).unwrap().modified().unwrap();
        let before = stamp(&index);
        fs::write(&lock, "after!").unwrap();
        File::options()
            .write(true)
            .open(&lock)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        fs::rename(&lock, &index).unwrap();
        assert_ne!(stamp(&index), before);
    }

    #[test]
    fn a_branch_patch_includes_committed_uncommitted_and_untracked_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        scratch(path, &["init", "-b", "main"]).unwrap();
        fs::write(path.join("a.rs"), "fn a() {}\n").unwrap();
        scratch(path, &["add", "a.rs"]).unwrap();
        scratch(path, &["commit", "-m", "init"]).unwrap();
        scratch(path, &["checkout", "-b", "feat"]).unwrap();
        fs::write(path.join("a.rs"), "fn a() { let x = 1; }\n").unwrap();
        scratch(path, &["add", "a.rs"]).unwrap();
        scratch(path, &["commit", "-m", "change"]).unwrap();
        fs::write(path.join("a.rs"), "fn a() { let x = 2; }\n").unwrap();
        fs::write(path.join("b.rs"), "fn b() {}\n").unwrap();

        let dir = super::Dir::parse(path.to_str().unwrap()).unwrap();
        let out = super::patch(&dir).unwrap();
        assert_eq!(out.base().as_str(), "main");
        assert_eq!(out.head().as_str(), "feat");
        assert!(!out.truncated());
        let text = String::from_utf8(out.patch().to_vec()).unwrap();
        assert!(text.contains("-fn a() {}"));
        assert!(text.contains("+fn a() { let x = 2; }"));
        assert_eq!(out.untracked().len(), 1);
        assert_eq!(out.untracked()[0].path().as_str(), "b.rs");
        assert_eq!(out.untracked()[0].content(), "fn b() {}\n");
    }

    #[test]
    fn a_branch_patch_diffs_from_merge_base_not_later_default_branch_commits() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        scratch(path, &["init", "-b", "main"]).unwrap();
        fs::write(path.join("shared.rs"), "fn shared() {}\n").unwrap();
        scratch(path, &["add", "shared.rs"]).unwrap();
        scratch(path, &["commit", "-m", "init"]).unwrap();
        scratch(path, &["checkout", "-b", "feat"]).unwrap();
        fs::write(path.join("shared.rs"), "fn shared() { let a = 1; }\n").unwrap();
        scratch(path, &["add", "shared.rs"]).unwrap();
        scratch(path, &["commit", "-m", "feat"]).unwrap();
        scratch(path, &["checkout", "main"]).unwrap();
        fs::write(path.join("main_only.rs"), "fn main_only() {}\n").unwrap();
        scratch(path, &["add", "main_only.rs"]).unwrap();
        scratch(path, &["commit", "-m", "main"]).unwrap();
        scratch(path, &["checkout", "feat"]).unwrap();
        fs::write(path.join("shared.rs"), "fn shared() { let a = 2; }\n").unwrap();

        let dir = super::Dir::parse(path.to_str().unwrap()).unwrap();
        let out = super::patch(&dir).unwrap();
        let text = String::from_utf8(out.patch().to_vec()).unwrap();
        assert!(text.contains("-fn shared() {}"));
        assert!(text.contains("+fn shared() { let a = 2; }"));
        assert!(!text.contains("main_only.rs"));
    }

    #[test]
    fn untracked_symlinks_are_skipped_and_oversized_files_mark_truncated() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        scratch(path, &["init", "-b", "main"]).unwrap();
        fs::write(path.join("a.rs"), "fn a() {}\n").unwrap();
        scratch(path, &["add", "a.rs"]).unwrap();
        scratch(path, &["commit", "-m", "init"]).unwrap();
        let outside = tempfile::tempdir().unwrap();
        let secret = outside.path().join("secret.txt");
        fs::write(&secret, "do not read").unwrap();
        std::os::unix::fs::symlink(&secret, path.join("link.txt")).unwrap();
        fs::write(
            path.join("huge.txt"),
            "x".repeat(super::UNTRACKED_BYTES_MAX + 10),
        )
        .unwrap();
        fs::write(path.join("small.txt"), "hello\n").unwrap();

        let dir = super::Dir::parse(path.to_str().unwrap()).unwrap();
        let out = super::patch(&dir).unwrap();
        assert!(out.truncated());
        let paths: Vec<&str> = out
            .untracked()
            .iter()
            .map(|file| file.path().as_str())
            .collect();
        assert_eq!(paths, ["small.txt"]);

        std::os::unix::fs::symlink(outside.path(), path.join("escape")).unwrap();
        let root_fd = rustix::fs::open(
            path,
            rustix::fs::OFlags::RDONLY
                | rustix::fs::OFlags::DIRECTORY
                | rustix::fs::OFlags::CLOEXEC,
            rustix::fs::Mode::empty(),
        )
        .unwrap();
        let escaped = super::RelativePath::parse("escape/secret.txt".to_owned()).unwrap();
        assert!(super::open_untracked_at(&root_fd, &escaped).is_err());

        let fifo_path = path.join("pipe.fifo");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo_path)
            .status()
            .unwrap();
        assert!(status.success());
        let fifo = super::RelativePath::parse("pipe.fifo".to_owned()).unwrap();
        if let Ok(fd) = super::open_untracked_at(&root_fd, &fifo) {
            assert!(!fs::File::from(fd).metadata().unwrap().file_type().is_file());
        }
    }

    #[test]
    fn a_commit_with_no_new_folder_keeps_the_tree_watch_and_a_new_folder_updates_it() {
        let dir = tempfile::tempdir().unwrap();
        let root = AbsPath::canonical(dir.path()).unwrap();
        assert!(git(root.as_path(), &["init", "-q", "-b", "main"]));
        let told = AbsPath::canonical(&crate::watch::told_folder(root.as_path())).unwrap();
        fs::write(told.join("lib.rs").as_path(), "start\n").unwrap();
        assert!(git(root.as_path(), &["add", "told/lib.rs"]));
        assert!(git(root.as_path(), &["commit", "-q", "-m", "start"]));

        let (wake, _woken) = mpsc::sync_channel(1);
        let mut watches = Watches::new(wake);
        let mut troubles = Troubles::default();
        let at = root.to_str().unwrap();
        let first = place(at).unwrap_in();
        let (place_stamp, listing) = (first.stamp(), super::Listing::of(&first));
        let super::WatchedTree {
            tree,
            anew,
            needs_relist,
        } = Tree::watch(
            None,
            first,
            place_stamp,
            Some(listing),
            &mut watches,
            &mut troubles,
        );
        assert!(anew);
        assert!(!needs_relist);
        let Watching::Whole { id, .. } = &tree.watching else {
            panic!("expected whole tree watch");
        };
        let id = id.id();
        assert!(watches.active().unwrap().contains_key(told.as_path()));

        fs::write(told.join("lib.rs").as_path(), "edited\n").unwrap();
        assert!(git(root.as_path(), &["add", "told/lib.rs"]));
        assert!(git(root.as_path(), &["commit", "-q", "-m", "edit"]));
        assert_ne!(stamp(tree.place.own.join("index").as_path()), tree.index);
        let next = place(at).unwrap_in();
        let (place_stamp, listing) = (next.stamp(), super::Listing::of(&next));
        let super::WatchedTree {
            tree,
            anew,
            needs_relist,
        } = Tree::watch(
            Some(tree),
            next,
            place_stamp,
            Some(listing),
            &mut watches,
            &mut troubles,
        );
        assert!(!anew);
        assert!(!needs_relist);
        assert_eq!(tree.watching.id().map(TreeWatch::id), Some(id));

        let extra = root.join("extra");
        fs::create_dir(extra.as_path()).unwrap();
        fs::write(extra.join("mod.rs").as_path(), "extra\n").unwrap();
        assert!(git(root.as_path(), &["add", "extra/mod.rs"]));
        assert!(git(root.as_path(), &["commit", "-q", "-m", "extra"]));
        let next = place(at).unwrap_in();
        let (place_stamp, listing) = (next.stamp(), super::Listing::of(&next));
        let super::WatchedTree {
            tree,
            anew,
            needs_relist,
        } = Tree::watch(
            Some(tree),
            next,
            place_stamp,
            Some(listing),
            &mut watches,
            &mut troubles,
        );
        assert!(anew);
        assert!(!needs_relist);
        assert_eq!(tree.watching.id().map(TreeWatch::id), Some(id));
        assert!(watches.active().unwrap().contains_key(extra.as_path()));

        assert!(git(root.as_path(), &["rm", "-q", "-r", "extra"]));
        assert!(git(root.as_path(), &["commit", "-q", "-m", "drop"]));
        let next = place(at).unwrap_in();
        let (place_stamp, listing) = (next.stamp(), super::Listing::of(&next));
        let super::WatchedTree {
            tree,
            anew,
            needs_relist,
        } = Tree::watch(
            Some(tree),
            next,
            place_stamp,
            Some(listing),
            &mut watches,
            &mut troubles,
        );
        assert!(anew);
        assert!(!needs_relist);
        assert_eq!(tree.watching.id().map(TreeWatch::id), Some(id));
        assert!(!watches.active().unwrap().contains_key(extra.as_path()));
        assert!(watches.active().unwrap().contains_key(told.as_path()));

        watches
            .remove_tree(tree.watching.into_id().unwrap())
            .unwrap();
        assert!(watches.active().unwrap().is_empty());
        let routing = locked(&watches.routing);
        assert!(routing.trees.is_empty());
        assert!(routing.outsides.is_empty());
        assert!(routing.direct.is_empty());
        assert!(routing.recursive.is_empty());
    }

    #[test]
    fn a_change_in_one_tree_is_heard_while_the_watch_on_another_changes() {
        const CHANGES: u32 = 60;
        let dir = tempfile::tempdir().unwrap();
        let root = AbsPath::canonical(dir.path()).unwrap();
        let (still, moving, extra) = (root.join("still"), root.join("moving"), root.join("extra"));
        for path in [&still, &moving, &extra] {
            fs::create_dir(path.as_path()).unwrap();
        }
        let folders = |paths: &[&AbsPath]| -> BTreeMap<AbsPath, RecursiveMode> {
            paths
                .iter()
                .map(|&path| (path.clone(), RecursiveMode::NonRecursive))
                .collect()
        };
        let (wake, woken) = mpsc::sync_channel(1);
        let mut watches = Watches::new(wake);
        let mut moving_watch = watches.add_tree(folders(&[&moving])).unwrap();
        let still_watch = watches.add_tree(folders(&[&still])).unwrap();
        for change in 0..CHANGES {
            clear_heard(&watches, &woken);
            fs::write(still.join("file").as_path(), change.to_string()).unwrap();
            let paths = if change % 2 == 0 {
                folders(&[&moving, &extra])
            } else {
                folders(&[&moving])
            };
            moving_watch = watches
                .update_tree(moving_watch, paths, &BTreeSet::new())
                .unwrap();
            if cfg!(target_os = "macos") {
                assert!(
                    watches.take_heard().contains_tree(&still_watch),
                    "change {change} was made before the stream restarted, which may have lost it"
                );
            } else {
                lune_waits::eventually(&format!("change {change} is heard"), || {
                    watches
                        .take_heard()
                        .contains_tree(&still_watch)
                        .then_some(())
                });
            }
        }
        watches.remove_tree(moving_watch).unwrap();
        watches.remove_tree(still_watch).unwrap();
    }

    #[test]
    fn a_folder_made_unheard_is_watched_and_a_tree_with_none_keeps_its_watch() {
        let dir = tempfile::tempdir().unwrap();
        let root = AbsPath::canonical(dir.path()).unwrap();
        let (beside, own) = (root.join("beside"), root.join("own"));
        assert!(git(root.as_path(), &["init", "-q", "-b", "main"]));
        for folder in [&beside, &own] {
            fs::create_dir(folder.as_path()).unwrap();
            fs::write(folder.join("lib.rs").as_path(), "start\n").unwrap();
        }
        assert!(git(root.as_path(), &["add", "beside/lib.rs", "own/lib.rs"]));
        assert!(git(root.as_path(), &["commit", "-q", "-m", "start"]));
        for folder in [&beside, &own] {
            fs::remove_dir_all(folder.as_path()).unwrap();
        }

        let (wake, _woken) = mpsc::sync_channel(1);
        let mut watches = Watches::new(wake);
        let deaf = |_: notify::Result<Event>| {};
        watches.engine = super::WatchEngine::Running {
            watcher: Box::new(RecommendedWatcher::new(deaf, notify::Config::default()).unwrap()),
            active: BTreeMap::new(),
        };
        let mut troubles = Troubles::default();
        let at = root.to_str().unwrap();
        let mut watch_again = |tree: Option<Tree>, watches: &mut Watches| {
            let place = place(at).unwrap_in();
            let (stamp, listing) = (place.stamp(), super::Listing::of(&place));
            Tree::watch(tree, place, stamp, Some(listing), watches, &mut troubles)
        };
        let mut tree = watch_again(None, &mut watches).tree;
        let id = tree.watching.id().unwrap().id();
        let restarts = [
            (&beside, WatchKey::Tree(TreeId(u64::MAX))),
            (&own, WatchKey::Tree(id)),
        ];
        for (folder, caller) in restarts {
            let restart = |watches: &Watches| {
                locked(&watches.routing).hear_restart(Some(caller));
            };
            assert!(!watches.active().unwrap().contains_key(folder.as_path()));

            fs::create_dir(folder.as_path()).unwrap();
            restart(&watches);
            let armed = watch_again(Some(tree), &mut watches);
            assert!(armed.anew, "{caller:?} restarted the stream");
            assert!(watches.active().unwrap().contains_key(folder.as_path()));

            restart(&watches);
            let kept = watch_again(Some(armed.tree), &mut watches);
            assert!(!kept.anew, "{caller:?} restarted the stream");
            assert_eq!(kept.tree.watching.id().map(TreeWatch::id), Some(id));
            tree = kept.tree;
        }
        watches
            .remove_tree(tree.watching.into_id().unwrap())
            .unwrap();
    }

    #[test]
    fn shared_watches_reference_count_modes_and_clean_up_on_remove() {
        let dir = tempfile::tempdir().unwrap();
        let root = AbsPath::canonical(dir.path()).unwrap();
        let shared = root.join("shared");
        let child = shared.join("child");
        let other = root.join("other");
        for path in [&child, &other] {
            fs::create_dir_all(path.as_path()).unwrap();
        }
        let (wake, _woken) = mpsc::sync_channel(1);
        let mut watches = Watches::new(wake);
        let first = watches
            .add_tree(BTreeMap::from([
                (shared.clone(), RecursiveMode::NonRecursive),
                (child.clone(), RecursiveMode::NonRecursive),
            ]))
            .unwrap();
        assert_eq!(
            watches.active().unwrap().get(shared.as_path()),
            Some(&RecursiveMode::NonRecursive)
        );
        assert_eq!(
            watches.active().unwrap().get(child.as_path()),
            Some(&RecursiveMode::NonRecursive)
        );

        let second = watches
            .add_tree(BTreeMap::from([
                (shared.clone(), RecursiveMode::Recursive),
                (other.clone(), RecursiveMode::NonRecursive),
            ]))
            .unwrap();
        assert_eq!(
            watches.active().unwrap().get(shared.as_path()),
            Some(&RecursiveMode::Recursive)
        );
        assert_eq!(
            watches.active().unwrap().get(other.as_path()),
            Some(&RecursiveMode::NonRecursive)
        );

        watches.remove_tree(second).unwrap();
        assert_eq!(
            watches.active().unwrap().get(shared.as_path()),
            Some(&RecursiveMode::NonRecursive)
        );
        assert_eq!(
            watches.active().unwrap().get(child.as_path()),
            Some(&RecursiveMode::NonRecursive)
        );
        assert!(!watches.active().unwrap().contains_key(other.as_path()));

        #[cfg(target_os = "linux")]
        {
            use std::fs::Permissions;
            use std::os::unix::fs::PermissionsExt as _;

            let unread = root.join("unread");
            fs::create_dir(unread.as_path()).unwrap();
            fs::set_permissions(unread.as_path(), Permissions::from_mode(0o000)).unwrap();
            let failed = watches.add_tree(BTreeMap::from([
                (shared.clone(), RecursiveMode::Recursive),
                (unread.clone(), RecursiveMode::NonRecursive),
            ]));
            fs::set_permissions(unread.as_path(), Permissions::from_mode(0o755)).unwrap();
            assert!(failed.is_err());
            assert_eq!(
                watches.active().unwrap().get(shared.as_path()),
                Some(&RecursiveMode::NonRecursive)
            );
            assert_eq!(
                watches.active().unwrap().get(child.as_path()),
                Some(&RecursiveMode::NonRecursive)
            );
            assert!(!watches.active().unwrap().contains_key(unread.as_path()));
            assert_eq!(watches.tree_count(), 1);
        }

        watches.remove_tree(first).unwrap();
        assert!(watches.active().unwrap().is_empty());
        let routing = locked(&watches.routing);
        assert!(routing.trees.is_empty());
        assert!(routing.outsides.is_empty());
        assert!(routing.direct.is_empty());
        assert!(routing.recursive.is_empty());
    }

    #[test]
    fn removing_a_recursive_watch_restores_a_shared_touched_descendant() {
        let dir = tempfile::tempdir().unwrap();
        let root = AbsPath::canonical(dir.path()).unwrap();
        let shared = root.join("shared");
        let child = shared.join("child");
        fs::create_dir_all(child.as_path()).unwrap();
        let (wake, woken) = mpsc::sync_channel(1);
        let mut watches = Watches::new(wake);
        let survivor = watches
            .add_tree(BTreeMap::from([(
                child.clone(),
                RecursiveMode::NonRecursive,
            )]))
            .unwrap();
        let recursive = watches
            .add_tree(BTreeMap::from([
                (shared.clone(), RecursiveMode::Recursive),
                (child.clone(), RecursiveMode::NonRecursive),
            ]))
            .unwrap();
        assert_eq!(
            watches.active().unwrap().get(shared.as_path()),
            Some(&RecursiveMode::Recursive)
        );
        assert!(!watches.active().unwrap().contains_key(child.as_path()));

        watches.remove_tree(recursive).unwrap();
        assert!(!watches.active().unwrap().contains_key(shared.as_path()));
        assert_eq!(
            watches.active().unwrap().get(child.as_path()),
            Some(&RecursiveMode::NonRecursive)
        );
        clear_heard(&watches, &woken);

        write_heard_by_tree(
            "the restored descendant watch hears an edit",
            &watches,
            &woken,
            &survivor,
            &child.join("probe"),
        );

        watches.remove_tree(survivor).unwrap();
        assert!(watches.active().unwrap().is_empty());
        assert_eq!(watches.tree_count(), 0);
    }

    #[test]
    fn dirs_record_ignores_duplicates_at_the_cap_and_escalates_on_overflow() {
        let mut dirs = Dirs::None;
        for index in 0..DIR_EVENTS_MAX {
            let path = NonEmptyPathBuf::new(PathBuf::from(format!("/repo/dir-{index}"))).unwrap();
            dirs.record(&path);
        }
        let dup = NonEmptyPathBuf::new(PathBuf::from("/repo/dir-0")).unwrap();
        dirs.record(&dup);
        let Dirs::Under(events) = &dirs else {
            panic!("duplicate path at the cap must not escalate");
        };
        assert_eq!(events.len(), DIR_EVENTS_MAX);

        let overflow = NonEmptyPathBuf::new(PathBuf::from("/repo/dir-overflow")).unwrap();
        dirs.record(&overflow);
        assert!(matches!(dirs, Dirs::All));
    }

    #[test]
    fn a_heard_ask_waits_out_a_flight_that_reads_the_sweeps_shared_refs() {
        let started = std::time::Instant::now();
        let flight = |refs_gen| super::Flight {
            id: super::FlightId(0),
            started,
            refs_gen,
            members: BTreeMap::new(),
        };
        let heard = super::Next::After {
            cause: super::Cause::Heard,
            since: started,
        };
        assert!(flight(None).joinable(heard));
        assert!(!flight(Some(1)).joinable(heard));
        assert!(flight(Some(1)).joinable(super::Next::Swept));
    }

    #[test]
    fn a_status_after_arming_places_each_member_again_and_not_only_the_top() {
        let dir = tempfile::tempdir().unwrap();
        let root = AbsPath::canonical(dir.path()).unwrap();
        assert!(git(root.as_path(), &["init", "-q", "-b", "main"]));
        let src = root.join("src");
        fs::create_dir_all(src.as_path()).unwrap();
        let top = place(root.to_str().unwrap()).unwrap_in();
        assert!(git(src.as_path(), &["init", "-q", "-b", "inner"]));
        let top_dir = Dir::parse(root.to_str().unwrap()).unwrap();
        let src_dir = Dir::parse(src.to_str().unwrap()).unwrap();
        let cache = super::StatusCache::default();
        let read = |recheck| {
            super::answer_status(
                super::Asking {
                    ask: super::Ask {
                        target: super::Target::Tree(top.top.clone()),
                        id: super::FlightId(0),
                        dir: top_dir.clone(),
                        kind: PlacedKind::In,
                        refs_gen: None,
                        relist_attempts: 0,
                    },
                    placing: super::Placing::In {
                        place: top.clone(),
                        stamp: top.stamp(),
                    },
                    fallback: None,
                    recheck,
                },
                &cache,
            )
            .read
        };
        assert!(matches!(read(vec![top_dir.clone()]), super::Read::Said(_)));
        assert!(matches!(
            read(vec![top_dir.clone(), src_dir]),
            super::Read::Moved
        ));
    }

    #[test]
    fn a_folder_hints_at_the_checkout_whose_dot_git_is_a_link() {
        let dir = tempfile::tempdir().unwrap();
        let root = AbsPath::canonical(dir.path()).unwrap();
        let outer = root.join("outer");
        fs::create_dir_all(outer.as_path()).unwrap();
        assert!(git(outer.as_path(), &["init", "-q", "-b", "main"]));
        let inner = outer.join("inner");
        fs::create_dir_all(inner.join("src").as_path()).unwrap();
        assert!(git(inner.as_path(), &["init", "-q", "-b", "inner"]));
        let stored = root.join("inner.git");
        fs::rename(inner.join(".git").as_path(), stored.as_path()).unwrap();
        std::os::unix::fs::symlink(stored.as_path(), inner.join(".git").as_path()).unwrap();
        let src = Dir::parse(inner.join("src").to_str().unwrap()).unwrap();
        assert_eq!(place(src.as_str()).unwrap_in().top, inner);
        assert_eq!(super::hint_top(&src), Some(inner));
    }

    #[test]
    fn a_change_heard_after_a_first_ask_that_moved_is_said_to_be_heard() {
        let landed = std::time::Instant::now();
        let first_ask_landed = || {
            let mut was = super::Asked::new();
            was.fly(
                super::FlightId(0),
                super::Target::Dir(Dir::parse("/r/src").unwrap()),
            );
            was.flight = None;
            was.last = Some(super::Last {
                ended: landed,
                took: Duration::from_millis(1),
                trouble: None,
            });
            was.rerun(super::Cause::Moved(None), landed);
            assert_eq!(was.why(), None);
            was
        };

        let mut heard = first_ask_landed();
        heard.rerun(super::Cause::Heard, landed);
        assert_eq!(heard.why(), Some(super::Why::Heard));

        let mut forced = first_ask_landed();
        forced.rerun(super::Cause::Heard, landed);
        forced.rerun(super::Cause::Forced, landed);
        assert_eq!(forced.why(), None);
    }

    #[test]
    fn handle_event_records_exact_remove_any_and_caps_oversized_event_batches() {
        let root = AbsPath::from_absolute(PathBuf::from("/repo")).unwrap();
        let src = root.join("src");
        let (wake, woken) = mpsc::sync_channel(1);
        let id = TreeId(0);
        let key = WatchKey::Tree(id);
        let mut initial = Routing::default();
        initial.trees.insert(
            id,
            TreeTarget {
                heard: false,
                dirs: Dirs::None,
                dirs_unheard: false,
                refs: None,
            },
        );
        initial.add_path(key, &root, RecursiveMode::NonRecursive);
        initial.add_path(key, &src, RecursiveMode::NonRecursive);
        let routing = Mutex::new(initial);

        let self_deleted =
            Event::new(EventKind::Remove(RemoveKind::Any)).add_path(src.as_path().to_path_buf());
        handle_event(Ok(self_deleted), &routing, &wake);
        assert!(woken.try_recv().is_ok());
        {
            let mut routing = locked(&routing);
            let target = routing.trees.get_mut(&id).unwrap();
            assert!(mem::take(&mut target.heard));
            let Dirs::Under(recorded) = target.dirs.take() else {
                panic!("exact Remove(Any) on a watched directory must be recorded");
            };
            let expected =
                BTreeSet::from([NonEmptyPathBuf::new(src.as_path().to_path_buf()).unwrap()]);
            assert_eq!(recorded.paths(), &expected);
        }

        let mut oversized = Event::new(EventKind::Remove(RemoveKind::Any));
        for index in 0..=EVENT_PATHS_MAX {
            oversized =
                oversized.add_path(root.join(format!("path-{index}")).as_path().to_path_buf());
        }
        handle_event(Ok(oversized), &routing, &wake);
        assert!(woken.try_recv().is_ok());
        {
            let mut routing = locked(&routing);
            let target = routing.trees.get_mut(&id).unwrap();
            assert!(mem::take(&mut target.heard));
            assert!(matches!(target.dirs.take(), Dirs::All));
        }
    }

    #[test]
    fn reconcile_skips_no_op_tracked_diff_and_failed_update_leaves_siblings_watched() {
        let dir = tempfile::tempdir().unwrap();
        let root = AbsPath::canonical(dir.path()).unwrap();
        let src = root.join("src");
        fs::create_dir(src.as_path()).unwrap();
        assert!(git(root.as_path(), &["init", "-q", "-b", "main"]));
        fs::write(src.join("lib.rs").as_path(), "start\n").unwrap();
        assert!(git(root.as_path(), &["add", "src/lib.rs"]));
        assert!(git(root.as_path(), &["commit", "-q", "-m", "start"]));

        let placed = place(root.to_str().unwrap()).unwrap_in();
        let old_tracked = TrackedDirs::from_paths(BTreeSet::from([root.clone(), src.clone()]));
        let ghost = root.join("ghost");
        let new_tracked =
            TrackedDirs::from_paths(BTreeSet::from([root.clone(), src.clone(), ghost]));
        let (old_paths, old_aliases) = watched(&placed, Some(&old_tracked));
        assert!(
            reconcile(
                &placed,
                Some(&old_tracked),
                &old_paths,
                &old_aliases,
                Some(&new_tracked),
                Dirs::None,
            )
            .is_none()
        );

        #[cfg(target_os = "linux")]
        {
            use std::fs::Permissions;
            use std::os::unix::fs::PermissionsExt as _;

            let sibling = root.join("sibling");
            let unread = root.join("unread");
            fs::create_dir(sibling.as_path()).unwrap();
            fs::create_dir(unread.as_path()).unwrap();
            let (wake, _woken) = mpsc::sync_channel(1);
            let mut watches = Watches::new(wake);
            let kept = watches
                .add_tree(BTreeMap::from([(
                    sibling.clone(),
                    RecursiveMode::NonRecursive,
                )]))
                .unwrap();
            let updated = watches
                .add_tree(BTreeMap::from([(src.clone(), RecursiveMode::NonRecursive)]))
                .unwrap();
            fs::set_permissions(unread.as_path(), Permissions::from_mode(0o000)).unwrap();
            let failed = watches.update_tree(
                updated,
                BTreeMap::from([
                    (src.clone(), RecursiveMode::NonRecursive),
                    (unread.clone(), RecursiveMode::NonRecursive),
                ]),
                &BTreeSet::new(),
            );
            fs::set_permissions(unread.as_path(), Permissions::from_mode(0o755)).unwrap();
            assert!(failed.is_err());
            assert_eq!(watches.tree_count(), 1);
            assert_eq!(
                watches.active().unwrap().get(sibling.as_path()),
                Some(&RecursiveMode::NonRecursive)
            );
            assert!(!watches.active().unwrap().contains_key(src.as_path()));
            assert!(!watches.active().unwrap().contains_key(unread.as_path()));
            watches.remove_tree(kept).unwrap();
            assert!(watches.active().unwrap().is_empty());
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn readd_failure_on_shared_descendant_rescans_survivor_without_dropping_caller() {
        use std::fs::Permissions;
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let root = AbsPath::canonical(dir.path()).unwrap();
        let shared = root.join("shared");
        let child = shared.join("child");
        let other = root.join("other");
        fs::create_dir_all(child.as_path()).unwrap();
        fs::create_dir(other.as_path()).unwrap();

        let (wake, woken) = mpsc::sync_channel(1);
        let mut watches = Watches::new(wake);
        let survivor = watches
            .add_tree(BTreeMap::from([(
                child.clone(),
                RecursiveMode::NonRecursive,
            )]))
            .unwrap();
        let caller = watches
            .add_tree(BTreeMap::from([
                (shared.clone(), RecursiveMode::Recursive),
                (other.clone(), RecursiveMode::NonRecursive),
            ]))
            .unwrap();
        while woken.try_recv().is_ok() {}
        let _ = watches.take_heard();

        fs::set_permissions(child.as_path(), Permissions::from_mode(0o000)).unwrap();
        let caller = watches
            .update_tree(
                caller,
                BTreeMap::from([(other.clone(), RecursiveMode::NonRecursive)]),
                &BTreeSet::new(),
            )
            .unwrap();
        fs::set_permissions(child.as_path(), Permissions::from_mode(0o755)).unwrap();

        assert_eq!(
            watches.active().unwrap().get(other.as_path()),
            Some(&RecursiveMode::NonRecursive)
        );
        assert!(!watches.active().unwrap().contains_key(shared.as_path()));
        assert!(!watches.active().unwrap().contains_key(child.as_path()));
        assert!(woken.try_recv().is_ok());
        assert!(watches.take_heard().contains_tree(&survivor));
        assert!(matches!(watches.take_dirs(&survivor), Dirs::All));

        let survivor = watches
            .update_tree(
                survivor,
                BTreeMap::from([(child.clone(), RecursiveMode::NonRecursive)]),
                &BTreeSet::from([child.clone()]),
            )
            .unwrap();
        assert_eq!(
            watches.active().unwrap().get(child.as_path()),
            Some(&RecursiveMode::NonRecursive)
        );
        clear_heard(&watches, &woken);

        write_heard_by_tree(
            "rescanned survivor hears edits after recovery",
            &watches,
            &woken,
            &survivor,
            &child.join("probe"),
        );

        watches.remove_tree(caller).unwrap();
        watches.remove_tree(survivor).unwrap();
        assert!(watches.active().unwrap().is_empty());
    }

    #[test]
    fn needs_rebuild_restores_all_surviving_watches_on_next_sync() {
        let dir = tempfile::tempdir().unwrap();
        let root = AbsPath::canonical(dir.path()).unwrap();
        let first_dir = root.join("first");
        let second_dir = root.join("second");
        let third_dir = root.join("third");
        for path in [&first_dir, &second_dir, &third_dir] {
            fs::create_dir(path.as_path()).unwrap();
        }
        let (wake, woken) = mpsc::sync_channel(1);
        let mut watches = Watches::new(wake);
        let first = watches
            .add_tree(BTreeMap::from([(
                first_dir.clone(),
                RecursiveMode::NonRecursive,
            )]))
            .unwrap();
        let second = watches
            .add_tree(BTreeMap::from([(
                second_dir.clone(),
                RecursiveMode::NonRecursive,
            )]))
            .unwrap();

        watches.engine = WatchEngine::NeedsRebuild;
        let third = watches
            .add_tree(BTreeMap::from([(
                third_dir.clone(),
                RecursiveMode::NonRecursive,
            )]))
            .unwrap();
        assert_eq!(
            watches.active().unwrap().get(first_dir.as_path()),
            Some(&RecursiveMode::NonRecursive)
        );
        assert_eq!(
            watches.active().unwrap().get(second_dir.as_path()),
            Some(&RecursiveMode::NonRecursive)
        );
        assert_eq!(
            watches.active().unwrap().get(third_dir.as_path()),
            Some(&RecursiveMode::NonRecursive)
        );
        clear_heard(&watches, &woken);

        write_heard_by_tree(
            "first survivor hears edit after rebuild",
            &watches,
            &woken,
            &first,
            &first_dir.join("probe"),
        );

        clear_heard(&watches, &woken);
        write_heard_by_tree(
            "second survivor hears edit after rebuild",
            &watches,
            &woken,
            &second,
            &second_dir.join("probe"),
        );

        watches.remove_tree(third).unwrap();
        watches.remove_tree(second).unwrap();
        watches.remove_tree(first).unwrap();
        assert!(watches.active().unwrap().is_empty());
    }

    #[test]
    fn ask_prunes_abandoned_worktree_immediately_when_directory_leaves_repository() {
        let dir = tempfile::tempdir().unwrap();
        let root = AbsPath::canonical(dir.path()).unwrap();
        assert!(git(root.as_path(), &["init", "-q", "-b", "main"]));
        let followed = Dir::parse(root.to_str().unwrap()).unwrap();

        let (wake, _woken) = mpsc::sync_channel(1);
        let mut asked = BTreeMap::new();
        let mut trees = HashMap::new();
        let mut watches = Watches::new(wake);
        let mut troubles = Troubles::default();

        let (placing, listing) = placing_of(followed.as_str());
        let super::Located { placed, .. } = locate(
            &followed,
            Placed::Unsaid,
            placing,
            listing,
            &asked,
            &mut trees,
            &mut watches,
            &mut troubles,
        );
        assert!(matches!(placed, Placed::In(_)));
        assert_eq!(trees.len(), 1);
        assert_eq!(watches.tree_count(), 1);
        assert_eq!(watches.outside_count(), 0);

        fs::remove_dir_all(root.join(".git").as_path()).unwrap();
        let (placing, listing) = placing_of(followed.as_str());
        let super::Located { placed, .. } = locate(
            &followed,
            placed,
            placing,
            listing,
            &asked,
            &mut trees,
            &mut watches,
            &mut troubles,
        );
        assert!(matches!(placed, Placed::Outside(_)));
        assert!(trees.is_empty());
        assert_eq!(watches.tree_count(), 0);
        assert_eq!(watches.outside_count(), 1);

        asked.insert(
            followed.clone(),
            super::Asked {
                placed,
                ..super::Asked::new()
            },
        );
        assert_watches_consistent(&asked, &trees, &watches);

        if let Some(was) = asked.remove(&followed)
            && let Placed::Outside(outside) = was.placed
            && let Some(id) = outside.watching.into_id()
        {
            watches.remove_outside(id).synced.unwrap();
        }
        assert_watches_consistent(&asked, &trees, &watches);
    }

    #[test]
    fn parsed_event_classifies_boundary_events_and_filters_empty_paths() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("sub");
        let file = dir.path().join("file");
        fs::create_dir(&sub).unwrap();
        fs::write(&file, "x").unwrap();

        assert!(matches!(
            ParsedEvent::of(Ok(Event::new(EventKind::Access(AccessKind::Any)))),
            ParsedEvent::Ignore
        ));
        assert!(matches!(
            ParsedEvent::of(Err(notify::Error::generic("boom"))),
            ParsedEvent::RescanAll
        ));
        assert!(matches!(
            ParsedEvent::of(Ok(Event::new(EventKind::Create(CreateKind::Folder)))),
            ParsedEvent::HearAll { dir_changed: true }
        ));
        assert!(matches!(
            ParsedEvent::of(Ok(Event::new(EventKind::Modify(ModifyKind::Name(
                RenameMode::Any
            )))
            .add_path(PathBuf::new()),)),
            ParsedEvent::Ignore
        ));

        let renamed = Event::new(EventKind::Modify(ModifyKind::Name(RenameMode::Any)))
            .add_path(PathBuf::new())
            .add_path(sub.clone())
            .add_path(file.clone());
        let ParsedEvent::Paths {
            rename: true,
            paths,
            ..
        } = ParsedEvent::of(Ok(renamed))
        else {
            panic!("expected parsed rename paths");
        };
        assert_eq!(paths.len(), 2);
        assert_eq!(paths[0].path.as_path(), sub.as_path());
        assert!(paths[0].renamed_dir);
        assert_eq!(paths[1].path.as_path(), file.as_path());
        assert!(!paths[1].renamed_dir);

        let top = AbsPath::from_absolute(PathBuf::from("/repo")).unwrap();
        assert!(FoldersOnly::TooManyDirs.trouble(&top).contains("more than"));
        assert_eq!(
            FoldersOnly::Unlisted("failed".to_owned()).trouble(&top),
            "failed"
        );
    }

    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "tree watch dropped without being removed from Watches")]
    fn dropping_armed_tree_watch_panics_in_debug_builds() {
        let dir = tempfile::tempdir().unwrap();
        let root = AbsPath::canonical(dir.path()).unwrap();
        let (wake, _woken) = mpsc::sync_channel(1);
        let mut watches = Watches::new(wake);
        let leaked = watches
            .add_tree(BTreeMap::from([(root, RecursiveMode::NonRecursive)]))
            .unwrap();
        drop(leaked);
    }

    #[test]
    fn recursive_add_one_cleans_up_partial_watches_and_retries_child_missing() {
        struct FakePathsMut {
            outcomes: std::collections::VecDeque<notify::Result<()>>,
            remove_error: bool,
            removed: Vec<PathBuf>,
            add_calls: usize,
        }

        impl PathsMut for FakePathsMut {
            fn add(&mut self, _path: &Path, _mode: RecursiveMode) -> notify::Result<()> {
                self.add_calls += 1;
                self.outcomes.pop_front().unwrap_or(Ok(()))
            }

            fn remove(&mut self, path: &Path) -> notify::Result<()> {
                self.removed.push(path.to_path_buf());
                if self.remove_error {
                    Err(notify::Error::generic("remove failed"))
                } else {
                    Ok(())
                }
            }

            fn commit(self: Box<Self>) -> notify::Result<()> {
                Ok(())
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let root = AbsPath::canonical(dir.path()).unwrap();
        let refs = root.join("refs");
        let missing_child = refs.join("heads/feat");
        fs::create_dir(refs.as_path()).unwrap();

        let child_missing = || {
            notify::Error::new(ErrorKind::PathNotFound)
                .add_path(missing_child.as_path().to_path_buf())
        };
        let mut edits = FakePathsMut {
            outcomes: std::collections::VecDeque::from([Err(child_missing()), Ok(())]),
            remove_error: false,
            removed: Vec::new(),
            add_calls: 0,
        };
        let mut active = BTreeMap::new();
        assert!(matches!(
            add_one(&mut edits, &mut active, &refs, RecursiveMode::Recursive),
            AddOutcome::Watched
        ));
        assert_eq!(edits.add_calls, 2);
        assert_eq!(edits.removed, vec![refs.as_path().to_path_buf()]);
        assert_eq!(active.get(&refs), Some(&RecursiveMode::Recursive));

        let mut exhausted = FakePathsMut {
            outcomes: (0..RECURSIVE_ADD_RETRIES)
                .map(|_| Err(child_missing()))
                .collect(),
            remove_error: false,
            removed: Vec::new(),
            add_calls: 0,
        };
        let mut active = BTreeMap::new();
        assert!(matches!(
            add_one(&mut exhausted, &mut active, &refs, RecursiveMode::Recursive),
            AddOutcome::Failed {
                needs_reset: false,
                ..
            }
        ));
        assert_eq!(exhausted.add_calls, RECURSIVE_ADD_RETRIES);
        assert_eq!(exhausted.removed.len(), RECURSIVE_ADD_RETRIES);
        assert!(active.is_empty());

        let mut max_watches = FakePathsMut {
            outcomes: std::collections::VecDeque::from([Err(notify::Error::new(
                ErrorKind::MaxFilesWatch,
            ))]),
            remove_error: false,
            removed: Vec::new(),
            add_calls: 0,
        };
        let mut active = BTreeMap::new();
        assert!(matches!(
            add_one(
                &mut max_watches,
                &mut active,
                &refs,
                RecursiveMode::Recursive
            ),
            AddOutcome::Failed {
                needs_reset: false,
                ..
            }
        ));
        assert_eq!(max_watches.removed, vec![refs.as_path().to_path_buf()]);

        let mut cleanup_fails = FakePathsMut {
            outcomes: std::collections::VecDeque::from([Err(notify::Error::new(
                ErrorKind::MaxFilesWatch,
            ))]),
            remove_error: true,
            removed: Vec::new(),
            add_calls: 0,
        };
        assert!(matches!(
            add_one(
                &mut cleanup_fails,
                &mut active,
                &refs,
                RecursiveMode::Recursive
            ),
            AddOutcome::Failed {
                needs_reset: true,
                ..
            }
        ));

        let active_child = refs.join("heads");
        let mut with_descendant = BTreeMap::from([(active_child, RecursiveMode::NonRecursive)]);
        let mut has_descendant_edits = FakePathsMut {
            outcomes: std::collections::VecDeque::from([Err(notify::Error::new(
                ErrorKind::MaxFilesWatch,
            ))]),
            remove_error: false,
            removed: Vec::new(),
            add_calls: 0,
        };
        assert!(matches!(
            add_one(
                &mut has_descendant_edits,
                &mut with_descendant,
                &refs,
                RecursiveMode::Recursive
            ),
            AddOutcome::Failed {
                needs_reset: true,
                ..
            }
        ));
        assert_eq!(has_descendant_edits.removed, [] as [PathBuf; 0]);

        let gone = root.join("gone");
        let mut root_missing = FakePathsMut {
            outcomes: std::collections::VecDeque::from([Err(notify::Error::new(
                ErrorKind::PathNotFound,
            )
            .add_path(gone.as_path().to_path_buf()))]),
            remove_error: false,
            removed: Vec::new(),
            add_calls: 0,
        };
        assert!(matches!(
            add_one(
                &mut root_missing,
                &mut active,
                &gone,
                RecursiveMode::Recursive
            ),
            AddOutcome::Skipped
        ));
    }

    #[test]
    fn non_recursive_child_under_recursive_watch_preserves_parent_recursive_watch() {
        let dir = tempfile::tempdir().unwrap();
        let root = AbsPath::canonical(dir.path()).unwrap();
        let refs = root.join("refs");
        let heads = refs.join("heads");
        fs::create_dir_all(heads.as_path()).unwrap();

        let (wake, woken) = mpsc::sync_channel(1);
        let mut watches = Watches::new(wake);
        let tree = watches
            .add_tree(BTreeMap::from([(refs.clone(), RecursiveMode::Recursive)]))
            .unwrap();
        let ground = Ground {
            real: heads.clone(),
            git: false,
        };
        let outside = watches.add_outside(&ground, false).unwrap();
        assert_eq!(
            watches.active().unwrap().get(refs.as_path()),
            Some(&RecursiveMode::Recursive)
        );
        assert!(!watches.active().unwrap().contains_key(heads.as_path()));
        clear_heard(&watches, &woken);
        let _ = watches.take_dirs(&tree);

        let feat = heads.join("feat");
        make_until_heard_dir(
            "recursive parent hears nested dir while child is watched",
            &watches,
            &woken,
            &tree,
            &feat,
        );
        clear_heard(&watches, &woken);

        write_until_heard_tree(
            "recursive parent watches newly created nested dir",
            &watches,
            &woken,
            &tree,
            &feat.join("branch"),
        );

        watches.remove_outside(outside).synced.unwrap();
        assert_eq!(
            watches.active().unwrap().get(refs.as_path()),
            Some(&RecursiveMode::Recursive)
        );
        clear_heard(&watches, &woken);

        write_heard_by_tree(
            "recursive parent still hears heads after child removed",
            &watches,
            &woken,
            &tree,
            &heads.join("main"),
        );

        let _ = watches.take_dirs(&tree);
        let other = heads.join("other");
        make_until_heard_dir(
            "recursive parent hears new dir after child removed",
            &watches,
            &woken,
            &tree,
            &other,
        );
        clear_heard(&watches, &woken);

        write_until_heard_tree(
            "recursive parent hears write inside new nested dir",
            &watches,
            &woken,
            &tree,
            &other.join("tip"),
        );

        watches.remove_tree(tree).unwrap();
        assert!(watches.active().unwrap().is_empty());

        let first_outside = watches.add_outside(&ground, false).unwrap();
        assert_eq!(
            watches.active().unwrap().get(heads.as_path()),
            Some(&RecursiveMode::NonRecursive)
        );
        let second_tree = watches
            .add_tree(BTreeMap::from([(refs.clone(), RecursiveMode::Recursive)]))
            .unwrap();
        assert_eq!(
            watches.active().unwrap().get(refs.as_path()),
            Some(&RecursiveMode::Recursive)
        );
        assert!(!watches.active().unwrap().contains_key(heads.as_path()));
        watches.remove_outside(first_outside).synced.unwrap();
        clear_heard(&watches, &woken);

        write_heard_by_tree(
            "recursive parent survives pre-existing child removal",
            &watches,
            &woken,
            &second_tree,
            &heads.join("after"),
        );

        watches.remove_tree(second_tree).unwrap();
        assert!(watches.active().unwrap().is_empty());
    }

    #[test]
    fn moving_parent_directory_rescans_nested_tree_and_outside_targets() {
        let dir = tempfile::tempdir().unwrap();
        let root = AbsPath::canonical(dir.path()).unwrap();
        let outer = root.join("outer");
        let sub = outer.join("sub");
        let inner = sub.join("inner");
        let plain = sub.join("plain");
        fs::create_dir_all(inner.as_path()).unwrap();
        fs::create_dir_all(plain.as_path()).unwrap();

        let (wake, woken) = mpsc::sync_channel(1);
        let mut watches = Watches::new(wake.clone());
        let outer_tree = watches
            .add_tree(BTreeMap::from([
                (outer.clone(), RecursiveMode::NonRecursive),
                (sub.clone(), RecursiveMode::NonRecursive),
            ]))
            .unwrap();
        let inner_tree = watches
            .add_tree(BTreeMap::from([(
                inner.clone(),
                RecursiveMode::NonRecursive,
            )]))
            .unwrap();
        let plain_outside = watches
            .add_outside(
                &Ground {
                    real: plain.clone(),
                    git: false,
                },
                false,
            )
            .unwrap();
        let settled = inner.join("settled");
        make_until_heard_dir(
            "the watchers hear every folder made before the move",
            &watches,
            &woken,
            &inner_tree,
            &settled,
        );
        clear_heard(&watches, &woken);
        let _ = watches.take_dirs(&outer_tree);
        let _ = watches.take_dirs(&inner_tree);

        let moved = Event::new(EventKind::Modify(ModifyKind::Name(RenameMode::From)))
            .add_path(sub.as_path().to_path_buf());
        handle_event(Ok(moved), &watches.routing, &wake);
        assert!(woken.try_recv().is_ok());
        let heard = watches.take_heard();
        assert!(heard.contains_tree(&outer_tree));
        assert!(heard.contains_tree(&inner_tree));
        assert!(heard.contains_outside(&plain_outside));
        assert!(watches.went(&plain_outside));
        let Dirs::Under(recorded) = watches.take_dirs(&inner_tree) else {
            panic!("nested tree must record moved ancestor path");
        };
        let expected = BTreeSet::from([NonEmptyPathBuf::new(sub.as_path().to_path_buf()).unwrap()]);
        assert_eq!(recorded.paths(), &expected);

        let moved_out = root.join("moved-out");
        let replacement = root.join("replacement");
        fs::create_dir_all(replacement.join("inner").as_path()).unwrap();
        fs::create_dir_all(replacement.join("plain").as_path()).unwrap();
        clear_heard(&watches, &woken);
        let _ = watches.take_dirs(&outer_tree);
        let _ = watches.take_dirs(&inner_tree);

        fs::rename(sub.as_path(), moved_out.as_path()).unwrap();
        fs::rename(replacement.as_path(), sub.as_path()).unwrap();
        let mut heard_inner = watches.take_heard().contains_tree(&inner_tree);
        let mut recorded_dirs = !matches!(watches.take_dirs(&inner_tree), Dirs::None);
        if !(heard_inner && recorded_dirs) {
            lune_waits::eventually_told(
                "swapping parent folder notifies nested watchers",
                || {
                    fs::rename(sub.as_path(), replacement.as_path()).unwrap();
                    fs::rename(moved_out.as_path(), sub.as_path()).unwrap();
                    fs::rename(sub.as_path(), moved_out.as_path()).unwrap();
                    fs::rename(replacement.as_path(), sub.as_path()).unwrap();
                },
                || {
                    heard_inner |= watches.take_heard().contains_tree(&inner_tree);
                    recorded_dirs |= !matches!(watches.take_dirs(&inner_tree), Dirs::None);
                    (heard_inner && recorded_dirs).then_some(())
                },
            );
        }

        let inner_tree = watches
            .update_tree(
                inner_tree,
                BTreeMap::from([(inner.clone(), RecursiveMode::NonRecursive)]),
                &BTreeSet::from([inner.clone()]),
            )
            .unwrap();
        clear_heard(&watches, &woken);

        write_heard_by_tree(
            "refreshed nested tree hears edits on new inode",
            &watches,
            &woken,
            &inner_tree,
            &inner.join("probe"),
        );

        watches.remove_outside(plain_outside).synced.unwrap();
        watches.remove_tree(inner_tree).unwrap();
        watches.remove_tree(outer_tree).unwrap();
        assert!(watches.active().unwrap().is_empty());
    }

    #[test]
    fn reconcile_with_canonical_aliases_handles_case_mismatched_tracked_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let root = AbsPath::canonical(dir.path()).unwrap();
        let actual_src = root.join("Src");
        let logical_src = root.join("src");
        fs::create_dir(actual_src.as_path()).unwrap();
        assert!(git(root.as_path(), &["init", "-q", "-b", "main"]));
        fs::write(actual_src.join("lib.rs").as_path(), "start\n").unwrap();
        assert!(git(root.as_path(), &["add", "Src/lib.rs"]));
        assert!(git(root.as_path(), &["commit", "-q", "-m", "start"]));

        let placed = place(root.to_str().unwrap()).unwrap_in();
        let tracked_dirs =
            TrackedDirs::from_paths(BTreeSet::from([root.clone(), logical_src.clone()]));
        let resolve = |path: &AbsPath| {
            let mapped = if *path == logical_src {
                actual_src.clone()
            } else {
                path.clone()
            };
            super::is_real_dir(mapped.as_path()).then_some(mapped)
        };

        let (paths, aliases) = watched_with(&placed, Some(&tracked_dirs), resolve);
        assert!(paths.contains_key(&actual_src));
        assert!(!paths.contains_key(&logical_src));
        assert_eq!(aliases.get(&logical_src), Some(&actual_src));

        fs::remove_dir_all(actual_src.as_path()).unwrap();
        let affected =
            DirEvents::single(NonEmptyPathBuf::new(actual_src.as_path().to_path_buf()).unwrap());
        let after_delete = reconcile_with(
            &placed,
            Some(&tracked_dirs),
            &paths,
            &aliases,
            Some(&tracked_dirs),
            Dirs::Under(affected),
            resolve,
            true,
        )
        .unwrap();
        assert!(!after_delete.paths.contains_key(&actual_src));
        assert!(after_delete.aliases.is_empty());

        fs::create_dir(actual_src.as_path()).unwrap();
        let affected =
            DirEvents::single(NonEmptyPathBuf::new(actual_src.as_path().to_path_buf()).unwrap());
        let after_recreate = reconcile_with(
            &placed,
            Some(&tracked_dirs),
            &after_delete.paths,
            &after_delete.aliases,
            Some(&tracked_dirs),
            Dirs::Under(affected),
            resolve,
            true,
        )
        .unwrap();
        assert!(after_recreate.paths.contains_key(&actual_src));
        assert_eq!(after_recreate.aliases.get(&logical_src), Some(&actual_src));

        fs::remove_dir_all(actual_src.as_path()).unwrap();
        let root_only = TrackedDirs::from_paths(BTreeSet::from([root.clone()]));
        let after_drop = reconcile_with(
            &placed,
            Some(&tracked_dirs),
            &after_recreate.paths,
            &after_recreate.aliases,
            Some(&root_only),
            Dirs::None,
            resolve,
            true,
        )
        .unwrap();
        assert!(!after_drop.paths.contains_key(&actual_src));
        assert!(after_drop.aliases.is_empty());
    }

    #[test]
    fn watched_skips_symlinked_dot_git_and_reconcile_prunes_stale_recursive_first() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let root = AbsPath::canonical(dir.path()).unwrap();
        let repo = root.join("repo");
        let external_git = root.join("external.git");
        let old_refs = root.join("old-refs");
        let kept_dir = repo.join("kept");
        let dropped_dir = repo.join("dropped");
        let added_dir = repo.join("added");
        for path in [&repo, &old_refs, &kept_dir, &dropped_dir, &added_dir] {
            fs::create_dir_all(path.as_path()).unwrap();
        }
        assert!(git(repo.as_path(), &["init", "-q", "-b", "main"]));
        fs::rename(repo.join(".git").as_path(), external_git.as_path()).unwrap();
        symlink(external_git.as_path(), repo.join(".git").as_path()).unwrap();
        fs::remove_dir_all(external_git.join("refs").as_path()).unwrap();
        symlink(old_refs.as_path(), external_git.join("refs").as_path()).unwrap();

        let placed = place(repo.to_str().unwrap()).unwrap_in();
        let old_tracked = TrackedDirs::from_paths(BTreeSet::from([
            repo.clone(),
            kept_dir.clone(),
            dropped_dir.clone(),
        ]));
        let (old_paths, old_aliases) = watched(&placed, Some(&old_tracked));
        assert!(old_paths.contains_key(&external_git));
        assert!(!old_paths.contains_key(repo.join(".git").as_path()));
        assert_eq!(old_paths.get(&old_refs), Some(&RecursiveMode::Recursive));

        fs::remove_file(external_git.join("refs").as_path()).unwrap();
        symlink(dropped_dir.as_path(), external_git.join("refs").as_path()).unwrap();
        let new_tracked = TrackedDirs::from_paths(BTreeSet::from([
            repo.clone(),
            kept_dir.clone(),
            added_dir.clone(),
        ]));
        let updated = reconcile(
            &placed,
            Some(&old_tracked),
            &old_paths,
            &old_aliases,
            Some(&new_tracked),
            Dirs::None,
        )
        .unwrap();
        assert!(!updated.paths.contains_key(&old_refs));
        assert_eq!(
            updated.paths.get(&dropped_dir),
            Some(&RecursiveMode::Recursive)
        );
        assert_eq!(
            updated.paths.get(&added_dir),
            Some(&RecursiveMode::NonRecursive)
        );
        assert_eq!(
            updated.paths.get(&kept_dir),
            Some(&RecursiveMode::NonRecursive)
        );
    }

    #[test]
    fn flow_git_helpers_check_cleanliness_ancestry_and_safe_pushes() {
        let scratch_dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(scratch_dir.path()).unwrap();
        let bare = root.join("origin.git");
        let work = root.join("work");
        fs::create_dir(&bare).unwrap();
        scratch(&bare, &["init", "--bare", "-q", "-b", "main"]).unwrap();
        scratch(
            &root,
            &[
                "clone",
                "-q",
                bare.to_str().unwrap(),
                work.to_str().unwrap(),
            ],
        )
        .unwrap();
        let work_dir = &Dir::parse(work.to_str().unwrap()).unwrap();

        fs::write(work.join("README"), "v1\n").unwrap();
        assert!(!is_clean(work_dir).unwrap());
        scratch(&work, &["add", "README"]).unwrap();
        scratch(&work, &["commit", "-q", "-m", "initial"]).unwrap();
        scratch(&work, &["push", "-q", "-u", "origin", "main"]).unwrap();
        assert!(is_clean(work_dir).unwrap());
        assert!(!rebase_in_progress(work_dir).unwrap());
        let base_oid = head_oid(work_dir).unwrap();

        scratch(&work, &["switch", "-q", "-c", "feat"]).unwrap();
        fs::write(work.join("feat.txt"), "hello\n").unwrap();
        scratch(&work, &["add", "feat.txt"]).unwrap();
        scratch(&work, &["commit", "-q", "-m", "feat"]).unwrap();
        let feat_oid = head_oid(work_dir).unwrap();
        assert!(is_ancestor(work_dir, base_oid.as_str(), feat_oid.as_str()).unwrap());
        assert!(!is_ancestor(work_dir, feat_oid.as_str(), base_oid.as_str()).unwrap());

        let pushed = push_if_ahead(work_dir).unwrap();
        assert_eq!(pushed, feat_oid);
        assert_eq!(
            upstream_oid(work_dir, "feat").unwrap().as_ref(),
            Some(&feat_oid),
            "a first push tracks the branch it made"
        );
        let pushed_again = push_if_ahead(work_dir).unwrap();
        assert_eq!(pushed_again, feat_oid);

        fs::write(work.join("feat.txt"), "amended\n").unwrap();
        scratch(&work, &["add", "feat.txt"]).unwrap();
        scratch(&work, &["commit", "-q", "--amend", "-m", "feat amended"]).unwrap();
        let amended_oid = head_oid(work_dir).unwrap();
        assert_ne!(amended_oid, feat_oid);
        assert!(push_force_with_lease(work_dir, &feat_oid).is_err());
        push_force_with_lease(work_dir, &amended_oid).unwrap();
        let remote_feat = String::from_utf8(
            scratch(
                &root,
                &[
                    "--git-dir",
                    bare.to_str().unwrap(),
                    "rev-parse",
                    "refs/heads/feat",
                ],
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(remote_feat.trim(), amended_oid.as_str());
    }

    #[test]
    fn a_push_reports_the_commit_it_pushed_when_the_branch_moves_during_it() {
        let scratch_dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(scratch_dir.path()).unwrap();
        let bare = root.join("origin.git");
        let work = root.join("work");
        fs::create_dir(&bare).unwrap();
        scratch(&bare, &["init", "--bare", "-q", "-b", "main"]).unwrap();
        let (bare_str, work_str) = (bare.to_str().unwrap(), work.to_str().unwrap());
        let work_dir = &Dir::parse(work_str).unwrap();
        scratch(&root, &["clone", "-q", bare_str, work_str]).unwrap();
        scratch(&work, &["commit", "-q", "--allow-empty", "-m", "initial"]).unwrap();
        scratch(&work, &["switch", "-q", "-c", "feat"]).unwrap();
        let pushed_head = head_oid(work_dir).unwrap();
        let hook = work.join(".git").join("hooks").join("pre-push");
        let staged = std::process::Command::new("sh")
            .args(["-c", "printf '#!/bin/sh\\ngit -c user.name=t -c user.email=t@t -c commit.gpgsign=false commit -q --allow-empty -m raced\\n' > \"$1\" && chmod +x \"$1\"", "sh"])
            .arg(&hook)
            .status()
            .unwrap();
        assert!(staged.success());

        let pushed = push_if_ahead(work_dir).unwrap();
        assert_eq!(pushed, pushed_head);
        assert_ne!(
            head_oid(work_dir).unwrap(),
            pushed_head,
            "the hook moved HEAD"
        );
        let remote = scratch(
            &root,
            &["--git-dir", bare_str, "rev-parse", "refs/heads/feat"],
        );
        let remote = String::from_utf8(remote.unwrap()).unwrap();
        assert_eq!(remote.trim(), pushed_head.as_str());
    }

    #[test]
    fn push_if_ahead_leases_a_diverged_branch_and_uses_plain_push_when_only_ahead() {
        let scratch_dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(scratch_dir.path()).unwrap();
        let bare = root.join("origin.git");
        let work = root.join("work");
        let other = root.join("other");
        fs::create_dir(&bare).unwrap();
        scratch(&bare, &["init", "--bare", "-q", "-b", "main"]).unwrap();
        let bare_str = bare.to_str().unwrap();
        scratch(&root, &["clone", "-q", bare_str, work.to_str().unwrap()]).unwrap();
        let work_dir = &Dir::parse(work.to_str().unwrap()).unwrap();

        fs::write(work.join("README"), "v1\n").unwrap();
        scratch(&work, &["add", "README"]).unwrap();
        scratch(&work, &["commit", "-q", "-m", "initial"]).unwrap();
        scratch(&work, &["push", "-q", "-u", "origin", "main"]).unwrap();
        let base_oid = head_oid(work_dir).unwrap();

        scratch(&root, &["clone", "-q", bare_str, other.to_str().unwrap()]).unwrap();

        scratch(&work, &["switch", "-q", "-c", "feat"]).unwrap();
        fs::write(work.join("feat.txt"), "one\n").unwrap();
        scratch(&work, &["add", "feat.txt"]).unwrap();
        scratch(&work, &["commit", "-q", "-m", "feat one"]).unwrap();
        let first_oid = push_if_ahead(work_dir).unwrap();
        assert_eq!(
            upstream_oid(work_dir, "feat").unwrap(),
            Some(first_oid.clone())
        );

        let remote_feat = || {
            let out = scratch(
                &root,
                &["--git-dir", bare_str, "rev-parse", "refs/heads/feat"],
            )
            .unwrap();
            String::from_utf8(out).unwrap().trim().to_owned()
        };

        scratch(
            &root,
            &[
                "--git-dir",
                bare_str,
                "update-ref",
                "refs/heads/feat",
                base_oid.as_str(),
            ],
        )
        .unwrap();
        fs::write(work.join("feat.txt"), "two\n").unwrap();
        scratch(&work, &["add", "feat.txt"]).unwrap();
        scratch(&work, &["commit", "-q", "-m", "feat two"]).unwrap();
        let second_oid = head_oid(work_dir).unwrap();
        assert_eq!(
            push_if_ahead(work_dir).unwrap(),
            second_oid,
            "ahead-only uses a plain push, so a behind remote ref still fast-forwards"
        );
        assert_eq!(remote_feat(), second_oid.as_str());

        scratch(&other, &["fetch", "-q", "origin", "feat"]).unwrap();
        scratch(&other, &["switch", "-q", "-c", "feat", "FETCH_HEAD"]).unwrap();
        fs::write(other.join("other.txt"), "peer\n").unwrap();
        scratch(&other, &["add", "other.txt"]).unwrap();
        scratch(&other, &["commit", "-q", "-m", "peer commit"]).unwrap();
        scratch(&other, &["push", "-q", "origin", "feat"]).unwrap();
        let peer_oid = remote_feat();
        scratch(&work, &["fetch", "-q", "origin", "feat"]).unwrap();
        assert_eq!(
            push_if_ahead(work_dir).unwrap(),
            second_oid,
            "strictly behind upstream does not push"
        );
        assert_eq!(remote_feat(), peer_oid);

        scratch(&work, &["merge", "-q", "--ff-only", "origin/feat"]).unwrap();
        scratch(&other, &["switch", "-q", "main"]).unwrap();
        fs::write(other.join("README"), "v2\n").unwrap();
        scratch(&other, &["add", "README"]).unwrap();
        scratch(&other, &["commit", "-q", "-m", "main v2"]).unwrap();
        scratch(&other, &["push", "-q", "origin", "main"]).unwrap();

        scratch(&work, &["fetch", "-q", "origin", "main"]).unwrap();
        scratch(&work, &["rebase", "-q", "origin/main"]).unwrap();
        let rebased_oid = head_oid(work_dir).unwrap();
        assert_ne!(rebased_oid.as_str(), peer_oid);
        assert_eq!(push_if_ahead(work_dir).unwrap(), rebased_oid);
        assert_eq!(remote_feat(), rebased_oid.as_str());
        assert_eq!(
            upstream_oid(work_dir, "feat").unwrap(),
            Some(rebased_oid.clone())
        );

        scratch(&other, &["fetch", "-q", "origin", "feat"]).unwrap();
        scratch(&other, &["switch", "-q", "feat"]).unwrap();
        scratch(&other, &["reset", "-q", "--hard", "FETCH_HEAD"]).unwrap();
        fs::write(other.join("other.txt"), "peer two\n").unwrap();
        scratch(&other, &["add", "other.txt"]).unwrap();
        scratch(&other, &["commit", "-q", "-m", "peer two"]).unwrap();
        scratch(&other, &["push", "-q", "origin", "feat"]).unwrap();
        let remote_moved = remote_feat();
        assert_ne!(remote_moved, rebased_oid.as_str());

        fs::write(work.join("feat.txt"), "amended\n").unwrap();
        scratch(&work, &["add", "feat.txt"]).unwrap();
        scratch(&work, &["commit", "-q", "--amend", "-m", "amended"]).unwrap();
        let refused = push_if_ahead(work_dir).unwrap_err();
        assert!(refused.contains("--force-with-lease"), "{refused}");
        assert!(refused.contains("stale info"), "{refused}");
        assert_eq!(remote_feat(), remote_moved);
    }

    #[test]
    fn push_failure_and_push_answer_pick_rejection_lines_and_fallbacks() {
        use std::os::unix::process::ExitStatusExt as _;
        use std::process::ExitStatus;

        use crate::program::Ran;

        let ok = ExitStatus::from_raw(0);
        let failed = ExitStatus::from_raw(1 << 8);
        assert!(ok.success());
        assert_eq!(failed.code(), Some(1));

        assert_eq!(
            push_answer(Ran::Ended {
                status: ok,
                stdout: Vec::new(),
                stderr: b"To origin\n".to_vec(),
            }),
            Ok(())
        );
        assert_eq!(
            push_answer(Ran::Stuck),
            Err("it did not answer in time".to_owned())
        );

        let rejected = b"To /tmp/origin.git\n ! [rejected]        feat -> feat (stale info)\nerror: failed to push some refs\n";
        assert_eq!(
            push_failure(rejected, failed),
            "! [rejected]        feat -> feat (stale info)"
        );
        assert_eq!(
            push_answer(Ran::Ended {
                status: failed,
                stdout: Vec::new(),
                stderr: rejected.to_vec(),
            }),
            Err("! [rejected]        feat -> feat (stale info)".to_owned())
        );

        let fatal = b"remote: hook notice\nfatal: Could not read from remote repository.\n";
        assert_eq!(
            push_failure(fatal, failed),
            "fatal: Could not read from remote repository."
        );

        let error_line = b"To /tmp/origin.git\nerror: failed to push some refs to 'origin'\n";
        assert_eq!(
            push_failure(error_line, failed),
            "error: failed to push some refs to 'origin'"
        );

        let plain = b"\n   remote: permission denied\n  second line\n";
        assert_eq!(push_failure(plain, failed), "remote: permission denied");

        assert_eq!(push_failure(b"   \n\t\n", failed), failed.to_string());
        assert_eq!(push_failure(b"", failed), failed.to_string());
    }

    #[test]
    fn push_if_ahead_uses_push_target_tracking_ref_when_upstream_tracks_base_or_other_remote() {
        let scratch_dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(scratch_dir.path()).unwrap();
        let origin = root.join("origin.git");
        let fork = root.join("fork.git");
        let work = root.join("work");
        let other = root.join("other");
        fs::create_dir(&origin).unwrap();
        fs::create_dir(&fork).unwrap();
        scratch(&origin, &["init", "--bare", "-q", "-b", "main"]).unwrap();
        scratch(&fork, &["init", "--bare", "-q", "-b", "main"]).unwrap();
        let origin_str = origin.to_str().unwrap();
        let fork_str = fork.to_str().unwrap();
        scratch(&root, &["clone", "-q", origin_str, work.to_str().unwrap()]).unwrap();
        let work_dir = &Dir::parse(work.to_str().unwrap()).unwrap();

        fs::write(work.join("README"), "v1\n").unwrap();
        scratch(&work, &["add", "README"]).unwrap();
        scratch(&work, &["commit", "-q", "-m", "initial"]).unwrap();
        scratch(&work, &["push", "-q", "-u", "origin", "main"]).unwrap();
        scratch(&root, &["clone", "-q", origin_str, other.to_str().unwrap()]).unwrap();

        scratch(
            &work,
            &["switch", "-q", "-c", "feat", "--track", "origin/main"],
        )
        .unwrap();
        fs::write(work.join("feat.txt"), "one\n").unwrap();
        scratch(&work, &["add", "feat.txt"]).unwrap();
        scratch(&work, &["commit", "-q", "-m", "feat one"]).unwrap();
        let feat_one = head_oid(work_dir).unwrap();

        fs::write(other.join("README"), "v2\n").unwrap();
        scratch(&other, &["add", "README"]).unwrap();
        scratch(&other, &["commit", "-q", "-m", "main v2"]).unwrap();
        scratch(&other, &["push", "-q", "origin", "main"]).unwrap();
        scratch(&work, &["fetch", "-q", "origin", "main"]).unwrap();

        assert_eq!(push_if_ahead(work_dir).unwrap(), feat_one);
        let remote_ref = |bare: &str, name: &str| {
            let out = scratch(&root, &["--git-dir", bare, "rev-parse", name]).unwrap();
            String::from_utf8(out).unwrap().trim().to_owned()
        };
        assert_eq!(remote_ref(origin_str, "refs/heads/feat"), feat_one.as_str());

        scratch(&work, &["rebase", "-q", "origin/main"]).unwrap();
        let feat_rebased = head_oid(work_dir).unwrap();
        assert_ne!(feat_rebased, feat_one);
        assert_eq!(push_if_ahead(work_dir).unwrap(), feat_rebased);
        assert_eq!(
            remote_ref(origin_str, "refs/heads/feat"),
            feat_rebased.as_str()
        );

        scratch(&work, &["remote", "add", "fork", fork_str]).unwrap();
        scratch(&work, &["switch", "-q", "-c", "tri", "origin/main"]).unwrap();
        fs::write(work.join("tri.txt"), "one\n").unwrap();
        scratch(&work, &["add", "tri.txt"]).unwrap();
        scratch(&work, &["commit", "-q", "-m", "tri one"]).unwrap();
        let tri_one = head_oid(work_dir).unwrap();
        scratch(&work, &["push", "-q", "-u", "origin", "tri"]).unwrap();
        scratch(&work, &["config", "branch.tri.pushRemote", "fork"]).unwrap();

        fs::write(work.join("tri.txt"), "amended\n").unwrap();
        scratch(&work, &["add", "tri.txt"]).unwrap();
        scratch(&work, &["commit", "-q", "--amend", "-m", "tri amended"]).unwrap();
        let tri_amended = head_oid(work_dir).unwrap();
        assert_ne!(tri_amended, tri_one);
        assert_eq!(push_if_ahead(work_dir).unwrap(), tri_amended);
        assert_eq!(remote_ref(fork_str, "refs/heads/tri"), tri_amended.as_str());
        assert_eq!(remote_ref(origin_str, "refs/heads/tri"), tri_one.as_str());

        fs::write(work.join("tri.txt"), "amended two\n").unwrap();
        scratch(&work, &["add", "tri.txt"]).unwrap();
        scratch(&work, &["commit", "-q", "--amend", "-m", "tri amended two"]).unwrap();
        let tri_two = head_oid(work_dir).unwrap();
        assert_eq!(push_if_ahead(work_dir).unwrap(), tri_two);
        assert_eq!(remote_ref(fork_str, "refs/heads/tri"), tri_two.as_str());
    }

    #[test]
    fn leased_push_refuses_background_fetched_peer_commit_unseen_by_local_branch() {
        let scratch_dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(scratch_dir.path()).unwrap();
        let bare = root.join("origin.git");
        let work = root.join("work");
        let other = root.join("other");
        fs::create_dir(&bare).unwrap();
        scratch(&bare, &["init", "--bare", "-q", "-b", "main"]).unwrap();
        let bare_str = bare.to_str().unwrap();
        scratch(&root, &["clone", "-q", bare_str, work.to_str().unwrap()]).unwrap();
        let work_dir = &Dir::parse(work.to_str().unwrap()).unwrap();

        fs::write(work.join("README"), "v1\n").unwrap();
        scratch(&work, &["add", "README"]).unwrap();
        scratch(&work, &["commit", "-q", "-m", "initial"]).unwrap();
        scratch(&work, &["push", "-q", "-u", "origin", "main"]).unwrap();
        scratch(&root, &["clone", "-q", bare_str, other.to_str().unwrap()]).unwrap();

        scratch(&work, &["switch", "-q", "-c", "feat"]).unwrap();
        fs::write(work.join("feat.txt"), "one\n").unwrap();
        scratch(&work, &["add", "feat.txt"]).unwrap();
        scratch(&work, &["commit", "-q", "-m", "feat one"]).unwrap();
        push_if_ahead(work_dir).unwrap();

        scratch(&other, &["fetch", "-q", "origin", "feat"]).unwrap();
        scratch(&other, &["switch", "-q", "-c", "feat", "FETCH_HEAD"]).unwrap();
        fs::write(other.join("peer.txt"), "peer\n").unwrap();
        scratch(&other, &["add", "peer.txt"]).unwrap();
        scratch(&other, &["commit", "-q", "-m", "peer commit"]).unwrap();
        scratch(&other, &["push", "-q", "origin", "feat"]).unwrap();
        let remote_feat = || {
            let out = scratch(
                &root,
                &["--git-dir", bare_str, "rev-parse", "refs/heads/feat"],
            )
            .unwrap();
            String::from_utf8(out).unwrap().trim().to_owned()
        };
        let peer_oid = remote_feat();
        scratch(&work, &["fetch", "-q", "origin", "feat"]).unwrap();

        fs::write(work.join("feat.txt"), "amended locally\n").unwrap();
        scratch(&work, &["add", "feat.txt"]).unwrap();
        scratch(&work, &["commit", "-q", "--amend", "-m", "amended"]).unwrap();
        let amended = head_oid(work_dir).unwrap();

        let err = push_if_ahead(work_dir).unwrap_err();
        assert!(err.contains("never integrated"), "{err}");
        assert_eq!(remote_feat(), peer_oid);

        let lease_err = push_force_with_lease(work_dir, &amended).unwrap_err();
        assert!(lease_err.contains("never integrated"), "{lease_err}");
        assert_eq!(remote_feat(), peer_oid);

        scratch(&work, &["reset", "-q", "--hard", "origin/feat"]).unwrap();
        fs::write(work.join("peer.txt"), "peer + local\n").unwrap();
        scratch(&work, &["add", "peer.txt"]).unwrap();
        scratch(&work, &["commit", "-q", "--amend", "-m", "integrated"]).unwrap();
        let integrated = head_oid(work_dir).unwrap();
        assert_eq!(push_if_ahead(work_dir).unwrap(), integrated);
        assert_eq!(remote_feat(), integrated.as_str());
    }

    #[test]
    fn push_if_ahead_skips_local_dot_remote_and_rejects_dot_push_remote_or_no_remotes() {
        let scratch_dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(scratch_dir.path()).unwrap();
        let bare = root.join("origin.git");
        let work = root.join("work");
        let lone = root.join("lone");
        fs::create_dir(&bare).unwrap();
        fs::create_dir(&lone).unwrap();
        scratch(&bare, &["init", "--bare", "-q", "-b", "main"]).unwrap();
        let bare_str = bare.to_str().unwrap();
        scratch(&root, &["clone", "-q", bare_str, work.to_str().unwrap()]).unwrap();
        let work_dir = &Dir::parse(work.to_str().unwrap()).unwrap();

        fs::write(work.join("README"), "v1\n").unwrap();
        scratch(&work, &["add", "README"]).unwrap();
        scratch(&work, &["commit", "-q", "-m", "initial"]).unwrap();
        scratch(&work, &["push", "-q", "-u", "origin", "main"]).unwrap();

        scratch(&work, &["switch", "-q", "-c", "feat", "--track", "main"]).unwrap();
        fs::write(work.join("feat.txt"), "one\n").unwrap();
        scratch(&work, &["add", "feat.txt"]).unwrap();
        scratch(&work, &["commit", "-q", "-m", "feat one"]).unwrap();
        let feat_oid = head_oid(work_dir).unwrap();

        assert_eq!(push_if_ahead(work_dir).unwrap(), feat_oid);
        let remote_feat = String::from_utf8(
            scratch(
                &root,
                &["--git-dir", bare_str, "rev-parse", "refs/heads/feat"],
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(remote_feat.trim(), feat_oid.as_str());

        scratch(&work, &["config", "branch.feat.pushRemote", "."]).unwrap();
        let dot_err = push_if_ahead(work_dir).unwrap_err();
        assert!(dot_err.contains("no remote name"), "{dot_err}");

        scratch(&lone, &["init", "-q", "-b", "main"]).unwrap();
        fs::write(lone.join("a"), "1\n").unwrap();
        scratch(&lone, &["add", "a"]).unwrap();
        scratch(&lone, &["commit", "-q", "-m", "init"]).unwrap();
        scratch(&lone, &["switch", "-q", "-c", "feat"]).unwrap();
        let lone_dir = &Dir::parse(lone.to_str().unwrap()).unwrap();
        let no_remote = push_if_ahead(lone_dir).unwrap_err();
        assert!(no_remote.contains("no git remote"), "{no_remote}");
    }

    #[test]
    fn push_respects_custom_fetch_refspec_and_single_branch_clones() {
        let scratch_dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(scratch_dir.path()).unwrap();
        let bare = root.join("origin.git");
        let custom = root.join("custom");
        let single = root.join("single");
        fs::create_dir(&bare).unwrap();
        scratch(&bare, &["init", "--bare", "-q", "-b", "main"]).unwrap();
        let bare_str = bare.to_str().unwrap();
        scratch(&root, &["clone", "-q", bare_str, custom.to_str().unwrap()]).unwrap();
        let custom_dir = &Dir::parse(custom.to_str().unwrap()).unwrap();

        fs::write(custom.join("README"), "v1\n").unwrap();
        scratch(&custom, &["add", "README"]).unwrap();
        scratch(&custom, &["commit", "-q", "-m", "initial"]).unwrap();
        scratch(&custom, &["push", "-q", "-u", "origin", "main"]).unwrap();

        scratch(
            &custom,
            &[
                "config",
                "remote.origin.fetch",
                "+refs/heads/*:refs/remotes/custom/*",
            ],
        )
        .unwrap();
        scratch(&custom, &["switch", "-q", "-c", "feat"]).unwrap();
        fs::write(custom.join("feat.txt"), "v1\n").unwrap();
        scratch(&custom, &["add", "feat.txt"]).unwrap();
        scratch(&custom, &["commit", "-q", "-m", "v1"]).unwrap();
        let v1 = push_if_ahead(custom_dir).unwrap();
        assert_eq!(upstream_oid(custom_dir, "feat").unwrap(), Some(v1));

        fs::write(custom.join("feat.txt"), "v2\n").unwrap();
        scratch(&custom, &["add", "feat.txt"]).unwrap();
        scratch(&custom, &["commit", "-q", "--amend", "-m", "v2"]).unwrap();
        let v2 = head_oid(custom_dir).unwrap();
        assert_eq!(push_if_ahead(custom_dir).unwrap(), v2);
        let remote_feat = String::from_utf8(
            scratch(
                &root,
                &["--git-dir", bare_str, "rev-parse", "refs/heads/feat"],
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(remote_feat.trim(), v2.as_str());

        scratch(
            &root,
            &[
                "clone",
                "-q",
                "--single-branch",
                "-b",
                "main",
                bare_str,
                single.to_str().unwrap(),
            ],
        )
        .unwrap();
        let single_dir = &Dir::parse(single.to_str().unwrap()).unwrap();
        scratch(&single, &["switch", "-q", "-c", "solo"]).unwrap();
        scratch(&single, &["config", "branch.solo.remote", "origin"]).unwrap();
        scratch(
            &single,
            &["config", "branch.solo.merge", "refs/heads/custom-merge"],
        )
        .unwrap();
        fs::write(single.join("solo.txt"), "one\n").unwrap();
        scratch(&single, &["add", "solo.txt"]).unwrap();
        scratch(&single, &["commit", "-q", "-m", "solo one"]).unwrap();
        let solo_one = head_oid(single_dir).unwrap();
        assert_eq!(push_if_ahead(single_dir).unwrap(), solo_one);
        let merge_after =
            String::from_utf8(scratch(&single, &["config", "--get", "branch.solo.merge"]).unwrap())
                .unwrap();
        assert_eq!(
            merge_after.trim(),
            "refs/heads/custom-merge",
            "existing upstream config must not be overwritten in a single-branch clone"
        );
        let lease_err = push_force_with_lease(single_dir, &solo_one).unwrap_err();
        assert!(lease_err.contains("no fetch refspec"), "{lease_err}");
    }

    #[test]
    fn push_branch_rejects_moved_head_and_validates_names_and_fetch_refspecs() {
        let scratch_dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(scratch_dir.path()).unwrap();
        let bare = root.join("origin.git");
        let work = root.join("work");
        fs::create_dir(&bare).unwrap();
        scratch(&bare, &["init", "--bare", "-q", "-b", "main"]).unwrap();
        let bare_str = bare.to_str().unwrap();
        scratch(&root, &["clone", "-q", bare_str, work.to_str().unwrap()]).unwrap();
        let work_dir = &Dir::parse(work.to_str().unwrap()).unwrap();

        fs::write(work.join("README"), "v1\n").unwrap();
        scratch(&work, &["add", "README"]).unwrap();
        scratch(&work, &["commit", "-q", "-m", "initial"]).unwrap();
        scratch(&work, &["push", "-q", "-u", "origin", "main"]).unwrap();
        scratch(&work, &["switch", "-q", "-c", "feat"]).unwrap();
        fs::write(work.join("feat.txt"), "one\n").unwrap();
        scratch(&work, &["add", "feat.txt"]).unwrap();
        scratch(&work, &["commit", "-q", "-m", "feat one"]).unwrap();
        let feat_oid = head_oid(work_dir).unwrap();
        let feat_branch = ShortBranch::parse("feat").unwrap();

        scratch(&work, &["switch", "-q", "main"]).unwrap();
        let err = push_branch_if_ahead(work_dir, &feat_branch)
            .unwrap_err()
            .to_string();
        assert!(err.contains("HEAD moved from feat to main"), "{err}");
        let lease_err = push_branch_force_with_lease(work_dir, &feat_branch, &feat_oid)
            .unwrap_err()
            .to_string();
        assert!(
            lease_err.contains("HEAD moved from feat to main"),
            "{lease_err}"
        );

        assert!(ShortBranch::parse("").is_err());
        assert!(ShortBranch::parse("bad:branch").is_err());
        assert!(ShortBranch::parse("bad branch").is_err());
        assert!(RemoteName::parse("").is_err());
        assert!(RemoteName::parse(".").is_err());
        assert!(RemoteName::parse("bad\nremote").is_err());

        assert_eq!(
            map_fetch_refspec(["+refs/heads/*:refs/remotes/origin/*"], "refs/heads/feat"),
            Some("refs/remotes/origin/feat".to_owned())
        );
        assert_eq!(
            map_fetch_refspec(["+refs/heads/*:refs/remotes/custom/*"], "refs/heads/a/b"),
            Some("refs/remotes/custom/a/b".to_owned())
        );
        assert_eq!(
            map_fetch_refspec(
                ["+refs/heads/main:refs/remotes/origin/main"],
                "refs/heads/feat"
            ),
            None
        );
        assert_eq!(
            map_fetch_refspec(
                ["+refs/heads/*:refs/remotes/origin/*", "^refs/heads/priv/*"],
                "refs/heads/priv/secret"
            ),
            None
        );
    }

    #[test]
    fn leased_push_handles_bare_worktree_rebase_and_expired_reflog() {
        let scratch_dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(scratch_dir.path()).unwrap();
        let origin = root.join("origin.git");
        let seed = root.join("seed");
        let other = root.join("other");
        let hub = root.join("hub");
        let bare = hub.join(".bare");
        let wt_feat = hub.join("feat");
        fs::create_dir(&origin).unwrap();
        scratch(&origin, &["init", "--bare", "-q", "-b", "main"]).unwrap();
        let origin_str = origin.to_str().unwrap();
        scratch(&root, &["clone", "-q", origin_str, seed.to_str().unwrap()]).unwrap();

        fs::write(seed.join("README"), "v1\n").unwrap();
        scratch(&seed, &["add", "README"]).unwrap();
        scratch(&seed, &["commit", "-q", "-m", "initial"]).unwrap();
        scratch(&seed, &["push", "-q", "-u", "origin", "main"]).unwrap();
        scratch(&seed, &["switch", "-q", "-c", "feat"]).unwrap();
        fs::write(seed.join("feat.txt"), "one\n").unwrap();
        scratch(&seed, &["add", "feat.txt"]).unwrap();
        scratch(&seed, &["commit", "-q", "-m", "feat one"]).unwrap();
        scratch(&seed, &["push", "-q", "-u", "origin", "feat"]).unwrap();

        scratch(&seed, &["switch", "-q", "main"]).unwrap();
        fs::write(seed.join("README"), "v2\n").unwrap();
        scratch(&seed, &["add", "README"]).unwrap();
        scratch(&seed, &["commit", "-q", "-m", "main v2"]).unwrap();
        scratch(&seed, &["push", "-q", "origin", "main"]).unwrap();

        fs::create_dir(&hub).unwrap();
        let bare_str = bare.to_str().unwrap();
        scratch(&hub, &["clone", "--bare", "-q", origin_str, bare_str]).unwrap();
        scratch(
            &hub,
            &[
                "--git-dir",
                bare_str,
                "config",
                "remote.origin.fetch",
                "+refs/heads/*:refs/remotes/origin/*",
            ],
        )
        .unwrap();
        scratch(&hub, &["--git-dir", bare_str, "fetch", "-q", "origin"]).unwrap();
        scratch(
            &hub,
            &[
                "--git-dir",
                bare_str,
                "worktree",
                "add",
                "-q",
                wt_feat.to_str().unwrap(),
                "feat",
            ],
        )
        .unwrap();
        assert!(!bare.join("logs/refs/heads/feat").exists());

        let wt_dir = &Dir::parse(wt_feat.to_str().unwrap()).unwrap();
        let remote_feat = || {
            let out = scratch(
                &root,
                &["--git-dir", origin_str, "rev-parse", "refs/heads/feat"],
            )
            .unwrap();
            String::from_utf8(out).unwrap().trim().to_owned()
        };

        scratch(&wt_feat, &["rebase", "-q", "origin/main"]).unwrap();
        let rebased = head_oid(wt_dir).unwrap();
        push_force_with_lease(wt_dir, &rebased).unwrap();
        assert_eq!(remote_feat(), rebased.as_str());

        scratch(
            &wt_feat,
            &[
                "reflog",
                "expire",
                "--expire=now",
                "--expire-unreachable=now",
                "--all",
            ],
        )
        .unwrap();
        fs::write(wt_feat.join("feat.txt"), "amended after expire\n").unwrap();
        scratch(&wt_feat, &["add", "feat.txt"]).unwrap();
        scratch(&wt_feat, &["commit", "-q", "--amend", "-m", "amended"]).unwrap();
        let amended = head_oid(wt_dir).unwrap();
        assert_eq!(push_if_ahead(wt_dir).unwrap(), amended);
        assert_eq!(remote_feat(), amended.as_str());

        scratch(&root, &["clone", "-q", origin_str, other.to_str().unwrap()]).unwrap();
        scratch(&other, &["fetch", "-q", "origin", "feat"]).unwrap();
        scratch(&other, &["switch", "-q", "-c", "feat", "FETCH_HEAD"]).unwrap();
        fs::write(other.join("peer.txt"), "peer\n").unwrap();
        scratch(&other, &["add", "peer.txt"]).unwrap();
        scratch(&other, &["commit", "-q", "-m", "peer"]).unwrap();
        scratch(&other, &["push", "-q", "origin", "feat"]).unwrap();
        let peer_oid = remote_feat();
        scratch(&wt_feat, &["fetch", "-q", "origin", "feat"]).unwrap();

        fs::write(wt_feat.join("feat.txt"), "local rewrite\n").unwrap();
        scratch(&wt_feat, &["add", "feat.txt"]).unwrap();
        scratch(
            &wt_feat,
            &["commit", "-q", "--amend", "-m", "local rewrite"],
        )
        .unwrap();
        let local_rewrite = head_oid(wt_dir).unwrap();
        let err = push_if_ahead(wt_dir).unwrap_err();
        assert!(err.contains("never integrated"), "{err}");
        let lease_err = push_force_with_lease(wt_dir, &local_rewrite).unwrap_err();
        assert!(lease_err.contains("never integrated"), "{lease_err}");
        assert_eq!(remote_feat(), peer_oid);

        scratch(&wt_feat, &["config", "core.logAllRefUpdates", "false"]).unwrap();
        scratch(&wt_feat, &["reset", "-q", "--hard", "origin/feat"]).unwrap();
        let _ = fs::remove_file(bare.join("logs/refs/heads/feat"));
        let synced = head_oid(wt_dir).unwrap();
        push_force_with_lease(wt_dir, &synced).unwrap();
    }

    #[test]
    fn leased_push_ignores_log_show_signature_tracks_synced_branch_and_strips_color() {
        let scratch_dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(scratch_dir.path()).unwrap();
        let bare = root.join("origin.git");
        let work = root.join("work");
        fs::create_dir(&bare).unwrap();
        scratch(&bare, &["init", "--bare", "-q", "-b", "main"]).unwrap();
        let bare_str = bare.to_str().unwrap();
        scratch(&root, &["clone", "-q", bare_str, work.to_str().unwrap()]).unwrap();
        let work_dir = &Dir::parse(work.to_str().unwrap()).unwrap();

        fs::write(work.join("README"), "v1\n").unwrap();
        scratch(&work, &["add", "README"]).unwrap();
        scratch(&work, &["commit", "-q", "-m", "initial"]).unwrap();
        scratch(&work, &["push", "-q", "-u", "origin", "main"]).unwrap();

        scratch(&work, &["switch", "-q", "-c", "feat"]).unwrap();
        fs::write(work.join("feat.txt"), "one\n").unwrap();
        scratch(&work, &["add", "feat.txt"]).unwrap();
        scratch(&work, &["commit", "-q", "-m", "feat one"]).unwrap();
        scratch(&work, &["push", "-q", "origin", "feat"]).unwrap();
        let pushed_oid = head_oid(work_dir).unwrap();
        assert_eq!(upstream_oid(work_dir, "feat").unwrap(), None);
        assert_eq!(push_if_ahead(work_dir).unwrap(), pushed_oid);
        assert_eq!(upstream_oid(work_dir, "feat").unwrap(), Some(pushed_oid));

        let tree = String::from_utf8(scratch(&work, &["rev-parse", "HEAD^{tree}"]).unwrap())
            .unwrap()
            .trim()
            .to_owned();
        let signed_commit_obj = format!(
            "tree {tree}\nauthor t <t@t> 1700000000 +0000\ncommitter t <t@t> 1700000000 +0000\n\
             gpgsig -----BEGIN SSH SIGNATURE-----\n dummy\n -----END SSH SIGNATURE-----\n\n\
             signed rewrite\n"
        );
        let stdin = crate::program::saying(&signed_commit_obj).unwrap();
        let mut hash_obj = Git::at(work_dir, "hash-object");
        hash_obj.args(["-t", "commit", "-w", "--stdin"]);
        let signed_oid = String::from_utf8(
            hash_obj
                .named(std::iter::empty::<&str>())
                .run_reading(LIMIT, stdin)
                .unwrap()
                .answer()
                .unwrap(),
        )
        .unwrap()
        .trim()
        .to_owned();
        scratch(&work, &["reset", "-q", "--hard", &signed_oid]).unwrap();
        scratch(&work, &["config", "log.showSignature", "true"]).unwrap();
        let signed_head = head_oid(work_dir).unwrap();
        assert_eq!(push_if_ahead(work_dir).unwrap(), signed_head);

        scratch(&work, &["config", "color.ui", "always"]).unwrap();
        scratch(&work, &["config", "color.push", "always"]).unwrap();
        scratch(
            &work,
            &["config", "branch.feat.pushRemote", "missing-remote"],
        )
        .unwrap();
        let color_err = push_force_with_lease(work_dir, &signed_head).unwrap_err();
        assert!(color_err.contains("no fetch refspec"), "{color_err}");
        scratch(&work, &["config", "--unset", "branch.feat.pushRemote"]).unwrap();
        scratch(
            &work,
            &["remote", "set-url", "origin", "/nonexistent/origin.git"],
        )
        .unwrap();
        let push_err = push_force_with_lease(work_dir, &signed_head).unwrap_err();
        assert!(push_err.contains("fatal:"), "{push_err}");
        assert!(!push_err.contains('\x1b'), "{push_err}");
    }

    #[test]
    fn a_branch_with_no_commits_of_its_own_moves_up_to_the_base_and_one_with_some_stays() {
        use super::{CaughtUp, catch_up_to_base};

        let scratch_dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(scratch_dir.path()).unwrap();
        let (bare, work, other) = (root.join("origin.git"), root.join("work"), root.join("o"));
        fs::create_dir(&bare).unwrap();
        scratch(&bare, &["init", "--bare", "-q", "-b", "main"]).unwrap();
        let bare_str = bare.to_str().unwrap();
        scratch(&root, &["clone", "-q", bare_str, work.to_str().unwrap()]).unwrap();
        let work_dir = &Dir::parse(work.to_str().unwrap()).unwrap();
        let feat = ShortBranch::parse("feat").unwrap();
        let committed = |dir: &Path, said: &str| {
            fs::write(dir.join("README"), said).unwrap();
            scratch(dir, &["add", "README"]).unwrap();
            scratch(dir, &["commit", "-q", "-m", said]).unwrap();
        };
        committed(&work, "one");
        scratch(&work, &["push", "-q", "-u", "origin", "main"]).unwrap();
        scratch(&work, &["remote", "set-head", "origin", "-a"]).unwrap();
        scratch(&root, &["clone", "-q", bare_str, other.to_str().unwrap()]).unwrap();
        scratch(&work, &["switch", "-q", "-c", "feat"]).unwrap();
        assert_eq!(catch_up_to_base(work_dir, &feat), Ok(CaughtUp::Already));

        committed(&other, "two");
        scratch(&other, &["push", "-q", "origin", "main"]).unwrap();
        let landed = head_oid(&Dir::parse(other.to_str().unwrap()).unwrap()).unwrap();
        fs::write(work.join("README"), "unsaved").unwrap();
        let kept = catch_up_to_base(work_dir, &feat).unwrap_err();
        assert!(kept.contains("Your local changes"), "{kept}");
        assert_eq!(fs::read_to_string(work.join("README")).unwrap(), "unsaved");
        scratch(&work, &["checkout", "-q", "README"]).unwrap();
        assert_eq!(
            catch_up_to_base(work_dir, &feat),
            Ok(CaughtUp::Forward {
                base: landed.clone()
            })
        );
        assert_eq!(head_oid(work_dir).unwrap(), landed);
        assert_eq!(fs::read_to_string(work.join("README")).unwrap(), "two");

        fs::write(work.join("own"), "own").unwrap();
        scratch(&work, &["add", "own"]).unwrap();
        scratch(&work, &["commit", "-q", "-m", "own"]).unwrap();
        let own = head_oid(work_dir).unwrap();
        assert_eq!(catch_up_to_base(work_dir, &feat), Ok(CaughtUp::Already));
        committed(&other, "three");
        scratch(&other, &["push", "-q", "origin", "main"]).unwrap();
        assert_eq!(catch_up_to_base(work_dir, &feat), Ok(CaughtUp::OwnCommits));
        assert_eq!(head_oid(work_dir).unwrap(), own);
    }

    #[test]
    fn reconcile_remote_head_fast_forwards_adopts_same_tree_and_rejects_divergence() {
        use lune_domain::flows::GitOid;

        use super::{RemoteHeadCheck, reconcile_remote_head};

        let scratch_dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(scratch_dir.path()).unwrap();
        let bare = root.join("origin.git");
        let work = root.join("work");
        let bot = root.join("bot");
        fs::create_dir(&bare).unwrap();
        scratch(&bare, &["init", "--bare", "-q", "-b", "main"]).unwrap();
        let bare_str = bare.to_str().unwrap();
        scratch(&root, &["clone", "-q", bare_str, work.to_str().unwrap()]).unwrap();
        let work_dir = &Dir::parse(work.to_str().unwrap()).unwrap();
        let feat_branch = ShortBranch::parse("feat").unwrap();
        let main_branch = ShortBranch::parse("main").unwrap();

        fs::write(work.join("README"), "v1\n").unwrap();
        scratch(&work, &["add", "README"]).unwrap();
        scratch(&work, &["commit", "-q", "-m", "initial"]).unwrap();
        scratch(&work, &["push", "-q", "-u", "origin", "main"]).unwrap();
        scratch(&root, &["clone", "-q", bare_str, bot.to_str().unwrap()]).unwrap();

        scratch(&work, &["switch", "-q", "-c", "feat"]).unwrap();
        fs::write(work.join("feat.txt"), "one\n").unwrap();
        scratch(&work, &["add", "feat.txt"]).unwrap();
        scratch(&work, &["commit", "-q", "-m", "feat one"]).unwrap();
        let feat_one = push_if_ahead(work_dir).unwrap();

        assert_eq!(
            reconcile_remote_head(work_dir, &feat_branch, &feat_one, Some(&main_branch)).unwrap(),
            RemoteHeadCheck::SameAsLocal(feat_one.clone())
        );

        fs::write(bot.join("README"), "v2\n").unwrap();
        scratch(&bot, &["add", "README"]).unwrap();
        scratch(&bot, &["commit", "-q", "-m", "main v2"]).unwrap();
        scratch(&bot, &["push", "-q", "origin", "main"]).unwrap();

        scratch(&bot, &["fetch", "-q", "origin", "feat"]).unwrap();
        scratch(&bot, &["switch", "-q", "-c", "feat", "FETCH_HEAD"]).unwrap();
        scratch(&bot, &["merge", "-q", "--no-edit", "main"]).unwrap();
        scratch(&bot, &["push", "-q", "origin", "feat"]).unwrap();
        let bot_descendant = GitOid::parse(
            String::from_utf8(scratch(&bot, &["rev-parse", "HEAD"]).unwrap())
                .unwrap()
                .trim(),
        )
        .unwrap();
        assert_ne!(bot_descendant, feat_one);

        assert_eq!(
            reconcile_remote_head(work_dir, &feat_branch, &feat_one, Some(&main_branch)).unwrap(),
            RemoteHeadCheck::FastForwarded(bot_descendant.clone())
        );
        assert_eq!(head_oid(work_dir).unwrap(), bot_descendant);

        scratch(&bot, &["switch", "-q", "main"]).unwrap();
        fs::write(bot.join("README"), "v3\n").unwrap();
        scratch(&bot, &["add", "README"]).unwrap();
        scratch(&bot, &["commit", "-q", "-m", "main v3"]).unwrap();
        scratch(&bot, &["push", "-q", "origin", "main"]).unwrap();

        scratch(&bot, &["switch", "-q", "feat"]).unwrap();
        scratch(&bot, &["merge", "-q", "--no-edit", "main"]).unwrap();
        scratch(&bot, &["push", "-q", "origin", "feat"]).unwrap();
        let bot_merge = GitOid::parse(
            String::from_utf8(scratch(&bot, &["rev-parse", "HEAD"]).unwrap())
                .unwrap()
                .trim(),
        )
        .unwrap();

        scratch(&work, &["fetch", "-q", "origin", "main"]).unwrap();
        scratch(&work, &["rebase", "-q", "origin/main"]).unwrap();
        let local_rebased = head_oid(work_dir).unwrap();
        assert_ne!(local_rebased, bot_merge);

        assert_eq!(
            reconcile_remote_head(work_dir, &feat_branch, &local_rebased, Some(&main_branch))
                .unwrap(),
            RemoteHeadCheck::Adopted(bot_merge.clone())
        );
        assert_eq!(head_oid(work_dir).unwrap(), bot_merge);
        assert!(is_clean(work_dir).unwrap());

        scratch(&bot, &["switch", "-q", "main"]).unwrap();
        scratch(
            &bot,
            &["commit", "-q", "--allow-empty", "-m", "main v4 empty"],
        )
        .unwrap();
        scratch(&bot, &["push", "-q", "origin", "main"]).unwrap();

        scratch(&work, &["fetch", "-q", "origin", "main"]).unwrap();
        scratch(&work, &["merge", "-q", "--no-edit", "origin/main"]).unwrap();
        let local_with_v4 = head_oid(work_dir).unwrap();
        assert_eq!(
            reconcile_remote_head(work_dir, &feat_branch, &local_with_v4, Some(&main_branch))
                .unwrap(),
            RemoteHeadCheck::Diverged {
                local_head: local_with_v4.clone(),
                remote_head: bot_merge.clone(),
            }
        );
        assert_eq!(head_oid(work_dir).unwrap(), local_with_v4);

        scratch(&bot, &["switch", "-q", "feat"]).unwrap();
        scratch(&bot, &["merge", "-q", "--no-edit", "main"]).unwrap();
        fs::write(bot.join("extra.txt"), "diverged\n").unwrap();
        scratch(&bot, &["add", "extra.txt"]).unwrap();
        scratch(&bot, &["commit", "-q", "-m", "bot extra"]).unwrap();
        scratch(&bot, &["push", "-q", "origin", "feat"]).unwrap();
        let bot_diverged = GitOid::parse(
            String::from_utf8(scratch(&bot, &["rev-parse", "HEAD"]).unwrap())
                .unwrap()
                .trim(),
        )
        .unwrap();

        assert_eq!(
            reconcile_remote_head(work_dir, &feat_branch, &local_with_v4, Some(&main_branch))
                .unwrap(),
            RemoteHeadCheck::Diverged {
                local_head: local_with_v4.clone(),
                remote_head: bot_diverged,
            }
        );
        assert_eq!(head_oid(work_dir).unwrap(), local_with_v4);

        let local_main_before = super::commit_oid(work_dir, "refs/heads/main")
            .unwrap()
            .unwrap();
        scratch(
            &work,
            &[
                "config",
                "--replace-all",
                "remote.origin.fetch",
                "+refs/heads/*:refs/heads/*",
            ],
        )
        .unwrap();
        let fetched_main = super::fetch_base_oid(
            work_dir,
            &super::RemoteName::parse("origin").unwrap(),
            Some(&main_branch),
        )
        .unwrap();
        assert_ne!(fetched_main, local_main_before);
        assert_eq!(
            super::commit_oid(work_dir, "refs/heads/main")
                .unwrap()
                .unwrap(),
            local_main_before
        );

        let stale_cas =
            super::adopt_same_tree_ref(work_dir, &feat_branch, &feat_one, &bot_merge).unwrap_err();
        assert!(stale_cas.contains("HEAD moved to"), "{stale_cas}");
        assert!(!stale_cas.contains(" but expected "), "{stale_cas}");
        assert_eq!(head_oid(work_dir).unwrap(), local_with_v4);
    }

    #[test]
    fn refresher_replaces_stale_detached_status_before_returning() {
        use lune_domain::mux::{OwnMade, TerminalKey};
        use lune_domain::projects::ViewId;

        let dir = tempfile::tempdir().unwrap();
        let root = AbsPath::canonical(dir.path()).unwrap();
        let repo = root.join("repo");
        let sub = repo.join("sub");
        let later_sub = repo.join("later");
        let untracked = root.join("untracked");
        for path in [&repo, &sub, &untracked] {
            fs::create_dir_all(path.as_path()).unwrap();
        }
        assert!(git(repo.as_path(), &["init", "-q", "-b", "fix"]));
        fs::write(repo.join("file").as_path(), "hello\n").unwrap();
        assert!(git(repo.as_path(), &["add", "file"]));
        assert!(git(repo.as_path(), &["commit", "-q", "-m", "init"]));

        let (wake_git, git_woken) = mpsc::sync_channel(1);
        let (wake_github, _github_woken) = mpsc::sync_channel(1);
        let (wake_projects, _projects_woken) = mpsc::sync_channel(1);
        let core = crate::core::start(crate::core::Wakes {
            git: wake_git.clone(),
            github: wake_github,
            projects: wake_projects,
        })
        .unwrap();
        let repo_dir = Dir::parse(repo.to_str().unwrap()).unwrap();
        let later_dir = Dir::parse(later_sub.to_str().unwrap()).unwrap();
        let make_terminal = |id: u32, cwd: Dir| {
            crate::core::Located::Shown(crate::core::Shown::Listed {
                key: TerminalKey {
                    id: NonZeroU32::new(id).unwrap(),
                    made: OwnMade::from_nanos(u64::from(id) * 10),
                },
                cwd: Some(lune_domain::projects::Cwd::Folder(cwd)),
                titled: None,
                program: crate::core::Program::Ended,
            })
        };
        core.send(crate::core::Command::Terminals(BTreeMap::from([
            (ViewId::of(1).unwrap(), make_terminal(1, repo_dir.clone())),
            (ViewId::of(2).unwrap(), make_terminal(2, later_dir.clone())),
        ])))
        .unwrap();

        let refresher =
            super::follow(core.clone(), wake_git, git_woken, Duration::from_mins(5)).unwrap();
        let status_of = |core: &mpsc::SyncSender<crate::core::Command>, target: &Dir| {
            let host = crate::core::ask(core, crate::core::Command::HostAll)?.to_api(None);
            let status = host
                .git_statuses
                .iter()
                .find(|it| it.dir == target.as_str())?;
            lune_protocol::git::GitStatus::of_api(status)
        };
        let branch_of =
            |core: &mpsc::SyncSender<crate::core::Command>, target: &Dir| match status_of(
                core, target,
            )? {
                lune_protocol::git::GitStatus::Checkout {
                    head: lune_protocol::git::Head::Branch { name, .. },
                    ..
                } => Some(name.as_str().to_owned()),
                _ => None,
            };
        lune_waits::eventually(
            "git follow reads repo branch and caches missing subdir outside",
            || {
                let repo_ready = branch_of(&core, &repo_dir).as_deref() == Some("fix");
                let later_outside = matches!(
                    status_of(&core, &later_dir),
                    Some(lune_protocol::git::GitStatus::Outside)
                );
                (repo_ready && later_outside).then_some(())
            },
        );

        let stale = crate::core::ask(&core, |answer| crate::core::Command::GitStatus {
            dir: repo_dir.clone(),
            status: lune_protocol::git::GitStatus::Checkout {
                repository: None,
                head: lune_protocol::git::Head::Detached,
                changes: lune_protocol::git::Changes::default(),
                stashes: 0,
            },
            why: None,
            answer,
        });
        assert!(matches!(
            stale,
            Some(crate::core::GitStatusStored::Published { .. })
        ));
        assert_eq!(
            branch_of(&core, &repo_dir),
            None,
            "core holds the stale detached snapshot"
        );

        fs::create_dir(later_sub.as_path()).unwrap();
        let sub_dir = Dir::parse(sub.to_str().unwrap()).unwrap();
        let version = refreshed(&refresher, &sub_dir);
        assert_eq!(
            version,
            crate::core::ask(&core, crate::core::Command::HostLocal)
                .unwrap()
                .version(),
            "refresh version matches published core local version"
        );
        assert_eq!(
            branch_of(&core, &repo_dir).as_deref(),
            Some("fix"),
            "refresh restores the live branch in core before returning"
        );
        assert_eq!(
            branch_of(&core, &later_dir).as_deref(),
            Some("fix"),
            "refresh also updates a tracked subdir previously cached as Placed::Outside"
        );

        let stale_again = crate::core::ask(&core, |answer| crate::core::Command::GitStatus {
            dir: repo_dir.clone(),
            status: lune_protocol::git::GitStatus::Checkout {
                repository: None,
                head: lune_protocol::git::Head::Detached,
                changes: lune_protocol::git::Changes::default(),
                stashes: 0,
            },
            why: None,
            answer,
        });
        assert!(matches!(
            stale_again,
            Some(crate::core::GitStatusStored::Published { .. })
        ));
        assert_eq!(branch_of(&core, &repo_dir), None);
        let symlink = root.join("sub-link");
        std::os::unix::fs::symlink(sub.as_path(), symlink.as_path()).unwrap();
        let symlink_dir = Dir::parse(symlink.to_str().unwrap()).unwrap();
        refreshed(&refresher, &symlink_dir);
        assert_eq!(
            branch_of(&core, &repo_dir).as_deref(),
            Some("fix"),
            "refresh through a symlink restores the live branch in core before returning"
        );

        let untracked_dir = Dir::parse(untracked.to_str().unwrap()).unwrap();
        assert_eq!(
            refresh(&refresher, &untracked_dir),
            super::RefreshOutcome::Untracked,
            "untracked directory reports Untracked rather than Refreshed"
        );
        assert_eq!(branch_of(&core, &repo_dir).as_deref(), Some("fix"));

        let missing_dir = Dir::parse(root.join("missing").to_str().unwrap()).unwrap();
        assert_eq!(
            refresh(&refresher, &missing_dir),
            super::RefreshOutcome::Untracked,
            "nonexistent untracked path reports Untracked"
        );
    }

    #[test]
    fn refresher_reports_failed_when_git_status_fails_on_tracked_dir() {
        use lune_domain::mux::{OwnMade, TerminalKey};
        use lune_domain::projects::ViewId;

        let dir = tempfile::tempdir().unwrap();
        let root = AbsPath::canonical(dir.path()).unwrap();
        let repo = root.join("repo");
        fs::create_dir_all(repo.as_path()).unwrap();
        assert!(git(repo.as_path(), &["init", "-q", "-b", "fix"]));
        fs::write(repo.join("file").as_path(), "hello\n").unwrap();
        assert!(git(repo.as_path(), &["add", "file"]));
        assert!(git(repo.as_path(), &["commit", "-q", "-m", "init"]));

        let (wake_git, git_woken) = mpsc::sync_channel(1);
        let (wake_github, _github_woken) = mpsc::sync_channel(1);
        let (wake_projects, _projects_woken) = mpsc::sync_channel(1);
        let core = crate::core::start(crate::core::Wakes {
            git: wake_git.clone(),
            github: wake_github,
            projects: wake_projects,
        })
        .unwrap();
        let repo_dir = Dir::parse(repo.to_str().unwrap()).unwrap();
        let terminal = crate::core::Located::Shown(crate::core::Shown::Listed {
            key: TerminalKey {
                id: NonZeroU32::new(1).unwrap(),
                made: OwnMade::from_nanos(10),
            },
            cwd: Some(lune_domain::projects::Cwd::Folder(repo_dir.clone())),
            titled: None,
            program: crate::core::Program::Ended,
        });
        core.send(crate::core::Command::Terminals(BTreeMap::from([(
            ViewId::of(1).unwrap(),
            terminal,
        )])))
        .unwrap();

        let refresher =
            super::follow(core.clone(), wake_git, git_woken, Duration::from_mins(5)).unwrap();
        lune_waits::eventually("git follow reads initial status", || {
            let host = crate::core::ask(&core, crate::core::Command::HostAll)?.to_api(None);
            host.git_statuses
                .iter()
                .any(|it| it.dir == repo_dir.as_str())
                .then_some(())
        });

        fs::write(repo.join(".git/index").as_path(), b"corrupt").unwrap();
        let dir_req = Dir::parse(repo.to_str().unwrap()).unwrap();
        assert_eq!(
            refresh(&refresher, &dir_req),
            super::RefreshOutcome::Failed,
            "failed git status reports Failed instead of Refreshed"
        );
    }

    #[test]
    fn settle_exits_immediately_when_refresh_arrives() {
        let (wake, woken) = mpsc::sync_channel(2);
        let (refresher, requests) = super::Refresher::pair(wake.clone());
        let dir = Dir::parse("/tmp/lune-settle-test").unwrap();
        let (done, _waited) = mpsc::sync_channel(1);
        refresher
            .requests
            .try_send(super::Refresh {
                dir,
                done: Some(done),
            })
            .unwrap();
        wake.try_send(()).unwrap();
        wake.try_send(()).unwrap();
        let mut pending = Vec::with_capacity(super::REFRESHES_MAX);
        super::settle_without_refreshes(&woken, &requests, &mut pending, super::REFRESHES_MAX);
        assert_eq!(pending.len(), 1);
        assert_eq!(woken.try_recv(), Ok(()));
    }

    #[test]
    fn refresher_reports_full_timed_out_and_disconnected_outcomes() {
        let dir = Dir::parse("/tmp/lune-refresher-test").unwrap();

        let (wake, _woken) = mpsc::sync_channel(1);
        let (refresher, requests) = super::Refresher::pair(wake);
        drop(requests);
        assert_eq!(
            refresher.refresh(&dir),
            super::RefreshOutcome::Disconnected,
            "dropped refresh receiver reports Disconnected"
        );

        let (wake, woken) = mpsc::sync_channel(1);
        let (refresher, requests) = super::Refresher::pair(wake);
        let reader = std::thread::spawn(move || {
            let _dropped = lune_waits::heard("refresh request reaches receiver", &requests);
        });
        assert_eq!(
            refresher.refresh(&dir),
            super::RefreshOutcome::Disconnected,
            "dropped reply sender reports Disconnected"
        );
        reader.join().unwrap();
        assert_eq!(woken.try_recv(), Ok(()));

        let (wake, woken) = mpsc::sync_channel(1);
        let (refresher, _requests) = super::Refresher::pair(wake);
        let mut held = Vec::with_capacity(super::REFRESHES_MAX);
        for _ in 0..super::REFRESHES_MAX {
            let (done, waiter) = mpsc::sync_channel(1);
            refresher
                .requests
                .try_send(super::Refresh {
                    dir: dir.clone(),
                    done: Some(done),
                })
                .unwrap();
            held.push(waiter);
        }
        assert_eq!(
            refresher.refresh(&dir),
            super::RefreshOutcome::Full,
            "saturated queue reports Full"
        );
        assert_eq!(woken.try_recv(), Ok(()));
        drop(held);

        let (wake, woken) = mpsc::sync_channel(1);
        let (refresher, _requests) = super::Refresher::pair(wake);
        assert_eq!(
            refresher.refresh_within(&dir, Duration::from_millis(1)),
            super::RefreshOutcome::TimedOut,
            "unacknowledged refresh reports TimedOut"
        );
        assert_eq!(woken.try_recv(), Ok(()));
    }

    #[test]
    fn refresher_nudge_returns_immediately_when_full_or_disconnected() {
        let dir = Dir::parse("/tmp/lune-nudge-test").unwrap();

        let (wake, woken) = mpsc::sync_channel(1);
        let (refresher, requests) = super::Refresher::pair(wake);
        drop(requests);
        refresher.nudge(&dir);
        assert_eq!(woken.try_recv(), Err(mpsc::TryRecvError::Empty));

        let (wake, woken) = mpsc::sync_channel(1);
        let (refresher, requests) = super::Refresher::pair(wake);
        refresher.nudge(&dir);
        let queued = lune_waits::heard("nudge enqueues refresh request", &requests);
        assert_eq!(queued.dir, dir);
        assert!(queued.done.is_none());
        assert_eq!(woken.try_recv(), Ok(()));

        let (wake, woken) = mpsc::sync_channel(1);
        let (refresher, _requests) = super::Refresher::pair(wake);
        for _ in 0..super::REFRESHES_MAX {
            refresher
                .requests
                .try_send(super::Refresh {
                    dir: dir.clone(),
                    done: None,
                })
                .unwrap();
        }
        refresher.nudge(&dir);
        assert_eq!(woken.try_recv(), Ok(()));
    }

    fn nudged(follow: &mut super::Follow, dirs: &super::FollowDirs, dir: &Dir) {
        let mut pending = vec![super::Refresh {
            dir: dir.clone(),
            done: None,
        }];
        follow.wait_for(dirs, &mut pending);
        assert!(pending.is_empty());
        assert!(follow.waiting.is_empty(), "nothing waits on a nudge");
    }

    #[test]
    fn a_nudge_while_a_status_is_in_flight_reads_the_worktree_again() {
        let dir = tempfile::tempdir().unwrap();
        let repo = AbsPath::canonical(dir.path()).unwrap();
        assert!(git(repo.as_path(), &["init", "-q", "-b", "main"]));
        assert!(git(
            repo.as_path(),
            &["commit", "-q", "--allow-empty", "-m", "init"]
        ));
        let core = core_following(&[&repo]);
        let dirs = crate::core::ask(&core, crate::core::Command::Dirs).unwrap();
        let (wake, _woken) = mpsc::sync_channel(1);
        let (_quiet, quiet) = mpsc::sync_channel(1);
        let mut follow = super::Follow::new(wake).unwrap();
        let repo_dir = Dir::parse(repo.to_str().unwrap()).unwrap();
        follow.forget_stale(&dirs);
        land_all_until_swept(&mut follow, &core, &quiet);
        assert_eq!(branch_in(&core, &repo).as_deref(), Some("main"));

        nudged(&mut follow, &dirs, &repo_dir);
        assert!(
            follow
                .dispatch(&quiet, Duration::from_hours(1))
                .unwrap()
                .is_empty()
        );
        assert_eq!(follow.flights.len(), 1, "a nudge reads before the sweep");
        let first = follow.asked[&repo_dir].flight.clone().unwrap();
        let landing = lune_waits::Patience::begun().heard("first status", &follow.pool.answers);

        assert!(git(repo.as_path(), &["switch", "-q", "-c", "next"]));
        nudged(&mut follow, &dirs, &repo_dir);
        assert!(follow.land_answer(landing, &core));
        land_all(&mut follow, &core);
        assert!(
            follow
                .dispatch(&quiet, Duration::from_hours(1))
                .unwrap()
                .is_empty()
        );
        let second = follow.asked[&repo_dir].flight.clone().unwrap();
        assert_ne!(first, second);
        land_all(&mut follow, &core);
        assert_eq!(branch_in(&core, &repo).as_deref(), Some("next"));
    }

    #[test]
    fn a_nudge_still_being_placed_reads_its_worktree_however_late_it_is_placed() {
        let dir = tempfile::tempdir().unwrap();
        let repo = AbsPath::canonical(dir.path()).unwrap();
        assert!(git(repo.as_path(), &["init", "-q", "-b", "main"]));
        assert!(git(
            repo.as_path(),
            &["commit", "-q", "--allow-empty", "-m", "init"]
        ));
        let core = core_following(&[&repo]);
        let dirs = crate::core::ask(&core, crate::core::Command::Dirs).unwrap();
        let (wake, _woken) = mpsc::sync_channel(1);
        let (_quiet, quiet) = mpsc::sync_channel(1);
        let mut follow = super::Follow::new(wake).unwrap();
        let repo_dir = Dir::parse(repo.to_str().unwrap()).unwrap();
        follow.forget_stale(&dirs);
        land_all_until_swept(&mut follow, &core, &quiet);
        assert_eq!(follow.asked[&repo_dir].next, super::Next::Swept);

        follow.trees.get_mut(&repo).unwrap().stamp = None;
        nudged(&mut follow, &dirs, &repo_dir);
        let key = super::RefreshKey::of(&repo_dir);
        let begun = follow.resolving_refreshes[&key].expect("the nudge is being placed");
        assert_eq!(follow.asked[&repo_dir].next, super::Next::Swept);
        let sweep = Duration::from_hours(1);
        assert!(
            follow.rest(sweep, &BTreeSet::new()) > super::REFRESH_WAIT_MAX,
            "a nudge has no deadline to be dropped at"
        );
        follow.answer_waiting();

        lune_waits::eventually("the nudge is placed", || {
            assert!(follow.land(&core));
            follow.resolving_refreshes.is_empty().then_some(())
        });
        assert_eq!(
            follow.asked[&repo_dir].next,
            super::Next::After {
                cause: super::Cause::Forced,
                since: begun,
            }
        );
    }

    #[test]
    fn place_within_distinguishes_outside_from_git_errors() {
        let dir = tempfile::tempdir().unwrap();
        let root = AbsPath::canonical(dir.path()).unwrap();
        let plain = root.join("plain");
        let missing = root.join("missing");
        let regular = root.join("file");
        let repo = root.join("repo");
        let bare = root.join("bare.git");
        let broken_gitfile = root.join("broken-gitfile");
        let invalid_gitfile = root.join("invalid-gitfile");
        for path in [&plain, &repo, &bare, &broken_gitfile, &invalid_gitfile] {
            fs::create_dir_all(path.as_path()).unwrap();
        }
        fs::write(regular.as_path(), "content\n").unwrap();
        assert!(git(repo.as_path(), &["init", "-q", "-b", "main"]));
        assert!(git(bare.as_path(), &["init", "--bare", "-q"]));
        fs::write(
            broken_gitfile.join(".git").as_path(),
            "gitdir: /nonexistent/path/for/lune-test\n",
        )
        .unwrap();
        fs::write(invalid_gitfile.join(".git").as_path(), "not a gitdir\n").unwrap();

        assert!(matches!(
            super::place_within(repo.as_path(), super::LIMIT),
            super::PlaceOutcome::In(_)
        ));
        for outside in [
            plain.as_path(),
            missing.as_path(),
            regular.as_path(),
            repo.join(".git").as_path(),
            bare.as_path(),
        ] {
            assert!(
                super::place_within(outside, super::LIMIT) == super::PlaceOutcome::Outside,
                "{} should classify as Outside",
                outside.display()
            );
        }
        for broken in [broken_gitfile.as_path(), invalid_gitfile.as_path()] {
            assert!(
                super::place_within(broken, super::LIMIT) == super::PlaceOutcome::Unanswered,
                "{} should classify as Unanswered",
                broken.display()
            );
        }
        assert!(!super::outside_place(
            b"fatal: detected dubious ownership in repository at '/tmp/repo'\n"
        ));
        assert!(!super::outside_place(
            b"fatal: cannot change to '/tmp/secret': Permission denied\n"
        ));
    }

    #[test]
    fn plan_refreshes_excludes_unqueried_nested_repo_from_parent_worktree() {
        use lune_domain::mux::{OwnMade, TerminalKey};
        use lune_domain::projects::ViewId;

        let dir = tempfile::tempdir().unwrap();
        let root = AbsPath::canonical(dir.path()).unwrap();
        let repo = root.join("repo");
        let sub = repo.join("sub");
        let nested = repo.join("nested");
        let nested_sub = nested.join("inner");
        let submodule = repo.join("submodule");
        for path in [&repo, &sub, &nested, &nested_sub, &submodule] {
            fs::create_dir_all(path.as_path()).unwrap();
        }
        assert!(git(repo.as_path(), &["init", "-q", "-b", "main"]));
        assert!(git(nested.as_path(), &["init", "-q", "-b", "main"]));
        fs::write(submodule.join(".git").as_path(), "gitdir: ../nested/.git\n").unwrap();

        let (wake, _woken) = mpsc::sync_channel(1);
        let core = crate::core::start(crate::core::Wakes {
            git: mpsc::sync_channel(1).0,
            github: mpsc::sync_channel(1).0,
            projects: mpsc::sync_channel(1).0,
        })
        .unwrap();
        let mut follow = super::Follow::new(wake).unwrap();
        let repo_dir = Dir::parse(repo.to_str().unwrap()).unwrap();
        let sub_dir = Dir::parse(sub.to_str().unwrap()).unwrap();
        let git_dir = Dir::parse(repo.join(".git").to_str().unwrap()).unwrap();
        let nested_dir = Dir::parse(nested.to_str().unwrap()).unwrap();
        let nested_sub_dir = Dir::parse(nested_sub.to_str().unwrap()).unwrap();
        let submodule_dir = Dir::parse(submodule.to_str().unwrap()).unwrap();
        let make_terminal = |id: u32, cwd: Dir| {
            crate::core::Located::Shown(crate::core::Shown::Listed {
                key: TerminalKey {
                    id: NonZeroU32::new(id).unwrap(),
                    made: OwnMade::from_nanos(u64::from(id) * 10),
                },
                cwd: Some(lune_domain::projects::Cwd::Folder(cwd)),
                titled: None,
                program: crate::core::Program::Ended,
            })
        };
        core.send(crate::core::Command::Terminals(BTreeMap::from([
            (ViewId::of(1).unwrap(), make_terminal(1, repo_dir.clone())),
            (ViewId::of(2).unwrap(), make_terminal(2, sub_dir.clone())),
            (ViewId::of(3).unwrap(), make_terminal(3, git_dir)),
            (ViewId::of(4).unwrap(), make_terminal(4, nested_dir)),
            (ViewId::of(5).unwrap(), make_terminal(5, nested_sub_dir)),
            (ViewId::of(6).unwrap(), make_terminal(6, submodule_dir)),
        ])))
        .unwrap();
        let dirs = crate::core::ask(&core, crate::core::Command::Dirs).unwrap();
        follow.forget_stale(&dirs);
        let (done, _waited) = mpsc::sync_channel(1);
        let mut pending = vec![super::Refresh {
            dir: Dir::parse(repo.to_str().unwrap()).unwrap(),
            done: Some(done),
        }];

        follow.wait_for(&dirs, &mut pending);
        assert!(pending.is_empty());
        assert_eq!(follow.waiting.len(), 1);
        lune_waits::eventually("refresh placement resolves on worker", || {
            assert!(follow.land(&core));
            matches!(follow.waiting[0].plan, super::RefreshPlan::Matched(_)).then_some(())
        });
        let super::RefreshPlan::Matched(matched) = &follow.waiting[0].plan else {
            panic!("expected one matched refresh plan");
        };
        assert_eq!(
            matched.iter().cloned().collect::<BTreeSet<_>>(),
            BTreeSet::from([repo_dir, sub_dir])
        );
    }

    fn core_following(followed: &[&AbsPath]) -> mpsc::SyncSender<crate::core::Command> {
        use lune_domain::mux::{OwnMade, TerminalKey};
        use lune_domain::projects::ViewId;

        let core = crate::core::start(crate::core::Wakes {
            git: mpsc::sync_channel(1).0,
            github: mpsc::sync_channel(1).0,
            projects: mpsc::sync_channel(1).0,
        })
        .unwrap();
        let terminals = (1u32..).zip(followed).map(|(id, dir)| {
            let terminal = crate::core::Located::Shown(crate::core::Shown::Listed {
                key: TerminalKey {
                    id: NonZeroU32::new(id).unwrap(),
                    made: OwnMade::from_nanos(u64::from(id) * 10),
                },
                cwd: Some(lune_domain::projects::Cwd::parse(dir.to_str().unwrap()).unwrap()),
                titled: None,
                program: crate::core::Program::Ended,
            });
            (ViewId::of(u64::from(id)).unwrap(), terminal)
        });
        core.send(crate::core::Command::Terminals(terminals.collect()))
            .unwrap();
        core
    }

    fn branch_in(core: &mpsc::SyncSender<crate::core::Command>, dir: &AbsPath) -> Option<String> {
        let host = crate::core::ask(core, crate::core::Command::HostAll)?.to_api(None);
        let status = host
            .git_statuses
            .iter()
            .find(|status| status.dir == dir.to_str().unwrap())?;
        match lune_protocol::git::GitStatus::of_api(status)? {
            lune_protocol::git::GitStatus::Checkout {
                head: lune_protocol::git::Head::Branch { name, .. },
                ..
            } => Some(name.as_str().to_owned()),
            _ => None,
        }
    }

    fn members(follow: &super::Follow, top: &AbsPath) -> BTreeSet<Dir> {
        follow.flights[&super::Target::Tree(top.clone())]
            .members
            .keys()
            .cloned()
            .collect()
    }

    fn land_all(follow: &mut super::Follow, core: &mpsc::SyncSender<crate::core::Command>) {
        lune_waits::eventually("every git answer on its way lands", || {
            assert!(follow.land(core));
            (follow.flights.is_empty() && follow.verifying.is_empty()).then_some(())
        });
    }

    fn land_all_until_swept(
        follow: &mut super::Follow,
        core: &mpsc::SyncSender<crate::core::Command>,
        quiet: &mpsc::Receiver<()>,
    ) {
        lune_waits::eventually("each worktree waits for the sweep", || {
            follow.hear();
            assert!(follow.land(core));
            let hour = Duration::from_hours(1);
            assert!(follow.dispatch(quiet, hour).unwrap().is_empty());
            let mut asked = follow.asked.values();
            let swept = asked.all(|was| was.next == super::Next::Swept);
            (swept && follow.flights.is_empty() && follow.verifying.is_empty()).then_some(())
        });
    }

    fn next_status(
        what: &str,
        follow: &mut super::Follow,
        core: &mpsc::SyncSender<crate::core::Command>,
    ) -> super::PoolAnswer {
        let patience = lune_waits::Patience::begun();
        loop {
            let answer = patience.heard(what, &follow.pool.answers);
            if matches!(answer, super::PoolAnswer::Status(_)) {
                return answer;
            }
            assert!(follow.land_answer(answer, core));
        }
    }

    fn heard_dir(follow: &super::Follow, tree: super::TreeId, dir: &AbsPath) -> bool {
        match &locked(&follow.watches.routing).trees[&tree].dirs {
            Dirs::None => false,
            Dirs::Under(events) => events
                .paths()
                .iter()
                .any(|path| path.as_path() == dir.as_path()),
            Dirs::All => true,
        }
    }

    struct RefusedWhileFull {
        native: super::Stream,
        full: Arc<AtomicBool>,
        started: Arc<AtomicBool>,
    }

    impl RefusedWhileFull {
        fn made_while(full: &Arc<AtomicBool>) -> super::MakeStream {
            let full = full.clone();
            Box::new(move |routing, wake| {
                let started = Arc::new(AtomicBool::new(false));
                let (routing, wake, hearing) = (routing.clone(), wake.clone(), started.clone());
                let native = notify::recommended_watcher(move |event| {
                    if hearing.load(Ordering::SeqCst) {
                        super::handle_event(event, &routing, &wake);
                    }
                })?;
                Ok(Box::new(RefusedWhileFull {
                    native: Box::new(native),
                    full: full.clone(),
                    started,
                }))
            })
        }
    }

    impl Watcher for RefusedWhileFull {
        fn new<F: notify::EventHandler>(_: F, _: notify::Config) -> notify::Result<Self> {
            unreachable!("made by what says when the system is full")
        }

        fn watch(&mut self, _: &Path, _: RecursiveMode) -> notify::Result<()> {
            unreachable!("paths are watched a batch at a time")
        }

        fn unwatch(&mut self, _: &Path) -> notify::Result<()> {
            unreachable!("paths are let go a batch at a time")
        }

        fn paths_mut<'me>(&'me mut self) -> Box<dyn notify::PathsMut + 'me> {
            Box::new(RefusedEdits {
                native: self.native.paths_mut(),
                full: &self.full,
                started: &self.started,
            })
        }

        fn kind() -> notify::WatcherKind {
            notify::WatcherKind::NullWatcher
        }
    }

    struct RefusedEdits<'a> {
        native: Box<dyn notify::PathsMut + 'a>,
        full: &'a AtomicBool,
        started: &'a AtomicBool,
    }

    impl notify::PathsMut for RefusedEdits<'_> {
        fn add(&mut self, path: &Path, mode: RecursiveMode) -> notify::Result<()> {
            self.native.add(path, mode)
        }

        fn remove(&mut self, path: &Path) -> notify::Result<()> {
            self.native.remove(path)
        }

        fn commit(self: Box<Self>) -> notify::Result<()> {
            let full = self.full.load(Ordering::SeqCst);
            self.started.store(!full, Ordering::SeqCst);
            if full {
                return Err(notify::Error::generic("unable to start FSEvent stream"));
            }
            self.native.commit()
        }
    }

    #[test]
    fn worktrees_the_system_refuses_to_watch_are_swept_until_it_has_room() {
        let dir = tempfile::tempdir().unwrap();
        let root = AbsPath::canonical(dir.path()).unwrap();
        let (one, two) = (root.join("one"), root.join("two"));
        for repo in [&one, &two] {
            fs::create_dir(repo.as_path()).unwrap();
            assert!(git(repo.as_path(), &["init", "-q", "-b", "main"]));
            fs::write(repo.join("lib.rs").as_path(), "start\n").unwrap();
            assert!(git(repo.as_path(), &["add", "lib.rs"]));
            assert!(git(repo.as_path(), &["commit", "-q", "-m", "start"]));
        }
        let core = core_following(&[&one, &two]);
        let dirs = crate::core::ask(&core, crate::core::Command::Dirs).unwrap();
        let (wake, _woken) = mpsc::sync_channel(1);
        let (_quiet, quiet) = mpsc::sync_channel(1);
        let full = Arc::new(AtomicBool::new(true));
        let mut follow = super::Follow::new(wake.clone()).unwrap();
        follow.watches = Watches::made_by(RefusedWhileFull::made_while(&full), wake);
        follow.forget_stale(&dirs);

        let quiet_until_swept =
            |follow: &mut super::Follow| land_all_until_swept(follow, &core, &quiet);
        let sweep = |follow: &mut super::Follow| {
            for was in follow.asked.values_mut() {
                was.last.as_mut().unwrap().took = Duration::ZERO;
            }
            assert!(follow.dispatch(&quiet, Duration::ZERO).unwrap().is_empty());
            land_all(follow, &core);
            quiet_until_swept(follow);
        };
        let swept_alone = |follow: &super::Follow| {
            follow
                .trees
                .values()
                .all(|tree| matches!(tree.watching, Watching::Sweep(_)))
        };
        let try_again = |follow: &mut super::Follow| {
            for tree in follow.trees.values_mut() {
                let Watching::Sweep(unwatched) = &mut tree.watching else {
                    panic!("{} is watched", tree.place.top.display());
                };
                assert!(!unwatched.is_tried_again());
                unwatched.again = std::time::Instant::now();
            }
            sweep(follow);
        };
        let watched = |follow: &super::Follow| {
            follow
                .trees
                .values()
                .all(|tree| matches!(tree.watching, Watching::Whole { .. }))
        };
        let switch = |repo: &AbsPath, branch: &str| {
            assert!(git(repo.as_path(), &["switch", "-q", "-c", branch]));
        };

        quiet_until_swept(&mut follow);
        assert_eq!(follow.trees.len(), 2);
        assert!(swept_alone(&follow));
        switch(&one, "unheard");
        sweep(&mut follow);
        assert_eq!(branch_in(&core, &one).as_deref(), Some("unheard"));
        assert!(swept_alone(&follow));

        try_again(&mut follow);
        assert!(swept_alone(&follow));

        full.store(false, Ordering::SeqCst);
        sweep(&mut follow);
        assert!(
            swept_alone(&follow),
            "a refused watch is not tried again at each sweep"
        );
        try_again(&mut follow);
        assert!(watched(&follow), "a refused watch takes the room there is");
        for (repo, branch) in [(&one, "heard-one"), (&two, "heard-two")] {
            switch(repo, branch);
            lune_waits::eventually_told(
                "a watched worktree is read as it changes",
                || {
                    assert!(git(repo.as_path(), &["switch", "-q", "main"]));
                    assert!(git(repo.as_path(), &["switch", "-q", branch]));
                },
                || {
                    quiet_until_swept(&mut follow);
                    (branch_in(&core, repo).as_deref() == Some(branch)).then_some(())
                },
            );
        }

        full.store(true, Ordering::SeqCst);
        let folder = one.join("src");
        fs::create_dir(folder.as_path()).unwrap();
        fs::write(folder.join("lib.rs").as_path(), "start\n").unwrap();
        assert!(git(one.as_path(), &["add", "src/lib.rs"]));
        lune_waits::eventually("a refused edit leaves no worktree deaf", || {
            sweep(&mut follow);
            swept_alone(&follow).then_some(())
        });
        switch(&two, "unheard-two");
        sweep(&mut follow);
        assert_eq!(branch_in(&core, &two).as_deref(), Some("unheard-two"));

        full.store(false, Ordering::SeqCst);
        try_again(&mut follow);
        assert!(watched(&follow), "each worktree is watched again");
    }

    #[test]
    fn a_waiting_refresh_wakes_the_follow_thread_by_its_deadline() {
        let (wake, _woken) = mpsc::sync_channel(1);
        let mut follow = super::Follow::new(wake).unwrap();
        let sweep = Duration::from_hours(1);
        let unblocked = BTreeSet::new();
        assert_eq!(follow.rest(sweep, &unblocked), sweep);

        let dir = Dir::parse("/tmp/lune-rest-test").unwrap();
        let (done, _replies) = mpsc::sync_channel(1);
        follow.waiting.push(super::Waiting {
            done,
            plan: super::RefreshPlan::Matched(vec![dir]),
            begun: std::time::Instant::now(),
            results: BTreeMap::new(),
        });
        assert!(
            follow.rest(sweep, &unblocked) <= super::REFRESH_WAIT_MAX,
            "a refresh no answer will finish is failed on time"
        );
    }

    #[test]
    fn one_git_status_reads_a_worktree_for_every_folder_followed_in_it() {
        let dir = tempfile::tempdir().unwrap();
        let root = AbsPath::canonical(dir.path()).unwrap();
        let (repo, other) = (root.join("repo"), root.join("other"));
        let (a, b) = (repo.join("a"), repo.join("b"));
        for path in [&a, &b, &other] {
            fs::create_dir_all(path.as_path()).unwrap();
        }
        for (at, branch) in [(&repo, "main"), (&other, "trunk")] {
            assert!(git(at.as_path(), &["init", "-q", "-b", branch]));
            assert!(git(
                at.as_path(),
                &["commit", "-q", "--allow-empty", "-m", "init"]
            ));
        }
        let core = core_following(&[&repo, &a, &b, &other]);
        let dirs = crate::core::ask(&core, crate::core::Command::Dirs).unwrap();
        let (wake, _woken) = mpsc::sync_channel(1);
        let (_quiet, quiet) = mpsc::sync_channel(1);
        let mut follow = super::Follow::new(wake).unwrap();
        let in_repo: BTreeSet<Dir> = [&repo, &a, &b]
            .map(|dir| Dir::parse(dir.to_str().unwrap()).unwrap())
            .into();

        follow.forget_stale(&dirs);
        let blocked = follow.dispatch(&quiet, Duration::from_hours(1)).unwrap();
        assert!(blocked.is_empty());
        assert_eq!(follow.flights.len(), 2, "one status for each worktree");
        assert_eq!(members(&follow, &repo), in_repo);
        land_all(&mut follow, &core);
        for (at, branch) in [
            (&repo, "main"),
            (&a, "main"),
            (&b, "main"),
            (&other, "trunk"),
        ] {
            assert_eq!(
                branch_in(&core, at).as_deref(),
                Some(branch),
                "{}",
                at.display()
            );
        }

        assert!(git(repo.as_path(), &["switch", "-q", "-c", "next"]));
        for was in follow.asked.values_mut() {
            was.last.as_mut().unwrap().took = Duration::ZERO;
        }
        let blocked = follow.dispatch(&quiet, Duration::ZERO).unwrap();
        assert!(blocked.is_empty());
        assert_eq!(
            follow.flights.len(),
            2,
            "the next sweep reads each worktree once"
        );
        assert_eq!(members(&follow, &repo), in_repo);
        land_all(&mut follow, &core);
        for at in [&repo, &a, &b] {
            assert_eq!(
                branch_in(&core, at).as_deref(),
                Some("next"),
                "{}",
                at.display()
            );
        }
    }

    #[test]
    fn a_folder_that_cannot_be_entered_leaves_its_worktree_read() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let root = AbsPath::canonical(dir.path()).unwrap();
        let repo = root.join("repo");
        let (shut, open) = (repo.join("a"), repo.join("b"));
        for path in [&shut, &open] {
            fs::create_dir_all(path.as_path()).unwrap();
        }
        assert!(git(repo.as_path(), &["init", "-q", "-b", "main"]));
        assert!(git(
            repo.as_path(),
            &["commit", "-q", "--allow-empty", "-m", "init"]
        ));
        let core = core_following(&[&shut, &open]);
        let dirs = crate::core::ask(&core, crate::core::Command::Dirs).unwrap();
        let (wake, _woken) = mpsc::sync_channel(1);
        let (_quiet, quiet) = mpsc::sync_channel(1);
        let mut follow = super::Follow::new(wake).unwrap();
        follow.forget_stale(&dirs);
        assert!(
            follow
                .dispatch(&quiet, Duration::from_hours(1))
                .unwrap()
                .is_empty()
        );
        land_all(&mut follow, &core);
        assert_eq!(branch_in(&core, &open).as_deref(), Some("main"));

        assert!(git(repo.as_path(), &["switch", "-q", "-c", "next"]));
        let mode = |mode| {
            fs::set_permissions(shut.as_path(), fs::Permissions::from_mode(mode)).unwrap();
        };
        mode(0o000);
        for was in follow.asked.values_mut() {
            was.last.as_mut().unwrap().took = Duration::ZERO;
        }
        let blocked = follow.dispatch(&quiet, Duration::ZERO).unwrap();
        land_all(&mut follow, &core);
        mode(0o755);
        assert!(blocked.is_empty());
        assert_eq!(
            branch_in(&core, &open).as_deref(),
            Some("next"),
            "the worktree is read at its top, not in the folder that began the flight"
        );
    }

    #[test]
    fn a_flight_whose_index_moves_before_publication_relists_and_watches_new_folders_first() {
        let dir = tempfile::tempdir().unwrap();
        let root = AbsPath::canonical(dir.path()).unwrap();
        let src = root.join("src");
        fs::create_dir_all(src.as_path()).unwrap();
        fs::write(src.join("lib.rs").as_path(), "start\n").unwrap();
        assert!(git(root.as_path(), &["init", "-q", "-b", "main"]));

        let core = core_following(&[&src]);
        let dirs = crate::core::ask(&core, crate::core::Command::Dirs).unwrap();
        let (wake, _woken) = mpsc::sync_channel(8);
        let (_quiet, quiet) = mpsc::sync_channel(1);
        let mut follow = super::Follow::new(wake).unwrap();
        follow.forget_stale(&dirs);
        assert!(
            follow
                .dispatch(&quiet, Duration::from_hours(1))
                .unwrap()
                .is_empty()
        );

        let sited = lune_waits::Patience::begun().heard("initial siting", &follow.pool.answers);
        assert!(matches!(sited, super::PoolAnswer::Sited(_)));
        assert!(git(root.as_path(), &["add", "src/lib.rs"]));
        assert!(git(root.as_path(), &["commit", "-q", "-m", "start"]));
        assert!(follow.land_answer(sited, &core));
        assert_eq!(follow.flights.len(), 1);
        assert_eq!(branch_in(&core, &src), None);

        let relisted =
            lune_waits::Patience::begun().heard("relist after stale siting", &follow.pool.answers);
        assert!(matches!(relisted, super::PoolAnswer::Sited(_)));
        assert!(follow.land_answer(relisted, &core));
        assert!(follow.watches.active().unwrap().contains_key(src.as_path()));
        land_all(&mut follow, &core);
        assert_eq!(branch_in(&core, &src).as_deref(), Some("main"));

        let extra = root.join("extra");
        fs::create_dir_all(extra.as_path()).unwrap();
        fs::write(extra.join("mod.rs").as_path(), "extra\n").unwrap();
        for was in follow.asked.values_mut() {
            was.last.as_mut().unwrap().took = Duration::ZERO;
        }
        assert!(follow.dispatch(&quiet, Duration::ZERO).unwrap().is_empty());
        let status = next_status("steady status", &mut follow, &core);
        assert!(git(root.as_path(), &["add", "extra/mod.rs"]));
        assert!(git(root.as_path(), &["commit", "-q", "-m", "extra"]));
        assert!(follow.land_answer(status, &core));
        assert_eq!(follow.flights.len(), 1);

        let relisted =
            lune_waits::Patience::begun().heard("relist after stale status", &follow.pool.answers);
        assert!(matches!(relisted, super::PoolAnswer::Sited(_)));
        assert!(follow.land_answer(relisted, &core));
        assert!(
            follow
                .watches
                .active()
                .unwrap()
                .contains_key(extra.as_path())
        );
        land_all(&mut follow, &core);
    }

    #[test]
    fn verify_after_first_status_marks_a_move_heard_and_coalesces_concurrent_verifies() {
        let dir = tempfile::tempdir().unwrap();
        let root = AbsPath::canonical(dir.path()).unwrap();
        let src = root.join("src");
        let steady = root.join("steady");
        for path in [&src, &steady] {
            fs::create_dir_all(path.as_path()).unwrap();
        }
        fs::write(src.join("lib.rs").as_path(), "start\n").unwrap();
        fs::write(steady.join("lib.rs").as_path(), "steady\n").unwrap();
        assert!(git(root.as_path(), &["init", "-q", "-b", "main"]));
        assert!(git(root.as_path(), &["add", "src/lib.rs", "steady/lib.rs"]));
        assert!(git(root.as_path(), &["commit", "-q", "-m", "start"]));

        let core = core_following(&[&src, &steady]);
        let dirs = crate::core::ask(&core, crate::core::Command::Dirs).unwrap();
        let src_dir = Dir::parse(src.to_str().unwrap()).unwrap();
        let steady_dir = Dir::parse(steady.to_str().unwrap()).unwrap();
        let (wake, _woken) = mpsc::sync_channel(8);
        let (_quiet, quiet) = mpsc::sync_channel(1);
        let mut follow = super::Follow::new(wake).unwrap();
        follow.forget_stale(&dirs);
        assert!(
            follow
                .dispatch(&quiet, Duration::from_hours(1))
                .unwrap()
                .is_empty()
        );

        let sited = lune_waits::Patience::begun().heard("first siting", &follow.pool.answers);
        assert!(matches!(sited, super::PoolAnswer::Sited(_)));
        assert!(follow.land_answer(sited, &core));
        let status = next_status("first status", &mut follow, &core);

        let tree_id = follow.trees[&root].watching.id().unwrap().id();
        let inner = src.join(".git");
        let made = || assert!(git(src.as_path(), &["init", "-q", "-b", "inner"]));
        made();
        lune_waits::eventually_told(
            "top watch hears src/.git",
            || {
                fs::remove_dir_all(inner.as_path()).unwrap();
                made();
            },
            || heard_dir(&follow, tree_id, &inner).then_some(()),
        );

        assert!(follow.land_answer(status, &core));
        assert!(follow.verifying.contains_key(&src_dir));
        let verified =
            lune_waits::Patience::begun().heard("verify after move", &follow.pool.answers);
        assert!(matches!(verified, super::PoolAnswer::Verified { .. }));
        assert!(follow.land_answer(verified, &core));
        assert_eq!(follow.asked[&src_dir].why(), Some(super::Why::Heard));

        follow.request_verify(&steady_dir, Some(root.clone()), super::Why::Heard);
        follow.request_verify(&steady_dir, Some(root.clone()), super::Why::Heard);
        assert!(matches!(
            follow.verifying[&steady_dir],
            super::VerifyState::InFlight { queued: Some(_) }
        ));
        let first_verified =
            lune_waits::Patience::begun().heard("first steady verify", &follow.pool.answers);
        assert!(follow.land_answer(first_verified, &core));
        assert!(matches!(
            follow.verifying[&steady_dir],
            super::VerifyState::InFlight { queued: None }
        ));
        let second_verified =
            lune_waits::Patience::begun().heard("queued steady verify", &follow.pool.answers);
        assert!(follow.land_answer(second_verified, &core));
        assert!(!follow.verifying.contains_key(&steady_dir));
    }

    #[test]
    fn coalesced_moved_verify_preserves_heard_and_stale_verify_across_forget_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let root = AbsPath::canonical(dir.path()).unwrap();
        let src = root.join("src");
        let steady = root.join("steady");
        for path in [&src, &steady] {
            fs::create_dir_all(path.as_path()).unwrap();
        }
        fs::write(src.join("lib.rs").as_path(), "start\n").unwrap();
        fs::write(steady.join("lib.rs").as_path(), "steady\n").unwrap();
        assert!(git(root.as_path(), &["init", "-q", "-b", "main"]));
        assert!(git(root.as_path(), &["add", "src/lib.rs", "steady/lib.rs"]));
        assert!(git(root.as_path(), &["commit", "-q", "-m", "start"]));

        let core = core_following(&[&src, &steady]);
        let dirs = crate::core::ask(&core, crate::core::Command::Dirs).unwrap();
        let src_dir = Dir::parse(src.to_str().unwrap()).unwrap();
        let steady_dir = Dir::parse(steady.to_str().unwrap()).unwrap();
        let (wake, _woken) = mpsc::sync_channel(8);
        let (_quiet, quiet) = mpsc::sync_channel(1);
        let mut follow = super::Follow::new(wake).unwrap();
        follow.forget_stale(&dirs);
        assert!(
            follow
                .dispatch(&quiet, Duration::from_hours(1))
                .unwrap()
                .is_empty()
        );
        land_all(&mut follow, &core);

        assert!(git(src.as_path(), &["init", "-q", "-b", "inner"]));
        follow.request_verify(&src_dir, Some(root.clone()), super::Why::Swept);
        follow.request_verify(&src_dir, Some(root.clone()), super::Why::Heard);
        let moved_verify = lune_waits::Patience::begun()
            .heard("swept verify with queued heard", &follow.pool.answers);
        assert!(follow.land_answer(moved_verify, &core));
        assert!(!follow.verifying.contains_key(&src_dir));
        assert_eq!(follow.asked[&src_dir].why(), Some(super::Why::Heard));

        let empty_core = core_following(&[]);
        let empty = crate::core::ask(&empty_core, crate::core::Command::Dirs).unwrap();
        follow.request_verify(&steady_dir, None, super::Why::Swept);
        follow.forget_stale(&empty);
        assert!(matches!(
            follow.verifying[&steady_dir],
            super::VerifyState::Stale { queued: None }
        ));
        follow.forget_stale(&dirs);
        follow.request_verify(&steady_dir, Some(root.clone()), super::Why::Heard);
        assert!(matches!(
            follow.verifying[&steady_dir],
            super::VerifyState::Stale { queued: Some(_) }
        ));
        let stale_reply =
            lune_waits::Patience::begun().heard("stale verify after re-add", &follow.pool.answers);
        assert!(follow.land_answer(stale_reply, &core));
        assert!(!follow.asked[&steady_dir].placement_stale);
        assert!(matches!(
            follow.verifying[&steady_dir],
            super::VerifyState::InFlight { queued: None }
        ));
        let fresh_reply =
            lune_waits::Patience::begun().heard("queued verify after stale", &follow.pool.answers);
        assert!(follow.land_answer(fresh_reply, &core));
        assert!(!follow.verifying.contains_key(&steady_dir));
        assert!(!follow.asked[&steady_dir].placement_stale);
    }

    #[test]
    fn a_swept_relist_promotes_to_heard_when_watch_hears_before_relisted_siting_lands() {
        let dir = tempfile::tempdir().unwrap();
        let root = AbsPath::canonical(dir.path()).unwrap();
        let src = root.join("src");
        fs::create_dir_all(src.as_path()).unwrap();
        fs::write(src.join("lib.rs").as_path(), "start\n").unwrap();
        assert!(git(root.as_path(), &["init", "-q", "-b", "main"]));
        assert!(git(root.as_path(), &["add", "src/lib.rs"]));
        assert!(git(root.as_path(), &["commit", "-q", "-m", "start"]));

        let core = core_following(&[&src]);
        let dirs = crate::core::ask(&core, crate::core::Command::Dirs).unwrap();
        let src_dir = Dir::parse(src.to_str().unwrap()).unwrap();
        let (wake, _woken) = mpsc::sync_channel(8);
        let (_quiet, quiet) = mpsc::sync_channel(1);
        let mut follow = super::Follow::new(wake).unwrap();
        follow.forget_stale(&dirs);
        assert!(
            follow
                .dispatch(&quiet, Duration::from_hours(1))
                .unwrap()
                .is_empty()
        );
        land_all_until_swept(&mut follow, &core, &quiet);

        for was in follow.asked.values_mut() {
            was.last.as_mut().unwrap().took = Duration::ZERO;
        }
        assert!(follow.dispatch(&quiet, Duration::ZERO).unwrap().is_empty());
        let status = next_status("swept status", &mut follow, &core);
        let extra = root.join("extra");
        fs::create_dir_all(extra.as_path()).unwrap();
        fs::write(extra.join("mod.rs").as_path(), "extra\n").unwrap();
        assert!(git(root.as_path(), &["add", "extra/mod.rs"]));
        assert!(git(root.as_path(), &["commit", "-q", "-m", "extra"]));

        assert!(follow.land_answer(status, &core));
        assert_eq!(
            follow.flights[&super::Target::Tree(root.clone())].members[&src_dir].why,
            Some(super::Why::Swept)
        );
        let relisted =
            lune_waits::Patience::begun().heard("relist after swept status", &follow.pool.answers);
        assert!(matches!(relisted, super::PoolAnswer::Sited(_)));

        follow
            .asked
            .get_mut(&src_dir)
            .unwrap()
            .rerun(super::Cause::Heard, std::time::Instant::now());
        assert!(follow.land_answer(relisted, &core));
        assert_eq!(
            follow.flights[&super::Target::Tree(root.clone())].members[&src_dir].why,
            Some(super::Why::Heard)
        );
        land_all(&mut follow, &core);
    }

    #[test]
    fn a_folder_watched_only_after_its_status_was_read_is_read_again() {
        let dir = tempfile::tempdir().unwrap();
        let root = AbsPath::canonical(dir.path()).unwrap();
        let src = root.join("src");
        let file = src.join("lib.rs");
        fs::create_dir(src.as_path()).unwrap();
        fs::write(file.as_path(), "start\n").unwrap();
        assert!(git(root.as_path(), &["init", "-q", "-b", "main"]));
        assert!(git(root.as_path(), &["add", "src/lib.rs"]));
        assert!(git(root.as_path(), &["commit", "-q", "-m", "start"]));

        let core = core_following(&[&root]);
        let dirs = crate::core::ask(&core, crate::core::Command::Dirs).unwrap();
        let root_dir = Dir::parse(root.to_str().unwrap()).unwrap();
        let (wake, _woken) = mpsc::sync_channel(8);
        let (_quiet, quiet) = mpsc::sync_channel(1);
        let mut follow = super::Follow::new(wake).unwrap();
        follow.forget_stale(&dirs);
        assert!(
            follow
                .dispatch(&quiet, Duration::from_hours(1))
                .unwrap()
                .is_empty()
        );
        land_all(&mut follow, &core);

        let made_anew = || {
            fs::remove_dir_all(src.as_path()).unwrap();
            fs::create_dir(src.as_path()).unwrap();
        };
        let status = lune_waits::eventually("a status is read before src is watched", || {
            let tree_id = follow.trees[&root].watching.id().unwrap().id();
            made_anew();
            lune_waits::eventually_told("the watch hears src made anew", made_anew, || {
                heard_dir(&follow, tree_id, &src).then_some(())
            });
            follow.hear();
            let was = follow.asked.get_mut(&root_dir).unwrap();
            assert_eq!(was.why(), Some(super::Why::Heard));
            was.last.as_mut().unwrap().took = Duration::ZERO;
            assert!(
                follow
                    .dispatch(&quiet, Duration::from_hours(1))
                    .unwrap()
                    .is_empty()
            );
            let answer = lune_waits::Patience::begun().heard("git answers", &follow.pool.answers);
            if matches!(answer, super::PoolAnswer::Status(_)) {
                return Some(answer);
            }
            assert!(follow.land_answer(answer, &core));
            land_all(&mut follow, &core);
            None
        });

        fs::write(file.as_path(), "start\n").unwrap();
        assert!(follow.land_answer(status, &core));
        assert_eq!(
            follow.asked[&root_dir].why(),
            Some(super::Why::Heard),
            "a file written in src before its watch began is not left to the sweep"
        );
    }

    #[test]
    fn a_slow_worktree_holds_back_no_other_worktree_s_status() {
        let dir = tempfile::tempdir().unwrap();
        let root = AbsPath::canonical(dir.path()).unwrap();
        let (slow, fast) = (root.join("slow"), root.join("fast"));
        let released = root.join("released");
        for (at, branch) in [(&slow, "main"), (&fast, "main")] {
            fs::create_dir_all(at.as_path()).unwrap();
            assert!(git(at.as_path(), &["init", "-q", "-b", branch]));
        }
        fs::write(slow.join(".gitattributes").as_path(), "file filter=held\n").unwrap();
        fs::write(slow.join("file").as_path(), "held\n").unwrap();
        assert!(git(slow.as_path(), &["add", "."]));
        assert!(git(slow.as_path(), &["commit", "-q", "-m", "init"]));
        assert!(git(
            fast.as_path(),
            &["commit", "-q", "--allow-empty", "-m", "init"]
        ));
        let held = format!(
            "i=0; while [ ! -e '{}' ] && [ $i -lt 1200 ]; do sleep 0.05; i=$((i+1)); done; cat",
            released.display()
        );
        assert!(git(slow.as_path(), &["config", "filter.held.clean", &held]));
        let later = SystemTime::now() + Duration::from_mins(1);
        File::options()
            .write(true)
            .open(slow.join("file").as_path())
            .unwrap()
            .set_modified(later)
            .unwrap();
        let core = core_following(&[&slow, &fast]);
        let dirs = crate::core::ask(&core, crate::core::Command::Dirs).unwrap();
        let (wake, _woken) = mpsc::sync_channel(1);
        let (_quiet, quiet) = mpsc::sync_channel(1);
        let mut follow = super::Follow::new(wake).unwrap();
        let slow_flight = super::Target::Tree(slow.clone());
        let fast_flight = super::Target::Tree(fast.clone());

        follow.forget_stale(&dirs);
        assert!(
            follow
                .dispatch(&quiet, Duration::from_hours(1))
                .unwrap()
                .is_empty()
        );
        assert_eq!(follow.flights.len(), 2);
        lune_waits::eventually("the fast worktree's status lands", || {
            assert!(follow.land(&core));
            (!follow.flights.contains_key(&fast_flight)).then_some(())
        });
        assert_eq!(branch_in(&core, &fast).as_deref(), Some("main"));
        assert!(git(fast.as_path(), &["switch", "-q", "-c", "next"]));
        let fast_dir = Dir::parse(fast.to_str().unwrap()).unwrap();
        follow
            .asked
            .get_mut(&fast_dir)
            .unwrap()
            .last
            .as_mut()
            .unwrap()
            .took = Duration::ZERO;
        assert!(follow.dispatch(&quiet, Duration::ZERO).unwrap().is_empty());
        assert!(follow.flights.contains_key(&fast_flight));
        lune_waits::eventually("the fast worktree is read again", || {
            assert!(follow.land(&core));
            (!follow.flights.contains_key(&fast_flight)).then_some(())
        });
        assert_eq!(branch_in(&core, &fast).as_deref(), Some("next"));
        assert!(
            follow.flights.contains_key(&slow_flight),
            "the slow worktree's status is still held"
        );
        assert_eq!(branch_in(&core, &slow), None);

        fs::write(released.as_path(), "").unwrap();
        land_all(&mut follow, &core);
        assert_eq!(branch_in(&core, &slow).as_deref(), Some("main"));
    }

    #[test]
    fn a_commit_in_one_worktree_leaves_the_others_of_its_repository_unread() {
        let dir = tempfile::tempdir().unwrap();
        let root = AbsPath::canonical(dir.path()).unwrap();
        let (repo, linked) = (root.join("repo"), root.join("linked"));
        fs::create_dir_all(repo.as_path()).unwrap();
        assert!(git(repo.as_path(), &["init", "-q", "-b", "main"]));
        assert!(git(
            repo.as_path(),
            &["commit", "-q", "--allow-empty", "-m", "init"]
        ));
        let linked_at = linked.to_str().unwrap();
        assert!(git(
            repo.as_path(),
            &["worktree", "add", "-q", "-b", "feature", linked_at]
        ));
        let core = core_following(&[&repo, &linked]);
        let dirs = crate::core::ask(&core, crate::core::Command::Dirs).unwrap();
        let (wake, woken) = mpsc::sync_channel(1);
        let (_quiet, quiet) = mpsc::sync_channel(1);
        let mut follow = super::Follow::new(wake).unwrap();
        follow.forget_stale(&dirs);
        assert!(
            follow
                .dispatch(&quiet, Duration::from_hours(1))
                .unwrap()
                .is_empty()
        );
        land_all(&mut follow, &core);
        assert_eq!(branch_in(&core, &linked).as_deref(), Some("feature"));
        let linked_own = follow.trees[&linked].place.own.clone();
        lune_waits::goes_quiet("what made the worktrees is heard", || woken.try_recv().ok());
        clear_heard(&follow.watches, &woken);

        let heard_linked = |follow: &super::Follow, what: &str, change: &dyn Fn()| {
            let (main, linked) = (&follow.trees[&repo], &follow.trees[&linked]);
            let (main, linked) = (main.watching.id().unwrap(), linked.watching.id().unwrap());
            let mut main_heard = false;
            change();
            lune_waits::eventually_told(what, change, || {
                let heard = follow.watches.take_heard();
                main_heard |= heard.contains_tree(main);
                heard.contains_tree(linked).then_some(())
            });
            main_heard
        };
        let commit = |worktree: &AbsPath, message: &str| {
            assert!(git(
                worktree.as_path(),
                &["commit", "-q", "--allow-empty", "-m", message]
            ));
        };
        let mut main_heard =
            heard_linked(&follow, "the linked worktree hears its own commit", &|| {
                commit(&linked, "linked");
            });
        main_heard |= heard_linked(
            &follow,
            "the linked worktree hears all that came before",
            &|| fs::write(linked_own.join("lune-heard").as_path(), "").unwrap(),
        );
        assert!(
            !main_heard,
            "the main worktree's branch, upstream and bases did not move"
        );

        heard_linked(&follow, "the linked worktree hears its base move", &|| {
            commit(&repo, "main");
        });
    }

    #[test]
    fn a_worktree_hears_the_refs_its_status_reads_and_its_own_files() {
        let place = super::Place {
            top: AbsPath::from_absolute(PathBuf::from("/r/linked")).unwrap(),
            own: AbsPath::from_absolute(PathBuf::from("/r/repo/.git/worktrees/linked")).unwrap(),
            common: AbsPath::from_absolute(PathBuf::from("/r/repo/.git")).unwrap(),
        };
        let wanted = super::WantedRefs::Only(super::ReadRefs::of(BTreeSet::from([
            "refs/heads/feature".to_owned(),
            "refs/remotes/origin/feature/x".to_owned(),
        ])));
        let linked = super::RefFilter::of(&place, wanted.clone());
        let main = super::RefFilter::of(
            &super::Place {
                top: AbsPath::from_absolute(PathBuf::from("/r/repo")).unwrap(),
                own: place.common.clone(),
                common: place.common.clone(),
            },
            wanted,
        );
        let hears = |filter: &super::RefFilter, path: &str| filter.hears(Path::new(path));
        for heard in [
            "/r/repo/.git/refs",
            "/r/repo/.git/refs/heads/feature",
            "/r/repo/.git/refs/remotes/origin",
            "/r/repo/.git/refs/remotes/origin/feature",
            "/r/repo/.git/refs/remotes/origin/feature/x",
            "/r/repo/.git/packed-refs",
            "/r/repo/.git/config",
            "/r/repo/.git/worktrees/linked/HEAD",
            "/r/repo/.git/worktrees/linked/index.lock",
            "/r/linked/src",
        ] {
            assert!(hears(&linked, heard), "{heard}");
        }
        for unheard in [
            "/r/repo/.git/refs/heads/main",
            "/r/repo/.git/refs/heads/feature.lock",
            "/r/repo/.git/refs/heads/feature-2",
            "/r/repo/.git/refs/remotes/origin/feat",
            "/r/repo/.git/refs/stash",
            "/r/repo/.git/HEAD",
            "/r/repo/.git/index.lock",
            "/r/repo/.git/packed-refs.lock",
            "/r/repo/.git/config.lock",
            "/r/repo/.git/ORIG_HEAD",
            "/r/repo/.git/COMMIT_EDITMSG",
        ] {
            assert!(!hears(&linked, unheard), "{unheard}");
        }
        assert!(hears(&main, "/r/repo/.git/index"));
        assert!(hears(&main, "/r/repo/.git/HEAD"));
        assert!(!hears(&main, "/r/repo/.git/packed-refs.lock"));
        assert!(!hears(&main, "/r/repo/.git/refs/heads/main"));
        let all = super::RefFilter::of(&place, super::WantedRefs::All);
        assert!(hears(&all, "/r/repo/.git/refs/heads/main"));
    }

    fn placing_of(dir: &str) -> (super::Placing, Option<super::Listing>) {
        match place(dir) {
            super::PlaceOutcome::In(found) => {
                let listing = super::Listing::of(&found);
                let stamp = found.stamp();
                (
                    super::Placing::In {
                        place: found,
                        stamp,
                    },
                    Some(listing),
                )
            }
            super::PlaceOutcome::Outside => (super::Placing::Outside, None),
            super::PlaceOutcome::Unanswered => (super::Placing::Unanswered, None),
        }
    }

    struct SpawnGuard {
        _test_lock: std::sync::MutexGuard<'static, ()>,
        scope: PathBuf,
    }

    impl SpawnGuard {
        fn start(scope: &AbsPath) -> Self {
            let lock = super::SPAWN_TEST_LOCK
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let scope = scope.as_path().to_path_buf();
            let mut log = super::SPAWN_LOG
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *log = Some(super::SpawnLog {
                scope: scope.clone(),
                total: 0,
                coordinator: 0,
                by_command: BTreeMap::new(),
            });
            drop(log);
            SpawnGuard {
                _test_lock: lock,
                scope,
            }
        }

        fn reset(&self) {
            let mut log = super::SPAWN_LOG
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *log = Some(super::SpawnLog {
                scope: self.scope.clone(),
                total: 0,
                coordinator: 0,
                by_command: BTreeMap::new(),
            });
        }

        fn snapshot(&self) -> (usize, usize, BTreeMap<String, usize>) {
            let log = super::SPAWN_LOG
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let log = log.as_ref().expect("spawn log active");
            assert_eq!(log.scope, self.scope);
            (log.total, log.coordinator, log.by_command.clone())
        }
    }

    impl Drop for SpawnGuard {
        fn drop(&mut self) {
            let mut log = super::SPAWN_LOG
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *log = None;
        }
    }

    fn measure_span<T>(work: impl FnOnce() -> T) -> (T, Duration) {
        let started = std::time::Instant::now();
        let value = work();
        let took = std::time::Instant::now().saturating_duration_since(started);
        (value, took)
    }

    fn build_feature_worktrees(root: &AbsPath, count: usize) -> Vec<AbsPath> {
        let main_repo = root.join("main");
        fs::create_dir_all(main_repo.as_path()).unwrap();
        assert!(git(main_repo.as_path(), &["init", "-q", "-b", "main"]));
        fs::write(main_repo.join("base.txt").as_path(), "line1\nline2\n").unwrap();
        assert!(git(main_repo.as_path(), &["add", "base.txt"]));
        assert!(git(main_repo.as_path(), &["commit", "-q", "-m", "init"]));
        let mut worktrees = Vec::with_capacity(count);
        for index in 0..count {
            let wt = root.join(format!("wt-{index:02}"));
            let branch = format!("feat-{index:02}");
            assert!(git(
                main_repo.as_path(),
                &["worktree", "add", "-q", "-b", &branch, wt.to_str().unwrap()]
            ));
            fs::write(
                wt.join(format!("file-{index:02}.txt")).as_path(),
                format!("feature {index}\n"),
            )
            .unwrap();
            assert!(git(wt.as_path(), &["add", "."]));
            assert!(git(wt.as_path(), &["commit", "-q", "-m", "feature"]));
            worktrees.push(wt);
        }
        worktrees
    }

    #[test]
    fn cached_head_changed_matches_uncached_across_worktree_states() {
        let dir = tempfile::tempdir().unwrap();
        let root = AbsPath::canonical(dir.path()).unwrap();
        let repo = root.join("repo");
        fs::create_dir_all(repo.as_path()).unwrap();
        assert!(git(repo.as_path(), &["init", "-q", "-b", "main"]));
        fs::write(repo.join("a.txt").as_path(), "one\ntwo\n").unwrap();
        assert!(git(repo.as_path(), &["add", "a.txt"]));
        assert!(git(repo.as_path(), &["commit", "-q", "-m", "base"]));

        let clean_wt = root.join("clean");
        assert!(git(
            repo.as_path(),
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feat-clean",
                clean_wt.to_str().unwrap()
            ]
        ));
        fs::write(clean_wt.join("a.txt").as_path(), "one\ntwo\nthree\n").unwrap();
        assert!(git(clean_wt.as_path(), &["add", "a.txt"]));
        assert!(git(clean_wt.as_path(), &["commit", "-q", "-m", "clean"]));

        let dirty_wt = root.join("dirty");
        assert!(git(
            repo.as_path(),
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feat-dirty",
                dirty_wt.to_str().unwrap()
            ]
        ));
        fs::write(dirty_wt.join("a.txt").as_path(), "one\nchanged\n").unwrap();

        let detached_wt = root.join("detached");
        assert!(git(
            repo.as_path(),
            &[
                "worktree",
                "add",
                "-q",
                "--detach",
                detached_wt.to_str().unwrap()
            ]
        ));

        let rebase_wt = root.join("rebase");
        assert!(git(
            repo.as_path(),
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feat-rebase",
                rebase_wt.to_str().unwrap()
            ]
        ));
        fs::write(rebase_wt.join("a.txt").as_path(), "one\ntwo\nrebase\n").unwrap();
        assert!(git(rebase_wt.as_path(), &["add", "a.txt"]));
        assert!(git(rebase_wt.as_path(), &["commit", "-q", "-m", "rebase"]));
        let rebase_place = place(rebase_wt.to_str().unwrap()).unwrap_in();
        assert!(git(
            rebase_wt.as_path(),
            &["checkout", "-q", "--detach", "HEAD"]
        ));
        let rebase_merge = rebase_place.own.join("rebase-merge");
        fs::create_dir_all(rebase_merge.as_path()).unwrap();
        fs::write(
            rebase_merge.join("head-name").as_path(),
            "refs/heads/feat-rebase\n",
        )
        .unwrap();

        let no_default = root.join("no-default");
        fs::create_dir_all(no_default.as_path()).unwrap();
        assert!(git(no_default.as_path(), &["init", "-q", "-b", "topic"]));
        fs::write(no_default.join("b.txt").as_path(), "hello\n").unwrap();
        assert!(git(no_default.as_path(), &["add", "b.txt"]));
        assert!(git(no_default.as_path(), &["commit", "-q", "-m", "topic"]));

        let cache = super::StatusCache::default();

        for (wt, branch, clean, is_rebasing) in [
            (&clean_wt, "feat-clean", true, false),
            (&dirty_wt, "feat-dirty", false, false),
            (&rebase_wt, "feat-rebase", true, true),
            (&no_default, "topic", true, false),
        ] {
            let wt_dir = Dir::parse(wt.to_str().unwrap()).unwrap();
            let placed = place(wt.to_str().unwrap()).unwrap_in();
            let oid = head_oid(&wt_dir).unwrap();
            let expected = head_changed(&wt_dir, branch).unwrap();
            let ctx = super::CountContext {
                common: Some(&placed.common),
                own: Some(&placed.own),
                cache: Some(&cache),
                refs_gen: Some(1),
                head_oid: Some(oid.as_str()),
                clean,
                is_rebasing,
            };
            let first = super::head_changed_with_cache(&wt_dir, branch, ctx).unwrap();
            let second = super::head_changed_with_cache(&wt_dir, branch, ctx).unwrap();
            assert_eq!(first, expected, "first cached call for {branch}");
            assert_eq!(second, expected, "second cached call for {branch}");
        }

        let detached_dir = Dir::parse(detached_wt.to_str().unwrap()).unwrap();
        let detached_place = place(detached_wt.to_str().unwrap()).unwrap_in();
        let uncached = status(&detached_dir, PlacedKind::In, Some(&detached_place.common)).unwrap();
        let cached = super::status_with_cache(
            &detached_dir,
            PlacedKind::In,
            Some(&detached_place.common),
            Some(&detached_place.own),
            Some(&cache),
            Some(1),
        )
        .unwrap();
        assert_eq!(cached.status, uncached.status);
        assert_eq!(cached.refs, uncached.refs);
        assert_eq!(cached.uncounted, uncached.uncounted);
    }

    fn due_for_single_sweep(
        follow: &mut super::Follow,
    ) -> (Duration, BTreeMap<Dir, std::time::Instant>) {
        let min_ended = follow
            .asked
            .values()
            .map(|was| was.last.as_ref().unwrap().ended)
            .min()
            .unwrap();
        let sweep = [
            Duration::from_hours(1),
            Duration::from_secs(60),
            Duration::from_secs(10),
        ]
        .into_iter()
        .find(|&candidate| min_ended.checked_sub(candidate).is_some())
        .expect("monotonic clock has at least 10s of headroom");
        for was in follow.asked.values_mut() {
            let last = was.last.as_mut().unwrap();
            last.ended = last.ended.checked_sub(sweep).unwrap();
            last.took = Duration::ZERO;
        }
        let previous_ends = follow
            .asked
            .iter()
            .map(|(dir, was)| (dir.clone(), was.last.as_ref().unwrap().ended))
            .collect();
        (sweep, previous_ends)
    }

    #[test]
    fn steady_state_sweep_runs_no_git_on_coordinator_and_deduplicates_subprocesses() {
        let dir = tempfile::tempdir().unwrap();
        let root = AbsPath::canonical(dir.path()).unwrap();
        let worktree_count = 8usize;
        let worktrees = build_feature_worktrees(&root, worktree_count);
        let refs: Vec<&AbsPath> = worktrees.iter().collect();
        let core = core_following(&refs);
        let dirs = crate::core::ask(&core, crate::core::Command::Dirs).unwrap();
        let handle = std::thread::Builder::new()
            .name("git".to_owned())
            .spawn(move || {
                let guard = SpawnGuard::start(&root);
                let (wake, _woken) = mpsc::sync_channel(16);
                let (_quiet, quiet) = mpsc::sync_channel(1);
                let mut follow = super::Follow::new(wake).unwrap();
                follow.forget_stale(&dirs);
                lune_waits::eventually("initial sweep completes", || {
                    let _ = follow.dispatch(&quiet, Duration::from_hours(1));
                    assert!(follow.land(&core));
                    (follow.flights.is_empty()
                        && follow.verifying.is_empty()
                        && follow
                            .asked
                            .values()
                            .all(|was| matches!(was.placed, Placed::In(_)) && was.last.is_some()))
                    .then_some(())
                });

                guard.reset();
                let (sweep, previous_ends) = due_for_single_sweep(&mut follow);
                lune_waits::eventually("steady-state sweep completes", || {
                    let _ = follow.dispatch(&quiet, sweep);
                    assert!(follow.land(&core));
                    (follow.flights.is_empty()
                        && follow.verifying.is_empty()
                        && follow.asked.iter().all(|(dir, was)| {
                            was.last.as_ref().unwrap().ended > previous_ends[dir]
                        }))
                    .then_some(())
                });
                guard.snapshot()
            })
            .unwrap();

        let (total, coordinator, by_command) = handle.join().unwrap();
        assert_eq!(
            coordinator, 0,
            "coordinator thread must spawn zero git processes in steady state, saw {by_command:?}"
        );
        assert!(
            total <= worktree_count * 2,
            "steady-state clean sweep must spawn <= 2N ({}) git processes, saw {total} ({by_command:?})",
            worktree_count * 2
        );
        assert_eq!(
            by_command.get("rev-parse").copied().unwrap_or(0),
            0,
            "steady-state sweep must skip git rev-parse"
        );
        assert_eq!(
            by_command.get("merge-base").copied().unwrap_or(0),
            0,
            "steady-state sweep must skip git merge-base"
        );
        assert_eq!(
            by_command.get("diff-index").copied().unwrap_or(0),
            0,
            "steady-state clean sweep must skip git diff-index"
        );
        assert!(
            by_command.get("for-each-ref").copied().unwrap_or(0) <= 1,
            "steady-state sweep must share per-repo for-each-ref snapshot, saw {by_command:?}"
        );
    }

    #[test]
    fn benchmark_thirty_two_feature_worktrees_sweep_and_refresh() {
        let dir = tempfile::tempdir().unwrap();
        let root = AbsPath::canonical(dir.path()).unwrap();
        let worktree_count = 32usize;
        let worktrees = build_feature_worktrees(&root, worktree_count);
        let refs: Vec<&AbsPath> = worktrees.iter().collect();
        let core = core_following(&refs);
        let dirs = crate::core::ask(&core, crate::core::Command::Dirs).unwrap();
        let core_for_sweep = core.clone();
        let root_for_sweep = root.clone();
        let sweep_handle = std::thread::Builder::new()
            .name("git".to_owned())
            .spawn(move || {
                let guard = SpawnGuard::start(&root_for_sweep);
                let (wake, _woken) = mpsc::sync_channel(64);
                let (_quiet, quiet) = mpsc::sync_channel(1);
                let mut follow = super::Follow::new(wake).unwrap();
                follow.forget_stale(&dirs);
                lune_waits::eventually("initial 32-worktree sweep lands", || {
                    let _ = follow.dispatch(&quiet, Duration::from_hours(1));
                    assert!(follow.land(&core_for_sweep));
                    (follow.flights.is_empty()
                        && follow.verifying.is_empty()
                        && follow
                            .asked
                            .values()
                            .all(|was| matches!(was.placed, Placed::In(_)) && was.last.is_some()))
                    .then_some(())
                });

                guard.reset();
                let (sweep, previous_ends) = due_for_single_sweep(&mut follow);
                let ((), sweep_duration) = measure_span(|| {
                    lune_waits::eventually("steady-state 32-worktree sweep lands", || {
                        let _ = follow.dispatch(&quiet, sweep);
                        assert!(follow.land(&core_for_sweep));
                        (follow.flights.is_empty()
                            && follow.verifying.is_empty()
                            && follow.asked.iter().all(|(dir, was)| {
                                was.last.as_ref().unwrap().ended > previous_ends[dir]
                            }))
                        .then_some(())
                    });
                });
                let snapshot = guard.snapshot();
                (sweep_duration, snapshot)
            })
            .unwrap();

        let (sweep_duration, (total, coordinator, by_command)) = sweep_handle.join().unwrap();
        assert_eq!(coordinator, 0);
        assert!(total < worktree_count * 3);

        let (wake, woken) = mpsc::sync_channel(64);
        let refresher =
            super::follow(core.clone(), wake, woken, Duration::from_millis(500)).unwrap();
        let target_dirs: Vec<Dir> = worktrees
            .iter()
            .map(|wt| Dir::parse(wt.to_str().unwrap()).unwrap())
            .collect();
        lune_waits::eventually("all 32 worktrees published", || {
            let host = crate::core::ask(&core, crate::core::Command::HostAll)?.to_api(None);
            (host.git_statuses.len() == worktree_count).then_some(())
        });

        let mut refresh_latencies = Vec::with_capacity(20);
        for wt_dir in target_dirs.iter().take(20) {
            let (_, latency) = measure_span(|| refreshed(&refresher, wt_dir));
            refresh_latencies.push(latency);
        }
        refresh_latencies.sort();
        let p95_index = (refresh_latencies.len() * 95) / 100;
        let p95_latency = refresh_latencies[p95_index.min(refresh_latencies.len() - 1)];

        eprintln!(
            "benchmark_32_worktrees: sweep_ms={} refresh_p95_ms={} git_spawns_total={} coordinator_spawns={} by_command={by_command:?}",
            sweep_duration.as_millis(),
            p95_latency.as_millis(),
            total,
            coordinator,
        );
    }

    #[test]
    fn batch_stack_merge_tree_commit_tree_and_replacing_lease_pushes() {
        let scratch_dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(scratch_dir.path()).unwrap();
        let origin = root.join("origin.git");
        let work = root.join("work");
        fs::create_dir(&origin).unwrap();
        scratch(&origin, &["init", "--bare", "-q", "-b", "main"]).unwrap();
        let origin_str = origin.to_str().unwrap();
        scratch(&root, &["clone", "-q", origin_str, work.to_str().unwrap()]).unwrap();
        scratch(&work, &["config", "user.name", "t"]).unwrap();
        scratch(&work, &["config", "user.email", "t@t"]).unwrap();

        fs::write(work.join("base.txt"), "v1\n").unwrap();
        scratch(&work, &["add", "base.txt"]).unwrap();
        scratch(&work, &["commit", "-q", "-m", "base v1"]).unwrap();
        scratch(&work, &["push", "-q", "-u", "origin", "main"]).unwrap();

        scratch(&work, &["switch", "-q", "-c", "feat-a"]).unwrap();
        fs::write(work.join("a.txt"), "from a\n").unwrap();
        scratch(&work, &["add", "a.txt"]).unwrap();
        scratch(&work, &["commit", "-q", "-m", "add a"]).unwrap();
        scratch(&work, &["push", "-q", "-u", "origin", "feat-a"]).unwrap();
        let work_dir = Dir::parse(work.to_str().unwrap()).unwrap();
        let head_a = super::head_oid(&work_dir).unwrap();

        scratch(&work, &["switch", "-q", "-c", "feat-b", "main"]).unwrap();
        fs::write(work.join("b.txt"), "from b\n").unwrap();
        scratch(&work, &["add", "b.txt"]).unwrap();
        scratch(&work, &["commit", "-q", "-m", "add b"]).unwrap();
        let head_b = super::head_oid(&work_dir).unwrap();

        scratch(&work, &["switch", "-q", "-c", "feat-conflict", "main"]).unwrap();
        fs::write(work.join("a.txt"), "conflicting a\n").unwrap();
        scratch(&work, &["add", "a.txt"]).unwrap();
        scratch(&work, &["commit", "-q", "-m", "conflict a"]).unwrap();
        let head_conflict = super::head_oid(&work_dir).unwrap();

        scratch(&work, &["switch", "-q", "main"]).unwrap();
        fs::write(work.join("base.txt"), "v2\n").unwrap();
        scratch(&work, &["add", "base.txt"]).unwrap();
        scratch(&work, &["commit", "-q", "-m", "base v2"]).unwrap();
        scratch(&work, &["push", "-q", "origin", "main"]).unwrap();
        let main_v2 = super::head_oid(&work_dir).unwrap();

        scratch(&work, &["switch", "-q", "feat-a"]).unwrap();

        let mb_a = super::merge_base(&work_dir, &main_v2, &head_a).unwrap();
        let tree_a = super::merge_tree(&work_dir, &mb_a, &main_v2, &head_a)
            .unwrap()
            .expect("feat-a merges cleanly onto main v2");
        let stack_a = super::commit_tree(&work_dir, &tree_a, &main_v2, "stack a").unwrap();

        let mb_b = super::merge_base(&work_dir, &main_v2, &head_b).unwrap();
        let tree_b = super::merge_tree(&work_dir, &mb_b, &stack_a, &head_b)
            .unwrap()
            .expect("feat-b merges cleanly onto stack_a");
        let stack_ab = super::commit_tree(&work_dir, &tree_b, &stack_a, "stack b").unwrap();
        assert_eq!(
            super::commit_subject(&work_dir, &stack_ab).unwrap(),
            "stack b"
        );

        let mb_c = super::merge_base(&work_dir, &main_v2, &head_conflict).unwrap();
        assert_eq!(
            super::merge_tree(&work_dir, &mb_c, &stack_ab, &head_conflict).unwrap(),
            None,
            "conflicting rider must return Ok(None)"
        );

        let branch_a = super::ShortBranch::parse("feat-a").unwrap();
        assert!(super::tip_seen_by_branch(&work_dir, &branch_a, &head_a, &head_a).unwrap());
        assert!(
            !super::tip_seen_by_branch(&work_dir, &branch_a, &head_a, &head_b).unwrap(),
            "commit on another branch is not seen by feat-a"
        );
        assert!(
            super::push_oid_force_with_lease(&work_dir, &branch_a, &head_b, &stack_ab, None)
                .is_err(),
            "push_oid_force_with_lease must refuse when local HEAD moved"
        );
        super::push_oid_force_with_lease(&work_dir, &branch_a, &head_a, &stack_ab, None).unwrap();
        assert_eq!(
            super::head_oid(&work_dir).unwrap(),
            head_a,
            "pushing stacked oid must not move local branch"
        );
        let remote_a = || {
            let out = scratch(
                &root,
                &["--git-dir", origin_str, "rev-parse", "refs/heads/feat-a"],
            )
            .unwrap();
            let text = String::from_utf8(out).unwrap();
            super::GitOid::parse(text.trim()).unwrap()
        };
        assert_eq!(remote_a(), stack_ab);

        assert!(
            super::push_oid_force_with_lease(&work_dir, &branch_a, &head_a, &stack_a, None)
                .is_err()
        );
        super::push_oid_force_with_lease(&work_dir, &branch_a, &head_a, &stack_a, Some(&stack_ab))
            .unwrap();
        assert_eq!(remote_a(), stack_a);

        let restored =
            super::push_if_ahead_replacing(&work_dir, &branch_a, Some(&stack_a), false).unwrap();
        assert_eq!(restored, head_a);
        assert_eq!(remote_a(), head_a);
    }

    #[test]
    fn push_failure_preserves_ssh_cause_before_could_not_read_from_remote_repository() {
        let failed = std::process::Command::new("false").status().unwrap();

        let unanswered = b"ssh: connect to host github.com port 22: Connection timed out\nfatal: Could not read from remote repository.\n";
        let unanswered_reason = push_failure(unanswered, failed);
        assert_eq!(
            unanswered_reason,
            "ssh: connect to host github.com port 22: Connection timed out; fatal: Could not read from remote repository."
        );
        assert!(lune_domain::flows::is_network_failure(&unanswered_reason));

        let with_warning = b"Warning: Permanently added 'github.com' (ED25519) to the list of known hosts.\nssh: connect to host github.com port 22: Connection refused\nfatal: Could not read from remote repository.\n";
        let warning_reason = push_failure(with_warning, failed);
        assert_eq!(
            warning_reason,
            "ssh: connect to host github.com port 22: Connection refused; fatal: Could not read from remote repository."
        );
        assert!(lune_domain::flows::is_network_failure(&warning_reason));

        let refused_key = b"git@github.com: Permission denied (publickey).\nfatal: Could not read from remote repository.\n";
        let refused_reason = push_failure(refused_key, failed);
        assert_eq!(
            refused_reason,
            "git@github.com: Permission denied (publickey).; fatal: Could not read from remote repository."
        );
        assert!(!lune_domain::flows::is_network_failure(&refused_reason));

        let warning_and_refused = b"Warning: Permanently added 'github.com' (ED25519) to the list of known hosts.\ngit@github.com: Permission denied (publickey).\nfatal: Could not read from remote repository.\n";
        let warning_refused_reason = push_failure(warning_and_refused, failed);
        assert_eq!(
            warning_refused_reason,
            "git@github.com: Permission denied (publickey).; fatal: Could not read from remote repository."
        );
        assert!(!lune_domain::flows::is_network_failure(
            &warning_refused_reason
        ));

        let bare_fatal = b"fatal: Could not read from remote repository.\n";
        assert!(!lune_domain::flows::is_network_failure(&push_failure(
            bare_fatal, failed
        )));

        let dual_stack_refused = b"ssh: connect to host github.com port 22: Network is unreachable\ngit@github.com: Permission denied (publickey).\nfatal: Could not read from remote repository.\n";
        let dual_stack_reason = push_failure(dual_stack_refused, failed);
        assert_eq!(
            dual_stack_reason,
            "git@github.com: Permission denied (publickey).; fatal: Could not read from remote repository."
        );
        assert!(!lune_domain::flows::is_network_failure(&dual_stack_reason));

        let identity_warning_timeout = b"Warning: Identity file /nonexistent not accessible: No such file or directory.\nssh: connect to host github.com port 22: Connection timed out\nfatal: Could not read from remote repository.\n";
        let identity_timeout_reason = push_failure(identity_warning_timeout, failed);
        assert_eq!(
            identity_timeout_reason,
            "ssh: connect to host github.com port 22: Connection timed out; fatal: Could not read from remote repository."
        );
        assert!(lune_domain::flows::is_network_failure(
            &identity_timeout_reason
        ));

        let host_key_changed = b"@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@\n@    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @\n@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@\nHost key verification failed.\nfatal: Could not read from remote repository.\n";
        let host_key_reason = push_failure(host_key_changed, failed);
        assert_eq!(
            host_key_reason,
            "Host key verification failed.; fatal: Could not read from remote repository."
        );
        assert!(!lune_domain::flows::is_network_failure(&host_key_reason));
    }

    #[test]
    fn retried_push_checks_arrived_head_without_repushing_and_preserves_lease_when_unarrived() {
        let scratch_dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(scratch_dir.path()).unwrap();
        let origin = root.join("origin.git");
        let work = root.join("work");
        let other = root.join("other");
        fs::create_dir(&origin).unwrap();
        scratch(&origin, &["init", "--bare", "-q", "-b", "main"]).unwrap();
        let origin_str = origin.to_str().unwrap();
        scratch(&root, &["clone", "-q", origin_str, work.to_str().unwrap()]).unwrap();
        let work_dir = Dir::parse(work.to_str().unwrap()).unwrap();

        fs::write(work.join("README"), "v1\n").unwrap();
        scratch(&work, &["add", "README"]).unwrap();
        scratch(&work, &["commit", "-q", "-m", "initial"]).unwrap();
        scratch(&work, &["push", "-q", "-u", "origin", "main"]).unwrap();
        scratch(&work, &["switch", "-q", "-c", "feat"]).unwrap();
        fs::write(work.join("feat.txt"), "v1\n").unwrap();
        scratch(&work, &["add", "feat.txt"]).unwrap();
        scratch(&work, &["commit", "-q", "-m", "feat v1"]).unwrap();
        scratch(&work, &["push", "-q", "-u", "origin", "feat"]).unwrap();
        let old_oid = head_oid(&work_dir).unwrap();
        let feat_branch = ShortBranch::parse("feat").unwrap();

        scratch(&root, &["clone", "-q", origin_str, other.to_str().unwrap()]).unwrap();
        scratch(&other, &["switch", "-q", "feat"]).unwrap();

        fs::write(work.join("feat.txt"), "v2\n").unwrap();
        scratch(&work, &["add", "feat.txt"]).unwrap();
        scratch(&work, &["commit", "-q", "--amend", "-m", "feat v2"]).unwrap();
        let rebased_oid = head_oid(&work_dir).unwrap();
        assert_ne!(rebased_oid, old_oid);

        scratch(
            &work,
            &[
                "push",
                "-q",
                "origin",
                &format!("{rebased_oid}:refs/heads/feat-tmp"),
            ],
        )
        .unwrap();
        scratch(
            &root,
            &[
                "--git-dir",
                origin_str,
                "update-ref",
                "refs/heads/feat",
                rebased_oid.as_str(),
            ],
        )
        .unwrap();
        scratch(
            &root,
            &[
                "--git-dir",
                origin_str,
                "update-ref",
                "-d",
                "refs/heads/feat-tmp",
            ],
        )
        .unwrap();
        assert_eq!(
            super::commit_oid(&work_dir, "refs/remotes/origin/feat").unwrap(),
            Some(old_oid.clone()),
            "local tracking ref still holds pre-push oid"
        );

        let hook = origin.join("hooks/pre-receive");
        fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
        }

        let arrived = super::push_force_with_lease_replacing(
            &work_dir,
            &feat_branch,
            &rebased_oid,
            None,
            true,
        )
        .unwrap();
        assert_eq!(arrived, rebased_oid);
        assert_eq!(
            super::commit_oid(&work_dir, "refs/remotes/origin/feat").unwrap(),
            Some(rebased_oid.clone()),
            "arrived retry updates local tracking ref"
        );

        fs::remove_file(&hook).unwrap();

        fs::write(work.join("feat.txt"), "v3\n").unwrap();
        scratch(&work, &["add", "feat.txt"]).unwrap();
        scratch(&work, &["commit", "-q", "--amend", "-m", "feat v3"]).unwrap();
        let local_v3 = head_oid(&work_dir).unwrap();

        fs::write(other.join("other.txt"), "diverged\n").unwrap();
        scratch(&other, &["add", "other.txt"]).unwrap();
        scratch(&other, &["commit", "-q", "-m", "other push"]).unwrap();
        scratch(&other, &["push", "-q", "--force", "origin", "feat"]).unwrap();

        let stale =
            super::push_force_with_lease_replacing(&work_dir, &feat_branch, &local_v3, None, true);
        assert!(
            matches!(stale, Err(super::PushRejection::Stale { .. })),
            "retried push must keep original lease and reject diverged remote: {stale:?}"
        );
    }

    fn status_file(path: &str, state: super::FileState) -> super::WorktreeFile {
        super::WorktreeFile {
            path: path.to_owned(),
            state,
        }
    }

    #[test]
    fn a_status_reads_its_branch_and_each_file_in_path_order() {
        use super::FileState::{PartlyStaged, Staged, Unstaged, Untracked};

        let old = "1".repeat(40);
        let new = "2".repeat(40);
        let mut raw = Vec::new();
        for record in [
            format!("# branch.oid {old}"),
            "# branch.head feat/porcelain".to_owned(),
            "# branch.upstream origin/feat/porcelain".to_owned(),
            "# branch.ab +3 -2".to_owned(),
            "# stash 1".to_owned(),
            format!("1 A. N... 000000 100644 100644 {old} {new} added.rs"),
            format!("1 .D N... 100644 100644 000000 {old} {old} deleted.rs"),
            format!("1 .M N... 100644 100644 100644 {old} {old} dir with spaces/caf\u{e9}.rs"),
            format!("1 MM N... 100644 100644 100644 {old} {new} partly.rs"),
            format!("1 M. N... 100644 100644 100644 {old} {new} staged.rs"),
            format!("u UU N... 100644 100644 100644 100644 {old} {new} {new} a conflict.txt"),
            "? new dir/".to_owned(),
            "? new file.txt".to_owned(),
        ] {
            raw.extend_from_slice(record.as_bytes());
            raw.push(0);
        }
        raw.extend_from_slice(b"? raw/\xffbytes.txt\0");

        let super::HeadAndFiles {
            commit,
            branch,
            files,
        } = super::parse_head_and_files(&raw).unwrap();
        assert_eq!(
            commit.as_ref().map(super::GitOid::as_str),
            Some(old.as_str())
        );
        assert_eq!(
            branch,
            Some(super::BranchStatus {
                name: "feat/porcelain".to_owned(),
                upstream: Some(super::Divergence {
                    ahead: 3,
                    behind: 2
                }),
            })
        );
        assert_eq!(
            files,
            [
                status_file("a conflict.txt", PartlyStaged),
                status_file("added.rs", Staged),
                status_file("deleted.rs", Unstaged),
                status_file("dir with spaces/caf\u{e9}.rs", Unstaged),
                status_file("partly.rs", PartlyStaged),
                status_file("staged.rs", Staged),
                status_file("new dir/", Untracked),
                status_file("new file.txt", Untracked),
                status_file("raw/\u{fffd}bytes.txt", Untracked),
            ]
        );
    }

    #[test]
    fn a_status_that_does_not_read_is_refused() {
        for unread in [
            "",
            "? new\0",
            "# branch.head \0",
            "# branch.head main\0# branch.ab +1\0",
            "# branch.head main\0# branch.ab +? -?\0",
            "# branch.head main\0? \0",
            "# branch.head main\0! ignored\0",
            "# branch.head main\x001 .. N... 100644 100644 100644 1111 2222 a.rs\0",
            "# branch.head main\x001 M. N... 100644 100644 100644 1111 2222 \0",
            "# branch.head main\x001 M. N... 100644 100644 100644 1111 a.rs\0",
            "# branch.head main\x002 R. N... 100644 100644 100644 1111 2222 R100 b.rs\0a.rs\0",
        ] {
            let unread = format!("# branch.oid (initial)\0{unread}");
            assert!(
                super::parse_head_and_files(unread.as_bytes()).is_err(),
                "{unread:?}"
            );
        }
        let on_main = |oid: &str| {
            let raw = format!("{oid}# branch.head main\0");
            super::parse_head_and_files(raw.as_bytes()).map(|read| read.commit)
        };
        assert_eq!(on_main("# branch.oid (initial)\0"), Ok(None));
        assert!(on_main("").is_err());
        assert!(on_main("# branch.oid 1111\0").is_err());
    }

    #[test]
    fn worktree_status_and_files_collapse_nested_untracked_dir_and_stage_it() {
        let holder = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(holder.path()).unwrap();
        scratch(&root, &["init", "-q", "-b", "main"]).unwrap();
        let dir = Dir::parse(root.to_str().unwrap()).unwrap();

        fs::write(root.join("README.md"), "init\n").unwrap();
        scratch(&root, &["add", "README.md"]).unwrap();
        scratch(&root, &["commit", "-q", "-m", "initial"]).unwrap();

        let nested = root.join("bulk_untracked");
        for group in 0..10 {
            let sub = nested.join(format!("sub_{group:02}"));
            fs::create_dir_all(&sub).unwrap();
            for item in 0..20 {
                fs::write(sub.join(format!("file_{item:02}.txt")), "payload\n").unwrap();
            }
        }

        let expected = [status_file("bulk_untracked/", super::FileState::Untracked)];
        let status = super::worktree_status(&dir).unwrap();
        assert_eq!(status.branch.as_deref(), Some("main"));
        assert_eq!(status.files, expected);
        assert_eq!(super::worktree_files(&dir).unwrap(), expected);

        let target = super::StageTarget::Paths(
            super::StagePaths::parse(vec!["bulk_untracked/".to_owned()]).unwrap(),
        );
        super::change_stage(&dir, &target, super::StageChange::Stage).unwrap();

        let staged_files = super::worktree_files(&dir).unwrap();
        assert_eq!(staged_files.len(), 200);
        assert!(
            staged_files
                .iter()
                .all(|file| file.state == super::FileState::Staged
                    && file.path.starts_with("bulk_untracked/"))
        );
    }

    #[test]
    fn worktree_status_reads_unborn_detached_and_diverged_branches() {
        let holder = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(holder.path()).unwrap();
        let origin = root.join("origin.git");
        let work = root.join("work");
        let other = root.join("other");
        fs::create_dir(&origin).unwrap();
        scratch(&origin, &["init", "--bare", "-q", "-b", "main"]).unwrap();

        let unborn_path = root.join("unborn");
        fs::create_dir(&unborn_path).unwrap();
        scratch(&unborn_path, &["init", "-q", "-b", "fresh"]).unwrap();
        let unborn_dir = Dir::parse(unborn_path.to_str().unwrap()).unwrap();
        let unborn_status = super::worktree_status(&unborn_dir).unwrap();
        assert_eq!(unborn_status.branch.as_deref(), Some("fresh"));
        assert_eq!(unborn_status.upstream, None);

        let origin_str = origin.to_str().unwrap();
        scratch(&root, &["clone", "-q", origin_str, work.to_str().unwrap()]).unwrap();
        let work_dir = Dir::parse(work.to_str().unwrap()).unwrap();
        fs::write(work.join("base.txt"), "v1\n").unwrap();
        scratch(&work, &["add", "base.txt"]).unwrap();
        scratch(&work, &["commit", "-q", "-m", "base"]).unwrap();
        scratch(&work, &["push", "-q", "-u", "origin", "main"]).unwrap();

        scratch(&root, &["clone", "-q", origin_str, other.to_str().unwrap()]).unwrap();
        fs::write(other.join("remote.txt"), "r1\n").unwrap();
        scratch(&other, &["add", "remote.txt"]).unwrap();
        scratch(&other, &["commit", "-q", "-m", "remote commit"]).unwrap();
        scratch(&other, &["push", "-q", "origin", "main"]).unwrap();

        fs::write(work.join("local.txt"), "l1\n").unwrap();
        scratch(&work, &["add", "local.txt"]).unwrap();
        scratch(&work, &["commit", "-q", "-m", "local commit"]).unwrap();
        scratch(&work, &["fetch", "-q", "origin"]).unwrap();

        let diverged = super::worktree_status(&work_dir).unwrap();
        assert_eq!(diverged.branch.as_deref(), Some("main"));
        assert_eq!(
            diverged.upstream,
            Some(super::Divergence {
                ahead: 1,
                behind: 1
            })
        );

        scratch(&work, &["tag", "main"]).unwrap();
        for away in [
            ["checkout", "-q", "--detach", "refs/heads/main"].as_slice(),
            &["checkout", "-q", "--detach", "tags/main"],
            &["symbolic-ref", "HEAD", "refs/remotes/origin/main"],
        ] {
            scratch(&work, away).unwrap();
            let status = super::worktree_status(&work_dir).unwrap();
            assert_eq!((status.branch, status.upstream), (None, None), "{away:?}");
        }
    }

    #[test]
    fn a_status_set_to_show_stashes_lists_its_files_alone() {
        let holder = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(holder.path()).unwrap();
        let dir = Dir::parse(root.to_str().unwrap()).unwrap();
        scratch(&root, &["init", "-q", "-b", "main"]).unwrap();
        fs::write(root.join("a"), "base\n").unwrap();
        scratch(&root, &["add", "a"]).unwrap();
        scratch(&root, &["commit", "-q", "-m", "base"]).unwrap();
        fs::write(root.join("a"), "stashed\n").unwrap();
        scratch(&root, &["stash", "-q"]).unwrap();
        scratch(&root, &["config", "status.showStash", "true"]).unwrap();
        fs::write(root.join("a"), "changed\n").unwrap();

        let changed = [status_file("a", super::FileState::Unstaged)];
        assert_eq!(super::worktree_files(&dir).unwrap(), changed);
        assert_eq!(super::worktree_status(&dir).unwrap().files, changed);
        assert!(!super::has_staged(&dir).unwrap());
    }

    #[test]
    fn a_file_keeps_its_place_in_the_list_when_a_conflict_is_staged() {
        use super::FileState::{PartlyStaged, Staged, Untracked};

        let holder = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(holder.path()).unwrap();
        let dir = Dir::parse(root.to_str().unwrap()).unwrap();
        let write_all = |names: &[&str], text: &str| {
            for name in names {
                fs::write(root.join(name), text).unwrap();
            }
        };
        scratch(&root, &["init", "-q", "-b", "main"]).unwrap();
        write_all(&["a", "b", "c", "d"], "base\n");
        scratch(&root, &["add", "."]).unwrap();
        scratch(&root, &["commit", "-q", "-m", "base"]).unwrap();
        scratch(&root, &["checkout", "-q", "-b", "side"]).unwrap();
        write_all(&["a", "b", "c", "d"], "side\n");
        scratch(&root, &["commit", "-q", "-a", "-m", "side"]).unwrap();
        scratch(&root, &["checkout", "-q", "main"]).unwrap();
        write_all(&["b", "d"], "main\n");
        scratch(&root, &["commit", "-q", "-a", "-m", "main"]).unwrap();
        scratch(&root, &["merge", "-q", "side"]).unwrap_err();
        write_all(&["0 new"], "new\n");

        let listed = |b| {
            [
                status_file("a", Staged),
                status_file("b", b),
                status_file("c", Staged),
                status_file("d", PartlyStaged),
                status_file("0 new", Untracked),
            ]
        };
        assert_eq!(
            super::worktree_status(&dir).unwrap().files,
            listed(PartlyStaged)
        );
        let target =
            super::StageTarget::Paths(super::StagePaths::parse(vec!["b".to_owned()]).unwrap());
        super::change_stage(&dir, &target, super::StageChange::Stage).unwrap();
        assert_eq!(super::worktree_files(&dir).unwrap(), listed(Staged));
        assert_eq!(super::worktree_status(&dir).unwrap().files, listed(Staged));
    }

    #[test]
    fn worktree_listing_status_records_presence_and_ignores_non_utf8_collisions() {
        use std::os::unix::fs::symlink;

        use super::FileState::{PartlyStaged, Staged, Unstaged, Untracked};
        use super::WorktreePresence::{NeedsStat, NotRegularFile, RegularFile};

        let holder = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(holder.path()).unwrap();
        let dir = Dir::parse(root.to_str().unwrap()).unwrap();
        scratch(&root, &["init", "-q", "-b", "main"]).unwrap();
        fs::write(root.join("gone.rs"), "base\n").unwrap();
        fs::write(root.join("typechange.rs"), "base\n").unwrap();
        fs::write(root.join("conflict.rs"), "base\n").unwrap();
        fs::write(root.join("target.rs"), "target\n").unwrap();
        fs::write(root.join("rm_cached.rs"), "cached\n").unwrap();
        fs::create_dir(root.join("onlydir")).unwrap();
        fs::write(root.join("onlydir/inner.rs"), "inner\n").unwrap();
        scratch(&root, &["add", "."]).unwrap();
        scratch(&root, &["commit", "-q", "-m", "base"]).unwrap();

        scratch(&root, &["checkout", "-q", "-b", "side"]).unwrap();
        scratch(&root, &["rm", "-q", "conflict.rs"]).unwrap();
        scratch(&root, &["commit", "-q", "-m", "remove on side"]).unwrap();

        scratch(&root, &["checkout", "-q", "main"]).unwrap();
        fs::write(root.join("conflict.rs"), "main edit\n").unwrap();
        scratch(&root, &["commit", "-q", "-a", "-m", "edit on main"]).unwrap();
        scratch(&root, &["merge", "-q", "side"]).unwrap_err();
        fs::remove_file(root.join("conflict.rs")).unwrap();

        fs::remove_file(root.join("gone.rs")).unwrap();
        fs::remove_file(root.join("typechange.rs")).unwrap();
        symlink("target.rs", root.join("typechange.rs")).unwrap();
        fs::write(root.join("staged_only.rs"), "staged\n").unwrap();
        scratch(&root, &["add", "staged_only.rs"]).unwrap();
        fs::write(root.join("staged_then_gone.rs"), "new\n").unwrap();
        scratch(&root, &["add", "staged_then_gone.rs"]).unwrap();
        fs::remove_file(root.join("staged_then_gone.rs")).unwrap();
        scratch(&root, &["rm", "-q", "--cached", "rm_cached.rs"]).unwrap();
        scratch(&root, &["rm", "-q", "--cached", "onlydir/inner.rs"]).unwrap();
        fs::write(root.join("fresh.rs"), "untracked\n").unwrap();

        let status =
            super::worktree_listing_status(&dir, &crate::program::Wanted::always()).unwrap();
        assert_eq!(status.state("gone.rs"), Some(Unstaged));
        assert_eq!(status.presence("gone.rs"), Some(NotRegularFile));
        assert_eq!(status.state("staged_only.rs"), Some(Staged));
        assert_eq!(status.presence("staged_only.rs"), Some(RegularFile));
        assert_eq!(status.state("staged_then_gone.rs"), Some(PartlyStaged));
        assert_eq!(status.presence("staged_then_gone.rs"), Some(NotRegularFile));
        assert_eq!(status.state("conflict.rs"), Some(PartlyStaged));
        assert_eq!(status.presence("conflict.rs"), Some(NotRegularFile));
        assert_eq!(status.state("typechange.rs"), Some(Unstaged));
        assert_eq!(status.presence("typechange.rs"), Some(NeedsStat));
        assert_eq!(status.state("rm_cached.rs"), Some(Untracked));
        assert_eq!(status.presence("rm_cached.rs"), Some(NeedsStat));
        assert_eq!(status.state("onlydir/inner.rs"), Some(Staged));
        assert_eq!(status.presence("onlydir/inner.rs"), Some(NeedsStat));
        assert_eq!(status.state("onlydir/"), Some(Untracked));
        assert_eq!(status.presence("onlydir/"), Some(NeedsStat));
        assert_eq!(status.state("fresh.rs"), Some(Untracked));
        assert_eq!(status.presence("fresh.rs"), Some(NeedsStat));

        let (cancel, wanted) = crate::program::cancel();
        cancel.give_up();
        let cancelled = super::worktree_listing_status(&dir, &wanted).unwrap_err();
        assert!(cancelled.contains("cancelled"), "{cancelled}");

        let raw = b"1 .D N... 100644 100644 000000 0000000000000000000000000000000000000000 0000000000000000000000000000000000000000 a\xffb\0";
        let parsed = super::parse_worktree_listing_status(raw).unwrap();
        assert_eq!(parsed.presence("a\u{FFFD}b"), None);
    }
}

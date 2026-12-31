pub mod config;

use std::collections::{BTreeSet, HashMap};
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs;
use std::io::{self, Read as _};
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};
use std::thread;
use std::time::{Duration, SystemTime};

use lune_domain::flows::{GitOid, LandingCheckout};
use lune_domain::projects::{Dir, PATH_BYTES_MAX, VIEWS_MAX, WorktreeId};
use lune_protocol::github::{PullNumber, State};
use lune_protocol::status::RefusalScope;
use rustix::fs::{AtFlags, FileType, Mode, OFlags, SeekFrom};
use tonic::Code;

use crate::api::{self, On, PruneRequest, PruneResponse, PrunesRequest, PrunesResponse};
use crate::core;
use crate::git::{self, Git, NamedHead, OsDir};
use crate::github::client::{BRANCHES_PER_BATCH_MAX, repo_name_key};
use crate::github::{
    self, Asker, Based, BranchPulls, BranchPullsOutcome, GitHubError, Pulled, RepositoryName,
    ViewedRepository,
};
use crate::log;
use crate::panics::{self, Panicked};
use crate::process::{self, Unread};
use crate::program::{self, Ran};
use crate::prune_config::{PruneConfig, RebuildableRules};
use crate::{seats, terminate};

const MOVED: &[u8] = b" but expected ";

const UNSET: &[u8] = b"fatal: no such section: ";

pub const PLANNING: Duration = Duration::from_mins(5);

pub const DELETING: Duration = Duration::from_mins(30);

pub const UNTOLD: &str = "cannot tell where the views are";

const ASKS_AT_ONCE: usize = 8;

const PUSH_TARGETS_PER_CALL_MAX: usize = 256;

const _: () = assert!(ASKS_AT_ONCE > 0);
const _: () = assert!(PUSH_TARGETS_PER_CALL_MAX > 0);

const GIT_SAYS: Duration = Duration::from_mins(1);

const REMOVING: Duration = Duration::from_mins(10);

const NOT_AT_HEAD: &str = "its HEAD is not its pull request's head";
const MAIN: &str = "it is the repository's main worktree";
const LOCKED: &str = "it is locked";
const HOLDS_ANOTHER: &str = "another worktree is in it";
const UNSAFE_PATH: &str = "its path overlaps the repository's git directory";
const CHANGED: &str = "it has modified or untracked files";
const A_VIEW: &str = "it has a view";
const AN_AGENT: &str = "an agent works in it";
const A_LUNE: &str = "a lune runs from it";
const DEFAULT: &str = "it is the default branch";
const PANICKED: &str = "what asked about it panicked";

const GIT_METADATA_DIRS: &[&str] = &[
    "branches",
    "hooks",
    "info",
    "logs",
    "modules",
    "objects",
    "refs",
    "worktrees",
];

const CACHEDIR_TAG: &str = "CACHEDIR.TAG";
const CACHEDIR_SIGNATURE: &[u8; 43] = b"Signature: 8a477f597d28d172789f06886806bc55";
const CACHEDIR_PROBE_BYTES: usize = CACHEDIR_SIGNATURE.len() + 2;
const CACHEDIR_READ_ATTEMPTS_MAX: usize = CACHEDIR_PROBE_BYTES * 2;
const IGNORED_PATH_COMPONENTS_MAX: usize = PATH_BYTES_MAX / 2 + 1;
const IGNORED_DIR_ENTRIES_MAX: usize = 1024;
const IGNORED_DIR_DEPTH_MAX: usize = 32;
const KEPT_FILES_LOGGED_MAX: usize = 8;
const COMPARE_BYTES_MAX: u64 = 16 * 1024 * 1024;
const COMPARE_CHUNK_BYTES: usize = 64 * 1024;
const COMPARE_EINTR_MAX: usize = 32;

const _: () = assert!(CACHEDIR_PROBE_BYTES == CACHEDIR_SIGNATURE.len() + 2);
const _: () = assert!(CACHEDIR_READ_ATTEMPTS_MAX >= CACHEDIR_PROBE_BYTES);
const _: () = assert!(IGNORED_PATH_COMPONENTS_MAX > 0);
const _: () = assert!(IGNORED_DIR_ENTRIES_MAX > 0);
const _: () = assert!(IGNORED_DIR_DEPTH_MAX > 0);
const _: () = assert!(IGNORED_DIR_DEPTH_MAX <= IGNORED_PATH_COMPONENTS_MAX);
const _: () = assert!(KEPT_FILES_LOGGED_MAX > 0);
const _: () = assert!(COMPARE_BYTES_MAX > 0);
const _: () = assert!(COMPARE_CHUNK_BYTES > 0);
const _: () = assert!(COMPARE_EINTR_MAX > 0);

pub use crate::git::{RemoteName, ShortBranch};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub repository: String,
    pub goes: Vec<Goes>,
    pub kept: Vec<Kept>,
    pub unasked: Vec<Unasked>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Goes {
    pub folder: Dir,
    pub branch: ShortBranch,
    pub head: GitOid,
    pub number: PullNumber,
    pub pushed: Pushed,
    pub bytes: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pushed {
    Nowhere,
    Goes(RemoteBranch),
    Stays(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Kept {
    pub folder: String,
    pub number: PullNumber,
    pub why: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unasked {
    pub folder: String,
    pub why: String,
}

#[derive(Debug)]
struct ProtectedBranches {
    default: ShortBranch,
    remotes: HashMap<RemoteName, ShortBranch>,
}

impl ProtectedBranches {
    fn new(default: ShortBranch) -> Self {
        Self {
            default,
            remotes: HashMap::new(),
        }
    }

    fn protects_local(&self, branch: &ShortBranch, remote: Option<&RemoteName>) -> bool {
        self.default == *branch || remote.is_some_and(|name| self.remotes.get(name) == Some(branch))
    }

    fn protects_remote(&self, far: &RemoteBranch) -> bool {
        self.default == far.branch || self.remotes.get(&far.remote) == Some(&far.branch)
    }
}

#[derive(Debug)]
pub(crate) struct Planned {
    inner: PlannedInner,
    rate_limited: bool,
}

#[derive(Debug)]
enum PlannedInner {
    Nothing(Plan),
    Deletes {
        plan: Plan,
        common: OsDir,
        protected: ProtectedBranches,
    },
}

impl Planned {
    fn nothing(plan: Plan, rate_limited: bool) -> Self {
        Self {
            inner: PlannedInner::Nothing(plan),
            rate_limited,
        }
    }

    fn deletes(
        plan: Plan,
        common: OsDir,
        protected: ProtectedBranches,
        rate_limited: bool,
    ) -> Self {
        assert_ne!(plan.goes, []);
        Self {
            inner: PlannedInner::Deletes {
                plan,
                common,
                protected,
            },
            rate_limited,
        }
    }

    #[must_use]
    pub fn plan(&self) -> &Plan {
        match &self.inner {
            PlannedInner::Nothing(plan) | PlannedInner::Deletes { plan, .. } => plan,
        }
    }

    #[must_use]
    pub const fn rate_limited(&self) -> bool {
        self.rate_limited
    }

    fn into_plan(self) -> Plan {
        match self.inner {
            PlannedInner::Nothing(plan) | PlannedInner::Deletes { plan, .. } => plan,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    pub folder: String,
    pub came: Came,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Came {
    Gone,
    WentBut(String),
    Stays(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pruned {
    Changed(Plan),
    Went(Vec<Outcome>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unpruned {
    Refused(String),
    InDoubt(String),
}

impl Unpruned {
    #[must_use]
    pub fn of(why: String, code: Option<Code>) -> Unpruned {
        match code {
            Some(code) if RefusalScope::Others.is_refusal_i32(code as i32) => {
                Unpruned::Refused(why)
            }
            _ => Unpruned::InDoubt(why),
        }
    }
}

impl fmt::Display for Unpruned {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Unpruned::Refused(why) | Unpruned::InDoubt(why) => f.write_str(why),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PruneError {
    GitSpawn {
        command: &'static str,
        error: String,
    },
    GitFailed {
        command: &'static str,
        why: String,
    },
    Git(String),
    Parse(String),
    Io(String),
    Precondition(String),
}

impl fmt::Display for PruneError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PruneError::GitSpawn { command, error } => {
                write!(f, "git {command} could not be run: {error}")
            }
            PruneError::GitFailed { command, why } => write!(f, "git {command}: {why}"),
            PruneError::Git(why)
            | PruneError::Parse(why)
            | PruneError::Io(why)
            | PruneError::Precondition(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for PruneError {}

#[derive(Debug)]
enum Unremoved {
    Worktree(PruneError),
    FarBranchStays { remote: RemoteName, why: PruneError },
    FarBranchGone { remote: RemoteName, why: PruneError },
}

impl fmt::Display for Unremoved {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Unremoved::Worktree(why) => why.fmt(f),
            Unremoved::FarBranchStays { remote, why } => {
                write!(f, "its branch on {remote} stays: {why}")
            }
            Unremoved::FarBranchGone { remote, why } => {
                write!(f, "{why}; its branch on {remote} has gone")
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Deleting {
    pub folder: Dir,
    pub branch: ShortBranch,
    pub head: GitOid,
    pub number: PullNumber,
    pub remote: Option<RemoteBranch>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RemoteBranch {
    pub remote: RemoteName,
    pub branch: ShortBranch,
}

impl Plan {
    #[must_use]
    pub fn deletes(&self) -> BTreeSet<Deleting> {
        self.goes.iter().map(Goes::does).collect()
    }

    #[must_use]
    pub fn repository_name(&self) -> &str {
        name_of(&self.repository)
    }
}

impl Goes {
    fn does(&self) -> Deleting {
        let remote = match &self.pushed {
            Pushed::Goes(far) => Some(far.clone()),
            Pushed::Nowhere | Pushed::Stays(_) => None,
        };
        Deleting {
            folder: self.folder.clone(),
            branch: self.branch.clone(),
            head: self.head.clone(),
            number: self.number,
            remote,
        }
    }

    fn pushed_remote(&self) -> Option<&RemoteName> {
        match &self.pushed {
            Pushed::Goes(far) => Some(&far.remote),
            Pushed::Nowhere | Pushed::Stays(_) => None,
        }
    }
}

#[must_use]
pub fn name_of(path: &str) -> &str {
    Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(path)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Occupied {
    views: Vec<PathBuf>,
    agents: Vec<PathBuf>,
    lunes: Vec<PathBuf>,
}

fn shows_a_ship_log(argv: &[OsString]) -> bool {
    argv.get(1).is_some_and(|word| word == "_ship")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lunes(Vec<PathBuf>);

impl Lunes {
    pub fn running() -> Result<Lunes, String> {
        let process::Mine { found, unreadable } = process::mine(&[((), terminate::LUNE)]);
        let pids = found
            .iter()
            .filter(|found| !shows_a_ship_log(&found.argv))
            .map(|found| found.id.pid);
        let pids = pids.chain(unreadable.iter().map(|unreadable| unreadable.id.pid));
        let mut cwds = Vec::new();
        for pid in pids {
            match process::cwd(pid) {
                Ok(cwd) => cwds.push(cwd),
                Err(Unread::Gone) => {}
                Err(Unread::Failed(why)) => {
                    return Err(format!("luned cannot tell where lune {pid} runs: {why}"));
                }
            }
        }
        Ok(Lunes(cwds))
    }

    #[cfg(test)]
    pub(crate) fn none() -> Lunes {
        Lunes(Vec::new())
    }
}

impl Occupied {
    pub fn of(local: &core::Local, lunes: Lunes) -> Result<Occupied, String> {
        Self::with_closing_row(local, lunes, None)
    }

    pub(crate) fn with_closing_row(
        local: &core::Local,
        lunes: Lunes,
        closing: Option<WorktreeId>,
    ) -> Result<Occupied, String> {
        let unread = seats::unread(local.unread, &local.unread_files);
        let unread = unread.map_err(|unplaced| unplaced.to_string())?;
        let held_views = (*local.held_views).as_ref().map_err(|why| {
            format!("luned keeps no layouts, and may leave out a terminal: {why}")
        })?;
        assert!(
            held_views.len() <= VIEWS_MAX,
            "held views stay within VIEWS_MAX"
        );
        for seats::Unread {
            pid,
            terminal,
            harness,
        } in &unread
        {
            let file = lune_protocol::unread::file_of(*harness);
            match terminal {
                None => {
                    return Err(format!(
                        "luned cannot read {file} of agent {pid}, which runs in no terminal"
                    ));
                }
                Some(key)
                    if !held_views
                        .iter()
                        .any(|it| it.terminal == Some(*key) && Some(it.worktree) != closing) =>
                {
                    return Err(format!(
                        "luned cannot read {file} of agent {pid}, which runs in a terminal no \
                         layout holds"
                    ));
                }
                Some(_) => {}
            }
        }
        assert!(
            u32::try_from(unread.len()).is_ok_and(|placed| placed >= local.unread),
            "every unread count is backed by a placed unread file"
        );
        let views: Vec<PathBuf> = held_views
            .iter()
            .filter(|view| Some(view.worktree) != closing && !view.ship_log)
            .map(|view| PathBuf::from(view.folder.as_str()))
            .collect();
        let agents: Vec<PathBuf> = local
            .agents
            .iter()
            .map(|agent| PathBuf::from(&agent.cwd))
            .collect();
        Ok(Occupied {
            views,
            agents,
            lunes: lunes.0,
        })
    }

    #[cfg(test)]
    fn why_in(&self, folder: &Path) -> Option<&'static str> {
        let real = fs::canonicalize(folder).ok();
        self.why_in_real(folder, real.as_deref())
    }

    fn why_in_real(&self, folder: &Path, real: Option<&Path>) -> Option<&'static str> {
        assert!(
            folder.is_absolute(),
            "worktree path to check for occupancy is absolute: {}",
            folder.display()
        );
        let holds = |dir: &PathBuf| {
            dir.starts_with(folder) || real.is_some_and(|real| dir.starts_with(real))
        };
        if self.views.iter().any(holds) {
            return Some(A_VIEW);
        }
        if self.agents.iter().any(holds) {
            return Some(AN_AGENT);
        }
        self.lunes.iter().any(holds).then_some(A_LUNE)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum WorktreeKind {
    Bare,
    Detached { head: GitOid },
    OnBranch { head: GitOid, branch: ShortBranch },
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum WorktreePath {
    Keepable(Dir),
    Unkeepable(OsDir),
}

impl WorktreePath {
    fn as_str(&self) -> &str {
        match self {
            WorktreePath::Keepable(dir) => dir.as_str(),
            WorktreePath::Unkeepable(dir) => dir.as_str(),
        }
    }

    fn as_path(&self) -> &Path {
        Path::new(self.as_str())
    }

    fn keepable(&self) -> Option<&Dir> {
        match self {
            WorktreePath::Keepable(dir) => Some(dir),
            WorktreePath::Unkeepable(_) => None,
        }
    }
}

impl fmt::Display for WorktreePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Listed {
    path: WorktreePath,
    kind: WorktreeKind,
    main: bool,
    locked: bool,
    prunable: bool,
}

impl Listed {
    fn head(&self) -> Option<&GitOid> {
        match &self.kind {
            WorktreeKind::Bare => None,
            WorktreeKind::Detached { head } | WorktreeKind::OnBranch { head, .. } => Some(head),
        }
    }

    fn branch(&self) -> Option<&ShortBranch> {
        match &self.kind {
            WorktreeKind::OnBranch { branch, .. } => Some(branch),
            WorktreeKind::Bare | WorktreeKind::Detached { .. } => None,
        }
    }
}

#[derive(Clone, Copy)]
struct OnBranch<'a> {
    listed: &'a Listed,
    folder: &'a Dir,
    branch: &'a ShortBranch,
}

impl<'a> OnBranch<'a> {
    fn of(listed: &'a Listed) -> Option<Self> {
        Some(OnBranch {
            listed,
            folder: listed.path.keepable()?,
            branch: listed.branch()?,
        })
    }
}

fn parse_listed(said: &[u8]) -> Result<Vec<Listed>, PruneError> {
    enum RawKind {
        Bare,
        Tree {
            head: Option<GitOid>,
            branch: Option<ShortBranch>,
        },
    }

    struct RawListed {
        path: WorktreePath,
        kind: RawKind,
        main: bool,
        locked: bool,
        prunable: bool,
    }

    let said = String::from_utf8_lossy(said);
    let mut raw: Vec<RawListed> = Vec::new();
    for line in said.split('\0') {
        let (word, rest) = line.split_once(' ').unwrap_or((line, ""));
        if word == "worktree" {
            let path = match Dir::parse(rest) {
                Ok(dir) => WorktreePath::Keepable(dir),
                Err(_) => WorktreePath::Unkeepable(OsDir::parse(rest).map_err(|why| {
                    PruneError::Parse(format!("git worktree list named an invalid path: {why}"))
                })?),
            };
            let main = raw.is_empty();
            raw.push(RawListed {
                path,
                kind: RawKind::Tree {
                    head: None,
                    branch: None,
                },
                main,
                locked: false,
                prunable: false,
            });
            continue;
        }
        let Some(one) = raw.last_mut() else {
            continue;
        };
        match word {
            "HEAD" => {
                let parsed = GitOid::parse(rest).map_err(|why| {
                    PruneError::Parse(format!(
                        "git worktree list said {} has head {why}",
                        one.path
                    ))
                })?;
                if let RawKind::Tree { head, .. } = &mut one.kind {
                    *head = Some(parsed);
                }
            }
            "branch" => {
                if let Some(short) = rest.strip_prefix("refs/heads/") {
                    let parsed = ShortBranch::parse(short).map_err(|why| {
                        PruneError::Parse(format!(
                            "git worktree list said {} is on {why}",
                            one.path
                        ))
                    })?;
                    if let RawKind::Tree { branch, .. } = &mut one.kind {
                        *branch = Some(parsed);
                    }
                }
            }
            "bare" => one.kind = RawKind::Bare,
            "locked" => one.locked = true,
            "prunable" => one.prunable = true,
            _ => {}
        }
    }
    raw.into_iter()
        .map(|one| {
            let kind = match one.kind {
                RawKind::Bare => WorktreeKind::Bare,
                RawKind::Tree { head, branch } => {
                    let head = head.ok_or_else(|| {
                        PruneError::Parse(format!(
                            "git worktree list gave no HEAD for {}",
                            one.path
                        ))
                    })?;
                    match branch {
                        Some(branch) => WorktreeKind::OnBranch { head, branch },
                        None => WorktreeKind::Detached { head },
                    }
                }
            };
            Ok(Listed {
                path: one.path,
                kind,
                main: one.main,
                locked: one.locked,
                prunable: one.prunable,
            })
        })
        .collect()
}

fn git_says(ran: io::Result<Ran>, asked: &'static str) -> Result<Vec<u8>, PruneError> {
    let ran = ran.map_err(|error| PruneError::GitSpawn {
        command: asked,
        error: error.to_string(),
    })?;
    ran.answer().map_err(|why| PruneError::GitFailed {
        command: asked,
        why,
    })
}

fn worktrees(common: &OsDir) -> Result<Vec<Listed>, PruneError> {
    let mut git = Git::of(common, "worktree");
    git.args(["list", "--porcelain", "-z"]);
    git_says(git.run(GIT_SAYS), "worktree list").and_then(|said| parse_listed(&said))
}

#[derive(Default)]
struct KeptFiles {
    shown: Vec<String>,
    extra: usize,
}

impl KeptFiles {
    fn push(&mut self, raw_path: &[u8]) {
        assert_ne!(raw_path, b"");
        assert!(!raw_path.contains(&0));
        assert!(self.shown.len() <= KEPT_FILES_LOGGED_MAX);
        if self.shown.len() < KEPT_FILES_LOGGED_MAX {
            self.shown.push(display_path(raw_path));
        } else {
            self.extra += 1;
        }
    }

    fn summary(&self) -> Option<String> {
        assert!(self.shown.len() <= KEPT_FILES_LOGGED_MAX);
        if self.extra > 0 {
            assert_eq!(self.shown.len(), KEPT_FILES_LOGGED_MAX);
        }
        if self.shown.is_empty() {
            return None;
        }
        let joined = self.shown.join(", ");
        if self.extra == 0 {
            Some(joined)
        } else {
            Some(format!("{joined}, and {} more", self.extra))
        }
    }
}

fn display_path(raw: &[u8]) -> String {
    assert_ne!(raw, b"");
    let text = String::from_utf8_lossy(raw);
    let mut clean = String::with_capacity(text.len());
    for ch in text.chars() {
        if ch.is_control() {
            clean.extend(ch.escape_default());
        } else {
            clean.push(ch);
        }
    }
    assert!(!clean.chars().any(char::is_control));
    clean
}

fn is_nix_result_link(name: &OsStr) -> bool {
    assert!(!name.is_empty());
    assert!(!name.as_bytes().contains(&b'/'));
    let Some(name) = name.to_str() else {
        return false;
    };
    name == "result"
        || name
            .strip_prefix("result-")
            .is_some_and(|suffix| !suffix.is_empty())
}

fn has_valid_cachedir_signature(bytes: &[u8]) -> bool {
    assert!(bytes.len() <= CACHEDIR_PROBE_BYTES);
    let Some(rest) = bytes.strip_prefix(CACHEDIR_SIGNATURE.as_slice()) else {
        return false;
    };
    rest.is_empty() || rest.starts_with(b"\n") || rest.starts_with(b"\r\n")
}

fn dir_has_cachedir_tag_fd(dir_fd: &OwnedFd) -> bool {
    let Ok(tag_fd) = rustix::fs::openat(
        dir_fd,
        CACHEDIR_TAG,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    ) else {
        return false;
    };
    let Ok(stat) = rustix::fs::fstat(&tag_fd) else {
        return false;
    };
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
        return false;
    }
    let mut file = fs::File::from(tag_fd);
    let mut probe = [0u8; CACHEDIR_PROBE_BYTES];
    let mut filled = 0;
    let mut finished = false;
    for _ in 0..CACHEDIR_READ_ATTEMPTS_MAX {
        match file.read(&mut probe[filled..]) {
            Ok(0) => {
                finished = true;
                break;
            }
            Ok(read) => {
                assert!(read <= probe.len() - filled);
                filled += read;
                if filled == probe.len() {
                    finished = true;
                    break;
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return false,
        }
    }
    if !finished {
        return false;
    }
    assert!(filled <= probe.len());
    has_valid_cachedir_signature(&probe[..filled])
}

fn read_chunk(file: &mut fs::File, buf: &mut [u8]) -> Option<usize> {
    assert_ne!(buf, [] as [u8; 0]);
    let mut filled = 0;
    for _ in 0..COMPARE_EINTR_MAX {
        while filled < buf.len() {
            match file.read(&mut buf[filled..]) {
                Ok(0) => {
                    assert!(filled <= buf.len());
                    return Some(filled);
                }
                Ok(read) => {
                    assert!(read <= buf.len() - filled);
                    filled += read;
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => break,
                Err(_) => return None,
            }
        }
        if filled == buf.len() {
            return Some(filled);
        }
    }
    None
}

fn same_regular_file_as_main(
    wt_parent: &OwnedFd,
    wt_stat: &rustix::fs::Stat,
    main_parent: &OwnedFd,
    leaf: &OsStr,
) -> bool {
    assert_eq!(
        FileType::from_raw_mode(wt_stat.st_mode),
        FileType::RegularFile
    );
    assert!(!leaf.is_empty());
    assert!(!leaf.as_bytes().contains(&b'/'));
    let Ok(main_stat) = rustix::fs::statat(main_parent, leaf, AtFlags::SYMLINK_NOFOLLOW) else {
        return false;
    };
    if FileType::from_raw_mode(main_stat.st_mode) != FileType::RegularFile {
        return false;
    }
    if wt_stat.st_dev == main_stat.st_dev && wt_stat.st_ino == main_stat.st_ino {
        return true;
    }
    if wt_stat.st_size != main_stat.st_size {
        return false;
    }
    let Ok(expected) = u64::try_from(wt_stat.st_size) else {
        return false;
    };
    if expected > COMPARE_BYTES_MAX {
        return false;
    }
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let Ok(wt_fd) = rustix::fs::openat(wt_parent, leaf, flags, Mode::empty()) else {
        return false;
    };
    let Ok(main_fd) = rustix::fs::openat(main_parent, leaf, flags, Mode::empty()) else {
        return false;
    };
    let (Ok(wt_opened), Ok(main_opened)) = (rustix::fs::fstat(&wt_fd), rustix::fs::fstat(&main_fd))
    else {
        return false;
    };
    if FileType::from_raw_mode(wt_opened.st_mode) != FileType::RegularFile
        || FileType::from_raw_mode(main_opened.st_mode) != FileType::RegularFile
        || wt_opened.st_dev != wt_stat.st_dev
        || wt_opened.st_ino != wt_stat.st_ino
        || main_opened.st_dev != main_stat.st_dev
        || main_opened.st_ino != main_stat.st_ino
        || wt_opened.st_size != wt_stat.st_size
        || main_opened.st_size != main_stat.st_size
    {
        return false;
    }
    let chunk_bytes_u64 = u64::try_from(COMPARE_CHUNK_BYTES).expect("chunk size fits u64");
    let buf_len = usize::try_from(expected.saturating_add(1).min(chunk_bytes_u64))
        .expect("bounded by COMPARE_CHUNK_BYTES");
    assert!(buf_len > 0);
    assert!(buf_len <= COMPARE_CHUNK_BYTES);
    let mut wt_file = fs::File::from(wt_fd);
    let mut main_file = fs::File::from(main_fd);
    let mut wt_buf = vec![0u8; buf_len];
    let mut main_buf = vec![0u8; buf_len];
    let mut compared: u64 = 0;
    let chunks_max = expected.div_ceil(chunk_bytes_u64).saturating_add(1);
    for _ in 0..chunks_max {
        let (Some(wt_read), Some(main_read)) = (
            read_chunk(&mut wt_file, &mut wt_buf),
            read_chunk(&mut main_file, &mut main_buf),
        ) else {
            return false;
        };
        if wt_read != main_read || wt_buf[..wt_read] != main_buf[..main_read] {
            return false;
        }
        if wt_read == 0 {
            return compared == expected;
        }
        let read_u64 = u64::try_from(wt_read).expect("read count fits u64");
        compared = compared.saturating_add(read_u64);
        if compared > expected {
            return false;
        }
    }
    false
}

fn is_worktree_local_relative_link(target: &[u8]) -> bool {
    !target.is_empty()
        && !target.starts_with(b"/")
        && !target.split(|&byte| byte == b'/').any(|part| part == b"..")
}

fn same_symlink_as_main(wt_parent: &OwnedFd, main_parent: &OwnedFd, leaf: &OsStr) -> bool {
    assert!(!leaf.is_empty());
    assert!(!leaf.as_bytes().contains(&b'/'));
    let Ok(main_stat) = rustix::fs::statat(main_parent, leaf, AtFlags::SYMLINK_NOFOLLOW) else {
        return false;
    };
    match FileType::from_raw_mode(main_stat.st_mode) {
        FileType::Symlink => {
            let wt_target = rustix::fs::statat(wt_parent, leaf, AtFlags::empty()).ok();
            let main_target = rustix::fs::statat(main_parent, leaf, AtFlags::empty()).ok();
            match (wt_target, main_target) {
                (Some(wt_target), Some(main_target)) => {
                    if wt_target.st_dev == main_target.st_dev
                        && wt_target.st_ino == main_target.st_ino
                    {
                        return true;
                    }
                    let (Ok(wt_link), Ok(main_link)) = (
                        rustix::fs::readlinkat(wt_parent, leaf, Vec::new()),
                        rustix::fs::readlinkat(main_parent, leaf, Vec::new()),
                    ) else {
                        return false;
                    };
                    wt_link.as_bytes() == main_link.as_bytes()
                        && is_worktree_local_relative_link(wt_link.as_bytes())
                }
                (None, None) => {
                    let (Ok(wt_link), Ok(main_link)) = (
                        rustix::fs::readlinkat(wt_parent, leaf, Vec::new()),
                        rustix::fs::readlinkat(main_parent, leaf, Vec::new()),
                    ) else {
                        return false;
                    };
                    let raw = wt_link.as_bytes();
                    raw == main_link.as_bytes()
                        && (raw.starts_with(b"/") || is_worktree_local_relative_link(raw))
                }
                (Some(_), None) | (None, Some(_)) => false,
            }
        }
        FileType::RegularFile | FileType::Directory => {
            let Ok(wt_target) = rustix::fs::statat(wt_parent, leaf, AtFlags::empty()) else {
                return false;
            };
            wt_target.st_dev == main_stat.st_dev && wt_target.st_ino == main_stat.st_ino
        }
        _ => false,
    }
}

fn join_raw_path(components: &[&[u8]], trailing_slash: bool) -> Vec<u8> {
    assert_ne!(components, [] as [&[u8]; 0]);
    let len: usize = components.iter().map(|part| part.len()).sum::<usize>()
        + components.len().saturating_sub(1)
        + usize::from(trailing_slash);
    let mut joined = Vec::with_capacity(len);
    for (index, part) in components.iter().enumerate() {
        if index > 0 {
            joined.push(b'/');
        }
        joined.extend_from_slice(part);
    }
    if trailing_slash {
        joined.push(b'/');
    }
    assert_ne!(joined, [] as [u8; 0]);
    assert!(!joined.contains(&0));
    joined
}

fn str_components<'a>(components: &'a [&'a [u8]]) -> Option<Vec<&'a str>> {
    components
        .iter()
        .map(|part| std::str::from_utf8(part).ok())
        .collect()
}

fn read_dir_child_names(dir_fd: &OwnedFd, remaining: &mut usize) -> Option<Vec<OsString>> {
    assert!(*remaining <= IGNORED_DIR_ENTRIES_MAX);
    let duped = rustix::io::dup(dir_fd).ok()?;
    let dir = rustix::fs::Dir::new(duped).ok()?;
    let mut names = Vec::new();
    let entries_seen_max = *remaining + 2;
    for (seen, entry) in dir.enumerate() {
        if seen >= entries_seen_max {
            return None;
        }
        let entry = entry.ok()?;
        let name = entry.file_name().to_bytes();
        if name == b"." || name == b".." {
            continue;
        }
        if *remaining == 0 {
            return None;
        }
        *remaining -= 1;
        names.push(OsStr::from_bytes(name).to_os_string());
    }
    names.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
    Some(names)
}

struct IgnoredDirFrame {
    wt_dir: OwnedFd,
    main_dir: Option<OwnedFd>,
    children: std::vec::IntoIter<OsString>,
    pushed_component: bool,
}

fn inspect_ignored_dir(
    wt_dir: OwnedFd,
    main_dir: Option<OwnedFd>,
    components: &mut Vec<Vec<u8>>,
    rules: &RebuildableRules,
    remaining: &mut usize,
    kept: &mut KeptFiles,
) {
    assert_ne!(components.as_slice(), [] as [Vec<u8>; 0]);
    assert!(components.len() <= IGNORED_PATH_COMPONENTS_MAX);
    assert!(*remaining <= IGNORED_DIR_ENTRIES_MAX);
    let initial_depth = components.len();
    let Some(initial_children) = read_dir_child_names(&wt_dir, remaining) else {
        let refs: Vec<&[u8]> = components.iter().map(Vec::as_slice).collect();
        kept.push(&join_raw_path(&refs, true));
        return;
    };
    if initial_children.is_empty() {
        return;
    }
    let mut stack = Vec::with_capacity(IGNORED_DIR_DEPTH_MAX.min(8));
    stack.push(IgnoredDirFrame {
        wt_dir,
        main_dir,
        children: initial_children.into_iter(),
        pushed_component: false,
    });
    let dir_flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let steps_max = IGNORED_DIR_ENTRIES_MAX * 2 + 2;
    for _ in 0..steps_max {
        let depth = stack.len();
        assert!(depth <= IGNORED_DIR_DEPTH_MAX);
        let Some(frame) = stack.last_mut() else {
            break;
        };
        let Some(child) = frame.children.next() else {
            let popped = stack.pop().expect("stack is non-empty");
            if popped.pushed_component {
                let removed = components.pop();
                assert!(removed.is_some());
            }
            if stack.is_empty() {
                break;
            }
            continue;
        };
        if components.len() >= IGNORED_PATH_COMPONENTS_MAX {
            let refs: Vec<&[u8]> = components.iter().map(Vec::as_slice).collect();
            kept.push(&join_raw_path(&refs, true));
            let popped = stack.pop().expect("stack is non-empty");
            if popped.pushed_component {
                let removed = components.pop();
                assert!(removed.is_some());
            }
            if stack.is_empty() {
                break;
            }
            continue;
        }
        components.push(child.as_bytes().to_vec());
        let Ok(stat) = rustix::fs::statat(&frame.wt_dir, &child, AtFlags::SYMLINK_NOFOLLOW) else {
            let refs: Vec<&[u8]> = components.iter().map(Vec::as_slice).collect();
            kept.push(&join_raw_path(&refs, false));
            components.pop();
            continue;
        };
        let refs: Vec<&[u8]> = components.iter().map(Vec::as_slice).collect();
        let str_parts = str_components(&refs);
        let mut child_frame = None;
        match FileType::from_raw_mode(stat.st_mode) {
            FileType::Symlink => {
                let disposable = is_nix_result_link(&child)
                    || str_parts
                        .as_deref()
                        .is_some_and(|parts| rules.matches_entry(parts, false))
                    || frame
                        .main_dir
                        .as_ref()
                        .is_some_and(|mp| same_symlink_as_main(&frame.wt_dir, mp, &child));
                if !disposable {
                    kept.push(&join_raw_path(&refs, false));
                }
            }
            FileType::RegularFile => {
                let disposable = str_parts
                    .as_deref()
                    .is_some_and(|parts| rules.matches_entry(parts, false))
                    || frame.main_dir.as_ref().is_some_and(|mp| {
                        same_regular_file_as_main(&frame.wt_dir, &stat, mp, &child)
                    });
                if !disposable {
                    kept.push(&join_raw_path(&refs, false));
                }
            }
            FileType::Directory => {
                let matched = str_parts
                    .as_deref()
                    .is_some_and(|parts| rules.matches_entry(parts, true));
                if !matched {
                    if depth >= IGNORED_DIR_DEPTH_MAX {
                        kept.push(&join_raw_path(&refs, true));
                    } else if let Ok(sub_wt) =
                        rustix::fs::openat(&frame.wt_dir, &child, dir_flags, Mode::empty())
                    {
                        if !dir_has_cachedir_tag_fd(&sub_wt) {
                            let sub_main = frame.main_dir.as_ref().and_then(|mp| {
                                rustix::fs::openat(mp, &child, dir_flags, Mode::empty()).ok()
                            });
                            if let Some(sub_children) = read_dir_child_names(&sub_wt, remaining) {
                                if !sub_children.is_empty() {
                                    child_frame = Some(IgnoredDirFrame {
                                        wt_dir: sub_wt,
                                        main_dir: sub_main,
                                        children: sub_children.into_iter(),
                                        pushed_component: true,
                                    });
                                }
                            } else {
                                kept.push(&join_raw_path(&refs, true));
                            }
                        }
                    } else {
                        kept.push(&join_raw_path(&refs, true));
                    }
                }
            }
            _ => kept.push(&join_raw_path(&refs, false)),
        }
        if let Some(next_frame) = child_frame {
            stack.push(next_frame);
        } else {
            let removed = components.pop();
            assert!(removed.is_some());
        }
    }
    assert!(stack.is_empty());
    assert_eq!(components.len(), initial_depth);
}

fn classify_ignored_entry(
    wt_root: &OwnedFd,
    main_root: Option<&OwnedFd>,
    rules: &RebuildableRules,
    raw_path: &[u8],
    kept: &mut KeptFiles,
) {
    assert_ne!(raw_path, b"");
    assert!(!raw_path.contains(&0));
    let trimmed = raw_path.strip_suffix(b"/").unwrap_or(raw_path);
    if trimmed.is_empty() {
        kept.push(raw_path);
        return;
    }
    let components: Vec<&[u8]> = trimmed.split(|&byte| byte == b'/').collect();
    if components.len() >= IGNORED_PATH_COMPONENTS_MAX
        || components
            .iter()
            .any(|part| part.is_empty() || *part == b"." || *part == b"..")
    {
        kept.push(raw_path);
        return;
    }
    let str_parts = str_components(&components);
    let dir_flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut wt_held: Option<OwnedFd> = None;
    let mut main_held: Option<OwnedFd> = None;
    let mut main_active = main_root.is_some();
    for (index, &part) in components[..components.len() - 1].iter().enumerate() {
        let wt_parent = wt_held.as_ref().unwrap_or(wt_root);
        let Ok(wt_dir) =
            rustix::fs::openat(wt_parent, OsStr::from_bytes(part), dir_flags, Mode::empty())
        else {
            kept.push(raw_path);
            return;
        };
        if dir_has_cachedir_tag_fd(&wt_dir)
            || str_parts
                .as_deref()
                .is_some_and(|parts| rules.matches_dir(&parts[..=index]))
        {
            return;
        }
        if main_active {
            let main_parent = main_held.as_ref().or(main_root);
            main_held = main_parent.and_then(|mp| {
                rustix::fs::openat(mp, OsStr::from_bytes(part), dir_flags, Mode::empty()).ok()
            });
            main_active = main_held.is_some();
        }
        wt_held = Some(wt_dir);
    }
    let leaf_bytes = components[components.len() - 1];
    let leaf = OsStr::from_bytes(leaf_bytes);
    let wt_parent = wt_held.as_ref().unwrap_or(wt_root);
    let main_parent = if main_active {
        main_held.as_ref().or(main_root)
    } else {
        None
    };
    let Ok(wt_stat) = rustix::fs::statat(wt_parent, leaf, AtFlags::SYMLINK_NOFOLLOW) else {
        kept.push(raw_path);
        return;
    };
    match FileType::from_raw_mode(wt_stat.st_mode) {
        FileType::Symlink => {
            let disposable = is_nix_result_link(leaf)
                || str_parts
                    .as_deref()
                    .is_some_and(|parts| rules.matches_entry(parts, false))
                || main_parent.is_some_and(|mp| same_symlink_as_main(wt_parent, mp, leaf));
            if !disposable {
                kept.push(raw_path);
            }
        }
        FileType::RegularFile => {
            let disposable = str_parts
                .as_deref()
                .is_some_and(|parts| rules.matches_entry(parts, false))
                || main_parent
                    .is_some_and(|mp| same_regular_file_as_main(wt_parent, &wt_stat, mp, leaf));
            if !disposable {
                kept.push(raw_path);
            }
        }
        FileType::Directory => {
            if str_parts
                .as_deref()
                .is_some_and(|parts| rules.matches_entry(parts, true))
            {
                return;
            }
            let Ok(wt_dir) = rustix::fs::openat(wt_parent, leaf, dir_flags, Mode::empty()) else {
                kept.push(raw_path);
                return;
            };
            if dir_has_cachedir_tag_fd(&wt_dir) {
                return;
            }
            let main_dir = main_parent
                .and_then(|mp| rustix::fs::openat(mp, leaf, dir_flags, Mode::empty()).ok());
            let mut owned_components: Vec<Vec<u8>> =
                components.iter().map(|part| part.to_vec()).collect();
            let mut remaining = IGNORED_DIR_ENTRIES_MAX;
            inspect_ignored_dir(
                wt_dir,
                main_dir,
                &mut owned_components,
                rules,
                &mut remaining,
                kept,
            );
        }
        _ => kept.push(raw_path),
    }
}

fn find_main_worktree(all: &[Listed], common: &OsDir) -> Option<PathBuf> {
    if let Some(main) = all.iter().find(|listed| listed.main)
        && !matches!(main.kind, WorktreeKind::Bare)
        && !main.prunable
    {
        return Some(main.path.as_path().to_path_buf());
    }
    let default = git::default_branch_in(common, GIT_SAYS)
        .ok()
        .map(|branch| branch.branch().to_owned());
    let find_branch = |target: &str| {
        all.iter()
            .find(|listed| {
                !listed.prunable && listed.branch().map(ShortBranch::as_str) == Some(target)
            })
            .map(|listed| listed.path.as_path().to_path_buf())
    };
    if let Some(ref default) = default
        && let Some(found) = find_branch(default)
    {
        return Some(found);
    }
    find_branch("main").or_else(|| find_branch("master"))
}

fn open_distinct_main(wt_root: &OwnedFd, main_worktree: Option<&Path>) -> Option<OwnedFd> {
    let main = main_worktree?;
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let main_fd = rustix::fs::open(main, flags, Mode::empty()).ok()?;
    let (Ok(wt_stat), Ok(main_stat)) = (rustix::fs::fstat(wt_root), rustix::fs::fstat(&main_fd))
    else {
        return None;
    };
    if wt_stat.st_dev == main_stat.st_dev && wt_stat.st_ino == main_stat.st_ino {
        return None;
    }
    Some(main_fd)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StatusEntry<'a> {
    Changed(&'a [u8]),
    Ignored(&'a [u8]),
}

fn parse_status_z(said: &[u8]) -> Result<Vec<StatusEntry<'_>>, PruneError> {
    if said.is_empty() {
        return Ok(Vec::new());
    }
    let Some(body) = said.strip_suffix(b"\0") else {
        return Err(PruneError::Parse(
            "git status gave an unreadable status entry".to_owned(),
        ));
    };
    let mut parsed = Vec::new();
    let mut entries = body.split(|&byte| byte == 0);
    while let Some(entry) = entries.next() {
        let [x, y, b' ', path @ ..] = entry else {
            return Err(PruneError::Parse(
                "git status gave an unreadable status entry".to_owned(),
            ));
        };
        if path.is_empty() {
            return Err(PruneError::Parse(
                "git status gave an unreadable status entry".to_owned(),
            ));
        }
        if matches!(*x, b'R' | b'C') || matches!(*y, b'R' | b'C') {
            let Some(origin) = entries.next() else {
                return Err(PruneError::Parse(
                    "git status gave an unreadable status entry".to_owned(),
                ));
            };
            if origin.is_empty() {
                return Err(PruneError::Parse(
                    "git status gave an unreadable status entry".to_owned(),
                ));
            }
        }
        if *x == b'!' && *y == b'!' {
            parsed.push(StatusEntry::Ignored(path));
        } else {
            parsed.push(StatusEntry::Changed(path));
        }
    }
    assert_ne!(parsed.len(), 0);
    Ok(parsed)
}

fn parse_ls_files_z(tracked: &[u8]) -> Result<Vec<(u8, &[u8])>, PruneError> {
    if tracked.is_empty() {
        return Ok(Vec::new());
    }
    let Some(body) = tracked.strip_suffix(b"\0") else {
        return Err(PruneError::Parse(
            "git ls-files gave an unreadable index entry".to_owned(),
        ));
    };
    let mut parsed = Vec::new();
    for entry in body.split(|&byte| byte == 0) {
        let [flag, b' ', name @ ..] = entry else {
            return Err(PruneError::Parse(
                "git ls-files gave an unreadable index entry".to_owned(),
            ));
        };
        if name.is_empty() {
            return Err(PruneError::Parse(
                "git ls-files gave an unreadable index entry".to_owned(),
            ));
        }
        parsed.push((*flag, name));
    }
    assert_ne!(parsed.len(), 0);
    Ok(parsed)
}

fn unclean_reason(
    folder: &Dir,
    main_worktree: Option<&Path>,
    rules: &RebuildableRules,
) -> Result<Option<String>, PruneError> {
    let mut git = Git::at(folder, "status");
    git.args([
        "--porcelain",
        "-z",
        "--untracked-files=normal",
        "--ignored=matching",
    ]);
    let said = git_says(git.run(GIT_SAYS), "status")?;
    let mut changed = KeptFiles::default();
    let mut ignored = KeptFiles::default();
    let mut roots: Option<(OwnedFd, Option<OwnedFd>)> = None;
    for entry in parse_status_z(&said)? {
        match entry {
            StatusEntry::Ignored(path) => {
                let (wt_root, main_root) = if let Some((wt_fd, main_fd)) = &roots {
                    (wt_fd, main_fd.as_ref())
                } else {
                    let wt_fd = rustix::fs::open(
                        folder.as_path(),
                        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                        Mode::empty(),
                    )
                    .map_err(|error| {
                        PruneError::Io(format!("worktree {folder} could not be opened: {error}"))
                    })?;
                    let main_fd = open_distinct_main(&wt_fd, main_worktree);
                    let (wt_fd, main_fd) = roots.insert((wt_fd, main_fd));
                    (wt_fd as &OwnedFd, main_fd.as_ref())
                };
                classify_ignored_entry(wt_root, main_root, rules, path, &mut ignored);
            }
            StatusEntry::Changed(path) => changed.push(path),
        }
    }
    let mut git = Git::at(folder, "ls-files");
    git.args(["-v", "-z"]);
    let tracked = git_says(git.run(GIT_SAYS), "ls-files")?;
    for (flag, name) in parse_ls_files_z(&tracked)? {
        if flag.is_ascii_lowercase() {
            changed.push(name);
            continue;
        }
        if flag == b'S' {
            let path = folder.as_path().join(OsStr::from_bytes(name));
            match fs::symlink_metadata(path) {
                Ok(_) => changed.push(name),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(PruneError::Io(error.to_string())),
            }
        }
    }
    match (changed.summary(), ignored.summary()) {
        (None, None) => Ok(None),
        (Some(changed), None) => Ok(Some(format!("{CHANGED}: {changed}"))),
        (None, Some(ignored)) => Ok(Some(format!("it has ignored files: {ignored}"))),
        (Some(changed), Some(ignored)) => Ok(Some(format!(
            "{CHANGED}: {changed}; ignored files: {ignored}"
        ))),
    }
}

fn holds_another(listed: &Listed, all: &[Listed]) -> bool {
    let folder = listed.path.as_path();
    all.iter().any(|other| {
        !other.prunable && other.path != listed.path && other.path.as_path().starts_with(folder)
    })
}

fn stays(
    listed: &Listed,
    folder: &Dir,
    all: &[Listed],
    common: &OsDir,
    head: &GitOid,
    occupied: &Occupied,
    main_worktree: Option<&Path>,
    rules: &RebuildableRules,
) -> Result<Option<String>, PruneError> {
    assert_eq!(
        listed.path.keepable(),
        Some(folder),
        "stays checks the keepable path of the listed worktree"
    );
    if listed.head() != Some(head) {
        return Ok(Some(NOT_AT_HEAD.to_owned()));
    }
    if listed.main {
        return Ok(Some(MAIN.to_owned()));
    }
    if listed.locked {
        return Ok(Some(LOCKED.to_owned()));
    }
    if holds_another(listed, all) {
        return Ok(Some(HOLDS_ANOTHER.to_owned()));
    }
    let real = match verify_worktree_path_safe(common, folder) {
        Ok(real) => real,
        Err(PathRefusal::Unsafe(_)) => return Ok(Some(UNSAFE_PATH.to_owned())),
        Err(PathRefusal::Io(why)) => return Err(PruneError::Io(why)),
    };
    if let Some(why) = unclean_reason(folder, main_worktree, rules)? {
        return Ok(Some(why));
    }
    Ok(occupied
        .why_in_real(folder.as_path(), Some(&real))
        .map(str::to_owned))
}

fn at_once<T: Sync, S, R: Send>(
    items: &[T],
    state: impl Fn() -> S + Sync,
    ask: impl Fn(&mut S, &T) -> R + Sync,
) -> Vec<Result<R, String>> {
    let next = AtomicUsize::new(0);
    let answers = Mutex::new(Vec::with_capacity(items.len()));
    let asking = || {
        let mut state = state();
        for _ in 0..items.len() {
            let at = next.fetch_add(1, Ordering::Relaxed);
            let Some(item) = items.get(at) else {
                return;
            };
            let answer = panics::contained(|| ask(&mut state, item));
            let answer = answer.map_err(|Panicked| PANICKED.to_owned());
            answers
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push((at, answer));
        }
    };
    let unspawned = thread::scope(|scope| {
        for _ in 0..ASKS_AT_ONCE.min(items.len()) {
            let asker = thread::Builder::new().name("prune ask".to_owned());
            if let Err(error) = panics::spawn_in(asker, scope, asking) {
                return Some(error);
            }
        }
        None
    });
    let mut answered: Vec<Option<Result<R, String>>> = items.iter().map(|_| None).collect();
    for (at, answer) in answers.into_inner().unwrap_or_else(PoisonError::into_inner) {
        assert!(at < answered.len(), "worker index out of bounds");
        assert!(answered[at].is_none(), "each item is answered at most once");
        answered[at] = Some(answer);
    }
    let unasked = || match &unspawned {
        Some(error) => format!("no thread asks about it: {error}"),
        None => "no thread asked about it".to_owned(),
    };
    answered
        .into_iter()
        .map(|answer| answer.unwrap_or_else(|| Err(unasked())))
        .collect()
}

fn take_nul_field<'a>(rest: &mut &'a [u8]) -> Result<&'a [u8], PruneError> {
    let Some(nul) = rest.iter().position(|&byte| byte == 0) else {
        return Err(PruneError::Parse(
            "git for-each-ref gave an unreadable push target".to_owned(),
        ));
    };
    let field = &rest[..nul];
    *rest = &rest[nul + 1..];
    Ok(field)
}

fn parse_push_target(remote: &str, tracking: &str) -> Result<Option<RemoteBranch>, PruneError> {
    let Some(there) = tracking.strip_prefix(&format!("refs/remotes/{remote}/")) else {
        return Ok(None);
    };
    let remote = RemoteName::parse(remote).map_err(|why| {
        PruneError::Parse(format!(
            "git for-each-ref named an invalid push remote: {why}"
        ))
    })?;
    let branch = ShortBranch::parse(there).map_err(|why| {
        PruneError::Parse(format!(
            "git for-each-ref named an invalid push branch: {why}"
        ))
    })?;
    Ok(Some(RemoteBranch { remote, branch }))
}

fn parse_push_targets(
    said: &[u8],
    wanted: &HashMap<String, ShortBranch>,
) -> Result<HashMap<ShortBranch, RemoteBranch>, PruneError> {
    let mut targets = HashMap::new();
    let mut seen = BTreeSet::new();
    let mut rest = said;
    while !rest.is_empty() {
        let refname = take_nul_field(&mut rest)?;
        let remote = take_nul_field(&mut rest)?;
        let tracking = take_nul_field(&mut rest)?;
        rest = rest.strip_prefix(b"\n").ok_or_else(|| {
            PruneError::Parse("git for-each-ref gave an unreadable push target".to_owned())
        })?;
        let Some(branch) = std::str::from_utf8(refname)
            .ok()
            .and_then(|refname| wanted.get(refname))
        else {
            continue;
        };
        if !seen.insert(branch) {
            return Err(PruneError::Parse(format!(
                "git for-each-ref listed refs/heads/{branch} more than once"
            )));
        }
        let remote = std::str::from_utf8(remote).map_err(|why| {
            PruneError::Parse(format!(
                "git for-each-ref named a non-utf8 push remote: {why}"
            ))
        })?;
        let tracking = std::str::from_utf8(tracking).map_err(|why| {
            PruneError::Parse(format!(
                "git for-each-ref named a non-utf8 push branch: {why}"
            ))
        })?;
        if let Some(target) = parse_push_target(remote, tracking)? {
            let previous = targets.insert(branch.clone(), target);
            assert!(previous.is_none(), "each wanted branch is inserted once");
        }
    }
    Ok(targets)
}

fn push_targets(
    common: &OsDir,
    branches: &[&ShortBranch],
) -> Result<HashMap<ShortBranch, RemoteBranch>, PruneError> {
    if branches.is_empty() {
        return Ok(HashMap::new());
    }
    let mut seen = BTreeSet::new();
    let mut unique = Vec::with_capacity(branches.len());
    for &branch in branches {
        if seen.insert(branch) {
            unique.push((format!("refs/heads/{branch}"), branch.clone()));
        }
    }
    let mut targets = HashMap::with_capacity(unique.len());
    for chunk in unique.chunks(PUSH_TARGETS_PER_CALL_MAX) {
        let mut wanted = HashMap::with_capacity(chunk.len());
        let mut refs = Vec::with_capacity(chunk.len());
        for (refname, branch) in chunk {
            let previous = wanted.insert(refname.clone(), branch.clone());
            assert!(previous.is_none(), "chunk refnames are unique");
            refs.push(refname.as_str());
        }
        let mut git = Git::of(common, "for-each-ref");
        git.arg("--format=%(refname)%00%(push:remotename)%00%(push)%00");
        let said = git_says(git.named(refs).run(GIT_SAYS), "for-each-ref")?;
        for (branch, target) in parse_push_targets(&said, &wanted)? {
            let previous = targets.insert(branch, target);
            assert!(previous.is_none(), "chunks cover disjoint branches");
        }
    }
    Ok(targets)
}

fn push_target(common: &OsDir, branch: &ShortBranch) -> Result<Option<RemoteBranch>, PruneError> {
    Ok(push_targets(common, &[branch])?.remove(branch))
}

fn default_heard(common: &OsDir, remote: &RemoteName) -> Result<Option<ShortBranch>, PruneError> {
    let pointed = git::pointed(
        |command| Git::of(common, command),
        git::Symbolic::RemoteHead(remote.as_str()),
        GIT_SAYS,
    )
    .map_err(PruneError::Git)?;
    pointed
        .map(|name| {
            ShortBranch::parse(&name).map_err(|why| {
                PruneError::Parse(format!("{remote}/HEAD points to an invalid branch: {why}"))
            })
        })
        .transpose()
}

fn remote_default(common: &OsDir, remote: &RemoteName) -> Result<Option<ShortBranch>, PruneError> {
    if let Some(default) = default_heard(common, remote)? {
        return Ok(Some(default));
    }
    let mut git = Git::of(common, "ls-remote");
    git.arg("--symref");
    let said = git_says(
        git.named([remote.as_str(), "HEAD"]).run_alone(GIT_SAYS),
        "ls-remote",
    )?;
    let said = String::from_utf8_lossy(&said);
    let named = said.lines().find_map(|line| {
        line.strip_prefix("ref: refs/heads/")?
            .strip_suffix("\tHEAD")
    });
    named
        .map(|name| {
            ShortBranch::parse(name).map_err(|why| {
                PruneError::Parse(format!(
                    "ls-remote {remote} HEAD named an invalid branch: {why}"
                ))
            })
        })
        .transpose()
}

fn remote_heads(
    common: &OsDir,
    remote: &RemoteName,
) -> Result<HashMap<String, GitOid>, PruneError> {
    let mut git = Git::of(common, "ls-remote");
    git.arg("--heads");
    let said = git_says(
        git.named([remote.as_str()]).run_alone(GIT_SAYS),
        "ls-remote",
    )?;
    let said = String::from_utf8_lossy(&said);
    let mut heads = HashMap::new();
    for line in said.lines() {
        let Some((head, name)) = line.split_once('\t') else {
            continue;
        };
        let Some(name) = name.strip_prefix("refs/heads/") else {
            continue;
        };
        let head = GitOid::parse(head).map_err(|why| {
            PruneError::Parse(format!("ls-remote {remote} said {name} is at {why}"))
        })?;
        heads.insert(name.to_owned(), head);
    }
    Ok(heads)
}

fn push_urls(common: &OsDir, remote: &RemoteName) -> Result<Vec<String>, PruneError> {
    let mut git = Git::of(common, "config");
    git.args(["--get-regexp", r"^remote\..*\.(pushurl|url)$"]);
    let said = git_says(git.run(GIT_SAYS), "config")?;
    let said = String::from_utf8_lossy(&said);
    let of = |key: &str| -> Vec<String> {
        let key = format!("remote.{remote}.{key} ");
        said.lines()
            .filter_map(|line| line.strip_prefix(&key))
            .map(str::to_owned)
            .collect()
    };
    let pushes = of("pushurl");
    let urls = if pushes.is_empty() { of("url") } else { pushes };
    if urls.is_empty() {
        return Err(PruneError::Parse(format!("{remote} has no url")));
    }
    Ok(urls)
}

struct Remotes<'a> {
    common: &'a OsDir,
    heads: HashMap<RemoteName, Result<HashMap<String, GitOid>, PruneError>>,
    urls: HashMap<RemoteName, Result<Vec<String>, PruneError>>,
    logins: HashMap<String, Result<String, String>>,
}

impl Remotes<'_> {
    fn pushed(&mut self, target: Option<&RemoteBranch>, pulled: &Pulled) -> Pushed {
        let Some(RemoteBranch { remote, branch }) = target else {
            return Pushed::Nowhere;
        };
        let common = self.common;
        let heads = self
            .heads
            .entry(remote.clone())
            .or_insert_with(|| remote_heads(common, remote));
        let there = match heads {
            Ok(heads) => heads.get(branch.as_str()),
            Err(why) => return Pushed::Stays(format!("git did not reach {remote}: {why}")),
        };
        let Some(there) = there else {
            return Pushed::Nowhere;
        };
        if *there != pulled.head {
            return Pushed::Stays(format!("{remote} has it at another commit"));
        }
        if branch.as_str() != pulled.head_name {
            return Pushed::Stays("its pull request's head is another branch".to_owned());
        }
        let Some(repository) = &pulled.head_repository else {
            return Pushed::Stays("its pull request's head repository has gone".to_owned());
        };
        let urls = self
            .urls
            .entry(remote.clone())
            .or_insert_with(|| push_urls(common, remote));
        match urls {
            Ok(urls) if urls.iter().all(|url| repository.is_at(url)) => {}
            Ok(_) => {
                return Pushed::Stays(format!("{remote} is not where its pull request's head is"));
            }
            Err(why) => return Pushed::Stays(format!("git did not say where {remote} is: {why}")),
        }
        let host = repository.host();
        let login = self
            .logins
            .entry(host.to_owned())
            .or_insert_with(|| github::logged_in(host));
        match login {
            Ok(login) if pulled.author.as_deref() == Some(login.as_str()) => {
                Pushed::Goes(RemoteBranch {
                    remote: remote.clone(),
                    branch: branch.clone(),
                })
            }
            Ok(_) => Pushed::Stays("someone else wrote its pull request".to_owned()),
            Err(why) => Pushed::Stays(format!("gh did not say who you are: {why}")),
        }
    }
}

fn bytes_of(folder: &Dir) -> Option<u64> {
    let mut du = Command::new("du");
    du.args(["-sk", "--", folder.as_str()]);
    let said = program::run(&mut du, GIT_SAYS).ok()?.answer().ok()?;
    let said = String::from_utf8_lossy(&said);
    let kibibytes: u64 = said.split_whitespace().next()?.parse().ok()?;
    kibibytes.checked_mul(1024)
}

fn untold(why: &str) -> String {
    format!("luned {UNTOLD}, so it deletes nothing: {why}")
}

type SaidOfBranches = HashMap<String, Result<BranchPulls, GitHubError>>;

fn said_of_branches(repository: &RepositoryName, branches: &[&str]) -> SaidOfBranches {
    let batches: Vec<&[&str]> = branches.chunks(BRANCHES_PER_BATCH_MAX).collect();
    let answers = at_once(
        &batches,
        || (),
        |(), batch| github::branch_pulls(repository, batch),
    );
    let mut said = HashMap::with_capacity(branches.len());
    for (batch, answer) in batches.into_iter().zip(answers) {
        match answer {
            Ok(Ok(BranchPullsOutcome::Fetched(pulls))) => {
                said.extend(pulls.into_iter().map(|(branch, pulls)| (branch, Ok(pulls))));
            }
            Ok(Ok(BranchPullsOutcome::Unsupported)) => {}
            Ok(Err(GitHubError::RateLimited(hit))) => {
                let limited = |branch: &&str| {
                    (
                        (*branch).to_owned(),
                        Err(GitHubError::RateLimited(hit.clone())),
                    )
                };
                said.extend(batch.iter().map(limited));
            }
            Ok(Err(GitHubError::Failed(why))) | Err(why) => log::say(&format!(
                "prune asks {repository} of {} branches one by one: {why}",
                batch.len()
            )),
        }
    }
    said
}

enum InBatch<T> {
    Said(T),
    Unsaid,
}

struct Batched {
    viewed: ViewedRepository,
    own: SaidOfBranches,
    parent: SaidOfBranches,
}

impl Batched {
    fn ask(
        asker: &Asker,
        askable: &[OnBranch<'_>],
        common: &OsDir,
    ) -> Result<Option<Self>, GitHubError> {
        let Some(first) = askable.first() else {
            return Ok(None);
        };
        let viewed = match asker.viewed_repository(first.folder, common) {
            Ok(Some(viewed)) => viewed,
            Ok(None) | Err(GitHubError::Failed(_)) => return Ok(None),
            Err(GitHubError::RateLimited(hit)) => return Err(GitHubError::RateLimited(hit)),
        };
        let named = at_once(
            askable,
            || (),
            |(), on| github::pushes_by_name_to(&viewed.own, on.folder, on.branch.as_said()),
        );
        let branches: Vec<&str> = askable
            .iter()
            .zip(named)
            .filter(|(_, named)| matches!(named, Ok(Ok(true))))
            .map(|(on, _)| on.branch.as_str())
            .collect();
        let own = said_of_branches(&viewed.own, &branches);
        let parent = viewed.fork.as_ref().map_or_else(HashMap::new, |fork| {
            said_of_branches(&fork.parent, &branches)
        });
        Ok(Some(Batched {
            viewed,
            own,
            parent,
        }))
    }

    fn standing<'a>(&self, pulls: &'a BranchPulls, on: &OnBranch<'_>) -> Option<&'a Pulled> {
        pulls.pull_from(&self.viewed.own).filter(|pulled| {
            pulled.pull_request.is_open() || on.branch.as_str() != self.viewed.default_branch
        })
    }

    fn on_parent(&self, on: &OnBranch<'_>) -> Result<InBatch<Option<&Pulled>>, GitHubError> {
        let Some(fork) = &self.viewed.fork else {
            return Ok(InBatch::Said(None));
        };
        let head = git::named_head(on.folder, on.branch.as_str()).map_err(GitHubError::Failed)?;
        let Some(head) = head.filter(|head| fork.parent_may_have(head)) else {
            return Ok(InBatch::Said(None));
        };
        Ok(match (head, self.parent.get(on.branch.as_str())) {
            (NamedHead::OnRemote, Some(said)) => {
                InBatch::Said(self.standing(said.as_ref().map_err(Clone::clone)?, on))
            }
            (NamedHead::OnRemote, None) | (NamedHead::PullRef { .. }, _) => InBatch::Unsaid,
        })
    }

    fn pull_of(&self, on: &OnBranch<'_>) -> Result<InBatch<Option<&Pulled>>, GitHubError> {
        let Some(own) = self.own.get(on.branch.as_str()) else {
            return Ok(InBatch::Unsaid);
        };
        let own = self.standing(own.as_ref().map_err(Clone::clone)?, on);
        if own.is_some_and(|own| own.pull_request.state != State::Closed) {
            return Ok(InBatch::Said(own));
        }
        Ok(match self.on_parent(on)? {
            InBatch::Said(parent) => InBatch::Said(parent.or(own)),
            InBatch::Unsaid => InBatch::Unsaid,
        })
    }

    fn based_on(
        &self,
        repository: &RepositoryName,
        branch: &str,
    ) -> Result<InBatch<Based>, GitHubError> {
        if repo_name_key(repository) != repo_name_key(&self.viewed.own) {
            return Ok(InBatch::Unsaid);
        }
        Ok(match self.own.get(branch) {
            Some(said) => InBatch::Said(said.as_ref().map_err(Clone::clone)?.based()),
            None => InBatch::Unsaid,
        })
    }
}

fn pull_of(
    batched: Option<&Batched>,
    asker: &mut Asker,
    common: &OsDir,
    on: &OnBranch<'_>,
) -> Result<Option<Pulled>, GitHubError> {
    if let Some(batched) = batched
        && let InBatch::Said(pulled) = batched.pull_of(on)?
    {
        return Ok(pulled.cloned());
    }
    asker.pull_of_checked(
        on.folder,
        common,
        on.branch.as_said(),
        "github::pull_of",
        None,
    )
}

pub(crate) fn plan(
    dir: &Dir,
    occupied: impl FnOnce() -> Result<Occupied, String>,
    config: &PruneConfig,
) -> Result<Planned, String> {
    let occupied = occupied().map_err(|why| untold(&why))?;
    let common = git::common_dir(dir)?;
    let rules = config.rules_for_common(&common);
    let repository = git::holder(common.as_str())
        .ok_or_else(|| format!("no directory holds the repository {common}"))?;
    let listed = worktrees(&common).map_err(|why| why.to_string())?;
    let main_worktree = find_main_worktree(&listed, &common);
    let askable: Vec<OnBranch<'_>> = listed
        .iter()
        .filter(|it| !it.prunable)
        .filter_map(OnBranch::of)
        .collect();
    let mut plan = Plan {
        repository,
        goes: Vec::new(),
        kept: Vec::new(),
        unasked: Vec::new(),
    };
    let mut rate_limited = false;
    let asker = Asker::default();
    let batched = match Batched::ask(&asker, &askable, &common) {
        Ok(batched) => batched,
        Err(error) => {
            rate_limited |= error.rate_limited().is_some();
            let why = error.to_string();
            plan.unasked.extend(askable.iter().map(|on| Unasked {
                folder: on.listed.path.as_str().to_owned(),
                why: why.clone(),
            }));
            return Ok(Planned::nothing(plan, rate_limited));
        }
    };
    let batched = batched.as_ref();
    let answers = at_once(
        &askable,
        || asker.clone(),
        |asker, on: &OnBranch<'_>| pull_of(batched, asker, &common, on),
    );
    let mut merged: Vec<(OnBranch<'_>, Pulled)> = Vec::new();
    for (on, answer) in askable.into_iter().zip(answers) {
        match answer {
            Ok(Ok(Some(pulled))) if pulled.pull_request.is_merged() => {
                merged.push((on, pulled));
            }
            Ok(Ok(_)) => {}
            Ok(Err(error)) => {
                rate_limited |= error.rate_limited().is_some();
                plan.unasked.push(Unasked {
                    folder: on.listed.path.as_str().to_owned(),
                    why: error.to_string(),
                });
            }
            Err(why) => plan.unasked.push(Unasked {
                folder: on.listed.path.as_str().to_owned(),
                why,
            }),
        }
    }
    let Sorted::Going { going, protected } = sorted_out(
        &mut plan,
        &mut rate_limited,
        merged,
        &listed,
        &occupied,
        &common,
        main_worktree.as_deref(),
        &rules,
        batched,
    )?
    else {
        return Ok(Planned::nothing(plan, rate_limited));
    };
    let others = at_once(
        &going,
        || asker.clone(),
        |asker, (on, pulled, _): &Going<'_>| others_of(batched, asker, &common, on, pulled),
    );
    let mut remotes = Remotes {
        common: &common,
        heads: HashMap::new(),
        urls: HashMap::new(),
        logins: HashMap::new(),
    };
    let mut goes = Vec::new();
    for ((on, pulled, target), others) in going.into_iter().zip(others) {
        let (folder, number) = (on.folder.clone(), pulled.pull_request.number());
        let merged_into = match others {
            Ok(Ok(Others::Leave)) => None,
            Ok(Ok(Others::MergedInto(merged))) => Some(merged),
            Ok(Ok(Others::Need(why))) => {
                plan.kept.push(Kept {
                    folder: folder.into(),
                    number,
                    why,
                });
                continue;
            }
            Ok(Err(error)) => {
                rate_limited |= error.rate_limited().is_some();
                plan.unasked.push(Unasked {
                    folder: folder.into(),
                    why: error.to_string(),
                });
                continue;
            }
            Err(why) => {
                plan.unasked.push(Unasked {
                    folder: folder.into(),
                    why,
                });
                continue;
            }
        };
        let pushed = match (remotes.pushed(target.as_ref(), &pulled), merged_into) {
            (Pushed::Goes(_), Some(merged)) => {
                Pushed::Stays(format!("{merged} was merged into it"))
            }
            (pushed, _) => pushed,
        };
        let branch = on.branch.clone();
        goes.push(Goes {
            folder,
            branch,
            head: pulled.head,
            number,
            pushed,
            bytes: None,
        });
    }
    if goes.is_empty() {
        return Ok(Planned::nothing(plan, rate_limited));
    }
    let bytes = at_once(&goes, || (), |(), goes: &Goes| bytes_of(&goes.folder));
    for (goes, bytes) in goes.iter_mut().zip(bytes) {
        goes.bytes = bytes.ok().flatten();
    }
    goes.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.folder.cmp(&b.folder)));
    plan.goes = goes;
    assert_eq!(
        plan.deletes().len(),
        plan.goes.len(),
        "each planned deletion is distinct"
    );
    for goes in &plan.goes {
        assert_planned_goes_valid(&common, goes, &protected);
    }
    Ok(Planned::deletes(plan, common, protected, rate_limited))
}

type Going<'a> = (OnBranch<'a>, Pulled, Option<RemoteBranch>);

enum Sorted<'a> {
    Nothing,
    Going {
        going: Vec<Going<'a>>,
        protected: ProtectedBranches,
    },
}

enum Others {
    Need(String),
    MergedInto(PullNumber),
    Leave,
}

fn others_of(
    batched: Option<&Batched>,
    asker: &mut Asker,
    common: &OsDir,
    on: &OnBranch<'_>,
    pulled: &Pulled,
) -> Result<Others, GitHubError> {
    let dir = on.folder;
    let on_parent = batched.map_or(Ok(InBatch::Unsaid), |batched| batched.on_parent(on))?;
    let open = match on_parent {
        InBatch::Said(pulled) => pulled
            .filter(|pulled| pulled.pull_request.is_open())
            .map(|pulled| pulled.pull_request.number()),
        InBatch::Unsaid => asker.open_on_parent(dir, common, on.branch.as_said())?,
    };
    if let Some(open) = open {
        return Ok(Others::Need(format!("{open} is open on its parent")));
    }
    let Some(repository) = &pulled.head_repository else {
        return Ok(Others::Leave);
    };
    let based = batched.map_or(Ok(InBatch::Unsaid), |batched| {
        batched.based_on(repository, &pulled.head_name)
    })?;
    let based = match based {
        InBatch::Said(based) => based,
        InBatch::Unsaid => github::based_on(dir, repository, &pulled.head_name)?,
    };
    Ok(match based {
        Based::Open(open) => Others::Need(format!("{open} is based on it")),
        Based::Merged(merged) => Others::MergedInto(merged),
        Based::Neither => Others::Leave,
    })
}

enum Blocked {
    Kept(String),
    Unasked(String),
}

enum StayChecked<'a> {
    AllBlocked(Vec<((OnBranch<'a>, Pulled), Blocked)>),
    HasClean {
        first_folder: &'a Dir,
        clean_branches: Vec<&'a ShortBranch>,
        items: Vec<((OnBranch<'a>, Pulled), Option<Blocked>)>,
    },
}

fn classify_stays(
    merged: Vec<(OnBranch<'_>, Pulled)>,
    stayed: Vec<Option<Blocked>>,
) -> StayChecked<'_> {
    assert_eq!(merged.len(), stayed.len());
    let total = merged.len();
    let mut blocked_prefix = Vec::with_capacity(total);
    let mut pairs = merged.into_iter().zip(stayed);
    while let Some(((on, pulled), stay)) = pairs.next() {
        if let Some(blocked) = stay {
            blocked_prefix.push(((on, pulled), blocked));
        } else {
            let first_folder = on.folder;
            let mut clean_branches = vec![on.branch];
            let mut items = Vec::with_capacity(total);
            items.extend(
                blocked_prefix
                    .into_iter()
                    .map(|(entry, blocked)| (entry, Some(blocked))),
            );
            items.push(((on, pulled), None));
            for ((on, pulled), stay) in pairs {
                if stay.is_none() {
                    clean_branches.push(on.branch);
                }
                items.push(((on, pulled), stay));
            }
            return StayChecked::HasClean {
                first_folder,
                clean_branches,
                items,
            };
        }
    }
    StayChecked::AllBlocked(blocked_prefix)
}

fn sorted_out<'a>(
    plan: &mut Plan,
    rate_limited: &mut bool,
    merged: Vec<(OnBranch<'a>, Pulled)>,
    all: &[Listed],
    occupied: &Occupied,
    common: &OsDir,
    main_worktree: Option<&Path>,
    rules: &RebuildableRules,
    batched: Option<&Batched>,
) -> Result<Sorted<'a>, String> {
    let merged_count = merged.len();
    let stayed: Vec<Option<Blocked>> = at_once(
        &merged,
        || (),
        |(), (on, pulled): &(OnBranch<'_>, Pulled)| {
            stays(
                on.listed,
                on.folder,
                all,
                common,
                &pulled.head,
                occupied,
                main_worktree,
                rules,
            )
            .map_err(|why| why.to_string())
        },
    )
    .into_iter()
    .map(|answer| match answer.and_then(|why| why) {
        Ok(None) => None,
        Ok(Some(why)) => Some(Blocked::Kept(why)),
        Err(why) => Some(Blocked::Unasked(why)),
    })
    .collect();
    let (first_folder, clean_branches, items) = match classify_stays(merged, stayed) {
        StayChecked::AllBlocked(blocked) => {
            for ((on, pulled), why) in blocked {
                let folder = on.folder.as_str().to_owned();
                match why {
                    Blocked::Kept(why) => plan.kept.push(Kept {
                        folder,
                        number: pulled.pull_request.number(),
                        why,
                    }),
                    Blocked::Unasked(why) => plan.unasked.push(Unasked { folder, why }),
                }
            }
            return Ok(Sorted::Nothing);
        }
        StayChecked::HasClean {
            first_folder,
            clean_branches,
            items,
        } => (first_folder, clean_branches, items),
    };
    let raw_default = match batched {
        Some(batched) => batched.viewed.default_branch.clone(),
        None => match github::default_branch(first_folder) {
            Ok(name) => name,
            Err(GitHubError::RateLimited(hit)) => {
                *rate_limited = true;
                let why = hit.to_string();
                for ((on, pulled), stay) in items {
                    let folder = on.folder.as_str().to_owned();
                    match stay {
                        Some(Blocked::Kept(reason)) => plan.kept.push(Kept {
                            folder,
                            number: pulled.pull_request.number(),
                            why: reason,
                        }),
                        Some(Blocked::Unasked(reason)) => {
                            plan.unasked.push(Unasked {
                                folder,
                                why: reason,
                            });
                        }
                        None => plan.unasked.push(Unasked {
                            folder,
                            why: why.clone(),
                        }),
                    }
                }
                return Ok(Sorted::Nothing);
            }
            Err(GitHubError::Failed(why)) => return Err(why),
        },
    };
    let default = ShortBranch::parse(&raw_default)
        .map_err(|why| format!("repository default branch is invalid: {why}"))?;
    let mut protected = ProtectedBranches::new(default);
    let targets = push_targets(common, &clean_branches).map_err(|why| why.to_string())?;
    let mut defaults: HashMap<RemoteName, Result<Option<ShortBranch>, PruneError>> = HashMap::new();
    let mut going = Vec::new();
    for ((on, pulled), stay) in items {
        let (folder, number) = (on.folder.as_str().to_owned(), pulled.pull_request.number());
        if let Some(why) = stay {
            match why {
                Blocked::Kept(why) => plan.kept.push(Kept {
                    folder,
                    number,
                    why,
                }),
                Blocked::Unasked(why) => plan.unasked.push(Unasked { folder, why }),
            }
            continue;
        }
        let target = targets.get(on.branch).cloned();
        let far = target.as_ref().map(|target| {
            let remote = &target.remote;
            defaults
                .entry(remote.clone())
                .or_insert_with(|| remote_default(common, remote))
                .clone()
        });
        let far = match far.transpose() {
            Ok(far) => far.flatten(),
            Err(why) => {
                plan.unasked.push(Unasked {
                    folder,
                    why: why.to_string(),
                });
                continue;
            }
        };
        if let (Some(target), Some(far)) = (&target, &far) {
            protected.remotes.insert(target.remote.clone(), far.clone());
        }
        let is_default =
            |name: &ShortBranch| *name == protected.default || far.as_ref() == Some(name);
        let there = target.as_ref().map(|target| &target.branch);
        if is_default(on.branch) || there.is_some_and(is_default) {
            plan.kept.push(Kept {
                folder,
                number,
                why: DEFAULT.to_owned(),
            });
            continue;
        }
        going.push((on, pulled, target));
    }
    assert!(going.len() <= merged_count);
    if going.is_empty() {
        return Ok(Sorted::Nothing);
    }
    Ok(Sorted::Going { going, protected })
}

struct VerifiedWorktree<'a> {
    folder: &'a Dir,
}

enum AgreedPlan {
    Nothing,
    Delete {
        goes: Vec<Goes>,
        common: OsDir,
        protected: ProtectedBranches,
    },
}

enum Agreement {
    Changed(Plan),
    Agreed(AgreedPlan),
}

impl AgreedPlan {
    fn from_planned(planned: Planned) -> Self {
        match planned.inner {
            PlannedInner::Nothing(_) => Self::Nothing,
            PlannedInner::Deletes {
                plan,
                common,
                protected,
            } => Self::Delete {
                goes: plan.goes,
                common,
                protected,
            },
        }
    }

    fn agree(planned: Planned, agreed: &BTreeSet<Deleting>) -> Agreement {
        if planned.plan().deletes() != *agreed {
            return Agreement::Changed(planned.into_plan());
        }
        Agreement::Agreed(Self::from_planned(planned))
    }
}

#[derive(Debug, PartialEq, Eq)]
enum PathRefusal {
    Unsafe(&'static str),
    Io(String),
}

fn is_hidden_dir(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with('.'))
}

fn is_inside_git_metadata(path: &Path, common: &Path, common_is_hidden: bool) -> bool {
    let Ok(relative) = path.strip_prefix(common) else {
        return false;
    };
    if common_is_hidden {
        return true;
    }
    relative
        .components()
        .next()
        .and_then(|component| match component {
            Component::Normal(name) => name.to_str(),
            _ => None,
        })
        .is_some_and(|name| GIT_METADATA_DIRS.contains(&name))
}

fn check_worktree_path_lexical(common: &OsDir, folder: &Dir) -> Result<(), &'static str> {
    let path = folder.as_path();
    let common_path = common.as_path();
    assert!(
        !path
            .components()
            .any(|component| matches!(component, Component::ParentDir)),
        "Dir invariant violated: parent traversal in {folder}"
    );
    if path == common_path {
        return Err("refusing to delete the common git directory");
    }
    if common_path.starts_with(path) {
        return Err("refusing to delete a folder containing the common git directory");
    }
    if is_inside_git_metadata(path, common_path, is_hidden_dir(common_path)) {
        return Err("refusing to delete a path inside the common git directory");
    }
    if let Some(holder) = git::holder(common.as_str())
        && path == Path::new(&holder)
    {
        return Err("refusing to delete the repository's own folder");
    }
    Ok(())
}

fn check_worktree_path_canonical(
    real_path: &Path,
    real_common: &Path,
    real_holder: Option<&Path>,
    common_is_hidden: bool,
) -> Result<(), &'static str> {
    if real_path == real_common {
        return Err("refusing to delete a symlink to the common git directory");
    }
    if real_common.starts_with(real_path) {
        return Err("refusing to delete a path canonically containing the common git directory");
    }
    if is_inside_git_metadata(real_path, real_common, common_is_hidden) {
        return Err("refusing to delete a path canonically inside the common git directory");
    }
    if let Some(real_holder) = real_holder
        && real_path == real_holder
    {
        return Err("refusing to delete a symlink to the repository's own folder");
    }
    Ok(())
}

fn assert_worktree_path_lexical(common: &OsDir, folder: &Dir) {
    let checked = check_worktree_path_lexical(common, folder);
    assert!(checked.is_ok(), "{}: {folder}", checked.err().unwrap_or(""));
}

fn verify_worktree_path_safe(common: &OsDir, folder: &Dir) -> Result<PathBuf, PathRefusal> {
    check_worktree_path_lexical(common, folder).map_err(PathRefusal::Unsafe)?;
    let real_path = fs::canonicalize(folder).map_err(|error| {
        PathRefusal::Io(format!("cannot canonicalize worktree {folder}: {error}"))
    })?;
    let real_common = fs::canonicalize(common).map_err(|error| {
        PathRefusal::Io(format!(
            "cannot canonicalize common git directory {common}: {error}"
        ))
    })?;
    let real_holder = git::holder(common.as_str())
        .map(|holder| {
            fs::canonicalize(&holder).map_err(|error| {
                PathRefusal::Io(format!(
                    "cannot canonicalize repository folder {holder}: {error}"
                ))
            })
        })
        .transpose()?;
    let common_is_hidden = is_hidden_dir(common.as_path()) || is_hidden_dir(&real_common);
    check_worktree_path_canonical(
        &real_path,
        &real_common,
        real_holder.as_deref(),
        common_is_hidden,
    )
    .map_err(PathRefusal::Unsafe)?;
    Ok(real_path)
}

fn assert_planned_goes_valid(common: &OsDir, goes: &Goes, protected: &ProtectedBranches) {
    assert_worktree_path_lexical(common, &goes.folder);
    assert!(
        !protected.protects_local(&goes.branch, goes.pushed_remote()),
        "planned prune targets default branch {}",
        goes.branch
    );
    if let Pushed::Goes(far) = &goes.pushed {
        assert!(
            !protected.protects_remote(far),
            "planned prune targets default branch {} on {}",
            far.branch,
            far.remote
        );
    }
}

fn assert_goes_unprotected(goes: &Goes, protected: &ProtectedBranches) {
    assert!(
        !protected.protects_local(&goes.branch, goes.pushed_remote()),
        "refusing to prune default branch {}",
        goes.branch
    );
    if let Pushed::Goes(far) = &goes.pushed {
        assert!(
            !protected.protects_remote(far),
            "refusing to delete default branch {} on {}",
            far.branch,
            far.remote
        );
    }
}

fn batch_snapshot(
    common: &OsDir,
    occupied: &impl Fn() -> Result<Occupied, String>,
) -> Result<(Occupied, Vec<Listed>, Option<PathBuf>), PruneError> {
    let occupied = occupied()
        .map_err(|why| PruneError::Precondition(format!("lune cannot tell its views: {why}")))?;
    let all = worktrees(common)?;
    let main_worktree = find_main_worktree(&all, common);
    Ok((occupied, all, main_worktree))
}

fn deleted(
    agreed: AgreedPlan,
    occupied: impl Fn() -> Result<Occupied, String>,
    config: &PruneConfig,
) -> Vec<Outcome> {
    let AgreedPlan::Delete {
        goes,
        common,
        protected,
    } = agreed
    else {
        return Vec::new();
    };
    if goes.is_empty() {
        return Vec::new();
    }
    for item in &goes {
        assert_goes_unprotected(item, &protected);
    }
    let rules = config.rules_for_common(&common);
    let mut outcomes: Vec<Option<Came>> = vec![None; goes.len()];

    let (pre_occupied, pre_all, pre_main) = match batch_snapshot(&common, &occupied) {
        Ok(snapshot) => snapshot,
        Err(why) => {
            let reason = Unremoved::Worktree(why).to_string();
            return goes
                .into_iter()
                .map(|item| Outcome {
                    folder: item.folder.into(),
                    came: Came::Stays(reason.clone()),
                })
                .collect();
        }
    };

    let all_indices: Vec<usize> = (0..goes.len()).collect();
    let pre_checks = at_once(
        &all_indices,
        || (),
        |(), &idx| {
            let item = &goes[idx];
            verify_listed_worktree_in(
                &common,
                &item.folder,
                &item.branch,
                &item.head,
                &pre_occupied,
                &pre_all,
                pre_main.as_deref(),
                &rules,
            )
        },
    );

    let mut verified: Vec<Option<(VerifiedWorktree<'_>, Option<&RemoteBranch>)>> =
        (0..goes.len()).map(|_| None).collect();
    let mut remote_targets: Vec<(usize, &RemoteBranch)> = Vec::new();

    for (idx, (item, check)) in goes.iter().zip(pre_checks).enumerate() {
        match check {
            Ok(Ok(witness)) => match &item.pushed {
                Pushed::Goes(far) => {
                    let _ = witness;
                    remote_targets.push((idx, far));
                }
                Pushed::Nowhere | Pushed::Stays(_) => {
                    verified[idx] = Some((witness, None));
                }
            },
            Ok(Err(why)) => {
                outcomes[idx] = Some(Came::Stays(Unremoved::Worktree(why).to_string()));
            }
            Err(why) => {
                outcomes[idx] = Some(Came::Stays(
                    Unremoved::Worktree(PruneError::Precondition(why)).to_string(),
                ));
            }
        }
    }

    let mut remote_deleted: Vec<(usize, &RemoteBranch)> = Vec::new();
    if !remote_targets.is_empty() {
        let remote_results = at_once(
            &remote_targets,
            || (),
            |(), &(idx, far)| far_branch_deleted(&common, &goes[idx].head, far, &protected),
        );
        for (&(idx, far), result) in remote_targets.iter().zip(remote_results) {
            match result {
                Ok(Ok(())) => remote_deleted.push((idx, far)),
                Ok(Err(why)) => {
                    outcomes[idx] = Some(Came::Stays(
                        Unremoved::FarBranchStays {
                            remote: far.remote.clone(),
                            why,
                        }
                        .to_string(),
                    ));
                }
                Err(why) => {
                    outcomes[idx] = Some(Came::Stays(
                        Unremoved::FarBranchStays {
                            remote: far.remote.clone(),
                            why: PruneError::Precondition(why),
                        }
                        .to_string(),
                    ));
                }
            }
        }
    }

    if !remote_deleted.is_empty() {
        match batch_snapshot(&common, &occupied) {
            Ok((post_occupied, post_all, post_main)) => {
                let post_checks = at_once(
                    &remote_deleted,
                    || (),
                    |(), &(idx, _)| {
                        let item = &goes[idx];
                        verify_listed_worktree_in(
                            &common,
                            &item.folder,
                            &item.branch,
                            &item.head,
                            &post_occupied,
                            &post_all,
                            post_main.as_deref(),
                            &rules,
                        )
                    },
                );
                for (&(idx, far), check) in remote_deleted.iter().zip(post_checks) {
                    match check {
                        Ok(Ok(witness)) => {
                            verified[idx] = Some((witness, Some(far)));
                        }
                        Ok(Err(why)) => {
                            outcomes[idx] = Some(Came::Stays(
                                Unremoved::FarBranchGone {
                                    remote: far.remote.clone(),
                                    why,
                                }
                                .to_string(),
                            ));
                        }
                        Err(why) => {
                            outcomes[idx] = Some(Came::Stays(
                                Unremoved::FarBranchGone {
                                    remote: far.remote.clone(),
                                    why: PruneError::Precondition(why),
                                }
                                .to_string(),
                            ));
                        }
                    }
                }
            }
            Err(why) => {
                for &(idx, far) in &remote_deleted {
                    outcomes[idx] = Some(Came::Stays(
                        Unremoved::FarBranchGone {
                            remote: far.remote.clone(),
                            why: why.clone(),
                        }
                        .to_string(),
                    ));
                }
            }
        }
    }

    let mut removed_indices: Vec<usize> = Vec::new();
    for (idx, slot) in verified.into_iter().enumerate() {
        let Some((witness, far)) = slot else {
            continue;
        };
        match worktree_removed(&common, witness) {
            Ok(()) => removed_indices.push(idx),
            Err(why) => {
                let unremoved = match far {
                    Some(far) => Unremoved::FarBranchGone {
                        remote: far.remote.clone(),
                        why,
                    },
                    None => Unremoved::Worktree(why),
                };
                outcomes[idx] = Some(Came::Stays(unremoved.to_string()));
            }
        }
    }

    if !removed_indices.is_empty() {
        match worktrees(&common) {
            Ok(after_all) => {
                for idx in removed_indices {
                    let came = match branch_deleted_in(&common, &goes[idx], &protected, &after_all)
                    {
                        Ok(()) => Came::Gone,
                        Err(why) => Came::WentBut(why.reason()),
                    };
                    outcomes[idx] = Some(came);
                }
            }
            Err(why) => {
                for idx in removed_indices {
                    let err =
                        BranchError::Retry(format!("its branch {} stays: {why}", goes[idx].branch));
                    outcomes[idx] = Some(Came::WentBut(err.reason()));
                }
            }
        }
    }

    goes.into_iter()
        .zip(outcomes)
        .map(|(item, came)| {
            let Some(came) = came else {
                unreachable!("every planned deletion produces an outcome");
            };
            Outcome {
                folder: item.folder.into(),
                came,
            }
        })
        .collect()
}

pub(crate) fn deleted_as_agreed(
    dir: &Dir,
    agreed: &BTreeSet<Deleting>,
    occupied: impl Fn() -> Result<Occupied, String>,
    config: &PruneConfig,
) -> Result<Pruned, String> {
    let planned = plan(dir, &occupied, config)?;
    match AgreedPlan::agree(planned, agreed) {
        Agreement::Changed(plan) => Ok(Pruned::Changed(plan)),
        Agreement::Agreed(plan) => Ok(Pruned::Went(deleted(plan, occupied, config))),
    }
}

#[cfg(test)]
fn removed(
    common: &OsDir,
    goes: &Goes,
    protected: &ProtectedBranches,
    occupied: &impl Fn() -> Result<Occupied, String>,
    rules: &RebuildableRules,
) -> Result<(), Unremoved> {
    assert!(
        !protected.protects_local(&goes.branch, goes.pushed_remote()),
        "refusing to prune default branch {}",
        goes.branch
    );
    let verified = stands_as_planned(common, goes, occupied, rules).map_err(Unremoved::Worktree)?;
    let Pushed::Goes(far) = &goes.pushed else {
        return worktree_removed(common, verified).map_err(Unremoved::Worktree);
    };
    let _ = verified;
    far_branch_deleted(common, &goes.head, far, protected).map_err(|why| {
        Unremoved::FarBranchStays {
            remote: far.remote.clone(),
            why,
        }
    })?;
    stands_as_planned(common, goes, occupied, rules)
        .and_then(|verified| worktree_removed(common, verified))
        .map_err(|why| Unremoved::FarBranchGone {
            remote: far.remote.clone(),
            why,
        })
}

#[cfg(test)]
fn stands_as_planned<'a>(
    common: &OsDir,
    goes: &'a Goes,
    occupied: &impl Fn() -> Result<Occupied, String>,
    rules: &RebuildableRules,
) -> Result<VerifiedWorktree<'a>, PruneError> {
    let occupied = occupied()
        .map_err(|why| PruneError::Precondition(format!("lune cannot tell its views: {why}")))?;
    verify_listed_worktree(
        common,
        &goes.folder,
        &goes.branch,
        &goes.head,
        &occupied,
        rules,
    )
}

fn verify_listed_worktree<'a>(
    common: &OsDir,
    folder: &'a Dir,
    branch: &ShortBranch,
    head: &GitOid,
    occupied: &Occupied,
    rules: &RebuildableRules,
) -> Result<VerifiedWorktree<'a>, PruneError> {
    let all = worktrees(common)?;
    let main_worktree = find_main_worktree(&all, common);
    verify_listed_worktree_in(
        common,
        folder,
        branch,
        head,
        occupied,
        &all,
        main_worktree.as_deref(),
        rules,
    )
}

fn verify_listed_worktree_in<'a>(
    common: &OsDir,
    folder: &'a Dir,
    branch: &ShortBranch,
    head: &GitOid,
    occupied: &Occupied,
    all: &[Listed],
    main_worktree: Option<&Path>,
    rules: &RebuildableRules,
) -> Result<VerifiedWorktree<'a>, PruneError> {
    let listed = all
        .iter()
        .find(|listed| listed.path.keepable() == Some(folder))
        .ok_or_else(|| PruneError::Precondition("git lists no such worktree now".to_owned()))?;
    if listed.prunable {
        return Err(PruneError::Precondition(
            "git marks it prunable now".to_owned(),
        ));
    }
    if listed.branch() != Some(branch) {
        return Err(PruneError::Precondition(format!(
            "it is no longer on {branch}"
        )));
    }
    if let Some(why) = stays(
        listed,
        folder,
        all,
        common,
        head,
        occupied,
        main_worktree,
        rules,
    )? {
        return Err(PruneError::Precondition(why));
    }
    Ok(VerifiedWorktree { folder })
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "consumes the one-shot VerifiedWorktree witness produced by stands_as_planned"
)]
fn worktree_removed(common: &OsDir, target: VerifiedWorktree<'_>) -> Result<(), PruneError> {
    assert_worktree_path_lexical(common, target.folder);
    let mut git = Git::of(common, "worktree");
    git.configured(&[("status.showUntrackedFiles", "normal")])
        .arg("remove");
    git_says(
        git.named([target.folder.as_str()]).run(REMOVING),
        "worktree remove",
    )?;
    cleanup_managed_parent(target.folder.as_path());
    Ok(())
}

fn cleanup_managed_parent(worktree: &Path) {
    let Ok(managed_root) = crate::state::worktrees_folder() else {
        return;
    };
    cleanup_managed_parent_in(worktree, &managed_root);
}

fn cleanup_managed_parent_in(worktree: &Path, managed_root: &Path) {
    let Ok(managed_root) = fs::canonicalize(managed_root) else {
        return;
    };
    let Some(parent) = worktree.parent() else {
        return;
    };
    let Ok(canonical_parent) = fs::canonicalize(parent) else {
        return;
    };
    if canonical_parent.parent() == Some(managed_root.as_path()) {
        let _ = fs::remove_dir(&canonical_parent);
    }
}

fn landed_default(checkout: &LandingCheckout) -> Result<bool, PruneError> {
    let location = &checkout.location;
    if git::default_branch_in(&location.common_dir, GIT_SAYS)
        .map_err(PruneError::Git)?
        .branch()
        == location.branch.as_str()
    {
        return Ok(true);
    }
    let Some(target) = push_target(&location.common_dir, &location.branch)? else {
        return Ok(false);
    };
    Ok(remote_default(&location.common_dir, &target.remote)?.as_ref() == Some(&location.branch))
}

fn worktree_git_dir(folder: &Path) -> Result<OsDir, PruneError> {
    assert!(folder.is_absolute());
    let mut git = Git::at(folder, "rev-parse");
    git.arg("--absolute-git-dir");
    let path = git::one_line(git_says(git.run(GIT_SAYS), "rev-parse --absolute-git-dir")?)
        .ok_or_else(|| PruneError::Parse("git gave no worktree git directory".to_owned()))?;
    OsDir::parse(&path).map_err(PruneError::Parse)
}

fn git_operation_in(admin: &OsDir) -> Result<Option<&'static str>, PruneError> {
    for (marker, operation) in [
        ("rebase-merge", "rebase"),
        ("rebase-apply", "rebase or am"),
        ("BISECT_START", "bisect"),
        ("MERGE_HEAD", "merge"),
        ("CHERRY_PICK_HEAD", "cherry-pick"),
        ("REVERT_HEAD", "revert"),
        ("sequencer", "sequencer"),
    ] {
        let path = admin.as_path().join(marker);
        if path
            .try_exists()
            .map_err(|why| PruneError::Io(format!("{}: {why}", path.display())))?
        {
            return Ok(Some(operation));
        }
    }
    Ok(None)
}

fn git_operation(folder: &Path) -> Result<Option<&'static str>, PruneError> {
    let admin = worktree_git_dir(folder)?;
    git_operation_in(&admin)
}

pub(crate) fn remove_landed(
    checkout: &LandingCheckout,
    occupied: &Occupied,
    rules: &RebuildableRules,
) -> Result<(), PruneError> {
    let location = &checkout.location;
    let folder = &location.folder;
    let common = &location.common_dir;
    match fs::symlink_metadata(folder) {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            if common
                .as_path()
                .try_exists()
                .map_err(|why| PruneError::Io(why.to_string()))?
                && worktrees(common)?
                    .iter()
                    .any(|tree| tree.path.keepable() == Some(folder))
            {
                return Err(PruneError::Precondition(
                    "git still lists the missing worktree".to_owned(),
                ));
            }
            return Ok(());
        }
        Err(error) => return Err(PruneError::Io(error.to_string())),
    }
    if git::common_dir(folder).map_err(PruneError::Git)? != *common {
        return Err(PruneError::Precondition(
            "the worktree now belongs to another repository".to_owned(),
        ));
    }
    if landed_default(checkout)? {
        return Err(PruneError::Precondition(DEFAULT.to_owned()));
    }
    if let Some(operation) = git_operation(folder.as_path())? {
        return Err(PruneError::Precondition(format!(
            "git {operation} is in progress"
        )));
    }
    let verified = verify_listed_worktree(
        common,
        folder,
        &location.branch,
        &checkout.head,
        occupied,
        rules,
    )?;
    worktree_removed(common, verified)
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum BranchError {
    Kept(String),
    Retry(String),
}

impl BranchError {
    fn reason(self) -> String {
        match self {
            Self::Kept(why) | Self::Retry(why) => why,
        }
    }
}

pub(crate) fn delete_landed_branch(checkout: &LandingCheckout) -> Result<(), BranchError> {
    let location = &checkout.location;
    match fs::symlink_metadata(&location.folder) {
        Ok(_) => return Err(BranchError::Kept("the worktree folder exists".to_owned())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(BranchError::Retry(error.to_string())),
    }
    let common = &location.common_dir;
    if !common
        .as_path()
        .try_exists()
        .map_err(|why| BranchError::Retry(why.to_string()))?
    {
        return Err(BranchError::Kept(format!(
            "the repository {common} has gone"
        )));
    }
    let name = format!("refs/heads/{}", location.branch);
    let mut git = Git::of(common, "show-ref");
    git.arg("--exists");
    let ran = git
        .named([name])
        .run(GIT_SAYS)
        .map_err(|why| BranchError::Retry(why.to_string()))?;
    if matches!(ran, Ran::Ended { status, .. } if status.code() == Some(2)) {
        return Ok(());
    }
    ran.answer().map_err(BranchError::Retry)?;
    if landed_default(checkout).map_err(|why| BranchError::Retry(why.to_string()))? {
        return Err(BranchError::Kept(DEFAULT.to_owned()));
    }
    let listed = worktrees(common).map_err(|why| BranchError::Retry(why.to_string()))?;
    if listed
        .iter()
        .any(|tree| tree.path.keepable() == Some(&location.folder))
    {
        return Err(BranchError::Kept(
            "git still lists the missing worktree".to_owned(),
        ));
    }
    delete_local_tip(common, &location.branch, &checkout.head, &listed)
}

fn far_branch_deleted(
    common: &OsDir,
    head: &GitOid,
    far: &RemoteBranch,
    protected: &ProtectedBranches,
) -> Result<(), PruneError> {
    let RemoteBranch { remote, branch } = far;
    assert!(
        !protected.protects_remote(far),
        "refusing to delete default branch {branch} on {remote}"
    );
    let mut git = Git::of(common, "push");
    git.leased(branch, git::Lease::At(head));
    git_says(
        git.named([remote.as_str(), &format!(":refs/heads/{branch}")])
            .run_alone(GIT_SAYS),
        "push",
    )
    .map(drop)
}

#[cfg(test)]
fn branch_deleted(
    common: &OsDir,
    goes: &Goes,
    protected: &ProtectedBranches,
) -> Result<(), BranchError> {
    assert!(
        !protected.protects_local(&goes.branch, goes.pushed_remote()),
        "refusing to delete default branch {}",
        goes.branch
    );
    let listed = worktrees(common)
        .map_err(|why| BranchError::Retry(format!("its branch {} stays: {why}", goes.branch)))?;
    branch_deleted_in(common, goes, protected, &listed)
}

fn branch_deleted_in(
    common: &OsDir,
    goes: &Goes,
    protected: &ProtectedBranches,
    listed: &[Listed],
) -> Result<(), BranchError> {
    assert!(
        !protected.protects_local(&goes.branch, goes.pushed_remote()),
        "refusing to delete default branch {}",
        goes.branch
    );
    delete_local_tip(common, &goes.branch, &goes.head, listed)
}

fn delete_local_tip(
    common: &OsDir,
    branch: &ShortBranch,
    head: &GitOid,
    listed: &[Listed],
) -> Result<(), BranchError> {
    let stays = |why: &str| format!("its branch {branch} stays: {why}");
    let on_it = |listed: &&Listed| listed.branch() == Some(branch);
    if let Some(other) = listed.iter().find(on_it) {
        return Err(BranchError::Kept(stays(&format!(
            "the worktree {} is on it",
            other.path
        ))));
    }
    for tree in listed
        .iter()
        .filter(|tree| matches!(tree.kind, WorktreeKind::Detached { .. }))
    {
        let operation = git_operation(tree.path.as_path())
            .map_err(|why| BranchError::Kept(stays(&why.to_string())))?;
        if let Some(operation) = operation {
            return Err(BranchError::Kept(stays(&format!(
                "{} has a {operation} in progress",
                tree.path
            ))));
        }
    }
    let mut git = Git::of(common, "update-ref");
    git.args(["--no-deref", "-d"]);
    let name = format!("refs/heads/{branch}");
    match git.named([name.as_str(), head.as_str()]).run(GIT_SAYS) {
        Ok(Ran::Ended { status, stderr, .. })
            if !status.success() && stderr.windows(MOVED.len()).any(|window| window == MOVED) =>
        {
            return Err(BranchError::Kept(stays("it has moved")));
        }
        ran => git_says(ran, "update-ref -d")
            .map_err(|why| BranchError::Retry(stays(&why.to_string())))?,
    };
    unset(common, branch).map_err(|why| {
        BranchError::Kept(format!(
            "its branch {branch} went, but its settings stay: {why}"
        ))
    })
}

fn unset(common: &OsDir, branch: &ShortBranch) -> Result<(), PruneError> {
    let mut git = Git::of(common, "config");
    git.arg("--remove-section");
    match git.named([format!("branch.{branch}")]).run(GIT_SAYS) {
        Ok(Ran::Ended { status, stderr, .. }) if !status.success() && stderr.starts_with(UNSET) => {
            Ok(())
        }
        ran => git_says(ran, "config").map(drop),
    }
}

const CACHE_REMOVE_DEPTH_MAX: usize = 128;
const CACHE_REMOVE_BATCH_MAX: usize = 4096;
const CACHE_REMOVE_ENTRIES_MAX: usize = 1_000_000;
const IDLE_CHECK_ENTRIES_MAX: usize = 4096;

const _: () = assert!(CACHE_REMOVE_DEPTH_MAX > 0);
const _: () = assert!(CACHE_REMOVE_BATCH_MAX > 0);
const _: () = assert!(CACHE_REMOVE_ENTRIES_MAX >= CACHE_REMOVE_BATCH_MAX);
const _: () = assert!(IDLE_CHECK_ENTRIES_MAX > 0);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct MergedSweepReport {
    pub pruned: usize,
    pub reclaimed_bytes: u64,
    pub skipped: usize,
    pub rate_limited: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct CacheStripReport {
    pub stripped_entries: usize,
    pub reclaimed_bytes: u64,
    pub skipped_worktrees: usize,
}

pub(crate) fn sweep_merged(
    dir: &Dir,
    occupied: impl Fn() -> Result<Occupied, String>,
    config: &PruneConfig,
) -> Result<MergedSweepReport, String> {
    let planned = plan(dir, &occupied, config)?;
    let rate_limited = planned.rate_limited();
    let initial = planned.plan();
    let mut skipped = initial.kept.len().saturating_add(initial.unasked.len());
    if initial.goes.is_empty() {
        return Ok(MergedSweepReport {
            pruned: 0,
            reclaimed_bytes: 0,
            skipped,
            rate_limited,
        });
    }
    let planned_count = initial.goes.len();
    let bytes_by_folder: HashMap<String, u64> = initial
        .goes
        .iter()
        .filter_map(|goes| Some((goes.folder.as_str().to_owned(), goes.bytes?)))
        .collect();
    let outcomes = deleted(AgreedPlan::from_planned(planned), occupied, config);
    assert_eq!(outcomes.len(), planned_count);
    let mut pruned = 0usize;
    let mut reclaimed_bytes = 0u64;
    let mut dropped = Vec::new();
    for outcome in outcomes {
        match outcome.came {
            Came::Gone | Came::WentBut(_) => {
                pruned = pruned.saturating_add(1);
                reclaimed_bytes = reclaimed_bytes
                    .saturating_add(bytes_by_folder.get(&outcome.folder).copied().unwrap_or(0));
                if let Ok(folder) = Dir::parse(&outcome.folder) {
                    dropped.push(folder);
                }
            }
            Came::Stays(_) => {
                skipped = skipped.saturating_add(1);
            }
        }
    }
    assert!(pruned <= planned_count);
    if !dropped.is_empty()
        && let Err(error) = crate::trust::TrustStore::system().untrust_worktrees(&dropped)
    {
        log::say(&format!(
            "cleanup: removing trust for pruned worktrees: {error}"
        ));
    }
    Ok(MergedSweepReport {
        pruned,
        reclaimed_bytes,
        skipped,
        rate_limited,
    })
}

enum IdleProbe {
    NothingToStrip,
    Skipped,
    Strippable(Vec<Vec<u8>>),
}

fn probe_idle_worktree(
    folder: &Dir,
    rules: &RebuildableRules,
    idle_for: Duration,
    now: SystemTime,
) -> IdleProbe {
    assert!(!idle_for.is_zero());
    let Ok(admin) = worktree_git_dir(folder.as_path()) else {
        return IdleProbe::Skipped;
    };
    if !matches!(git_operation_in(&admin), Ok(None)) {
        return IdleProbe::Skipped;
    }
    let mut git = Git::at(folder, "status");
    git.args([
        "--porcelain",
        "-z",
        "--untracked-files=normal",
        "--ignored=matching",
    ]);
    let Ok(said) = git_says(git.run(GIT_SAYS), "status") else {
        return IdleProbe::Skipped;
    };
    let Ok(entries) = parse_status_z(&said) else {
        return IdleProbe::Skipped;
    };
    let ignored_paths: Vec<Vec<u8>> = entries
        .iter()
        .filter_map(|entry| match entry {
            StatusEntry::Ignored(path) => Some((*path).to_vec()),
            StatusEntry::Changed(_) => None,
        })
        .collect();
    if ignored_paths.is_empty() {
        return IdleProbe::NothingToStrip;
    }
    if !worktree_is_idle(folder, &admin, &entries, idle_for, now) {
        return IdleProbe::Skipped;
    }
    let Ok((root, root_stat)) = open_worktree_root(folder) else {
        return IdleProbe::Skipped;
    };
    let all_kept = ignored_paths.iter().all(|raw_path| {
        matches!(
            open_disposable_ignored(&root, &root_stat, raw_path, rules),
            Ok(None)
        )
    });
    if all_kept {
        return IdleProbe::NothingToStrip;
    }
    IdleProbe::Strippable(ignored_paths)
}

fn open_worktree_root(folder: &Dir) -> io::Result<(OwnedFd, rustix::fs::Stat)> {
    let root = rustix::fs::open(
        folder.as_path(),
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    let root_stat = rustix::fs::fstat(&root)?;
    Ok((root, root_stat))
}

pub(crate) fn strip_idle_caches(
    dir: &Dir,
    idle_for: Duration,
    now: SystemTime,
    occupied: impl Fn() -> Result<Occupied, String>,
    config: &PruneConfig,
) -> Result<CacheStripReport, String> {
    assert!(!idle_for.is_zero());
    let initial_occupied = occupied().map_err(|why| untold(&why))?;
    let common = git::common_dir(dir)?;
    let rules = config.rules_for_common(&common);
    let listed = worktrees(&common).map_err(|why| why.to_string())?;
    let main_worktree = find_main_worktree(&listed, &common);
    let mut report = CacheStripReport::default();
    let mut candidates = Vec::new();
    for tree in &listed {
        if tree.prunable
            || tree.main
            || matches!(tree.kind, WorktreeKind::Bare)
            || main_worktree.as_deref() == Some(tree.path.as_path())
        {
            continue;
        }
        let Some(folder) = tree.path.keepable() else {
            report.skipped_worktrees = report.skipped_worktrees.saturating_add(1);
            continue;
        };
        if tree.locked || holds_another(tree, &listed) {
            report.skipped_worktrees = report.skipped_worktrees.saturating_add(1);
            continue;
        }
        let Ok(real) = verify_worktree_path_safe(&common, folder) else {
            report.skipped_worktrees = report.skipped_worktrees.saturating_add(1);
            continue;
        };
        if initial_occupied
            .why_in_real(folder.as_path(), Some(&real))
            .is_some()
        {
            report.skipped_worktrees = report.skipped_worktrees.saturating_add(1);
            continue;
        }
        candidates.push(folder);
    }
    let probed = at_once(
        &candidates,
        || (),
        |(), folder: &&Dir| probe_idle_worktree(folder, &rules, idle_for, now),
    );
    assert_eq!(probed.len(), candidates.len());
    for (folder, probe) in candidates.into_iter().zip(probed) {
        let probe = probe.unwrap_or_else(|why| {
            log::say(&format!(
                "cleanup: could not check {folder} for idle caches: {why}"
            ));
            IdleProbe::Skipped
        });
        let fresh_probe = match probe {
            IdleProbe::Strippable(_) => probe_idle_worktree(folder, &rules, idle_for, now),
            IdleProbe::NothingToStrip | IdleProbe::Skipped => probe,
        };
        let ignored_paths = match fresh_probe {
            IdleProbe::Strippable(ignored_paths) => ignored_paths,
            IdleProbe::NothingToStrip => continue,
            IdleProbe::Skipped => {
                report.skipped_worktrees = report.skipped_worktrees.saturating_add(1);
                continue;
            }
        };
        let Ok((root, root_stat)) = open_worktree_root(folder) else {
            report.skipped_worktrees = report.skipped_worktrees.saturating_add(1);
            continue;
        };
        let Ok(fresh_occupied) = occupied() else {
            report.skipped_worktrees = report.skipped_worktrees.saturating_add(1);
            continue;
        };
        for raw_path in ignored_paths {
            let entry = match open_disposable_ignored(&root, &root_stat, &raw_path, &rules) {
                Ok(Some(entry)) => entry,
                Ok(None) => continue,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => {
                    log::say(&format!(
                        "cleanup: could not inspect cache {} in {folder}: {error}",
                        display_path(&raw_path)
                    ));
                    continue;
                }
            };
            let Ok(fresh_real) = verify_worktree_path_safe(&common, folder) else {
                report.skipped_worktrees = report.skipped_worktrees.saturating_add(1);
                break;
            };
            let Ok(fresh_stat) =
                rustix::fs::statat(rustix::fs::CWD, &fresh_real, AtFlags::SYMLINK_NOFOLLOW)
            else {
                report.skipped_worktrees = report.skipped_worktrees.saturating_add(1);
                break;
            };
            if fresh_stat.st_dev != root_stat.st_dev || fresh_stat.st_ino != root_stat.st_ino {
                report.skipped_worktrees = report.skipped_worktrees.saturating_add(1);
                break;
            }
            if fresh_occupied
                .why_in_real(folder.as_path(), Some(&fresh_real))
                .is_some()
            {
                report.skipped_worktrees = report.skipped_worktrees.saturating_add(1);
                break;
            }
            match remove_disposable_entry(&root, &root_stat, entry) {
                Ok(reclaimed) => {
                    report.stripped_entries = report.stripped_entries.saturating_add(1);
                    report.reclaimed_bytes = report.reclaimed_bytes.saturating_add(reclaimed);
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => {
                    log::say(&format!(
                        "cleanup: could not strip cache {} in {folder}: {error}",
                        display_path(&raw_path)
                    ));
                }
            }
        }
    }
    Ok(report)
}

fn is_older_than(mtime: SystemTime, idle_for: Duration, now: SystemTime) -> bool {
    assert!(!idle_for.is_zero());
    now.duration_since(mtime).is_ok_and(|age| age >= idle_for)
}

fn path_is_idle(path: &Path, idle_for: Duration, now: SystemTime) -> bool {
    assert!(!idle_for.is_zero());
    fs::symlink_metadata(path)
        .and_then(|meta| meta.modified())
        .is_ok_and(|mtime| is_older_than(mtime, idle_for, now))
}

fn worktree_is_idle(
    folder: &Dir,
    admin: &OsDir,
    entries: &[StatusEntry<'_>],
    idle_for: Duration,
    now: SystemTime,
) -> bool {
    assert!(!idle_for.is_zero());
    if !path_is_idle(folder.as_path(), idle_for, now) {
        return false;
    }
    for marker in ["HEAD", "index", "logs/HEAD"] {
        let path = admin.as_path().join(marker);
        match fs::symlink_metadata(&path) {
            Ok(meta) => {
                if !meta
                    .modified()
                    .is_ok_and(|mtime| is_older_than(mtime, idle_for, now))
                {
                    return false;
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(_) => return false,
        }
    }
    for entry in entries {
        if let StatusEntry::Changed(raw_path) = entry {
            let Some(components) = parse_ignored_components(raw_path) else {
                return false;
            };
            let mut path = folder.as_path().to_path_buf();
            for part in components {
                path.push(OsStr::from_bytes(part));
            }
            match fs::symlink_metadata(&path) {
                Ok(meta) => {
                    if !meta
                        .modified()
                        .is_ok_and(|mtime| is_older_than(mtime, idle_for, now))
                    {
                        return false;
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    if let Some(parent) = path.parent()
                        && parent.starts_with(folder.as_path())
                        && !path_is_idle(parent, idle_for, now)
                    {
                        return false;
                    }
                }
                Err(_) => return false,
            }
        }
    }
    let Ok(children) = fs::read_dir(folder.as_path()) else {
        return false;
    };
    for (seen, child) in children.enumerate() {
        if seen >= IDLE_CHECK_ENTRIES_MAX {
            return false;
        }
        let Ok(child) = child else {
            return false;
        };
        if !path_is_idle(&child.path(), idle_for, now) {
            return false;
        }
    }
    true
}

fn parse_ignored_components(raw_path: &[u8]) -> Option<Vec<&[u8]>> {
    assert_ne!(raw_path, b"");
    assert!(!raw_path.contains(&0));
    let trimmed = raw_path.strip_suffix(b"/").unwrap_or(raw_path);
    if trimmed.is_empty() {
        return None;
    }
    let components: Vec<&[u8]> = trimmed.split(|&byte| byte == b'/').collect();
    if components.is_empty()
        || components.len() >= IGNORED_PATH_COMPONENTS_MAX
        || components[0] == b".git"
        || components
            .iter()
            .any(|part| part.is_empty() || *part == b"." || *part == b"..")
    {
        return None;
    }
    assert_ne!(components, [] as [&[u8]; 0]);
    assert!(components.len() < IGNORED_PATH_COMPONENTS_MAX);
    Some(components)
}

enum DisposableEntry {
    NixResultLink {
        parent: Option<OwnedFd>,
        leaf: OsString,
        size_bytes: u64,
    },
    CacheDir {
        parent: Option<OwnedFd>,
        leaf: OsString,
        dir_fd: OwnedFd,
    },
}

fn open_disposable_ignored(
    root: &OwnedFd,
    root_stat: &rustix::fs::Stat,
    raw_path: &[u8],
    rules: &RebuildableRules,
) -> io::Result<Option<DisposableEntry>> {
    assert_ne!(raw_path, b"");
    assert!(!raw_path.contains(&0));
    let Some(components) = parse_ignored_components(raw_path) else {
        return Ok(None);
    };
    let str_parts = str_components(&components);
    let dir_flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut held: Option<OwnedFd> = None;
    for &part in &components[..components.len() - 1] {
        let parent = held.as_ref().unwrap_or(root);
        let dir = rustix::fs::openat(parent, OsStr::from_bytes(part), dir_flags, Mode::empty())?;
        let dir_stat = rustix::fs::fstat(&dir)?;
        if FileType::from_raw_mode(dir_stat.st_mode) != FileType::Directory
            || dir_stat.st_dev != root_stat.st_dev
        {
            return Ok(None);
        }
        held = Some(dir);
    }
    let parent = held.as_ref().unwrap_or(root);
    let leaf = OsStr::from_bytes(components[components.len() - 1]);
    let stat = rustix::fs::statat(parent, leaf, AtFlags::SYMLINK_NOFOLLOW)?;
    match FileType::from_raw_mode(stat.st_mode) {
        FileType::Symlink if is_nix_result_link(leaf) => Ok(Some(DisposableEntry::NixResultLink {
            parent: held,
            leaf: leaf.to_os_string(),
            size_bytes: u64::try_from(stat.st_size).unwrap_or(0),
        })),
        FileType::Directory => {
            if stat.st_dev != root_stat.st_dev {
                return Ok(None);
            }
            let dir_fd = rustix::fs::openat(parent, leaf, dir_flags, Mode::empty())?;
            let opened_stat = rustix::fs::fstat(&dir_fd)?;
            if FileType::from_raw_mode(opened_stat.st_mode) != FileType::Directory
                || opened_stat.st_dev != root_stat.st_dev
            {
                return Ok(None);
            }
            let matched = str_parts
                .as_deref()
                .is_some_and(|parts| rules.matches_entry(parts, true));
            let disposable = matched || dir_has_cachedir_tag_fd(&dir_fd);
            if disposable {
                Ok(Some(DisposableEntry::CacheDir {
                    parent: held,
                    leaf: leaf.to_os_string(),
                    dir_fd,
                }))
            } else {
                Ok(None)
            }
        }
        _ => Ok(None),
    }
}

fn remove_disposable_entry(
    root: &OwnedFd,
    root_stat: &rustix::fs::Stat,
    entry: DisposableEntry,
) -> io::Result<u64> {
    match entry {
        DisposableEntry::NixResultLink {
            parent,
            leaf,
            size_bytes,
        } => {
            let dir_parent = parent.as_ref().unwrap_or(root);
            rustix::fs::unlinkat(dir_parent, &leaf, AtFlags::empty())?;
            Ok(size_bytes)
        }
        DisposableEntry::CacheDir {
            parent,
            leaf,
            dir_fd,
        } => {
            let dir_parent = parent.as_ref().unwrap_or(root);
            remove_dir_tree_nofollow(dir_parent, &leaf, dir_fd, root_stat)
        }
    }
}

fn ensure_owner_rwx(dir_fd: &OwnedFd) -> io::Result<()> {
    let stat = rustix::fs::fstat(dir_fd)?;
    assert_eq!(FileType::from_raw_mode(stat.st_mode), FileType::Directory);
    let current = Mode::from_raw_mode(stat.st_mode);
    if !current.contains(Mode::RWXU) {
        rustix::fs::fchmod(dir_fd, current | Mode::RWXU)?;
    }
    Ok(())
}

fn read_dir_batch(dir_fd: &OwnedFd) -> io::Result<(Vec<OsString>, bool)> {
    rustix::fs::seek(dir_fd, SeekFrom::Start(0))?;
    let mut dir = rustix::fs::Dir::read_from(dir_fd)?;
    let mut batch = Vec::new();
    let mut has_more = false;
    let reads_max = CACHE_REMOVE_BATCH_MAX + 3;
    for _ in 0..reads_max {
        let Some(entry) = dir.next() else {
            break;
        };
        let entry = entry?;
        let name = entry.file_name().to_bytes();
        if name == b"." || name == b".." {
            continue;
        }
        if batch.len() >= CACHE_REMOVE_BATCH_MAX {
            has_more = true;
            break;
        }
        batch.push(OsStr::from_bytes(name).to_os_string());
    }
    assert!(batch.len() <= CACHE_REMOVE_BATCH_MAX);
    Ok((batch, has_more))
}

struct RemoveDirFrame {
    dir_fd: OwnedFd,
    leaf: OsString,
    pending: Vec<OsString>,
    has_more: bool,
}

fn remove_dir_tree_nofollow(
    parent: &OwnedFd,
    leaf: &OsStr,
    dir_fd: OwnedFd,
    root_stat: &rustix::fs::Stat,
) -> io::Result<u64> {
    assert!(!leaf.is_empty());
    assert!(!leaf.as_bytes().contains(&b'/'));
    ensure_owner_rwx(&dir_fd)?;
    let dir_flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut stack = Vec::with_capacity(CACHE_REMOVE_DEPTH_MAX.min(16));
    stack.push(RemoveDirFrame {
        dir_fd,
        leaf: leaf.to_os_string(),
        pending: Vec::new(),
        has_more: true,
    });
    let mut total_bytes = 0u64;
    let mut removed_entries = 0usize;
    let steps_max = CACHE_REMOVE_ENTRIES_MAX
        .saturating_mul(3)
        .saturating_add(CACHE_REMOVE_DEPTH_MAX)
        .saturating_add(16);
    for _ in 0..steps_max {
        if stack.is_empty() {
            return Ok(total_bytes);
        }
        let stack_depth = stack.len();
        assert!(stack_depth <= CACHE_REMOVE_DEPTH_MAX + 1);
        let top = stack.last_mut().expect("stack is non-empty");
        if top.pending.is_empty() && top.has_more {
            let (batch, has_more) = read_dir_batch(&top.dir_fd)?;
            top.pending = batch;
            top.has_more = has_more && !top.pending.is_empty();
            continue;
        }
        if let Some(child) = top.pending.pop() {
            let stat = match rustix::fs::statat(&top.dir_fd, &child, AtFlags::SYMLINK_NOFOLLOW) {
                Ok(stat) => stat,
                Err(error) if io::Error::from(error).kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            };
            if FileType::from_raw_mode(stat.st_mode) == FileType::Directory {
                if stat.st_dev != root_stat.st_dev {
                    return Err(io::Error::other(
                        "cache directory crosses filesystem boundary",
                    ));
                }
                if stack_depth > CACHE_REMOVE_DEPTH_MAX {
                    return Err(io::Error::other("cache directory nesting exceeded limit"));
                }
                let child_fd =
                    match rustix::fs::openat(&top.dir_fd, &child, dir_flags, Mode::empty()) {
                        Ok(fd) => fd,
                        Err(error) if io::Error::from(error).kind() == io::ErrorKind::NotFound => {
                            continue;
                        }
                        Err(error) => return Err(error.into()),
                    };
                let child_stat = rustix::fs::fstat(&child_fd)?;
                if FileType::from_raw_mode(child_stat.st_mode) != FileType::Directory {
                    continue;
                }
                if child_stat.st_dev != root_stat.st_dev {
                    return Err(io::Error::other(
                        "cache directory crosses filesystem boundary",
                    ));
                }
                ensure_owner_rwx(&child_fd)?;
                stack.push(RemoveDirFrame {
                    dir_fd: child_fd,
                    leaf: child,
                    pending: Vec::new(),
                    has_more: true,
                });
            } else {
                if removed_entries >= CACHE_REMOVE_ENTRIES_MAX {
                    return Err(io::Error::other(
                        "cache directory entry count exceeded limit",
                    ));
                }
                total_bytes = total_bytes.saturating_add(u64::try_from(stat.st_size).unwrap_or(0));
                match rustix::fs::unlinkat(&top.dir_fd, &child, AtFlags::empty()) {
                    Ok(()) => {}
                    Err(error) if io::Error::from(error).kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error.into()),
                }
                removed_entries += 1;
            }
            continue;
        }
        if removed_entries >= CACHE_REMOVE_ENTRIES_MAX {
            return Err(io::Error::other(
                "cache directory entry count exceeded limit",
            ));
        }
        let finished = stack.pop().expect("stack is non-empty");
        drop(finished.dir_fd);
        let dir_parent = stack.last().map_or(parent, |frame| &frame.dir_fd);
        match rustix::fs::unlinkat(dir_parent, &finished.leaf, AtFlags::REMOVEDIR) {
            Ok(()) => {}
            Err(error) if io::Error::from(error).kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        removed_entries += 1;
    }
    Err(io::Error::other(
        "cache directory removal step limit exceeded",
    ))
}

impl From<&RemoteBranch> for api::prunes_response::RemoteBranch {
    fn from(far: &RemoteBranch) -> Self {
        let (remote, branch) = (
            far.remote.as_str().to_owned(),
            far.branch.as_str().to_owned(),
        );
        api::prunes_response::RemoteBranch { remote, branch }
    }
}

impl TryFrom<api::prunes_response::RemoteBranch> for RemoteBranch {
    type Error = String;

    fn try_from(far: api::prunes_response::RemoteBranch) -> Result<Self, String> {
        let remote = RemoteName::parse(&far.remote).map_err(|why| format!("remote: {why}"))?;
        let branch =
            ShortBranch::parse(&far.branch).map_err(|why| format!("remote branch: {why}"))?;
        Ok(RemoteBranch { remote, branch })
    }
}

fn pull_number(number: u32) -> Result<PullNumber, String> {
    PullNumber::of(number).ok_or_else(|| "a pruned pull request of number 0".to_owned())
}

impl From<&Goes> for api::prunes_response::Goes {
    fn from(goes: &Goes) -> Self {
        use api::prunes_response::goes::Pushed as Said;
        let pushed = match &goes.pushed {
            Pushed::Nowhere => None,
            Pushed::Goes(far) => Some(Said::Remote(far.into())),
            Pushed::Stays(why) => Some(Said::Stays(why.clone())),
        };
        api::prunes_response::Goes {
            folder: goes.folder.as_str().to_owned(),
            branch: goes.branch.as_str().to_owned(),
            head: goes.head.as_str().to_owned(),
            number: goes.number.get().get(),
            pushed,
            bytes: goes.bytes,
        }
    }
}

impl TryFrom<api::prunes_response::Goes> for Goes {
    type Error = String;

    fn try_from(goes: api::prunes_response::Goes) -> Result<Self, String> {
        use api::prunes_response::goes::Pushed as Said;
        let number = pull_number(goes.number)?;
        let folder = Dir::parse(&goes.folder).map_err(|why| format!("folder: {why}"))?;
        let branch = ShortBranch::parse(&goes.branch).map_err(|why| format!("branch: {why}"))?;
        let head = GitOid::parse(&goes.head).map_err(|why| format!("head: {why}"))?;
        let pushed = match goes.pushed {
            None => Pushed::Nowhere,
            Some(Said::Remote(far)) => Pushed::Goes(RemoteBranch::try_from(far)?),
            Some(Said::Stays(why)) => Pushed::Stays(why),
        };
        Ok(Goes {
            folder,
            branch,
            head,
            number,
            pushed,
            bytes: goes.bytes,
        })
    }
}

impl From<&Plan> for PrunesResponse {
    fn from(plan: &Plan) -> Self {
        let kept = plan.kept.iter().map(|kept| api::prunes_response::Kept {
            folder: kept.folder.clone(),
            number: kept.number.get().get(),
            why: kept.why.clone(),
        });
        let unasked = plan
            .unasked
            .iter()
            .map(|unasked| api::prunes_response::Unasked {
                folder: unasked.folder.clone(),
                why: unasked.why.clone(),
            });
        PrunesResponse {
            repository: plan.repository.clone(),
            goes: plan.goes.iter().map(Into::into).collect(),
            kept: kept.collect(),
            unasked: unasked.collect(),
        }
    }
}

impl TryFrom<PrunesResponse> for Plan {
    type Error = String;

    fn try_from(said: PrunesResponse) -> Result<Self, String> {
        let mut seen = BTreeSet::new();
        let mut goes = Vec::with_capacity(said.goes.len());
        for entry in said.goes {
            let entry = Goes::try_from(entry)?;
            if !seen.insert(entry.folder.clone()) {
                return Err(format!(
                    "duplicate worktree `{}` in prune plan",
                    entry.folder
                ));
            }
            goes.push(entry);
        }
        let kept = said
            .kept
            .into_iter()
            .map(|kept| {
                Ok(Kept {
                    folder: kept.folder,
                    number: pull_number(kept.number)?,
                    why: kept.why,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        let unasked = said
            .unasked
            .into_iter()
            .map(|unasked| Unasked {
                folder: unasked.folder,
                why: unasked.why,
            })
            .collect();
        Ok(Plan {
            repository: said.repository,
            goes,
            kept,
            unasked,
        })
    }
}

impl From<&Deleting> for api::prune_request::Deleting {
    fn from(deleting: &Deleting) -> Self {
        api::prune_request::Deleting {
            folder: deleting.folder.as_str().to_owned(),
            branch: deleting.branch.as_str().to_owned(),
            head: deleting.head.as_str().to_owned(),
            number: deleting.number.get().get(),
            remote: deleting.remote.as_ref().map(Into::into),
        }
    }
}

impl TryFrom<api::prune_request::Deleting> for Deleting {
    type Error = String;

    fn try_from(said: api::prune_request::Deleting) -> Result<Self, String> {
        let number = pull_number(said.number)?;
        let folder = Dir::parse(&said.folder).map_err(|why| format!("folder: {why}"))?;
        let branch = ShortBranch::parse(&said.branch).map_err(|why| format!("branch: {why}"))?;
        let head = GitOid::parse(&said.head).map_err(|why| format!("head: {why}"))?;
        let remote = said.remote.map(RemoteBranch::try_from).transpose()?;
        Ok(Deleting {
            folder,
            branch,
            head,
            number,
            remote,
        })
    }
}

impl From<&Pruned> for PruneResponse {
    fn from(pruned: &Pruned) -> Self {
        use api::prune_response::outcome::Came as SaidCame;
        use api::prune_response::{Answer, Outcomes};
        let said = |outcome: &Outcome| api::prune_response::Outcome {
            folder: outcome.folder.clone(),
            came: Some(match &outcome.came {
                Came::Gone => SaidCame::Gone(()),
                Came::WentBut(why) => SaidCame::WentBut(why.clone()),
                Came::Stays(why) => SaidCame::Stays(why.clone()),
            }),
        };
        let answer = match pruned {
            Pruned::Changed(plan) => Answer::Changed(plan.into()),
            Pruned::Went(outcomes) => Answer::Deleted(Outcomes {
                outcomes: outcomes.iter().map(said).collect(),
            }),
        };
        PruneResponse {
            answer: Some(answer),
        }
    }
}

pub fn pruned_of(said: PruneResponse) -> Result<Pruned, String> {
    use api::prune_response::Answer;
    match said.answer {
        Some(Answer::Changed(plan)) => Plan::try_from(plan).map(Pruned::Changed),
        Some(Answer::Deleted(deleted)) => {
            let outcomes = deleted.outcomes.into_iter().map(outcome_of);
            outcomes.collect::<Result<_, _>>().map(Pruned::Went)
        }
        None => Err("luned's answer says nothing of how it went".to_owned()),
    }
}

fn outcome_of(said: api::prune_response::Outcome) -> Result<Outcome, String> {
    use api::prune_response::outcome::Came as SaidCame;
    let folder = said.folder;
    let came = match said.came {
        Some(SaidCame::Gone(())) => Came::Gone,
        Some(SaidCame::WentBut(why)) => Came::WentBut(why),
        Some(SaidCame::Stays(why)) => Came::Stays(why),
        None => return Err(format!("luned's answer says nothing of how {folder} went")),
    };
    Ok(Outcome { folder, came })
}

#[must_use]
pub fn asked(on: Option<On>, dir: &Dir) -> PrunesRequest {
    PrunesRequest {
        on,
        dir: dir.as_str().to_owned(),
    }
}

#[must_use]
pub fn told(on: Option<On>, dir: &Dir, agreed: &BTreeSet<Deleting>) -> PruneRequest {
    PruneRequest {
        on,
        dir: dir.as_str().to_owned(),
        agreed: agreed.iter().map(Into::into).collect(),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use lune_domain::agent::Harness;
    use lune_domain::flows::{GitOid, LandingCheckout};
    use lune_protocol::github::{PullPage, PullRequest};

    use crate::github::RepositoryName;

    use super::*;

    fn dir(path: &str) -> Dir {
        Dir::parse(path).unwrap()
    }

    fn branch(name: &str) -> ShortBranch {
        ShortBranch::parse(name).unwrap()
    }

    fn remote(name: &str) -> RemoteName {
        RemoteName::parse(name).unwrap()
    }

    fn oid(hex: &str) -> GitOid {
        GitOid::parse(hex).unwrap()
    }

    fn goes(folder: &str, pushed: Pushed, bytes: Option<u64>) -> Goes {
        Goes {
            folder: dir(folder),
            branch: branch("fix"),
            head: oid(ABC),
            number: PullNumber::of(1).unwrap(),
            pushed,
            bytes,
        }
    }

    fn plan_of(goes: Vec<Goes>) -> Plan {
        Plan {
            repository: "/w/lune".to_owned(),
            goes,
            kept: Vec::new(),
            unasked: Vec::new(),
        }
    }

    fn on_origin(name: &str) -> RemoteBranch {
        RemoteBranch {
            remote: remote("origin"),
            branch: branch(name),
        }
    }

    #[test]
    fn two_plans_are_the_same_by_what_they_delete() {
        let (a, b) = (
            |bytes| goes("/w/a", Pushed::Nowhere, bytes),
            goes("/w/b", Pushed::Nowhere, None),
        );
        let plan = plan_of(vec![a(Some(9)), b.clone()]);
        assert_eq!(
            plan.deletes(),
            plan_of(vec![b.clone(), a(Some(1))]).deletes()
        );
        assert_ne!(plan.deletes(), plan_of(vec![a(Some(9))]).deletes());
        let remote = || Pushed::Goes(on_origin("fix"));
        let pushed = plan_of(vec![goes("/w/a", remote(), None)]);
        let stays = |why: &str| plan_of(vec![goes("/w/a", Pushed::Stays(why.to_owned()), None)]);
        assert_ne!(pushed.deletes(), stays("moved").deletes());
        assert_eq!(stays("moved").deletes(), stays("no agent").deletes());
        let nowhere = plan_of(vec![goes("/w/a", Pushed::Nowhere, None)]);
        assert_eq!(stays("moved").deletes(), nowhere.deletes());
        let moved = Goes {
            head: oid(DEF),
            ..goes("/w/a", Pushed::Nowhere, None)
        };
        assert_ne!(plan_of(vec![moved]).deletes(), stays("moved").deletes());
    }

    #[test]
    fn git_s_list_of_worktrees_reads_as_it_writes_it() {
        const ZERO: &str = "0120120120120120120120120120120120120120";
        const THREE: &str = "3453453453453453453453453453453453453453";
        let said = format!(
            "worktree /w/.bare\0bare\0\0\
             worktree /w/a b\0HEAD {ABC}\0branch refs/heads/fix/a\0\0\
             worktree /w/c\nd\0HEAD {DEF}\0detached\0\0\
             worktree /w/e\0HEAD {ZERO}\0branch refs/heads/e\0locked why not\0\0\
             worktree /w/f\0HEAD {THREE}\0branch refs/heads/f\0prunable gone\0\0"
        );
        let listed = parse_listed(said.as_bytes()).unwrap();
        let keepable = |path: &str| WorktreePath::Keepable(dir(path));
        let unkeepable = |path: &str| WorktreePath::Unkeepable(OsDir::parse(path).unwrap());
        assert_eq!(
            listed,
            [
                Listed {
                    path: keepable("/w/.bare"),
                    kind: WorktreeKind::Bare,
                    main: true,
                    locked: false,
                    prunable: false,
                },
                Listed {
                    path: keepable("/w/a b"),
                    kind: WorktreeKind::OnBranch {
                        head: oid(ABC),
                        branch: branch("fix/a"),
                    },
                    main: false,
                    locked: false,
                    prunable: false,
                },
                Listed {
                    path: unkeepable("/w/c\nd"),
                    kind: WorktreeKind::Detached { head: oid(DEF) },
                    main: false,
                    locked: false,
                    prunable: false,
                },
                Listed {
                    path: keepable("/w/e"),
                    kind: WorktreeKind::OnBranch {
                        head: oid(ZERO),
                        branch: branch("e"),
                    },
                    main: false,
                    locked: true,
                    prunable: false,
                },
                Listed {
                    path: keepable("/w/f"),
                    kind: WorktreeKind::OnBranch {
                        head: oid(THREE),
                        branch: branch("f"),
                    },
                    main: false,
                    locked: false,
                    prunable: true,
                },
            ]
        );
        assert!(OnBranch::of(&listed[2]).is_none());
        let nested = Listed {
            path: unkeepable("/w/a b/c\nd"),
            kind: WorktreeKind::Detached { head: oid(DEF) },
            main: false,
            locked: false,
            prunable: false,
        };
        assert!(
            holds_another(&listed[1], &[listed[1].clone(), nested]),
            "an unkeepable nested worktree still blocks pruning its parent"
        );
    }

    fn empty_local() -> core::Local {
        core::Local {
            git_statuses: Arc::new(Vec::new()),
            agents: Arc::new(Vec::new()),
            unread: 0,
            pull_requests: Arc::new(Vec::new()),
            issues: Arc::new(Vec::new()),
            unread_files: Arc::new(Vec::new()),
            sayings: Arc::new(Vec::new()),
            projects: Arc::new(crate::api::projects::Held::Kept(
                crate::api::projects::Kept::default(),
            )),
            held_views: Arc::new(Ok(Vec::new())),
            watched_reviews: Arc::new(Vec::new()),
            needs: Arc::new(Vec::new()),
            restart_notice: None,
            launch_warnings: Arc::new(Vec::new()),
            automations: Arc::new(Vec::new()),
        }
    }

    fn viewed(held_views: Result<Vec<core::HeldView>, String>) -> core::Local {
        core::Local {
            held_views: Arc::new(held_views),
            ..empty_local()
        }
    }

    #[test]
    fn an_agent_in_a_worktree_or_under_it_keeps_it() {
        let agents = Arc::new(vec![crate::api::Agent {
            cwd: "/w/c/src".to_owned(),
            ..crate::api::Agent::default()
        }]);
        let local = core::Local {
            agents,
            ..empty_local()
        };
        let occupied = Occupied::of(&local, Lunes::none()).unwrap();
        assert_eq!(occupied.why_in(Path::new("/w/c")), Some(AN_AGENT));
        assert_eq!(occupied.why_in(Path::new("/w/cc")), None);

        let at_root = viewed(Ok(vec![held_view("/", Some(9))]));
        let occupied = Occupied::of(&at_root, Lunes::none()).unwrap();
        assert_eq!(
            occupied.why_in(Path::new("/w/c")),
            None,
            "a terminal at / does not occupy a worktree"
        );
    }

    #[test]
    fn what_cannot_tell_where_the_views_are_plans_and_deletes_nothing() {
        let dir = Dir::parse("/w/a").unwrap();
        let untold = || Err("luned cannot tell where lune 9 runs: gone wrong".to_owned());
        let why = "luned cannot tell where the views are, so it deletes nothing: luned cannot \
                   tell where lune 9 runs: gone wrong";
        let config = PruneConfig::default();
        assert_eq!(plan(&dir, untold, &config).err(), Some(why.to_owned()));
        let pruned = deleted_as_agreed(&dir, &BTreeSet::new(), untold, &config);
        assert_eq!(pruned.err(), Some(why.to_owned()));
    }

    #[test]
    fn a_lune_in_a_worktree_or_under_it_keeps_it() {
        let lunes = Lunes(vec![PathBuf::from("/w/c/src"), PathBuf::from("/w/d")]);
        let occupied = Occupied::of(&empty_local(), lunes).unwrap();
        assert_eq!(occupied.why_in(Path::new("/w/c")), Some(A_LUNE));
        assert_eq!(occupied.why_in(Path::new("/w/d")), Some(A_LUNE));
        assert_eq!(occupied.why_in(Path::new("/w/cc")), None);
    }

    fn terminal_key(id: u32) -> crate::api::TerminalKey {
        crate::api::TerminalKey {
            id,
            made_at: Some(prost_types::Timestamp::default()),
        }
    }

    fn held_view(folder: &str, key: Option<u32>) -> core::HeldView {
        use lune_domain::mux::TerminalKey;
        use lune_domain::projects::Cwd;

        core::HeldView {
            worktree: WorktreeId::of(1).unwrap(),
            terminal: key.map(|id| TerminalKey::of(&terminal_key(id)).unwrap()),
            folder: Cwd::parse(folder).unwrap(),
            ship_log: false,
        }
    }

    #[test]
    fn a_ship_s_idle_log_keeps_no_worktree_and_its_running_step_does() {
        let log = core::HeldView {
            ship_log: true,
            ..held_view("/w/a", Some(4))
        };
        let occupied = Occupied::of(&viewed(Ok(vec![log])), Lunes::none()).unwrap();
        assert_eq!(occupied.why_in(Path::new("/w/a")), None);
        let argv = |words: &[&str]| words.iter().map(OsString::from).collect::<Vec<_>>();
        assert!(shows_a_ship_log(&argv(&["lune", "_ship", "/s/1"])));
        assert!(!shows_a_ship_log(&argv(&["lune", "_step", "/s/1"])));
        assert!(!shows_a_ship_log(&argv(&["lune"])));
    }

    #[test]
    fn a_view_of_a_layout_keeps_its_folder_whether_its_terminal_is_found_or_not() {
        let host = viewed(Ok(vec![
            held_view("/w/a/src", Some(4)),
            held_view("/w/b", None),
            held_view("/w/docs", None),
        ]));
        let occupied = Occupied::of(&host, Lunes::none()).unwrap();
        for held in ["/w/a", "/w/b", "/w/docs"] {
            assert_eq!(occupied.why_in(Path::new(held)), Some(A_VIEW), "{held}");
        }
        assert_eq!(occupied.why_in(Path::new("/w/d")), None);
        let unkept = viewed(Err("a newer file".to_owned()));
        let why = "luned keeps no layouts, and may leave out a terminal: a newer file";
        assert_eq!(Occupied::of(&unkept, Lunes::none()), Err(why.to_owned()));
    }

    #[test]
    fn the_lune_skill_quotes_why_a_worktree_with_a_view_stays() {
        let skill = crate::asks::SKILL
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        assert!(skill.contains(A_VIEW), "the skill quotes {A_VIEW:?}");
    }

    #[test]
    fn a_file_unread_in_a_terminal_no_layout_holds_could_be_anywhere() {
        let harnesses = [
            (Harness::ClaudeCode, "Claude Code's session file"),
            (Harness::Pi, "pi's status file"),
        ];
        for (harness, named) in harnesses {
            let file = crate::api::UnreadFile {
                pid: 9,
                terminal: Some(terminal_key(4)),
                harness: Some(harness.to_api().into()),
            };
            let local = |views| core::Local {
                unread: 1,
                unread_files: Arc::new(vec![file]),
                ..viewed(Ok(views))
            };
            let found = local(vec![held_view("/w/a", Some(4))]);
            assert!(Occupied::of(&found, Lunes::none()).is_ok());
            let unheld = format!(
                "luned cannot read {named} of agent 9, which runs in a terminal no layout holds"
            );
            for views in [vec![], vec![held_view("/w/a", Some(5))]] {
                assert_eq!(
                    Occupied::of(&local(views), Lunes::none()),
                    Err(unheld.clone())
                );
            }
        }
    }

    #[test]
    fn what_the_daemon_could_not_read_could_be_in_any_worktree() {
        assert!(Occupied::of(&empty_local(), Lunes::none()).is_ok());
        let files = |unread, unread_files| core::Local {
            unread,
            unread_files: Arc::new(unread_files),
            ..empty_local()
        };
        let file = || crate::api::UnreadFile {
            pid: 9,
            terminal: None,
            harness: Some(Harness::Pi.to_api().into()),
        };
        let unplaced = "luned cannot read 1 of Claude Code's session files, nor tell where its \
                        agent runs";
        assert_eq!(
            Occupied::of(&files(1, vec![]), Lunes::none()),
            Err(unplaced.to_owned())
        );
        let unplaced = "luned cannot read 1 of pi's status files, nor tell where its agent runs";
        let zero = crate::api::TerminalKey {
            id: 0,
            made_at: Some(prost_types::Timestamp::default()),
        };
        let unkeyed = crate::api::UnreadFile {
            terminal: Some(zero),
            ..file()
        };
        let unkeyed = Occupied::of(&files(1, vec![unkeyed]), Lunes::none());
        assert_eq!(unkeyed, Err(unplaced.to_owned()));
        let unseated = "luned cannot read pi's status file of agent 9, which runs in no terminal";
        assert_eq!(
            Occupied::of(&files(1, vec![file()]), Lunes::none()),
            Err(unseated.to_owned())
        );
    }

    const ABC: &str = "abcabcabcabcabcabcabcabcabcabcabcabcabca";

    const DEF: &str = "defdefdefdefdefdefdefdefdefdefdefdefdefd";

    fn pulled(author: Option<&str>, head: &str) -> Pulled {
        let page = PullPage::parse("https://github.com/o/n/pull/1").unwrap();
        Pulled {
            pull_request: PullRequest {
                page,
                state: State::Merged,
                stale: false,
            },
            base_name: "main".to_owned(),
            head_name: "origin-branch".to_owned(),
            head: GitOid::parse(head).unwrap(),
            author: author.map(str::to_owned),
            head_repository: Some(RepositoryName::parse("github.com", "o", "n").unwrap()),
            mergeable: lune_domain::flows::Mergeable::Unknown,
            merge_state: lune_domain::flows::MergeStateStatus::Unknown,
            closes: crate::github::Closes::default(),
            statuses_pending: false,
            title: None,
        }
    }

    #[test]
    fn the_branch_on_a_remote_goes_only_at_that_head_and_if_it_is_yours() {
        let ok = |remote: &str, head: &str| {
            Ok(HashMap::from([(
                format!("{remote}-branch"),
                GitOid::parse(head).unwrap(),
            )]))
        };
        let nowhere = OsDir::parse("/nowhere").unwrap();
        let mut remotes = Remotes {
            common: &nowhere,
            heads: HashMap::from([
                (remote("origin"), ok("origin", ABC)),
                (remote("gone"), Err(PruneError::Git("no key".to_owned()))),
                (remote("unsaid"), ok("unsaid", ABC)),
                (remote("fork"), ok("fork", ABC)),
                (remote("mirrored"), ok("mirrored", ABC)),
            ]),
            urls: HashMap::from([
                (
                    remote("origin"),
                    Ok(vec!["git@github.com:o/n.git".to_owned()]),
                ),
                (remote("unsaid"), Err(PruneError::Git("no key".to_owned()))),
                (
                    remote("fork"),
                    Ok(vec!["https://github.com/me/n".to_owned()]),
                ),
                (
                    remote("mirrored"),
                    Ok(vec![
                        "git@github.com:o/n.git".to_owned(),
                        "git@github.com:me/n".to_owned(),
                    ]),
                ),
            ]),
            logins: HashMap::from([("github.com".to_owned(), Ok("me".to_owned()))]),
        };
        let target = |name: &str| {
            Some(RemoteBranch {
                remote: remote(name),
                branch: branch(&format!("{name}-branch")),
            })
        };
        let goes = Pushed::Goes(on_origin("origin-branch"));
        assert_eq!(
            remotes.pushed(target("origin").as_ref(), &pulled(Some("me"), ABC)),
            goes
        );
        assert_eq!(
            remotes.pushed(None, &pulled(Some("me"), ABC)),
            Pushed::Nowhere
        );
        let elsewhere = Some(on_origin("other"));
        assert_eq!(
            remotes.pushed(elsewhere.as_ref(), &pulled(Some("me"), ABC)),
            Pushed::Nowhere
        );
        assert_eq!(
            remotes.pushed(target("origin").as_ref(), &pulled(Some("me"), DEF)),
            Pushed::Stays("origin has it at another commit".to_owned())
        );
        let elsewhere = Pulled {
            head_name: "fix".to_owned(),
            ..pulled(Some("me"), ABC)
        };
        assert_eq!(
            remotes.pushed(target("origin").as_ref(), &elsewhere),
            Pushed::Stays("its pull request's head is another branch".to_owned())
        );
        let of = |remote: &str| {
            let head_name = format!("{remote}-branch");
            Pulled {
                head_name,
                ..pulled(Some("me"), ABC)
            }
        };
        for remote in ["fork", "mirrored"] {
            assert_eq!(
                remotes.pushed(target(remote).as_ref(), &of(remote)),
                Pushed::Stays(format!("{remote} is not where its pull request's head is"))
            );
        }
        assert_eq!(
            remotes.pushed(target("unsaid").as_ref(), &of("unsaid")),
            Pushed::Stays("git did not say where unsaid is: no key".to_owned())
        );
        let gone = Pulled {
            head_repository: None,
            ..pulled(Some("me"), ABC)
        };
        assert_eq!(
            remotes.pushed(target("origin").as_ref(), &gone),
            Pushed::Stays("its pull request's head repository has gone".to_owned())
        );
        let theirs = Pushed::Stays("someone else wrote its pull request".to_owned());
        assert_eq!(
            remotes.pushed(target("origin").as_ref(), &pulled(Some("them"), ABC)),
            theirs
        );
        assert_eq!(
            remotes.pushed(target("origin").as_ref(), &pulled(None, ABC)),
            theirs
        );
        assert_eq!(
            remotes.pushed(target("gone").as_ref(), &pulled(Some("me"), ABC)),
            Pushed::Stays("git did not reach gone: no key".to_owned())
        );
    }

    #[test]
    fn a_remote_pushes_to_each_url_its_config_has() {
        let scratch = tempfile::tempdir().unwrap();
        let common = scratch.path().join("r.git");
        let common = common.to_str().unwrap();
        let git = |args: &[&str]| {
            let args = [["--git-dir", common].as_slice(), args].concat();
            let said = git::scratch(scratch.path(), &args);
            assert!(said.is_ok(), "{args:?}: {said:?}");
        };
        git::scratch(scratch.path(), &["init", "-q", "--bare", common]).unwrap();
        let common = &OsDir::parse(common).unwrap();
        git(&["config", "remote.fetched.url", "https://x/o/f"]);
        git(&["config", "remote.fetched-too.url", "https://x/o/too"]);
        git(&["config", "remote.pushed.url", "https://x/o/u"]);
        git(&["config", "--add", "remote.pushed.pushurl", "https://x/o/a"]);
        git(&["config", "--add", "remote.pushed.pushurl", "https://x/o/b"]);
        let said = |name: &str| push_urls(common, &remote(name));
        assert_eq!(said("fetched"), Ok(vec!["https://x/o/f".to_owned()]));
        assert_eq!(
            said("pushed"),
            Ok(vec!["https://x/o/a".to_owned(), "https://x/o/b".to_owned()])
        );
        assert_eq!(
            said("none"),
            Err(PruneError::Parse("none has no url".to_owned()))
        );
    }

    fn ran(dir: &Path, args: &[&str]) {
        let said = git::scratch(dir, args);
        assert!(said.is_ok(), "{args:?}: {said:?}");
    }

    fn common_in(repository: &Path) -> OsDir {
        OsDir::parse(repository.join(".git").to_str().unwrap()).unwrap()
    }

    fn protected_main() -> ProtectedBranches {
        ProtectedBranches::new(branch("main"))
    }

    #[test]
    fn git_refuses_to_remove_an_untracked_file_whatever_it_is_set_to_show() {
        let scratch = tempfile::tempdir().unwrap();
        let scratch = scratch.path().canonicalize().unwrap();
        let (repository, folder) = (scratch.join("r"), scratch.join("w"));
        ran(
            &scratch,
            &["init", "-q", "-b", "main", repository.to_str().unwrap()],
        );
        ran(&repository, &["commit", "-q", "--allow-empty", "-m", "one"]);
        ran(&repository, &["config", "status.showUntrackedFiles", "no"]);
        let at = folder.to_str().unwrap();
        ran(&repository, &["worktree", "add", "-q", "-b", "w", at]);
        fs::write(folder.join("new"), "not yet added").unwrap();
        let common = &common_in(&repository);
        let target = dir(at);
        assert!(worktree_removed(common, VerifiedWorktree { folder: &target }).is_err());
        assert!(folder.join("new").exists());
        fs::remove_file(folder.join("new")).unwrap();
        assert_eq!(
            worktree_removed(common, VerifiedWorktree { folder: &target }),
            Ok(())
        );
        assert!(!folder.exists());
    }

    #[test]
    fn landed_cleanup_keeps_a_changed_worktree_and_its_branch() {
        let scratch = tempfile::tempdir().unwrap();
        let root = scratch.path().canonicalize().unwrap();
        ran(&root, &["init", "-q", "-b", "main"]);
        ran(&root, &["commit", "-q", "--allow-empty", "-m", "one"]);
        let path = root.join("feature");
        let folder = dir(path.to_str().unwrap());
        ran(
            &root,
            &["worktree", "add", "-qb", "feature", folder.as_str()],
        );
        let occupied = Occupied::of(&empty_local(), Lunes::none()).unwrap();
        let checkout = LandingCheckout {
            location: lune_domain::flows::CheckoutLocation {
                folder: folder.clone(),
                common_dir: common_in(&root),
                branch: ShortBranch::parse("feature").unwrap(),
            },
            head: git::head_oid(&folder).unwrap(),
        };
        let rules = RebuildableRules::default();
        let admin = root.join(".git/worktrees/feature");
        let merging = admin.join("MERGE_HEAD");
        fs::write(&merging, checkout.head.as_str()).unwrap();
        assert_eq!(unclean_reason(&folder, Some(&root), &rules).unwrap(), None);
        assert_eq!(
            remove_landed(&checkout, &occupied, &rules),
            Err(PruneError::Precondition(
                "git merge is in progress".to_owned()
            ))
        );
        fs::remove_file(merging).unwrap();
        let busy = Occupied {
            views: Vec::new(),
            agents: vec![path.clone()],
            lunes: Vec::new(),
        };
        assert_eq!(
            remove_landed(&checkout, &busy, &rules),
            Err(PruneError::Precondition(AN_AGENT.to_owned()))
        );
        fs::write(root.join(".git/info/exclude"), "private.local\n").unwrap();
        fs::write(path.join("private.local"), "local settings").unwrap();
        assert_eq!(
            remove_landed(&checkout, &occupied, &rules),
            Err(PruneError::Precondition(
                "it has ignored files: private.local".to_owned()
            ))
        );
        assert_eq!(
            fs::read(path.join("private.local")).unwrap(),
            b"local settings"
        );
        fs::remove_file(path.join("private.local")).unwrap();
        fs::write(path.join("new-file"), "uncommitted").unwrap();
        assert_eq!(
            remove_landed(&checkout, &occupied, &rules),
            Err(PruneError::Precondition(format!("{CHANGED}: new-file")))
        );
        ran(&path, &["add", "new-file"]);
        ran(&path, &["commit", "-qm", "later work"]);
        assert_eq!(
            remove_landed(&checkout, &occupied, &rules),
            Err(PruneError::Precondition(NOT_AT_HEAD.to_owned()))
        );
        ran(&path, &["switch", "-qc", "other", checkout.head.as_str()]);
        assert!(
            matches!(remove_landed(&checkout, &occupied, &rules), Err(PruneError::Precondition(why)) if why.contains("no longer on feature"))
        );
        ran(&root, &["rev-parse", "--verify", "refs/heads/feature"]);
        assert!(path.exists());
    }

    #[test]
    fn automatic_cleanup_keeps_files_hidden_from_git_status() {
        let scratch = tempfile::tempdir().unwrap();
        let root = scratch.path().canonicalize().unwrap();
        ran(&root, &["init", "-q", "-b", "main"]);
        fs::write(root.join("tracked"), "initial").unwrap();
        ran(&root, &["add", "tracked"]);
        ran(&root, &["commit", "-qm", "initial"]);
        let folder = dir(root.to_str().unwrap());
        let rules = RebuildableRules::default();
        fs::write(root.join("tracked"), "local edit").unwrap();
        ran(&root, &["update-index", "--assume-unchanged", "tracked"]);
        assert_eq!(
            unclean_reason(&folder, None, &rules).unwrap(),
            Some(format!("{CHANGED}: tracked"))
        );
        ran(&root, &["update-index", "--no-assume-unchanged", "tracked"]);
        ran(&root, &["update-index", "--skip-worktree", "tracked"]);
        assert_eq!(
            unclean_reason(&folder, None, &rules).unwrap(),
            Some(format!("{CHANGED}: tracked"))
        );
        fs::remove_file(root.join("tracked")).unwrap();
        assert_eq!(unclean_reason(&folder, None, &rules).unwrap(), None);
    }

    fn landed_checkout_for(root: &Path, name: &str) -> (PathBuf, LandingCheckout) {
        let path = root.join(name);
        let folder = dir(path.to_str().unwrap());
        ran(root, &["worktree", "add", "-qb", name, folder.as_str()]);
        let checkout = LandingCheckout {
            location: lune_domain::flows::CheckoutLocation {
                folder: folder.clone(),
                common_dir: common_in(root),
                branch: ShortBranch::parse(name).unwrap(),
            },
            head: git::head_oid(&folder).unwrap(),
        };
        (path, checkout)
    }

    #[test]
    fn landed_cleanup_removes_worktree_holding_only_disposable_build_outputs() {
        use std::os::unix::fs::symlink;

        let scratch = tempfile::tempdir().unwrap();
        let scratch = scratch.path().canonicalize().unwrap();
        let root = scratch.join("repo");
        fs::create_dir(&root).unwrap();
        ran(&root, &["init", "-q", "-b", "main"]);
        fs::write(
            root.join(".gitignore"),
            "/target\n/exact-cache\n/crlf-cache\nnode_modules/\n/.direnv\n/result\n/result-*\n",
        )
        .unwrap();
        fs::create_dir(root.join("web")).unwrap();
        fs::write(root.join("web/package.json"), "{}\n").unwrap();
        ran(&root, &["add", ".gitignore", "web/package.json"]);
        ran(&root, &["commit", "-qm", "init"]);

        let outside = scratch.join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("keep.txt"), "do not delete").unwrap();

        let (wt, checkout) = landed_checkout_for(&root, "feature");
        fs::create_dir_all(wt.join("target/debug")).unwrap();
        fs::write(
            wt.join("target/CACHEDIR.TAG"),
            "Signature: 8a477f597d28d172789f06886806bc55\n# cargo cache\n",
        )
        .unwrap();
        fs::write(wt.join("target/debug/app"), "binary").unwrap();
        symlink(&outside, wt.join("target/ext-link")).unwrap();

        fs::create_dir(wt.join("exact-cache")).unwrap();
        fs::write(wt.join("exact-cache/CACHEDIR.TAG"), CACHEDIR_SIGNATURE).unwrap();

        fs::create_dir(wt.join("crlf-cache")).unwrap();
        fs::write(
            wt.join("crlf-cache/CACHEDIR.TAG"),
            "Signature: 8a477f597d28d172789f06886806bc55\r\n# crlf\r\n",
        )
        .unwrap();

        fs::create_dir_all(wt.join("node_modules/pkg")).unwrap();
        fs::write(wt.join("node_modules/pkg/index.js"), "export {}\n").unwrap();
        fs::create_dir_all(wt.join("web/node_modules/pkg")).unwrap();
        fs::create_dir_all(wt.join(".direnv/flake-profile")).unwrap();
        symlink(&outside, wt.join("result")).unwrap();
        symlink(&outside, wt.join("result-bin")).unwrap();
        symlink(scratch.join("missing-store-path"), wt.join("result-doc")).unwrap();

        let occupied = Occupied::of(&empty_local(), Lunes::none()).unwrap();
        let rules = RebuildableRules::default();
        assert_eq!(remove_landed(&checkout, &occupied, &rules), Ok(()));
        assert!(!wt.exists());
        assert_eq!(delete_landed_branch(&checkout), Ok(()));
        assert_eq!(
            fs::read(outside.join("keep.txt")).unwrap(),
            b"do not delete"
        );
    }

    #[test]
    fn landed_cleanup_keeps_worktree_with_non_disposable_ignored_files_and_names_them() {
        use std::os::unix::fs::symlink;

        let scratch = tempfile::tempdir().unwrap();
        let scratch = scratch.path().canonicalize().unwrap();
        let root = scratch.join("repo");
        fs::create_dir(&root).unwrap();
        ran(&root, &["init", "-q", "-b", "main"]);
        fs::write(
            root.join(".gitignore"),
            "/custom-cache\n/target\n/.env\n/node_modules\n/.direnv\n/result\n/result-*\n/extra-*\n/bad*\n",
        )
        .unwrap();
        fs::write(root.join("tracked.txt"), "hello\n").unwrap();
        ran(&root, &["add", ".gitignore", "tracked.txt"]);
        ran(&root, &["commit", "-qm", "init"]);

        let (wt, checkout) = landed_checkout_for(&root, "feature");
        let occupied = Occupied::of(&empty_local(), Lunes::none()).unwrap();
        let rules = RebuildableRules::default();

        fs::create_dir(wt.join("custom-cache")).unwrap();
        fs::write(wt.join("custom-cache/data.bin"), "cache-data").unwrap();
        fs::write(
            wt.join("custom-cache/CACHEDIR.TAG"),
            "Signature: 8a477f597d28d172789f06886806bc55\n",
        )
        .unwrap();
        fs::write(wt.join(".env"), "SECRET=1\n").unwrap();
        assert_eq!(
            remove_landed(&checkout, &occupied, &rules),
            Err(PruneError::Precondition(
                "it has ignored files: .env".to_owned()
            ))
        );
        assert!(wt.exists());
        fs::remove_file(wt.join(".env")).unwrap();

        fs::remove_file(wt.join("custom-cache/CACHEDIR.TAG")).unwrap();
        assert_eq!(
            remove_landed(&checkout, &occupied, &rules),
            Err(PruneError::Precondition(
                "it has ignored files: custom-cache/data.bin".to_owned()
            ))
        );

        for invalid in [
            b"not a tag\n".as_slice(),
            b"Signature: 8a477f597d28d172789f06886806bc5",
            b"Signature: 8A477F597D28D172789F06886806BC55\n",
            b"Signature: 8a477f597d28d172789f06886806bc55extra\n",
            b"Signature: 8a477f597d28d172789f06886806bc55\r",
        ] {
            fs::write(wt.join("custom-cache/CACHEDIR.TAG"), invalid).unwrap();
            assert_eq!(
                remove_landed(&checkout, &occupied, &rules),
                Err(PruneError::Precondition(
                    "it has ignored files: custom-cache/CACHEDIR.TAG, custom-cache/data.bin"
                        .to_owned()
                ))
            );
        }

        fs::remove_file(wt.join("custom-cache/CACHEDIR.TAG")).unwrap();
        fs::create_dir(wt.join("custom-cache/CACHEDIR.TAG")).unwrap();
        assert_eq!(
            remove_landed(&checkout, &occupied, &rules),
            Err(PruneError::Precondition(
                "it has ignored files: custom-cache/data.bin".to_owned()
            ))
        );
        fs::remove_dir(wt.join("custom-cache/CACHEDIR.TAG")).unwrap();

        let outside_tag = scratch.join("outside-tag");
        fs::write(
            &outside_tag,
            "Signature: 8a477f597d28d172789f06886806bc55\n",
        )
        .unwrap();
        symlink(&outside_tag, wt.join("custom-cache/CACHEDIR.TAG")).unwrap();
        assert_eq!(
            remove_landed(&checkout, &occupied, &rules),
            Err(PruneError::Precondition(
                "it has ignored files: custom-cache/CACHEDIR.TAG, custom-cache/data.bin".to_owned()
            ))
        );
        fs::remove_dir_all(wt.join("custom-cache")).unwrap();

        for name in ["node_modules", ".direnv", "result", "result-bin"] {
            fs::write(wt.join(name), "not a folder or link").unwrap();
            assert_eq!(
                remove_landed(&checkout, &occupied, &rules),
                Err(PruneError::Precondition(format!(
                    "it has ignored files: {name}"
                )))
            );
            fs::remove_file(wt.join(name)).unwrap();
        }

        fs::create_dir(wt.join("result")).unwrap();
        fs::write(wt.join("result/data.csv"), "1,2,3\n").unwrap();
        assert_eq!(
            remove_landed(&checkout, &occupied, &rules),
            Err(PruneError::Precondition(
                "it has ignored files: result/data.csv".to_owned()
            ))
        );
        fs::remove_dir_all(wt.join("result")).unwrap();

        ran(&wt, &["mv", "tracked.txt", "renamed.txt"]);
        fs::write(wt.join(".env"), "SECRET=1\n").unwrap();
        assert_eq!(
            remove_landed(&checkout, &occupied, &rules),
            Err(PruneError::Precondition(format!(
                "{CHANGED}: renamed.txt; ignored files: .env"
            )))
        );
        ran(&wt, &["mv", "renamed.txt", "tracked.txt"]);
        fs::remove_file(wt.join(".env")).unwrap();

        for idx in 0..10 {
            fs::write(wt.join(format!("extra-{idx:02}")), "x").unwrap();
        }
        assert_eq!(
            remove_landed(&checkout, &occupied, &rules),
            Err(PruneError::Precondition(
                "it has ignored files: extra-00, extra-01, extra-02, extra-03, extra-04, \
                 extra-05, extra-06, extra-07, and 2 more"
                    .to_owned()
            ))
        );
        for idx in 0..10 {
            fs::remove_file(wt.join(format!("extra-{idx:02}"))).unwrap();
        }

        fs::write(wt.join("bad\nname"), "x").unwrap();
        assert_eq!(
            remove_landed(&checkout, &occupied, &rules),
            Err(PruneError::Precondition(
                "it has ignored files: bad\\nname".to_owned()
            ))
        );
    }

    #[test]
    fn landed_cleanup_never_follows_symlinks_replacing_build_folders() {
        use std::os::unix::fs::symlink;

        let scratch = tempfile::tempdir().unwrap();
        let scratch = scratch.path().canonicalize().unwrap();
        let root = scratch.join("repo");
        fs::create_dir(&root).unwrap();
        ran(&root, &["init", "-q", "-b", "main"]);
        fs::write(
            root.join(".gitignore"),
            "/target\n/node_modules\n/.direnv\n/sub\n/result-\n",
        )
        .unwrap();
        ran(&root, &["add", ".gitignore"]);
        ran(&root, &["commit", "-qm", "init"]);

        let outside = scratch.join("outside");
        fs::create_dir_all(outside.join("node_modules")).unwrap();
        fs::write(
            outside.join("CACHEDIR.TAG"),
            "Signature: 8a477f597d28d172789f06886806bc55\n",
        )
        .unwrap();
        fs::write(outside.join("important.txt"), "precious").unwrap();

        let (wt, checkout) = landed_checkout_for(&root, "feature");
        let occupied = Occupied::of(&empty_local(), Lunes::none()).unwrap();
        let rules = RebuildableRules::default();

        for name in ["target", "node_modules", ".direnv", "sub", "result-"] {
            symlink(&outside, wt.join(name)).unwrap();
            assert_eq!(
                remove_landed(&checkout, &occupied, &rules),
                Err(PruneError::Precondition(format!(
                    "it has ignored files: {name}"
                )))
            );
            assert!(wt.exists());
            assert_eq!(
                fs::read(outside.join("important.txt")).unwrap(),
                b"precious"
            );
            fs::remove_file(wt.join(name)).unwrap();
        }
    }

    #[test]
    fn landed_cleanup_allows_self_ignored_cache_dirs_and_files_matching_main() {
        use std::os::unix::fs::symlink;

        let scratch = tempfile::tempdir().unwrap();
        let scratch = scratch.path().canonicalize().unwrap();
        let root = scratch.join("repo");
        fs::create_dir(&root).unwrap();
        ran(&root, &["init", "-q", "-b", "main"]);
        fs::write(
            root.join(".gitignore"),
            "/.env\n/.env.local\n/web/build/\n/mutants.out/\n/.pre-commit-config.yaml\n/secrets/\n",
        )
        .unwrap();
        ran(&root, &["add", ".gitignore"]);
        ran(&root, &["commit", "-qm", "init"]);

        fs::write(root.join(".env"), "API_KEY=shared\n").unwrap();
        fs::create_dir(root.join("secrets")).unwrap();
        fs::write(root.join("secrets/dev.key"), "same-key\n").unwrap();
        let shared_target = scratch.join("pre-commit.yaml");
        fs::write(&shared_target, "repos: []\n").unwrap();
        symlink(&shared_target, root.join(".pre-commit-config.yaml")).unwrap();

        let (wt, checkout) = landed_checkout_for(&root, "feature");
        let occupied = Occupied::of(&empty_local(), Lunes::none()).unwrap();
        let rules = RebuildableRules::default();

        fs::create_dir_all(wt.join(".ruff_cache/0.17.8")).unwrap();
        fs::write(wt.join(".ruff_cache/.gitignore"), "*\n").unwrap();
        fs::write(
            wt.join(".ruff_cache/CACHEDIR.TAG"),
            "Signature: 8a477f597d28d172789f06886806bc55\n",
        )
        .unwrap();
        fs::write(wt.join(".ruff_cache/0.17.8/data"), "cached").unwrap();

        fs::create_dir_all(wt.join("web/build")).unwrap();
        fs::write(wt.join("web/build/app.js"), "console.log(1)").unwrap();
        fs::create_dir_all(wt.join("mutants.out")).unwrap();
        fs::write(wt.join("mutants.out/outcomes.json"), "{}").unwrap();

        fs::write(wt.join(".env"), "API_KEY=shared\n").unwrap();
        fs::create_dir(wt.join("secrets")).unwrap();
        fs::write(wt.join("secrets/dev.key"), "same-key\n").unwrap();
        symlink(&shared_target, wt.join(".pre-commit-config.yaml")).unwrap();

        fs::write(wt.join(".env.local"), "UNIQUE=secret\n").unwrap();
        assert_eq!(
            remove_landed(&checkout, &occupied, &rules),
            Err(PruneError::Precondition(
                "it has ignored files: .env.local".to_owned()
            ))
        );
        fs::remove_file(wt.join(".env.local")).unwrap();

        fs::write(wt.join(".env"), "API_KEY=modified\n").unwrap();
        assert_eq!(
            remove_landed(&checkout, &occupied, &rules),
            Err(PruneError::Precondition(
                "it has ignored files: .env".to_owned()
            ))
        );

        fs::remove_file(wt.join(".env")).unwrap();
        symlink(root.join(".env"), wt.join(".env")).unwrap();

        let empty_rules = RebuildableRules::from_patterns(Vec::new());
        assert_eq!(
            remove_landed(&checkout, &occupied, &empty_rules),
            Err(PruneError::Precondition(
                "it has ignored files: mutants.out/outcomes.json, web/build/app.js".to_owned()
            ))
        );

        assert_eq!(remove_landed(&checkout, &occupied, &rules), Ok(()));
        assert!(!wt.exists());
        assert_eq!(fs::read(root.join(".env")).unwrap(), b"API_KEY=shared\n");
        assert_eq!(fs::read(&shared_target).unwrap(), b"repos: []\n");
    }

    #[test]
    fn relative_parent_symlinks_to_different_targets_keep_the_worktree() {
        use std::os::unix::fs::symlink;

        let scratch = tempfile::tempdir().unwrap();
        let scratch = scratch.path().canonicalize().unwrap();
        let root_parent = scratch.join("repos");
        let root = root_parent.join("app");
        fs::create_dir_all(&root).unwrap();
        ran(&root, &["init", "-q", "-b", "main"]);
        fs::write(root.join(".gitignore"), "/.env\n/local-link\n/deep/\n").unwrap();
        fs::write(root.join("tracked.env"), "TRACKED=1\n").unwrap();
        ran(&root, &["add", ".gitignore", "tracked.env"]);
        ran(&root, &["commit", "-qm", "init"]);

        fs::write(root_parent.join("shared.env"), "MAIN_SECRET=1\n").unwrap();
        symlink("../shared.env", root.join(".env")).unwrap();
        symlink("./tracked.env", root.join("local-link")).unwrap();

        let nested_parent = scratch.join("nested/worktrees");
        fs::create_dir_all(&nested_parent).unwrap();
        fs::write(nested_parent.join("shared.env"), "DIFFERENT_SECRET=2\n").unwrap();
        let wt = nested_parent.join("feature");
        let wt_dir = dir(wt.to_str().unwrap());
        ran(
            &root,
            &["worktree", "add", "-qb", "feature", wt_dir.as_str()],
        );
        let checkout = LandingCheckout {
            location: lune_domain::flows::CheckoutLocation {
                folder: wt_dir.clone(),
                common_dir: common_in(&root),
                branch: branch("feature"),
            },
            head: git::head_oid(&wt_dir).unwrap(),
        };

        symlink("../shared.env", wt.join(".env")).unwrap();
        symlink("./tracked.env", wt.join("local-link")).unwrap();

        let occupied = Occupied::of(&empty_local(), Lunes::none()).unwrap();
        let rules = RebuildableRules::default();
        assert_eq!(
            remove_landed(&checkout, &occupied, &rules),
            Err(PruneError::Precondition(
                "it has ignored files: .env".to_owned()
            ))
        );

        let mut deep = wt.join("deep");
        for level in 0..=IGNORED_DIR_DEPTH_MAX {
            deep = deep.join(format!("d{level}"));
        }
        fs::create_dir_all(&deep).unwrap();
        fs::write(deep.join("leaf.txt"), "deep").unwrap();
        fs::remove_file(wt.join(".env")).unwrap();
        let deep_result = remove_landed(&checkout, &occupied, &rules);
        assert!(
            matches!(deep_result, Err(PruneError::Precondition(ref why)) if why.starts_with("it has ignored files: deep/")),
            "{deep_result:?}"
        );
        fs::remove_dir_all(wt.join("deep")).unwrap();

        assert_eq!(remove_landed(&checkout, &occupied, &rules), Ok(()));
        assert!(!wt.exists());
    }

    #[test]
    fn status_and_ls_files_parsers_reject_malformed_and_truncated_streams() {
        assert_eq!(parse_status_z(b""), Ok(Vec::new()));
        assert_eq!(
            parse_status_z(b"R  new.txt\0old.txt\0!! target/\0"),
            Ok(vec![
                StatusEntry::Changed(b"new.txt"),
                StatusEntry::Ignored(b"target/"),
            ])
        );
        for malformed in [
            b"\0".as_slice(),
            b"!! .env",
            b"!! \0",
            b"M  \0",
            b"M  a\0\0M  b\0",
            b"R  new.txt\0",
            b"R  new.txt\0\0",
            b"C  copy.txt\0",
            b"bad\0",
        ] {
            assert!(parse_status_z(malformed).is_err(), "{malformed:?}");
        }

        assert_eq!(parse_ls_files_z(b""), Ok(Vec::new()));
        assert_eq!(
            parse_ls_files_z(b"H tracked\0h hidden\0"),
            Ok(vec![
                (b'H', b"tracked".as_slice()),
                (b'h', b"hidden".as_slice()),
            ])
        );
        for malformed in [
            b"\0".as_slice(),
            b"H tracked",
            b"S \0",
            b"H a\0\0H b\0",
            b"bad\0",
        ] {
            assert!(parse_ls_files_z(malformed).is_err(), "{malformed:?}");
        }
    }

    #[test]
    fn landed_cleanup_finishes_after_git_already_removed_the_worktree() {
        let scratch = tempfile::tempdir().unwrap();
        let root = scratch.path().canonicalize().unwrap();
        ran(&root, &["init", "-q", "-b", "main"]);
        ran(&root, &["commit", "-q", "--allow-empty", "-m", "one"]);
        let path = root.join("w");
        let folder = dir(path.to_str().unwrap());
        ran(
            &root,
            &["worktree", "add", "-qb", "feature", folder.as_str()],
        );
        let occupied = Occupied::of(&empty_local(), Lunes::none()).unwrap();
        let rules = RebuildableRules::default();
        let checkout = LandingCheckout {
            location: lune_domain::flows::CheckoutLocation {
                folder: folder.clone(),
                common_dir: common_in(&root),
                branch: ShortBranch::parse("feature").unwrap(),
            },
            head: git::head_oid(&folder).unwrap(),
        };
        let away = root.join("away");
        fs::rename(&path, &away).unwrap();
        assert_eq!(
            remove_landed(&checkout, &occupied, &rules),
            Err(PruneError::Precondition(
                "git still lists the missing worktree".to_owned()
            ))
        );
        fs::rename(away, &path).unwrap();
        ran(&root, &["worktree", "remove", folder.as_str()]);
        assert_eq!(remove_landed(&checkout, &occupied, &rules), Ok(()));
        ran(&root, &["switch", "feature"]);
        ran(&root, &["switch", "--detach"]);
        let bisect = root.join(".git/BISECT_START");
        fs::write(&bisect, "feature\n").unwrap();
        assert!(
            matches!(delete_landed_branch(&checkout), Err(BranchError::Kept(why)) if why.contains("bisect"))
        );
        ran(&root, &["rev-parse", "--verify", "feature"]);
        fs::remove_file(bisect).unwrap();
        ran(&root, &["switch", "main"]);
        let lock = root.join(".git/refs/heads/feature.lock");
        fs::write(&lock, "").unwrap();
        assert!(matches!(
            delete_landed_branch(&checkout),
            Err(BranchError::Retry(_))
        ));
        fs::remove_file(lock).unwrap();
        assert_eq!(delete_landed_branch(&checkout), Ok(()));
        assert_eq!(delete_landed_branch(&checkout), Ok(()));
        assert!(git::scratch(&root, &["show-ref", "--verify", "refs/heads/feature"]).is_err());
        assert_eq!(remove_landed(&checkout, &occupied, &rules), Ok(()));
    }

    #[test]
    fn a_branch_that_moves_after_it_was_seen_stays_and_one_that_did_not_goes() {
        let scratch = tempfile::tempdir().unwrap();
        let scratch = scratch.path().canonicalize().unwrap();
        let repository = scratch.join("r");
        ran(
            &scratch,
            &["init", "-q", "-b", "main", repository.to_str().unwrap()],
        );
        ran(&repository, &["commit", "-q", "--allow-empty", "-m", "one"]);
        ran(&repository, &["branch", "fix"]);
        let common = &common_in(&repository);
        let tip = |refname: &str| {
            let said = git::scratch(&repository, &["rev-parse", refname]).unwrap();
            oid(String::from_utf8(said).unwrap().trim_end())
        };
        let seen = Goes {
            head: tip("fix"),
            ..goes("/w", Pushed::Nowhere, None)
        };
        ran(&repository, &["commit", "-q", "--allow-empty", "-m", "two"]);
        ran(&repository, &["branch", "-f", "fix", "main"]);
        let protected = protected_main();
        let why = "its branch fix stays: it has moved";
        assert_eq!(
            branch_deleted(common, &seen, &protected),
            Err(BranchError::Kept(why.to_owned()))
        );
        assert_eq!(
            tip("fix"),
            tip("main"),
            "the commit made since it was seen is kept"
        );
        ran(&repository, &["config", "branch.fix.remote", "origin"]);
        ran(
            &repository,
            &["config", "branch.fix.merge", "refs/pull/12/head"],
        );
        let now = Goes {
            head: tip("fix"),
            ..seen
        };
        assert_eq!(branch_deleted(common, &now, &protected), Ok(()));
        let left = git::scratch(
            &repository,
            &["rev-parse", "--verify", "-q", "refs/heads/fix"],
        );
        assert!(left.is_err(), "{left:?}");
        let set = git::scratch(&repository, &["config", "--get-regexp", r"^branch\.fix\."]);
        assert!(
            set.is_err(),
            "a branch made fix later would track its pull request: {set:?}"
        );
        ran(&repository, &["branch", "fix"]);
        assert_eq!(
            branch_deleted(common, &now, &protected),
            Ok(()),
            "a branch with no settings goes too"
        );
    }

    #[test]
    fn a_branch_another_worktree_is_on_stays_though_that_worktree_is_gone() {
        let scratch = tempfile::tempdir().unwrap();
        let scratch = scratch.path().canonicalize().unwrap();
        let repository = scratch.join("r");
        ran(
            &scratch,
            &["init", "-q", "-b", "main", repository.to_str().unwrap()],
        );
        ran(&repository, &["commit", "-q", "--allow-empty", "-m", "one"]);
        let other = scratch.join("other");
        ran(
            &repository,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "fix",
                other.to_str().unwrap(),
            ],
        );
        let common = &common_in(&repository);
        let said = git::scratch(&repository, &["rev-parse", "refs/heads/fix"]).unwrap();
        let head = oid(String::from_utf8(said).unwrap().trim_end());
        let goes = Goes {
            head,
            ..goes("/w", Pushed::Nowhere, None)
        };
        let protected = protected_main();
        let why = format!(
            "its branch fix stays: the worktree {} is on it",
            other.display()
        );
        assert_eq!(
            branch_deleted(common, &goes, &protected),
            Err(BranchError::Kept(why.clone()))
        );
        fs::remove_dir_all(&other).unwrap();
        assert_eq!(
            branch_deleted(common, &goes, &protected),
            Err(BranchError::Kept(why)),
            "git still lists it, as prunable"
        );
        let left = git::scratch(
            &repository,
            &["rev-parse", "--verify", "-q", "refs/heads/fix"],
        );
        assert!(left.is_ok(), "{left:?}");
    }

    #[test]
    fn a_view_that_comes_as_its_far_branch_goes_keeps_the_worktree() {
        let scratch = tempfile::tempdir().unwrap();
        let scratch = scratch.path().canonicalize().unwrap();
        let (up, repository, folder) = (scratch.join("up"), scratch.join("r"), scratch.join("w"));
        ran(
            &scratch,
            &["init", "-q", "--bare", "-b", "main", up.to_str().unwrap()],
        );
        ran(
            &scratch,
            &["init", "-q", "-b", "main", repository.to_str().unwrap()],
        );
        ran(&repository, &["commit", "-q", "--allow-empty", "-m", "one"]);
        ran(
            &repository,
            &["remote", "add", "origin", up.to_str().unwrap()],
        );
        let at = folder.to_str().unwrap();
        ran(&repository, &["worktree", "add", "-q", "-b", "fix", at]);
        ran(&repository, &["push", "-q", "origin", "fix"]);
        let common = &common_in(&repository);
        let listed = worktrees(common).unwrap();
        let head = listed
            .iter()
            .find(|listed| listed.path.as_str() == at)
            .unwrap()
            .head()
            .unwrap()
            .clone();
        let origin = remote("origin");
        let occupied = || {
            let views = if remote_heads(common, &origin)
                .map_err(|why| why.to_string())?
                .contains_key("fix")
            {
                Vec::new()
            } else {
                vec![folder.clone()]
            };
            Ok(Occupied {
                views,
                agents: Vec::new(),
                lunes: Vec::new(),
            })
        };
        let goes = Goes {
            head,
            ..goes(at, Pushed::Goes(on_origin("fix")), None)
        };
        let plan = plan_of(vec![goes]);
        let agreed = plan.deletes();
        let planned = Planned::deletes(plan, common.clone(), protected_main(), false);
        let Agreement::Agreed(agreed) = AgreedPlan::agree(planned, &agreed) else {
            panic!("exact agreed plan did not agree");
        };
        let outcomes = deleted(agreed, occupied, &PruneConfig::default());
        let why = "it has a view; its branch on origin has gone";
        assert_eq!(outcomes[0].came, Came::Stays(why.to_owned()));
        assert!(folder.join(".git").is_file());
        let heads = remote_heads(common, &origin).unwrap();
        assert!(!heads.contains_key("fix"));
    }

    #[test]
    fn delete_assertions_crash_before_touching_wrong_worktree_or_branch() {
        use std::os::unix::fs::symlink;
        use std::panic::{AssertUnwindSafe, catch_unwind};

        let scratch = tempfile::tempdir().unwrap();
        let scratch = scratch.path().canonicalize().unwrap();
        let (up, repository, folder) = (scratch.join("up"), scratch.join("r"), scratch.join("w"));
        ran(
            &scratch,
            &["init", "-q", "--bare", "-b", "main", up.to_str().unwrap()],
        );
        ran(
            &scratch,
            &["init", "-q", "-b", "main", repository.to_str().unwrap()],
        );
        ran(&repository, &["commit", "-q", "--allow-empty", "-m", "one"]);
        ran(
            &repository,
            &["remote", "add", "origin", up.to_str().unwrap()],
        );
        ran(&repository, &["push", "-q", "origin", "main"]);
        let at = folder.to_str().unwrap();
        ran(&repository, &["worktree", "add", "-q", "-b", "fix", at]);
        let link = scratch.join("link-to-repo");
        symlink(&repository, &link).unwrap();
        let common = common_in(&repository);
        let inside_git = Path::new(common.as_str()).join("objects");
        let link_inside_git = scratch.join("link-to-git-objects");
        symlink(&inside_git, &link_inside_git).unwrap();
        let parent_traversal = folder.join("..").join("w");

        let tip = |refname: &str| {
            let said = git::scratch(&repository, &["rev-parse", refname]).unwrap();
            oid(String::from_utf8(said).unwrap().trim_end())
        };
        let main_head = tip("refs/heads/main");
        let protected = ProtectedBranches {
            default: branch("main"),
            remotes: HashMap::from([
                (remote("origin"), branch("main")),
                (remote("upstream"), branch("dev")),
            ]),
        };

        assert!(
            Dir::parse(parent_traversal.to_str().unwrap()).is_err(),
            "Dir refuses parent traversal before deletion paths are built"
        );
        for bad in [
            repository.to_str().unwrap(),
            common.as_str(),
            inside_git.to_str().unwrap(),
            link.to_str().unwrap(),
            link_inside_git.to_str().unwrap(),
        ] {
            let bad_dir = dir(bad);
            assert!(
                matches!(
                    verify_worktree_path_safe(&common, &bad_dir),
                    Err(PathRefusal::Unsafe(_))
                ),
                "verify_worktree_path_safe must refuse {bad:?}"
            );
        }
        for bad in [
            repository.to_str().unwrap(),
            common.as_str(),
            inside_git.to_str().unwrap(),
        ] {
            let bad_dir = dir(bad);
            let caught = catch_unwind(AssertUnwindSafe(|| {
                worktree_removed(&common, VerifiedWorktree { folder: &bad_dir })
            }));
            assert!(caught.is_err(), "worktree_removed must refuse {bad:?}");
        }
        assert!(repository.join(".git").is_dir());

        let missing = dir(scratch.join("vanished").to_str().unwrap());
        assert!(
            matches!(
                verify_worktree_path_safe(&common, &missing),
                Err(PathRefusal::Io(_))
            ),
            "missing worktree returns an I/O error rather than skipping canonicalization"
        );

        let main_goes = Goes {
            branch: branch("main"),
            head: main_head.clone(),
            ..goes(at, Pushed::Nowhere, None)
        };
        let upstream_dev_goes = Goes {
            branch: branch("dev"),
            head: main_head.clone(),
            ..goes(
                at,
                Pushed::Goes(RemoteBranch {
                    remote: remote("upstream"),
                    branch: branch("dev"),
                }),
                None,
            )
        };
        for bad in [&main_goes, &upstream_dev_goes] {
            let caught = catch_unwind(AssertUnwindSafe(|| {
                branch_deleted(&common, bad, &protected)
            }));
            assert!(caught.is_err(), "branch_deleted must refuse {bad:?}");
        }
        assert!(
            git::scratch(
                &repository,
                &["rev-parse", "--verify", "-q", "refs/heads/main"],
            )
            .is_ok()
        );

        ran(&repository, &["branch", "refs/fix"]);
        let refs_prefix_goes = Goes {
            branch: branch("refs/fix"),
            head: tip("refs/heads/refs/fix"),
            ..goes(at, Pushed::Nowhere, None)
        };
        assert_eq!(
            branch_deleted(&common, &refs_prefix_goes, &protected),
            Ok(()),
            "a legal git branch whose short name starts with refs/ is deleted cleanly"
        );

        ran(&repository, &["branch", "dev"]);
        let origin_dev_goes = Goes {
            branch: branch("dev"),
            head: tip("refs/heads/dev"),
            ..goes(at, Pushed::Goes(on_origin("dev")), None)
        };
        assert_eq!(
            branch_deleted(&common, &origin_dev_goes, &protected),
            Ok(()),
            "another remote's default branch does not block deleting origin's dev branch"
        );

        let far_default = on_origin("main");
        let far_upstream_default = RemoteBranch {
            remote: remote("upstream"),
            branch: branch("dev"),
        };
        for far in [&far_default, &far_upstream_default] {
            let caught = catch_unwind(AssertUnwindSafe(|| {
                far_branch_deleted(&common, &main_head, far, &protected)
            }));
            assert!(caught.is_err(), "far_branch_deleted must refuse {far:?}");
        }
        assert!(
            remote_heads(&common, &remote("origin"))
                .unwrap()
                .contains_key("main")
        );

        let fix_goes = Goes {
            head: main_head,
            ..goes(at, Pushed::Nowhere, None)
        };
        let planned = Planned::deletes(
            plan_of(vec![fix_goes.clone()]),
            common.clone(),
            protected,
            false,
        );
        assert!(
            matches!(
                AgreedPlan::agree(planned, &BTreeSet::new()),
                Agreement::Changed(_)
            ),
            "unagreed plan returns Changed rather than deleting"
        );

        fs::remove_dir_all(&folder).unwrap();
        let prunable = stands_as_planned(
            &common,
            &fix_goes,
            &|| {
                Ok(Occupied {
                    views: Vec::new(),
                    agents: Vec::new(),
                    lunes: Vec::new(),
                })
            },
            &RebuildableRules::default(),
        );
        assert_eq!(
            prunable.err(),
            Some(PruneError::Precondition(
                "git marks it prunable now".to_owned()
            ))
        );
    }

    #[test]
    fn bare_repository_allows_child_worktrees_and_refuses_git_metadata() {
        use std::os::unix::fs::symlink;

        let scratch = tempfile::tempdir().unwrap();
        let scratch = scratch.path().canonicalize().unwrap();
        let bare = scratch.join("app");
        let seed = scratch.join("seed");
        ran(
            &scratch,
            &["init", "-q", "--bare", "-b", "main", bare.to_str().unwrap()],
        );
        ran(
            &scratch,
            &[
                "clone",
                "-q",
                bare.to_str().unwrap(),
                seed.to_str().unwrap(),
            ],
        );
        ran(&seed, &["commit", "-q", "--allow-empty", "-m", "init"]);
        ran(&seed, &["push", "-q", "origin", "main"]);

        let child = bare.join("feat");
        let child_at = child.to_str().unwrap();
        ran(
            &scratch,
            &[
                "--git-dir",
                bare.to_str().unwrap(),
                "worktree",
                "add",
                "-q",
                "-b",
                "feat",
                child_at,
                "main",
            ],
        );

        let common = git::common_dir(&dir(child_at)).unwrap();
        assert_eq!(common.as_str(), bare.to_str().unwrap());
        assert!(verify_worktree_path_safe(&common, &dir(child_at)).is_ok());

        let objects = bare.join("objects");
        let worktrees_dir = bare.join("worktrees");
        let link_objects = scratch.join("link-bare-objects");
        symlink(&objects, &link_objects).unwrap();
        for bad in [
            bare.to_str().unwrap(),
            objects.to_str().unwrap(),
            worktrees_dir.to_str().unwrap(),
            link_objects.to_str().unwrap(),
        ] {
            assert!(
                matches!(
                    verify_worktree_path_safe(&common, &dir(bad)),
                    Err(PathRefusal::Unsafe(_))
                ),
                "bare repo must refuse {bad:?}"
            );
        }

        let head = oid(
            String::from_utf8(git::scratch(&child, &["rev-parse", "HEAD"]).unwrap())
                .unwrap()
                .trim_end(),
        );
        let child_goes = Goes {
            branch: branch("feat"),
            head,
            ..goes(child_at, Pushed::Nowhere, None)
        };
        let plan = plan_of(vec![child_goes]);
        let agreed = plan.deletes();
        let planned = Planned::deletes(plan, common.clone(), protected_main(), false);
        let Agreement::Agreed(agreed) = AgreedPlan::agree(planned, &agreed) else {
            panic!("exact agreed plan did not agree");
        };
        let outcomes = deleted(
            agreed,
            || {
                Ok(Occupied {
                    views: Vec::new(),
                    agents: Vec::new(),
                    lunes: Vec::new(),
                })
            },
            &PruneConfig::default(),
        );
        assert_eq!(
            outcomes,
            vec![Outcome {
                folder: child_at.to_owned(),
                came: Came::Gone,
            }]
        );
        assert!(!child.exists());
        assert!(bare.join("HEAD").is_file());
    }

    #[test]
    fn swapped_symlink_worktree_stays_without_aborting_other_deletions() {
        use std::os::unix::fs::symlink;

        let scratch = tempfile::tempdir().unwrap();
        let scratch = scratch.path().canonicalize().unwrap();
        let repository = scratch.join("r");
        ran(
            &scratch,
            &["init", "-q", "-b", "main", repository.to_str().unwrap()],
        );
        ran(&repository, &["commit", "-q", "--allow-empty", "-m", "one"]);
        let head = oid(String::from_utf8(
            git::scratch(&repository, &["rev-parse", "HEAD"]).unwrap(),
        )
        .unwrap()
        .trim_end());
        let first = scratch.join("first");
        let second = scratch.join("second");
        let third = scratch.join("third");
        for (name, path) in [("first", &first), ("second", &second), ("third", &third)] {
            ran(
                &repository,
                &["worktree", "add", "-q", "-b", name, path.to_str().unwrap()],
            );
        }
        fs::remove_dir_all(&second).unwrap();
        symlink(&repository, &second).unwrap();

        let common = common_in(&repository);
        let item = |name: &str, path: &Path| Goes {
            branch: branch(name),
            head: head.clone(),
            ..goes(path.to_str().unwrap(), Pushed::Nowhere, None)
        };
        let plan = plan_of(vec![
            item("first", &first),
            item("second", &second),
            item("third", &third),
        ]);
        let agreed = plan.deletes();
        let planned = Planned::deletes(plan, common, protected_main(), false);
        let Agreement::Agreed(agreed) = AgreedPlan::agree(planned, &agreed) else {
            panic!("exact agreed plan did not agree");
        };
        let outcomes = deleted(
            agreed,
            || {
                Ok(Occupied {
                    views: Vec::new(),
                    agents: Vec::new(),
                    lunes: Vec::new(),
                })
            },
            &PruneConfig::default(),
        );
        assert_eq!(
            outcomes,
            vec![
                Outcome {
                    folder: first.to_str().unwrap().to_owned(),
                    came: Came::Gone,
                },
                Outcome {
                    folder: second.to_str().unwrap().to_owned(),
                    came: Came::Stays(UNSAFE_PATH.to_owned()),
                },
                Outcome {
                    folder: third.to_str().unwrap().to_owned(),
                    came: Came::Gone,
                },
            ]
        );
        assert!(!first.exists());
        assert!(!third.exists());
        assert!(repository.join(".git").is_dir());
    }

    #[test]
    fn wire_boundary_rejects_malformed_prune_targets() {
        let valid = api::prune_request::Deleting {
            folder: "/w/a".to_owned(),
            branch: "fix".to_owned(),
            head: ABC.to_owned(),
            number: 1,
            remote: Some(api::prunes_response::RemoteBranch {
                remote: "origin".to_owned(),
                branch: "fix".to_owned(),
            }),
        };
        assert!(Deleting::try_from(valid.clone()).is_ok());
        for bad in [
            api::prune_request::Deleting {
                folder: String::new(),
                ..valid.clone()
            },
            api::prune_request::Deleting {
                folder: "relative/path".to_owned(),
                ..valid.clone()
            },
            api::prune_request::Deleting {
                branch: String::new(),
                ..valid.clone()
            },
            api::prune_request::Deleting {
                head: "HEAD".to_owned(),
                ..valid.clone()
            },
            api::prune_request::Deleting {
                remote: Some(api::prunes_response::RemoteBranch {
                    remote: String::new(),
                    branch: "fix".to_owned(),
                }),
                ..valid.clone()
            },
            api::prune_request::Deleting {
                remote: Some(api::prunes_response::RemoteBranch {
                    remote: "origin".to_owned(),
                    branch: String::new(),
                }),
                ..valid
            },
        ] {
            assert!(Deleting::try_from(bad.clone()).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn answers_asked_at_once_keep_their_order() {
        let items: Vec<usize> = (0..50).collect();
        let doubled = at_once(&items, || (), |(), item: &usize| item * 2);
        assert_eq!(
            doubled,
            items.iter().map(|item| Ok(item * 2)).collect::<Vec<_>>()
        );
        assert_eq!(
            at_once(&[] as &[usize], || (), |(), item: &usize| *item),
            []
        );
    }

    #[test]
    fn an_ask_that_panics_is_answered_as_unasked_and_the_rest_still_answer() {
        let items: Vec<usize> = (0..20).collect();
        let answers = at_once(
            &items,
            || (),
            |(), item: &usize| {
                assert_ne!(*item % 7, 3, "gh's answer about {item} does not read");
                *item
            },
        );
        let unasked = |item: usize| (item % 7 == 3).then(|| super::PANICKED.to_owned());
        let wanted: Vec<Result<usize, String>> = items
            .iter()
            .map(|&item| unasked(item).map_or(Ok(item), Err))
            .collect();
        assert_eq!(answers, wanted);
    }

    #[test]
    fn a_plan_crosses_the_wire_whole() {
        let goes = vec![
            goes("/w/a", Pushed::Nowhere, None),
            goes("/w/b", Pushed::Goes(on_origin("x")), Some(7)),
            goes("/w/c", Pushed::Stays("moved".to_owned()), Some(0)),
        ];
        let kept = vec![Kept {
            folder: "/w/d".to_owned(),
            number: PullNumber::of(2).unwrap(),
            why: "view".to_owned(),
        }];
        let unasked = vec![Unasked {
            folder: "/w/e".to_owned(),
            why: "gh".to_owned(),
        }];
        let plan = Plan {
            repository: "/w".to_owned(),
            goes,
            kept,
            unasked,
        };
        assert_eq!(
            Plan::try_from(PrunesResponse::from(&plan)),
            Ok(plan.clone())
        );
        let agreed = plan.deletes();
        let dir = Dir::parse("/w").unwrap();
        let said = told(None, &dir, &agreed)
            .agreed
            .into_iter()
            .map(Deleting::try_from)
            .collect::<Result<BTreeSet<Deleting>, _>>();
        assert_eq!(said, Ok(agreed));
        let outcome = |folder: &str, came| Outcome {
            folder: folder.to_owned(),
            came,
        };
        let went = Pruned::Went(vec![
            outcome("/w/a", Came::Gone),
            outcome("/w/b", Came::WentBut("x".to_owned())),
            outcome("/w/c", Came::Stays("y".to_owned())),
        ]);
        assert_eq!(pruned_of(PruneResponse::from(&went)).as_ref(), Ok(&went));
        let changed = Pruned::Changed(plan);
        assert_eq!(
            pruned_of(PruneResponse::from(&changed)).as_ref(),
            Ok(&changed)
        );
    }

    #[test]
    fn a_pruned_pull_request_of_number_0_does_not_read() {
        let mut zero_goes =
            PrunesResponse::from(&plan_of(vec![goes("/w/a", Pushed::Nowhere, None)]));
        zero_goes.goes[0].number = 0;
        assert_eq!(
            Plan::try_from(zero_goes.clone()),
            Err("a pruned pull request of number 0".to_owned())
        );
        assert_eq!(
            pruned_of(PruneResponse {
                answer: Some(api::prune_response::Answer::Changed(zero_goes)),
            }),
            Err("a pruned pull request of number 0".to_owned())
        );
        let zero_kept = PrunesResponse {
            repository: "/w".to_owned(),
            goes: Vec::new(),
            kept: vec![api::prunes_response::Kept {
                folder: "/w/d".to_owned(),
                number: 0,
                why: "view".to_owned(),
            }],
            unasked: Vec::new(),
        };
        assert_eq!(
            Plan::try_from(zero_kept),
            Err("a pruned pull request of number 0".to_owned())
        );
        let zero_deleting = api::prune_request::Deleting {
            folder: "/w/a".to_owned(),
            branch: "fix".to_owned(),
            head: ABC.to_owned(),
            number: 0,
            remote: None,
        };
        assert_eq!(
            Deleting::try_from(zero_deleting),
            Err("a pruned pull request of number 0".to_owned())
        );
    }

    #[test]
    fn duplicate_goes_in_a_prune_plan_do_not_read() {
        let duplicate = PrunesResponse::from(&plan_of(vec![
            goes("/w/a", Pushed::Nowhere, Some(10)),
            goes("/w/a", Pushed::Stays("remote kept".to_owned()), Some(20)),
        ]));
        assert_eq!(
            Plan::try_from(duplicate.clone()),
            Err("duplicate worktree `/w/a` in prune plan".to_owned())
        );
        assert_eq!(
            pruned_of(PruneResponse {
                answer: Some(api::prune_response::Answer::Changed(duplicate)),
            }),
            Err("duplicate worktree `/w/a` in prune plan".to_owned())
        );

        let mut distinct_meta = goes("/w/a", Pushed::Nowhere, Some(20));
        distinct_meta.number = PullNumber::of(99).unwrap();
        let duplicate_folder = PrunesResponse::from(&plan_of(vec![
            goes("/w/a", Pushed::Nowhere, Some(10)),
            distinct_meta,
        ]));
        assert_eq!(
            Plan::try_from(duplicate_folder),
            Err("duplicate worktree `/w/a` in prune plan".to_owned())
        );
    }

    #[test]
    fn an_answer_that_says_nothing_of_how_it_went_does_not_read() {
        use api::prune_response::{Answer, Outcome, Outcomes};
        assert!(pruned_of(PruneResponse { answer: None }).is_err());
        let outcomes = vec![Outcome {
            folder: "/w/a".to_owned(),
            came: None,
        }];
        let answer = Some(Answer::Deleted(Outcomes { outcomes }));
        assert_eq!(
            pruned_of(PruneResponse { answer }),
            Err("luned's answer says nothing of how /w/a went".to_owned())
        );
    }

    #[test]
    fn unpruned_distinguishes_refusal_codes_from_in_doubt_failures() {
        let why = || "boom".to_owned();
        for code in [
            Code::FailedPrecondition,
            Code::InvalidArgument,
            Code::PermissionDenied,
            Code::NotFound,
            Code::Unimplemented,
        ] {
            assert_eq!(
                Unpruned::of(why(), Some(code)),
                Unpruned::Refused(why()),
                "{code:?} refuses before deleting"
            );
        }
        for code in [
            None,
            Some(Code::Aborted),
            Some(Code::DeadlineExceeded),
            Some(Code::Unavailable),
            Some(Code::Unknown),
        ] {
            assert_eq!(
                Unpruned::of(why(), code),
                Unpruned::InDoubt(why()),
                "{code:?} leaves deletion in doubt"
            );
        }
    }

    #[test]
    fn cleanup_managed_parent_removes_empty_repo_key_folder_only() {
        let scratch = tempfile::tempdir().unwrap();
        let managed_root = scratch.path().join("xdg/lune/worktrees");
        let repo_parent = managed_root.join("app-1234567890abcdef");
        let wt_a = repo_parent.join("feat-a");
        let wt_b = repo_parent.join("feat-b");
        fs::create_dir_all(&wt_a).unwrap();
        fs::create_dir_all(&wt_b).unwrap();

        fs::remove_dir_all(&wt_a).unwrap();
        cleanup_managed_parent_in(&wt_a, &managed_root);
        assert!(repo_parent.is_dir(), "non-empty managed parent stays");

        fs::remove_dir_all(&wt_b).unwrap();
        cleanup_managed_parent_in(&wt_b, &managed_root);
        assert!(!repo_parent.exists(), "empty managed parent is removed");
        assert!(managed_root.is_dir(), "managed root itself stays");

        let external_parent = scratch.path().join("elsewhere");
        let external_wt = external_parent.join("feat");
        fs::create_dir_all(&external_wt).unwrap();
        fs::remove_dir_all(&external_wt).unwrap();
        cleanup_managed_parent_in(&external_wt, &managed_root);
        assert!(
            external_parent.is_dir(),
            "unmanaged parent is never removed"
        );
    }

    #[test]
    fn a_push_a_hook_refuses_says_what_the_hook_said_whatever_its_words() {
        use std::os::unix::fs::PermissionsExt as _;

        let scratch = tempfile::tempdir().unwrap();
        let scratch = scratch.path().canonicalize().unwrap();
        let (up, repository, folder) = (scratch.join("up"), scratch.join("r"), scratch.join("w"));
        ran(
            &scratch,
            &["init", "-q", "--bare", "-b", "main", up.to_str().unwrap()],
        );
        ran(
            &scratch,
            &["init", "-q", "-b", "main", repository.to_str().unwrap()],
        );
        ran(&repository, &["commit", "-q", "--allow-empty", "-m", "one"]);
        ran(
            &repository,
            &["remote", "add", "origin", up.to_str().unwrap()],
        );
        let at = folder.to_str().unwrap();
        ran(&repository, &["worktree", "add", "-q", "-b", "fix", at]);
        ran(&repository, &["push", "-q", "origin", "fix"]);
        let hooks = scratch.join("hooks");
        fs::create_dir(&hooks).unwrap();
        let hook = hooks.join("pre-push");
        let script = "#!/bin/sh\necho 'got 1 approval but expected 2' >&2\nexit 1\n";
        fs::write(&hook, script).unwrap();
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
        ran(
            &repository,
            &["config", "core.hooksPath", hooks.to_str().unwrap()],
        );
        let common = &common_in(&repository);
        let said = git::scratch(&repository, &["rev-parse", "refs/heads/fix"]).unwrap();
        let goes = Goes {
            head: oid(String::from_utf8(said).unwrap().trim_end()),
            ..goes(at, Pushed::Goes(on_origin("fix")), None)
        };
        let nobody = || {
            Ok(Occupied {
                views: Vec::new(),
                agents: Vec::new(),
                lunes: Vec::new(),
            })
        };
        let refused = removed(
            common,
            &goes,
            &protected_main(),
            &nobody,
            &RebuildableRules::default(),
        )
        .unwrap_err();
        assert!(matches!(
            &refused,
            Unremoved::FarBranchStays {
                why: PruneError::GitFailed {
                    command: "push",
                    ..
                },
                ..
            }
        ));
        assert_eq!(
            refused.to_string(),
            "its branch on origin stays: git push: got 1 approval but expected 2"
        );
        assert!(folder.join(".git").is_file());
        let heads = remote_heads(common, &remote("origin")).unwrap();
        assert!(heads.contains_key("fix"));
    }

    #[test]
    fn git_that_does_not_start_is_named_with_why() {
        let unstarted = git_says(Err(io::Error::other("missing git")), "status").unwrap_err();
        assert_eq!(
            unstarted.to_string(),
            "git status could not be run: missing git"
        );
    }

    #[test]
    fn push_targets_on_empty_input_does_not_run_git() {
        let nowhere = OsDir::parse("/nowhere/does-not-exist").unwrap();
        let targets = push_targets(&nowhere, &[]).unwrap();
        assert!(targets.is_empty());
    }

    #[test]
    fn push_targets_resolves_multiple_prefix_sharing_and_missing_branches() {
        let scratch = tempfile::tempdir().unwrap();
        let scratch = scratch.path().canonicalize().unwrap();
        let (up, repository) = (scratch.join("up"), scratch.join("r"));
        ran(
            &scratch,
            &["init", "-q", "--bare", "-b", "main", up.to_str().unwrap()],
        );
        ran(
            &scratch,
            &["init", "-q", "-b", "main", repository.to_str().unwrap()],
        );
        ran(&repository, &["commit", "-q", "--allow-empty", "-m", "one"]);
        ran(
            &repository,
            &["remote", "add", "origin", up.to_str().unwrap()],
        );
        ran(&repository, &["push", "-q", "-u", "origin", "main"]);
        ran(&repository, &["config", "push.default", "upstream"]);
        ran(&repository, &["branch", "foo/bar"]);
        ran(&repository, &["branch", "foo/baz"]);
        ran(&repository, &["branch", "local-only"]);
        ran(&repository, &["push", "-q", "-u", "origin", "foo/bar"]);
        ran(
            &repository,
            &["push", "-q", "-u", "origin", "foo/baz:remote-baz"],
        );
        let common = common_in(&repository);
        let foo = branch("foo");
        let foo_bar = branch("foo/bar");
        let foo_other = branch("foo/baz");
        let local_only = branch("local-only");
        let missing = branch("deleted-branch");

        let only_prefix = push_targets(&common, &[&foo]).unwrap();
        assert!(only_prefix.is_empty());
        assert_eq!(push_target(&common, &foo).unwrap(), None);

        let single_bar = push_target(&common, &foo_bar).unwrap();
        assert_eq!(single_bar, Some(on_origin("foo/bar")));

        let all = push_targets(
            &common,
            &[&foo, &foo_bar, &foo_other, &local_only, &missing, &foo_bar],
        )
        .unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all.get(&foo), None);
        assert_eq!(all.get(&foo_bar), Some(&on_origin("foo/bar")));
        assert_eq!(all.get(&foo_other), Some(&on_origin("remote-baz")));
        assert_eq!(all.get(&local_only), None);
        assert_eq!(all.get(&missing), None);
    }

    #[test]
    fn parse_push_targets_rejects_invalid_and_malformed_records() {
        let wanted = HashMap::from([
            ("refs/heads/foo".to_owned(), branch("foo")),
            ("refs/heads/bar".to_owned(), branch("bar")),
        ]);

        let unrequested_and_newlines = concat!(
            "refs/heads/foo\0origin\0refs/remotes/origin/foo\0\n",
            "refs/heads/bar\0\nmulti\nline\0\0\n",
            "refs/heads/foo/bar\0.\0refs/remotes/./bar\0\n",
        );
        let parsed = parse_push_targets(unrequested_and_newlines.as_bytes(), &wanted).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed.get(&branch("foo")), Some(&on_origin("foo")));

        let unrequested_non_utf8 =
            b"refs/heads/\xff\0origin\0refs/remotes/origin/x\0\nrefs/heads/foo\0origin\0refs/remotes/origin/foo\0\n";
        let parsed = parse_push_targets(unrequested_non_utf8, &wanted).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed.get(&branch("foo")), Some(&on_origin("foo")));

        let bad_remote = b"refs/heads/foo\0.\0refs/remotes/./foo\0\n";
        let error = parse_push_targets(bad_remote, &wanted).unwrap_err();
        assert!(matches!(error, PruneError::Parse(_)));
        assert!(
            error
                .to_string()
                .starts_with("git for-each-ref named an invalid push remote: "),
            "{error}"
        );

        let bad_branch = b"refs/heads/foo\0origin\0refs/remotes/origin/bad:name\0\n";
        let error = parse_push_targets(bad_branch, &wanted).unwrap_err();
        assert!(matches!(error, PruneError::Parse(_)));
        assert!(
            error
                .to_string()
                .starts_with("git for-each-ref named an invalid push branch: "),
            "{error}"
        );

        let trailing_space_branch = b"refs/heads/foo\0origin\0refs/remotes/origin/foo \0\n";
        let error = parse_push_targets(trailing_space_branch, &wanted).unwrap_err();
        assert!(matches!(error, PruneError::Parse(_)));
        assert!(
            error
                .to_string()
                .starts_with("git for-each-ref named an invalid push branch: "),
            "{error}"
        );

        let non_utf8_remote = b"refs/heads/foo\0\xff\0refs/remotes/x/foo\0\n";
        assert!(matches!(
            parse_push_targets(non_utf8_remote, &wanted),
            Err(PruneError::Parse(_))
        ));

        let non_utf8_branch = b"refs/heads/foo\0origin\0refs/remotes/origin/\xff\0\n";
        assert!(matches!(
            parse_push_targets(non_utf8_branch, &wanted),
            Err(PruneError::Parse(_))
        ));

        for malformed in [
            &b"refs/heads/foo\0origin\0refs/remotes/origin/foo\0"[..],
            &b"refs/heads/foo\0origin\0refs/remotes/origin/foo\n"[..],
            &b"refs/heads/foo\0origin\n"[..],
            &b"refs/heads/foo\0origin\0refs/remotes/origin/foo\0extra\0\n"[..],
            &b"refs/heads/foo\0origin\0refs/remotes/origin/foo\0\nrefs/heads/foo\0\0\0\n"[..],
        ] {
            assert!(
                matches!(
                    parse_push_targets(malformed, &wanted),
                    Err(PruneError::Parse(_))
                ),
                "expected parse error for {:?}",
                String::from_utf8_lossy(malformed)
            );
        }
    }

    #[test]
    fn push_targets_survives_newline_in_push_remote_and_chunks_large_batches() {
        use std::fmt::Write as _;

        let scratch = tempfile::tempdir().unwrap();
        let scratch = scratch.path().canonicalize().unwrap();
        let (up, repository) = (scratch.join("up"), scratch.join("r"));
        ran(
            &scratch,
            &["init", "-q", "--bare", "-b", "main", up.to_str().unwrap()],
        );
        ran(
            &scratch,
            &["init", "-q", "-b", "main", repository.to_str().unwrap()],
        );
        ran(&repository, &["commit", "-q", "--allow-empty", "-m", "one"]);
        ran(
            &repository,
            &["remote", "add", "origin", up.to_str().unwrap()],
        );
        ran(&repository, &["push", "-q", "-u", "origin", "main"]);
        ran(&repository, &["config", "push.default", "current"]);
        ran(&repository, &["config", "remote.pushDefault", "origin"]);

        ran(&repository, &["branch", "a-newline"]);
        ran(
            &repository,
            &["config", "branch.a-newline.pushRemote", "\nfirst\nsecond"],
        );
        let head =
            String::from_utf8(git::scratch(&repository, &["rev-parse", "HEAD"]).unwrap()).unwrap();
        let head = head.trim_end();
        let total = PUSH_TARGETS_PER_CALL_MAX + 5;
        let mut names = Vec::with_capacity(total + 1);
        names.push(branch("a-newline"));
        let mut updates = String::new();
        for index in 0..total {
            let name = format!("batch-{index:03}");
            writeln!(updates, "create refs/heads/{name} {head}").unwrap();
            names.push(branch(&name));
        }
        let mut update = Git::at(&repository, "update-ref");
        update.arg("--stdin");
        let stdin = program::saying(&updates).unwrap();
        update
            .named(std::iter::empty::<&str>())
            .run_reading(GIT_SAYS, stdin)
            .unwrap()
            .answer()
            .unwrap();

        let common = common_in(&repository);
        let refs: Vec<&ShortBranch> = names.iter().collect();
        let targets = push_targets(&common, &refs).unwrap();
        assert_eq!(targets.get(&branch("a-newline")), None);
        assert_eq!(targets.len(), total);
        assert_eq!(
            targets.get(&branch("batch-000")),
            Some(&on_origin("batch-000"))
        );
        let last = format!("batch-{:03}", total - 1);
        assert_eq!(targets.get(&branch(&last)), Some(&on_origin(&last)));
    }

    #[test]
    fn sorted_out_keeps_input_order_across_parallel_stays_and_batched_push_targets() {
        let scratch = tempfile::tempdir().unwrap();
        let scratch = scratch.path().canonicalize().unwrap();
        let (up, repository) = (scratch.join("up"), scratch.join("r"));
        ran(
            &scratch,
            &["init", "-q", "--bare", "-b", "main", up.to_str().unwrap()],
        );
        ran(
            &scratch,
            &["init", "-q", "-b", "main", repository.to_str().unwrap()],
        );
        ran(&repository, &["commit", "-q", "--allow-empty", "-m", "one"]);
        ran(
            &repository,
            &["remote", "add", "origin", up.to_str().unwrap()],
        );
        ran(&repository, &["push", "-q", "-u", "origin", "main"]);
        ran(&repository, &["remote", "set-head", "origin", "main"]);
        ran(&repository, &["config", "push.default", "upstream"]);

        let spec = [
            ("wt-01", "push-default", Some("main")),
            ("wt-02", "dirty-one", Some("dirty-one")),
            ("wt-03", "feat/one", Some("feat/one")),
            ("wt-04", "locked-one", Some("locked-one")),
            ("wt-05", "feat/two", Some("feat/two")),
            ("wt-06", "local-clean", None),
            ("wt-07", "wrong-head", Some("wrong-head")),
            ("wt-08", "clean-a", Some("clean-a")),
            ("wt-09", "clean-b", Some("clean-b")),
            ("wt-10", "clean-c", Some("clean-c")),
            ("wt-11", "clean-d", Some("clean-d")),
            ("wt-12", "clean-e", Some("clean-e")),
        ];
        for (folder_name, branch_name, remote_branch) in spec {
            let wt = scratch.join(folder_name);
            ran(
                &repository,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    branch_name,
                    wt.to_str().unwrap(),
                ],
            );
            if let Some(remote_branch) = remote_branch {
                if remote_branch == "main" {
                    ran(
                        &repository,
                        &["branch", "--set-upstream-to=origin/main", branch_name],
                    );
                } else {
                    ran(
                        &repository,
                        &[
                            "push",
                            "-q",
                            "-u",
                            "origin",
                            &format!("{branch_name}:{remote_branch}"),
                        ],
                    );
                }
            }
        }
        fs::write(scratch.join("wt-02/untracked.txt"), "dirty\n").unwrap();
        ran(
            &repository,
            &["worktree", "lock", scratch.join("wt-04").to_str().unwrap()],
        );

        let common = common_in(&repository);
        let listed = worktrees(&common).unwrap();
        let head_bytes = git::scratch(&repository, &["rev-parse", "HEAD"]).unwrap();
        let head = String::from_utf8(head_bytes).unwrap();
        let head = head.trim_end();
        let on_by_branch: HashMap<&str, OnBranch<'_>> = listed
            .iter()
            .filter_map(OnBranch::of)
            .map(|on| (on.branch.as_str(), on))
            .collect();

        let mut merged = Vec::new();
        for (index, (_, branch_name, _)) in spec.iter().enumerate() {
            let on = on_by_branch[branch_name];
            let pr_number = u64::try_from(index + 1).unwrap();
            let mut pr = pulled(
                Some("me"),
                if *branch_name == "wrong-head" {
                    ABC
                } else {
                    head
                },
            );
            pr.pull_request.page =
                PullPage::parse(&format!("https://github.com/o/n/pull/{pr_number}")).unwrap();
            pr.head_name = (*branch_name).to_owned();
            merged.push((on, pr));
        }

        let occupied = Occupied {
            views: Vec::new(),
            agents: Vec::new(),
            lunes: Vec::new(),
        };
        let batched = Batched {
            viewed: ViewedRepository {
                own: RepositoryName::parse("github.com", "o", "n").unwrap(),
                default_branch: "main".to_owned(),
                fork: None,
            },
            own: HashMap::new(),
            parent: HashMap::new(),
        };
        let mut plan = Plan {
            repository: repository.to_str().unwrap().to_owned(),
            goes: Vec::new(),
            kept: Vec::new(),
            unasked: Vec::new(),
        };
        let rules = RebuildableRules::default();
        let mut rate_limited = false;
        let sorted = sorted_out(
            &mut plan,
            &mut rate_limited,
            merged,
            &listed,
            &occupied,
            &common,
            Some(&repository),
            &rules,
            Some(&batched),
        )
        .unwrap();
        assert!(!rate_limited);

        assert!(plan.unasked.is_empty(), "{:?}", plan.unasked);
        let kept_summary: Vec<(&str, u32, &str)> = plan
            .kept
            .iter()
            .map(|kept| {
                (
                    Path::new(&kept.folder)
                        .file_name()
                        .unwrap()
                        .to_str()
                        .unwrap(),
                    kept.number.get().get(),
                    kept.why.as_str(),
                )
            })
            .collect();
        let dirty_reason = format!("{CHANGED}: untracked.txt");
        assert_eq!(
            kept_summary,
            vec![
                ("wt-01", 1, DEFAULT),
                ("wt-02", 2, dirty_reason.as_str()),
                ("wt-04", 4, LOCKED),
                ("wt-07", 7, NOT_AT_HEAD),
            ]
        );

        let Sorted::Going { going, protected } = sorted else {
            panic!("expected going worktrees");
        };
        assert_eq!(protected.default, branch("main"));
        assert_eq!(
            protected.remotes.get(&remote("origin")),
            Some(&branch("main"))
        );
        let going_summary: Vec<(&str, Option<RemoteBranch>)> = going
            .iter()
            .map(|(on, _, target)| (on.branch.as_str(), target.clone()))
            .collect();
        assert_eq!(
            going_summary,
            vec![
                ("feat/one", Some(on_origin("feat/one"))),
                ("feat/two", Some(on_origin("feat/two"))),
                ("local-clean", None),
                ("clean-a", Some(on_origin("clean-a"))),
                ("clean-b", Some(on_origin("clean-b"))),
                ("clean-c", Some(on_origin("clean-c"))),
                ("clean-d", Some(on_origin("clean-d"))),
                ("clean-e", Some(on_origin("clean-e"))),
            ]
        );
    }

    #[test]
    fn sorted_out_with_no_clean_merged_worktrees_skips_default_and_push_targets() {
        let scratch = tempfile::tempdir().unwrap();
        let scratch = scratch.path().canonicalize().unwrap();
        let repository = scratch.join("r");
        let wt = scratch.join("wt-dirty");
        ran(
            &scratch,
            &["init", "-q", "-b", "main", repository.to_str().unwrap()],
        );
        ran(&repository, &["commit", "-q", "--allow-empty", "-m", "one"]);
        ran(
            &repository,
            &["worktree", "add", "-q", "-b", "dirty", wt.to_str().unwrap()],
        );
        fs::write(wt.join("dirty.txt"), "dirty\n").unwrap();

        let common = common_in(&repository);
        let listed = worktrees(&common).unwrap();
        let head_bytes = git::scratch(&repository, &["rev-parse", "HEAD"]).unwrap();
        let head = String::from_utf8(head_bytes).unwrap();
        let on = listed
            .iter()
            .filter_map(OnBranch::of)
            .find(|on| on.branch.as_str() == "dirty")
            .unwrap();
        let occupied = Occupied {
            views: Vec::new(),
            agents: Vec::new(),
            lunes: Vec::new(),
        };
        let mut plan = Plan {
            repository: repository.to_str().unwrap().to_owned(),
            goes: Vec::new(),
            kept: Vec::new(),
            unasked: Vec::new(),
        };
        let rules = RebuildableRules::default();
        let mut rate_limited = false;
        let sorted = sorted_out(
            &mut plan,
            &mut rate_limited,
            vec![(on, pulled(Some("me"), head.trim_end()))],
            &listed,
            &occupied,
            &common,
            Some(&repository),
            &rules,
            None,
        )
        .unwrap();
        assert!(!rate_limited);
        assert!(matches!(sorted, Sorted::Nothing));
        assert_eq!(plan.unasked, []);
        assert_eq!(plan.kept.len(), 1);
        assert_eq!(plan.kept[0].why, format!("{CHANGED}: dirty.txt"));
    }

    #[test]
    fn strip_idle_caches_removes_disposable_caches_on_idle_dirty_worktree_and_preserves_env() {
        let scratch = tempfile::tempdir().unwrap();
        let scratch = scratch.path().canonicalize().unwrap();
        let repository = scratch.join("repo");
        let wt = scratch.join("wt-idle");
        let outside = scratch.join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("keep.txt"), "external\n").unwrap();

        ran(
            &scratch,
            &["init", "-q", "-b", "main", repository.to_str().unwrap()],
        );
        fs::write(
            repository.join(".gitignore"),
            "node_modules/\ntarget/\n.env\nresult\nlink-cache\n",
        )
        .unwrap();
        fs::write(repository.join("tracked.txt"), "v1\n").unwrap();
        ran(&repository, &["add", ".gitignore", "tracked.txt"]);
        ran(&repository, &["commit", "-q", "-m", "init"]);
        ran(
            &repository,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feat/idle",
                wt.to_str().unwrap(),
            ],
        );

        fs::create_dir_all(wt.join("node_modules/pkg")).unwrap();
        fs::write(wt.join("node_modules/pkg/index.js"), "console.log(1);\n").unwrap();
        fs::create_dir_all(wt.join("target")).unwrap();
        fs::write(
            wt.join("target").join(CACHEDIR_TAG),
            format!("{}\n", std::str::from_utf8(CACHEDIR_SIGNATURE).unwrap()),
        )
        .unwrap();
        fs::write(wt.join("target/artifact.o"), vec![b'x'; 256]).unwrap();
        std::os::unix::fs::symlink("/tmp/nix-store-result-demo", wt.join("result")).unwrap();
        std::os::unix::fs::symlink(&outside, wt.join("link-cache")).unwrap();
        fs::write(wt.join(".env"), "SECRET=1\n").unwrap();
        fs::write(wt.join("tracked.txt"), "dirty\n").unwrap();
        fs::write(wt.join("notes.txt"), "untracked\n").unwrap();

        let repo_dir = Dir::parse(repository.to_str().unwrap()).unwrap();
        let future_now = SystemTime::now() + Duration::from_hours(8 * 24);
        let idle_for = Duration::from_hours(7 * 24);
        let report = strip_idle_caches(
            &repo_dir,
            idle_for,
            future_now,
            || {
                Ok(Occupied {
                    views: Vec::new(),
                    agents: Vec::new(),
                    lunes: Vec::new(),
                })
            },
            &PruneConfig::default(),
        )
        .unwrap();

        assert_eq!(report.stripped_entries, 3);
        assert!(report.reclaimed_bytes > 0);
        assert_eq!(report.skipped_worktrees, 0);
        assert!(!wt.join("node_modules").exists());
        assert!(!wt.join("target").exists());
        assert!(fs::symlink_metadata(wt.join("result")).is_err());
        assert!(wt.join(".env").exists());
        assert!(wt.join("tracked.txt").exists());
        assert!(wt.join("notes.txt").exists());
        assert!(fs::symlink_metadata(wt.join("link-cache")).is_ok());
        assert!(outside.join("keep.txt").exists());
    }

    #[test]
    fn strip_idle_caches_skips_main_locked_occupied_recent_and_active_git_op() {
        let scratch = tempfile::tempdir().unwrap();
        let scratch = scratch.path().canonicalize().unwrap();
        let repository = scratch.join("repo");
        let wt_locked = scratch.join("wt-locked");
        let wt_occupied = scratch.join("wt-occupied");
        let wt_merge = scratch.join("wt-merge");
        let wt_recent = scratch.join("wt-recent");

        ran(
            &scratch,
            &["init", "-q", "-b", "main", repository.to_str().unwrap()],
        );
        fs::write(repository.join(".gitignore"), "node_modules/\n").unwrap();
        ran(&repository, &["add", ".gitignore"]);
        ran(&repository, &["commit", "-q", "-m", "init"]);

        for (branch, path) in [
            ("feat/locked", &wt_locked),
            ("feat/occupied", &wt_occupied),
            ("feat/merge", &wt_merge),
            ("feat/recent", &wt_recent),
        ] {
            ran(
                &repository,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    branch,
                    path.to_str().unwrap(),
                ],
            );
            fs::create_dir_all(path.join("node_modules/a")).unwrap();
            fs::write(path.join("node_modules/a/f.js"), "x\n").unwrap();
        }
        fs::create_dir_all(repository.join("node_modules/main")).unwrap();
        fs::write(repository.join("node_modules/main/f.js"), "x\n").unwrap();

        ran(
            &repository,
            &["worktree", "lock", wt_locked.to_str().unwrap()],
        );
        let merge_admin = String::from_utf8(
            git::scratch(&wt_merge, &["rev-parse", "--absolute-git-dir"]).unwrap(),
        )
        .unwrap();
        fs::write(
            Path::new(merge_admin.trim()).join("MERGE_HEAD"),
            "deadbeef\n",
        )
        .unwrap();

        let repo_dir = Dir::parse(repository.to_str().unwrap()).unwrap();
        let future_now = SystemTime::now() + Duration::from_hours(8 * 24);
        let idle_for = Duration::from_hours(7 * 24);

        let occupied_path = wt_occupied.clone();
        let report_recent = strip_idle_caches(
            &repo_dir,
            idle_for,
            SystemTime::now(),
            move || {
                Ok(Occupied {
                    views: vec![occupied_path.clone()],
                    agents: Vec::new(),
                    lunes: Vec::new(),
                })
            },
            &PruneConfig::default(),
        )
        .unwrap();
        assert_eq!(report_recent.stripped_entries, 0);
        assert_eq!(report_recent.skipped_worktrees, 4);
        assert!(wt_recent.join("node_modules").exists());

        let occupied_path = wt_occupied.clone();
        let report_idle = strip_idle_caches(
            &repo_dir,
            idle_for,
            future_now,
            move || {
                Ok(Occupied {
                    views: vec![occupied_path.clone()],
                    agents: Vec::new(),
                    lunes: Vec::new(),
                })
            },
            &PruneConfig::default(),
        )
        .unwrap();
        assert_eq!(report_idle.stripped_entries, 1);
        assert_eq!(report_idle.skipped_worktrees, 3);
        assert!(repository.join("node_modules").exists());
        assert!(wt_locked.join("node_modules").exists());
        assert!(wt_occupied.join("node_modules").exists());
        assert!(wt_merge.join("node_modules").exists());
        assert!(!wt_recent.join("node_modules").exists());
    }

    #[test]
    fn unattended_preserve_ignored_keeps_worktree_with_env_and_allows_disposable_caches() {
        let scratch = tempfile::tempdir().unwrap();
        let scratch = scratch.path().canonicalize().unwrap();
        let repository = scratch.join("repo");
        let wt_env = scratch.join("wt-env");
        let wt_cache = scratch.join("wt-cache");

        ran(
            &scratch,
            &["init", "-q", "-b", "main", repository.to_str().unwrap()],
        );
        fs::write(repository.join(".gitignore"), "node_modules/\n.env\n").unwrap();
        ran(&repository, &["add", ".gitignore"]);
        ran(&repository, &["commit", "-q", "-m", "init"]);
        ran(
            &repository,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feat/env",
                wt_env.to_str().unwrap(),
            ],
        );
        ran(
            &repository,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feat/cache",
                wt_cache.to_str().unwrap(),
            ],
        );
        fs::write(wt_env.join(".env"), "SECRET=1\n").unwrap();
        fs::create_dir_all(wt_cache.join("node_modules/pkg")).unwrap();
        fs::write(wt_cache.join("node_modules/pkg/a.js"), "1\n").unwrap();

        let common = common_in(&repository);
        let listed = worktrees(&common).unwrap();
        let head_bytes = git::scratch(&repository, &["rev-parse", "HEAD"]).unwrap();
        let head = GitOid::parse(String::from_utf8(head_bytes).unwrap().trim()).unwrap();
        let occupied = Occupied {
            views: Vec::new(),
            agents: Vec::new(),
            lunes: Vec::new(),
        };

        let rules = PruneConfig::default().rules_for_common(&common);
        let env_listed = listed
            .iter()
            .find(|item| item.branch().map(ShortBranch::as_str) == Some("feat/env"))
            .unwrap();
        let env_dir = env_listed.path.keepable().unwrap();
        let env_stays = stays(
            env_listed,
            env_dir,
            &listed,
            &common,
            &head,
            &occupied,
            Some(&repository),
            &rules,
        )
        .unwrap();
        assert_eq!(env_stays.as_deref(), Some("it has ignored files: .env"));

        let cache_listed = listed
            .iter()
            .find(|item| item.branch().map(ShortBranch::as_str) == Some("feat/cache"))
            .unwrap();
        let cache_dir = cache_listed.path.keepable().unwrap();
        let cache_stays = stays(
            cache_listed,
            cache_dir,
            &listed,
            &common,
            &head,
            &occupied,
            Some(&repository),
            &rules,
        )
        .unwrap();
        assert_eq!(cache_stays, None);
    }

    #[test]
    fn strip_idle_caches_removes_readonly_nested_dirs_and_ignores_clean_worktrees() {
        use std::os::unix::fs::PermissionsExt as _;

        let scratch = tempfile::tempdir().unwrap();
        let scratch = scratch.path().canonicalize().unwrap();
        let repository = scratch.join("repo");
        let wt_readonly = scratch.join("wt-readonly");
        let wt_clean = scratch.join("wt-clean");

        ran(
            &scratch,
            &["init", "-q", "-b", "main", repository.to_str().unwrap()],
        );
        fs::write(repository.join(".gitignore"), "node_modules/\n").unwrap();
        ran(&repository, &["add", ".gitignore"]);
        ran(&repository, &["commit", "-q", "-m", "init"]);
        for (branch, path) in [("feat/ro", &wt_readonly), ("feat/clean", &wt_clean)] {
            ran(
                &repository,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    branch,
                    path.to_str().unwrap(),
                ],
            );
        }

        let nested = wt_readonly.join("node_modules/pkg/sub");
        fs::create_dir_all(&nested).unwrap();
        fs::write(nested.join("mod.js"), "export const x = 1;\n").unwrap();
        fs::set_permissions(&nested, fs::Permissions::from_mode(0o555)).unwrap();
        fs::set_permissions(
            wt_readonly.join("node_modules/pkg"),
            fs::Permissions::from_mode(0o555),
        )
        .unwrap();

        let repo_dir = Dir::parse(repository.to_str().unwrap()).unwrap();
        let future_now = SystemTime::now() + Duration::from_hours(8 * 24);
        let idle_for = Duration::from_hours(7 * 24);

        let report_recent = strip_idle_caches(
            &repo_dir,
            idle_for,
            SystemTime::now(),
            || {
                Ok(Occupied {
                    views: Vec::new(),
                    agents: Vec::new(),
                    lunes: Vec::new(),
                })
            },
            &PruneConfig::default(),
        )
        .unwrap();
        assert_eq!(report_recent.stripped_entries, 0);
        assert_eq!(report_recent.skipped_worktrees, 1);

        let report_idle = strip_idle_caches(
            &repo_dir,
            idle_for,
            future_now,
            || {
                Ok(Occupied {
                    views: Vec::new(),
                    agents: Vec::new(),
                    lunes: Vec::new(),
                })
            },
            &PruneConfig::default(),
        )
        .unwrap();
        assert_eq!(report_idle.stripped_entries, 1);
        assert_eq!(report_idle.skipped_worktrees, 0);
        assert!(!wt_readonly.join("node_modules").exists());
    }

    fn unoccupied() -> Occupied {
        Occupied {
            views: Vec::new(),
            agents: Vec::new(),
            lunes: Vec::new(),
        }
    }

    fn repository_ignoring(scratch: &Path, ignored: &str) -> PathBuf {
        let repository = scratch.join("repo");
        ran(
            scratch,
            &["init", "-q", "-b", "main", repository.to_str().unwrap()],
        );
        fs::write(repository.join(".gitignore"), ignored).unwrap();
        fs::create_dir_all(repository.join("src")).unwrap();
        fs::write(repository.join("src/lib.rs"), "v1\n").unwrap();
        ran(&repository, &["add", ".gitignore", "src/lib.rs"]);
        ran(&repository, &["commit", "-q", "-m", "init"]);
        repository
    }

    fn worktree_added(repository: &Path, name: &str) -> PathBuf {
        let wt = repository.with_file_name(name);
        ran(
            repository,
            &["worktree", "add", "-q", "-b", name, wt.to_str().unwrap()],
        );
        wt
    }

    fn node_modules_added(wt: &Path) {
        fs::create_dir_all(wt.join("node_modules/pkg")).unwrap();
        fs::write(wt.join("node_modules/pkg/index.js"), "1\n").unwrap();
    }

    fn tagged_cache_added(cache: &Path) {
        fs::create_dir_all(cache).unwrap();
        fs::write(
            cache.join(CACHEDIR_TAG),
            format!("{}\n", std::str::from_utf8(CACHEDIR_SIGNATURE).unwrap()),
        )
        .unwrap();
        fs::write(cache.join("artifact"), vec![b'x'; 128]).unwrap();
    }

    fn stripped_after_idling(
        repository: &Path,
        occupied: impl Fn(usize, SystemTime) -> Occupied,
    ) -> (CacheStripReport, usize) {
        let now = SystemTime::now() + Duration::from_hours(8 * 24);
        let occupied_calls = AtomicUsize::new(0);
        let report = strip_idle_caches(
            &Dir::parse(repository.to_str().unwrap()).unwrap(),
            Duration::from_hours(7 * 24),
            now,
            || {
                Ok(occupied(
                    occupied_calls.fetch_add(1, Ordering::Relaxed),
                    now,
                ))
            },
            &PruneConfig::default(),
        )
        .unwrap();
        (report, occupied_calls.into_inner())
    }

    #[test]
    fn strip_idle_caches_rechecks_occupancy_once_for_a_worktree_with_many_caches() {
        let scratch = tempfile::tempdir().unwrap();
        let scratch = scratch.path().canonicalize().unwrap();
        let repository =
            repository_ignoring(&scratch, "node_modules/\ntarget/\ndist/\nresult\n.env\n");
        let wt = worktree_added(&repository, "many-caches");
        node_modules_added(&wt);
        tagged_cache_added(&wt.join("target"));
        tagged_cache_added(&wt.join("dist"));
        std::os::unix::fs::symlink("/tmp/nix-store-result-demo", wt.join("result")).unwrap();
        fs::write(wt.join(".env"), "SECRET=1\n").unwrap();

        let (report, occupied_calls) = stripped_after_idling(&repository, |_, _| unoccupied());

        assert_eq!(report.stripped_entries, 4);
        assert_eq!(report.skipped_worktrees, 0);
        assert_eq!(occupied_calls, 2);
        assert!(!wt.join("node_modules").exists());
        assert!(!wt.join("target").exists());
        assert!(!wt.join("dist").exists());
        assert!(fs::symlink_metadata(wt.join("result")).is_err());
        assert!(wt.join(".env").exists());
    }

    #[test]
    fn strip_idle_caches_does_not_recheck_occupancy_without_disposable_caches() {
        let scratch = tempfile::tempdir().unwrap();
        let scratch = scratch.path().canonicalize().unwrap();
        let repository = repository_ignoring(&scratch, ".env\nnotes.local\n");
        let wt = worktree_added(&repository, "env-only");
        fs::write(wt.join(".env"), "SECRET=1\n").unwrap();
        fs::write(wt.join("notes.local"), "keep me\n").unwrap();

        let (report, occupied_calls) = stripped_after_idling(&repository, |_, _| unoccupied());

        assert_eq!(report.stripped_entries, 0);
        assert_eq!(report.skipped_worktrees, 0);
        assert_eq!(occupied_calls, 1);
        assert!(wt.join(".env").exists());
        assert!(wt.join("notes.local").exists());
    }

    #[test]
    fn strip_idle_caches_keeps_caches_of_a_worktree_occupied_since_the_first_check() {
        let scratch = tempfile::tempdir().unwrap();
        let scratch = scratch.path().canonicalize().unwrap();
        let repository = repository_ignoring(&scratch, "node_modules/\ntarget/\n");
        let wt = worktree_added(&repository, "becomes-occupied");
        node_modules_added(&wt);
        tagged_cache_added(&wt.join("target"));

        let (report, occupied_calls) = stripped_after_idling(&repository, |call, _| Occupied {
            views: if call == 0 {
                Vec::new()
            } else {
                vec![wt.clone()]
            },
            ..unoccupied()
        });

        assert_eq!(report.stripped_entries, 0);
        assert_eq!(report.skipped_worktrees, 1);
        assert_eq!(occupied_calls, 2);
        assert!(wt.join("node_modules").exists());
        assert!(wt.join("target").exists());
    }

    #[test]
    fn strip_idle_caches_keeps_caches_of_a_worktree_edited_while_another_is_stripped() {
        let scratch = tempfile::tempdir().unwrap();
        let scratch = scratch.path().canonicalize().unwrap();
        let repository = repository_ignoring(&scratch, "node_modules/\n");
        let first = worktree_added(&repository, "first");
        let second = worktree_added(&repository, "second");
        node_modules_added(&first);
        node_modules_added(&second);

        let (report, occupied_calls) = stripped_after_idling(&repository, |call, now| {
            if call == 1 {
                let edited = second.join("src/lib.rs");
                fs::write(&edited, "edited\n").unwrap();
                let edited = fs::File::options().write(true).open(&edited).unwrap();
                edited.set_modified(now).unwrap();
            }
            unoccupied()
        });

        assert_eq!(report.stripped_entries, 1);
        assert_eq!(report.skipped_worktrees, 1);
        assert_eq!(occupied_calls, 2);
        assert!(!first.join("node_modules").exists());
        assert!(second.join("node_modules").exists());
    }

    #[test]
    fn strip_idle_caches_strips_more_worktrees_than_it_probes_at_once() {
        let scratch = tempfile::tempdir().unwrap();
        let scratch = scratch.path().canonicalize().unwrap();
        let repository = repository_ignoring(&scratch, "node_modules/\ntarget/\n");
        let worktree_count = ASKS_AT_ONCE + 4;
        let worktrees: Vec<PathBuf> = (0..worktree_count)
            .map(|index| {
                let wt = worktree_added(&repository, &format!("idle-{index:02}"));
                node_modules_added(&wt);
                tagged_cache_added(&wt.join("target"));
                wt
            })
            .collect();

        let (report, occupied_calls) = stripped_after_idling(&repository, |_, _| unoccupied());

        assert_eq!(report.stripped_entries, worktree_count * 2);
        assert_eq!(report.skipped_worktrees, 0);
        assert_eq!(occupied_calls, worktree_count + 1);
        for wt in worktrees {
            assert!(!wt.join("node_modules").exists());
            assert!(!wt.join("target").exists());
        }
    }

    #[test]
    fn parse_ignored_components_rejects_git_metadata_and_traversal() {
        assert_eq!(parse_ignored_components(b".git"), None);
        assert_eq!(parse_ignored_components(b".git/objects"), None);
        assert_eq!(parse_ignored_components(b"../escape"), None);
        assert_eq!(parse_ignored_components(b"a/../b"), None);
        assert_eq!(parse_ignored_components(b"./node_modules"), None);
        assert_eq!(parse_ignored_components(b"/"), None);
        assert_eq!(
            parse_ignored_components(b"web/node_modules/"),
            Some(vec![&b"web"[..], &b"node_modules"[..]])
        );
    }

    #[test]
    fn deleted_batches_occupied_snapshots_for_remote_worktrees_and_keeps_order() {
        let scratch = tempfile::tempdir().unwrap();
        let scratch = scratch.path().canonicalize().unwrap();
        let (up, repository) = (scratch.join("up"), scratch.join("r"));
        ran(
            &scratch,
            &["init", "-q", "--bare", "-b", "main", up.to_str().unwrap()],
        );
        ran(
            &scratch,
            &["init", "-q", "-b", "main", repository.to_str().unwrap()],
        );
        ran(&repository, &["commit", "-q", "--allow-empty", "-m", "one"]);
        ran(
            &repository,
            &["remote", "add", "origin", up.to_str().unwrap()],
        );
        let head = oid(String::from_utf8(
            git::scratch(&repository, &["rev-parse", "HEAD"]).unwrap(),
        )
        .unwrap()
        .trim_end());

        let names = ["zeta", "alpha", "mu", "beta"];
        let mut items = Vec::new();
        let mut folders = Vec::new();
        for name in names {
            let folder = scratch.join(format!("wt-{name}"));
            let at = folder.to_str().unwrap();
            ran(&repository, &["worktree", "add", "-q", "-b", name, at]);
            ran(&repository, &["push", "-q", "origin", name]);
            items.push(Goes {
                branch: branch(name),
                head: head.clone(),
                ..goes(at, Pushed::Goes(on_origin(name)), None)
            });
            folders.push(folder);
        }

        let common = common_in(&repository);
        let plan = plan_of(items);
        let agreed = plan.deletes();
        let planned = Planned::deletes(plan, common.clone(), protected_main(), false);
        let Agreement::Agreed(agreed) = AgreedPlan::agree(planned, &agreed) else {
            panic!("exact agreed plan did not agree");
        };

        let calls = AtomicUsize::new(0);
        let outcomes = deleted(
            agreed,
            || {
                calls.fetch_add(1, Ordering::Relaxed);
                Ok(Occupied {
                    views: Vec::new(),
                    agents: Vec::new(),
                    lunes: Vec::new(),
                })
            },
            &PruneConfig::default(),
        );

        assert_eq!(calls.load(Ordering::Relaxed), 2);
        let expected: Vec<Outcome> = folders
            .iter()
            .map(|folder| Outcome {
                folder: folder.to_str().unwrap().to_owned(),
                came: Came::Gone,
            })
            .collect();
        assert_eq!(outcomes, expected);
        for folder in &folders {
            assert!(!folder.exists());
        }
        let heads = remote_heads(&common, &remote("origin")).unwrap();
        for name in names {
            assert!(!heads.contains_key(name));
        }
    }

    #[test]
    fn deleted_calls_occupied_once_for_non_remote_worktrees() {
        let scratch = tempfile::tempdir().unwrap();
        let scratch = scratch.path().canonicalize().unwrap();
        let repository = scratch.join("r");
        ran(
            &scratch,
            &["init", "-q", "-b", "main", repository.to_str().unwrap()],
        );
        ran(&repository, &["commit", "-q", "--allow-empty", "-m", "one"]);
        let head = oid(String::from_utf8(
            git::scratch(&repository, &["rev-parse", "HEAD"]).unwrap(),
        )
        .unwrap()
        .trim_end());

        let names = ["one", "two", "three", "four"];
        let mut items = Vec::new();
        let mut folders = Vec::new();
        for name in names {
            let folder = scratch.join(format!("local-{name}"));
            let at = folder.to_str().unwrap();
            ran(&repository, &["worktree", "add", "-q", "-b", name, at]);
            items.push(Goes {
                branch: branch(name),
                head: head.clone(),
                ..goes(at, Pushed::Nowhere, None)
            });
            folders.push(folder);
        }

        let common = common_in(&repository);
        let plan = plan_of(items);
        let agreed = plan.deletes();
        let planned = Planned::deletes(plan, common, protected_main(), false);
        let Agreement::Agreed(agreed) = AgreedPlan::agree(planned, &agreed) else {
            panic!("exact agreed plan did not agree");
        };

        let calls = AtomicUsize::new(0);
        let outcomes = deleted(
            agreed,
            || {
                calls.fetch_add(1, Ordering::Relaxed);
                Ok(Occupied {
                    views: Vec::new(),
                    agents: Vec::new(),
                    lunes: Vec::new(),
                })
            },
            &PruneConfig::default(),
        );

        assert_eq!(calls.load(Ordering::Relaxed), 1);
        let expected: Vec<Outcome> = folders
            .iter()
            .map(|folder| Outcome {
                folder: folder.to_str().unwrap().to_owned(),
                came: Came::Gone,
            })
            .collect();
        assert_eq!(outcomes, expected);
        for folder in &folders {
            assert!(!folder.exists());
        }
    }

    #[test]
    fn deleted_runs_remote_branch_deletes_in_parallel_via_at_once() {
        use std::os::unix::fs::PermissionsExt as _;
        use std::time::Instant;

        let scratch = tempfile::tempdir().unwrap();
        let scratch = scratch.path().canonicalize().unwrap();
        let (up, repository) = (scratch.join("up"), scratch.join("r"));
        ran(
            &scratch,
            &["init", "-q", "--bare", "-b", "main", up.to_str().unwrap()],
        );
        ran(
            &scratch,
            &["init", "-q", "-b", "main", repository.to_str().unwrap()],
        );
        ran(&repository, &["commit", "-q", "--allow-empty", "-m", "one"]);
        ran(
            &repository,
            &["remote", "add", "origin", up.to_str().unwrap()],
        );
        let head = oid(String::from_utf8(
            git::scratch(&repository, &["rev-parse", "HEAD"]).unwrap(),
        )
        .unwrap()
        .trim_end());

        let names = ["par-0", "par-1", "par-2", "par-3", "par-4", "par-5"];
        let mut items = Vec::new();
        let mut folders = Vec::new();
        for name in names {
            let folder = scratch.join(format!("wt-{name}"));
            let at = folder.to_str().unwrap();
            ran(&repository, &["worktree", "add", "-q", "-b", name, at]);
            ran(&repository, &["push", "-q", "origin", name]);
            items.push(Goes {
                branch: branch(name),
                head: head.clone(),
                ..goes(at, Pushed::Goes(on_origin(name)), None)
            });
            folders.push(folder);
        }

        let hooks = scratch.join("hooks");
        let active = scratch.join("active");
        let seen = scratch.join("seen");
        fs::create_dir(&hooks).unwrap();
        fs::create_dir(&active).unwrap();
        fs::create_dir(&seen).unwrap();
        let hook = hooks.join("pre-push");
        let script = format!(
            "#!/bin/sh\ntouch \"{}/$$\"\nsleep 0.25\nls \"{}\" | wc -l > \"{}/$$\"\nrm -f \"{}/$$\"\n",
            active.display(),
            active.display(),
            seen.display(),
            active.display(),
        );
        fs::write(&hook, script).unwrap();
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
        ran(
            &repository,
            &["config", "core.hooksPath", hooks.to_str().unwrap()],
        );

        let common = common_in(&repository);
        let plan = plan_of(items);
        let agreed = plan.deletes();
        let planned = Planned::deletes(plan, common.clone(), protected_main(), false);
        let Agreement::Agreed(agreed) = AgreedPlan::agree(planned, &agreed) else {
            panic!("exact agreed plan did not agree");
        };

        let calls = AtomicUsize::new(0);
        let started = Instant::now();
        let outcomes = deleted(
            agreed,
            || {
                calls.fetch_add(1, Ordering::Relaxed);
                Ok(Occupied {
                    views: Vec::new(),
                    agents: Vec::new(),
                    lunes: Vec::new(),
                })
            },
            &PruneConfig::default(),
        );
        let elapsed = started.elapsed();

        assert_eq!(calls.load(Ordering::Relaxed), 2);
        let expected: Vec<Outcome> = folders
            .iter()
            .map(|folder| Outcome {
                folder: folder.to_str().unwrap().to_owned(),
                came: Came::Gone,
            })
            .collect();
        assert_eq!(outcomes, expected);
        let max_concurrent = fs::read_dir(&seen)
            .unwrap()
            .map(|entry| {
                fs::read_to_string(entry.unwrap().path())
                    .unwrap()
                    .trim()
                    .parse::<usize>()
                    .unwrap()
            })
            .max()
            .unwrap_or(0);
        assert!(
            max_concurrent >= 2,
            "expected concurrent remote deletes, saw max concurrency {max_concurrent}"
        );
        assert!(
            elapsed < Duration::from_millis(1250),
            "expected 6 parallel 250ms pushes to finish under 1250ms, took {elapsed:?}"
        );
        let heads = remote_heads(&common, &remote("origin")).unwrap();
        for name in names {
            assert!(!heads.contains_key(name));
        }
    }

    #[test]
    fn deleted_surfaces_occupied_errors_for_phase_1_and_phase_3() {
        let scratch = tempfile::tempdir().unwrap();
        let scratch = scratch.path().canonicalize().unwrap();
        let (up, repository) = (scratch.join("up"), scratch.join("r"));
        ran(
            &scratch,
            &["init", "-q", "--bare", "-b", "main", up.to_str().unwrap()],
        );
        ran(
            &scratch,
            &["init", "-q", "-b", "main", repository.to_str().unwrap()],
        );
        ran(&repository, &["commit", "-q", "--allow-empty", "-m", "one"]);
        ran(
            &repository,
            &["remote", "add", "origin", up.to_str().unwrap()],
        );
        let head = oid(String::from_utf8(
            git::scratch(&repository, &["rev-parse", "HEAD"]).unwrap(),
        )
        .unwrap()
        .trim_end());

        let first = scratch.join("wt-first");
        let second = scratch.join("wt-second");
        for (name, folder) in [("first", &first), ("second", &second)] {
            let at = folder.to_str().unwrap();
            ran(&repository, &["worktree", "add", "-q", "-b", name, at]);
            ran(&repository, &["push", "-q", "origin", name]);
        }

        let common = common_in(&repository);
        let make_agreed = || {
            let items = vec![
                Goes {
                    branch: branch("first"),
                    head: head.clone(),
                    ..goes(
                        first.to_str().unwrap(),
                        Pushed::Goes(on_origin("first")),
                        None,
                    )
                },
                Goes {
                    branch: branch("second"),
                    head: head.clone(),
                    ..goes(
                        second.to_str().unwrap(),
                        Pushed::Goes(on_origin("second")),
                        None,
                    )
                },
            ];
            let plan = plan_of(items);
            let agreed = plan.deletes();
            let planned = Planned::deletes(plan, common.clone(), protected_main(), false);
            let Agreement::Agreed(agreed) = AgreedPlan::agree(planned, &agreed) else {
                panic!("exact agreed plan did not agree");
            };
            agreed
        };

        let phase1_calls = AtomicUsize::new(0);
        let phase1_outcomes = deleted(
            make_agreed(),
            || {
                phase1_calls.fetch_add(1, Ordering::Relaxed);
                Err("daemon down".to_owned())
            },
            &PruneConfig::default(),
        );
        assert_eq!(phase1_calls.load(Ordering::Relaxed), 1);
        assert_eq!(
            phase1_outcomes,
            vec![
                Outcome {
                    folder: first.to_str().unwrap().to_owned(),
                    came: Came::Stays("lune cannot tell its views: daemon down".to_owned()),
                },
                Outcome {
                    folder: second.to_str().unwrap().to_owned(),
                    came: Came::Stays("lune cannot tell its views: daemon down".to_owned()),
                },
            ]
        );
        assert!(first.join(".git").is_file());
        assert!(second.join(".git").is_file());
        let heads = remote_heads(&common, &remote("origin")).unwrap();
        assert!(heads.contains_key("first"));
        assert!(heads.contains_key("second"));

        let phase3_calls = AtomicUsize::new(0);
        let phase3_outcomes = deleted(
            make_agreed(),
            || {
                if phase3_calls.fetch_add(1, Ordering::Relaxed) == 0 {
                    Ok(Occupied {
                        views: Vec::new(),
                        agents: Vec::new(),
                        lunes: Vec::new(),
                    })
                } else {
                    Err("daemon lost".to_owned())
                }
            },
            &PruneConfig::default(),
        );
        assert_eq!(phase3_calls.load(Ordering::Relaxed), 2);
        assert_eq!(
            phase3_outcomes,
            vec![
                Outcome {
                    folder: first.to_str().unwrap().to_owned(),
                    came: Came::Stays(
                        "lune cannot tell its views: daemon lost; its branch on origin has gone"
                            .to_owned(),
                    ),
                },
                Outcome {
                    folder: second.to_str().unwrap().to_owned(),
                    came: Came::Stays(
                        "lune cannot tell its views: daemon lost; its branch on origin has gone"
                            .to_owned(),
                    ),
                },
            ]
        );
        assert!(first.join(".git").is_file());
        assert!(second.join(".git").is_file());
        let heads = remote_heads(&common, &remote("origin")).unwrap();
        assert!(!heads.contains_key("first"));
        assert!(!heads.contains_key("second"));
    }
}

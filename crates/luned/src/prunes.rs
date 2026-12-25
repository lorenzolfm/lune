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
use std::time::Duration;

use lune_domain::flows::{GitOid, LandingCheckout};
use lune_domain::projects::{Dir, PATH_BYTES_MAX, VIEWS_MAX, WorktreeId};
use lune_protocol::github::PullNumber;
#[cfg(test)]
use lune_protocol::github::State;
use lune_protocol::said;
use lune_protocol::status::RefusalScope;
use rustix::fs::{AtFlags, FileType, Mode, OFlags};
use tonic::Code;

use crate::api::{self, On, PruneRequest, PruneResponse, PrunesRequest, PrunesResponse};
use crate::core;
use crate::git::{self, Git, OsDir};
use crate::github::{
    self, Asker, Based, GitHubClient, GitHubError, PruneBatchOutcome, PruneBranchMatch, Pulled,
    RepositoryName, ViewedRepository,
};
use crate::panics::{self, Panicked};
use crate::process::{self, Unread};
use crate::program::{self, Ran};
use crate::{seats, terminate};

const MOVED: &str = " but expected ";

const UNSET: &[u8] = b"fatal: no such section: ";

pub const PLANNING: Duration = Duration::from_mins(5);

pub const DELETING: Duration = Duration::from_mins(30);

pub const UNTOLD: &str = "cannot tell where the views are";

const ASKS_AT_ONCE: usize = crate::github::client::CONCURRENT_MAX;

const _: () = assert!(ASKS_AT_ONCE > 0);
const _: () = assert!(ASKS_AT_ONCE <= crate::github::client::CONCURRENT_MAX);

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
const KEPT_FILES_LOGGED_MAX: usize = 8;

const _: () = assert!(CACHEDIR_PROBE_BYTES == CACHEDIR_SIGNATURE.len() + 2);
const _: () = assert!(CACHEDIR_READ_ATTEMPTS_MAX >= CACHEDIR_PROBE_BYTES);
const _: () = assert!(IGNORED_PATH_COMPONENTS_MAX > 0);
const _: () = assert!(KEPT_FILES_LOGGED_MAX > 0);

const DISPOSABLE_DIRS: &[&str] = &[
    ".direnv",
    ".gradle",
    ".next",
    ".nuxt",
    ".parcel-cache",
    ".svelte-kit",
    ".turbo",
    ".venv",
    ".vite",
    ".zig-cache",
    "__pycache__",
    "node_modules",
];

#[expect(clippy::assert_is_empty, reason = "assert_ne! is not const")]
const _: () = {
    let mut index = 0;
    while index < DISPOSABLE_DIRS.len() {
        let name = DISPOSABLE_DIRS[index].as_bytes();
        assert!(!name.is_empty());
        assert!(!(name.len() == 1 && name[0] == b'.'));
        assert!(!(name.len() == 2 && name[0] == b'.' && name[1] == b'.'));
        let mut byte = 0;
        while byte < name.len() {
            assert!(name[byte] != b'/');
            assert!(name[byte] != 0);
            byte += 1;
        }
        index += 1;
    }
};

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
pub(crate) struct Planned(PlannedInner);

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
    #[must_use]
    pub fn plan(&self) -> &Plan {
        match &self.0 {
            PlannedInner::Nothing(plan) | PlannedInner::Deletes { plan, .. } => plan,
        }
    }

    fn into_plan(self) -> Plan {
        match self.0 {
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

fn parse_listed(said: &[u8]) -> Result<Vec<Listed>, String> {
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
                Err(_) => WorktreePath::Unkeepable(
                    OsDir::parse(rest)
                        .map_err(|why| format!("git worktree list named an invalid path: {why}"))?,
                ),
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
                let parsed = GitOid::parse(rest)
                    .map_err(|why| format!("git worktree list said {} has head {why}", one.path))?;
                if let RawKind::Tree { head, .. } = &mut one.kind {
                    *head = Some(parsed);
                }
            }
            "branch" => {
                if let Some(short) = rest.strip_prefix("refs/heads/") {
                    let parsed = ShortBranch::parse(short).map_err(|why| {
                        format!("git worktree list said {} is on {why}", one.path)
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
                        format!("git worktree list gave no HEAD for {}", one.path)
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

fn says(ran: io::Result<Ran>, asked: &str) -> Result<Vec<u8>, String> {
    let ran = ran.map_err(|error| format!("git {asked} could not be run: {error}"))?;
    ran.answer().map_err(|why| format!("git {asked}: {why}"))
}

fn worktrees(common: &OsDir) -> Result<Vec<Listed>, String> {
    let mut git = Git::of(common, "worktree");
    git.args(["list", "--porcelain", "-z"]);
    says(git.run(GIT_SAYS), "worktree list").and_then(|said| parse_listed(&said))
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

fn dir_has_cachedir_tag(parent: &OwnedFd, leaf: &OsStr) -> bool {
    assert!(!leaf.is_empty());
    assert!(!leaf.as_bytes().contains(&b'/'));
    let Ok(dir_fd) = rustix::fs::openat(
        parent,
        leaf,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    ) else {
        return false;
    };
    let Ok(tag_fd) = rustix::fs::openat(
        &dir_fd,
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

fn is_disposable_ignored(root: &OwnedFd, raw_path: &[u8]) -> bool {
    assert_ne!(raw_path, b"");
    assert!(!raw_path.contains(&0));
    let trimmed = raw_path.strip_suffix(b"/").unwrap_or(raw_path);
    if trimmed.is_empty() {
        return false;
    }
    let mut parts = trimmed.split(|&byte| byte == b'/');
    let Some(mut current) = parts.next() else {
        return false;
    };
    let mut held: Option<OwnedFd> = None;
    for (components, next) in (1usize..).zip(parts) {
        if components >= IGNORED_PATH_COMPONENTS_MAX {
            return false;
        }
        if current.is_empty() || current == b"." || current == b".." {
            return false;
        }
        let parent = held.as_ref().unwrap_or(root);
        let Ok(dir) = rustix::fs::openat(
            parent,
            OsStr::from_bytes(current),
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        ) else {
            return false;
        };
        held = Some(dir);
        current = next;
    }
    if current.is_empty() || current == b"." || current == b".." {
        return false;
    }
    let parent = held.as_ref().unwrap_or(root);
    let leaf = OsStr::from_bytes(current);
    let Ok(stat) = rustix::fs::statat(parent, leaf, AtFlags::SYMLINK_NOFOLLOW) else {
        return false;
    };
    match FileType::from_raw_mode(stat.st_mode) {
        FileType::Symlink => is_nix_result_link(leaf),
        FileType::Directory => {
            leaf.to_str()
                .is_some_and(|name| DISPOSABLE_DIRS.contains(&name))
                || dir_has_cachedir_tag(parent, leaf)
        }
        _ => false,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StatusEntry<'a> {
    Changed(&'a [u8]),
    Ignored(&'a [u8]),
}

fn parse_status_z(said: &[u8]) -> Result<Vec<StatusEntry<'_>>, String> {
    if said.is_empty() {
        return Ok(Vec::new());
    }
    let Some(body) = said.strip_suffix(b"\0") else {
        return Err("git status gave an unreadable status entry".to_owned());
    };
    let mut parsed = Vec::new();
    let mut entries = body.split(|&byte| byte == 0);
    while let Some(entry) = entries.next() {
        let [x, y, b' ', path @ ..] = entry else {
            return Err("git status gave an unreadable status entry".to_owned());
        };
        if path.is_empty() {
            return Err("git status gave an unreadable status entry".to_owned());
        }
        if matches!(*x, b'R' | b'C') || matches!(*y, b'R' | b'C') {
            let Some(origin) = entries.next() else {
                return Err("git status gave an unreadable status entry".to_owned());
            };
            if origin.is_empty() {
                return Err("git status gave an unreadable status entry".to_owned());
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

fn parse_ls_files_z(tracked: &[u8]) -> Result<Vec<(u8, &[u8])>, String> {
    if tracked.is_empty() {
        return Ok(Vec::new());
    }
    let Some(body) = tracked.strip_suffix(b"\0") else {
        return Err("git ls-files gave an unreadable index entry".to_owned());
    };
    let mut parsed = Vec::new();
    for entry in body.split(|&byte| byte == 0) {
        let [flag, b' ', name @ ..] = entry else {
            return Err("git ls-files gave an unreadable index entry".to_owned());
        };
        if name.is_empty() {
            return Err("git ls-files gave an unreadable index entry".to_owned());
        }
        parsed.push((*flag, name));
    }
    assert_ne!(parsed.len(), 0);
    Ok(parsed)
}

#[derive(Clone, Copy)]
enum CleanCheck {
    WorkingTree,
    PreserveIgnored,
}

fn unclean_reason(folder: &Dir, check: CleanCheck) -> Result<Option<String>, String> {
    let mut git = Git::at(folder, "status");
    git.args(["--porcelain", "-z", "--untracked-files=normal"]);
    match check {
        CleanCheck::WorkingTree => {}
        CleanCheck::PreserveIgnored => {
            git.arg("--ignored=matching");
        }
    }
    let said = says(git.run(GIT_SAYS), "status")?;
    match check {
        CleanCheck::WorkingTree => {
            return Ok((!said.is_empty()).then(|| CHANGED.to_owned()));
        }
        CleanCheck::PreserveIgnored => {}
    }
    let mut changed = KeptFiles::default();
    let mut ignored = KeptFiles::default();
    let mut root: Option<OwnedFd> = None;
    for entry in parse_status_z(&said)? {
        match entry {
            StatusEntry::Ignored(path) => {
                let root = if let Some(fd) = &root {
                    fd
                } else {
                    let fd = rustix::fs::open(
                        folder.as_path(),
                        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                        Mode::empty(),
                    )
                    .map_err(|error| format!("worktree {folder} could not be opened: {error}"))?;
                    root.insert(fd)
                };
                if !is_disposable_ignored(root, path) {
                    ignored.push(path);
                }
            }
            StatusEntry::Changed(path) => changed.push(path),
        }
    }
    let mut git = Git::at(folder, "ls-files");
    git.args(["-v", "-z"]);
    let tracked = says(git.run(GIT_SAYS), "ls-files")?;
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
                Err(error) => return Err(error.to_string()),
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

#[derive(Clone, Copy)]
enum Removal<'a> {
    Prune(&'a Occupied),
    AfterMerge(&'a Occupied),
}

fn stays(
    listed: &Listed,
    folder: &Dir,
    all: &[Listed],
    common: &OsDir,
    head: &GitOid,
    removal: Removal<'_>,
) -> Result<Option<String>, String> {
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
        Err(PathRefusal::Io(why)) => return Err(why),
    };
    let clean_check = match removal {
        Removal::Prune(_) => CleanCheck::WorkingTree,
        Removal::AfterMerge(_) => CleanCheck::PreserveIgnored,
    };
    if let Some(why) = unclean_reason(folder, clean_check)? {
        return Ok(Some(why));
    }
    let (Removal::Prune(occupied) | Removal::AfterMerge(occupied)) = removal;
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

fn push_target(common: &OsDir, branch: &ShortBranch) -> Result<Option<RemoteBranch>, String> {
    let mut git = Git::of(common, "for-each-ref");
    git.arg("--format=%(push:remotename)%00%(push)");
    let said = says(
        git.named([format!("refs/heads/{branch}")]).run(GIT_SAYS),
        "for-each-ref",
    )?;
    let said = String::from_utf8_lossy(&said);
    let Some((remote, tracking)) = said.trim_end().split_once('\0') else {
        return Ok(None);
    };
    let Some(there) = tracking.strip_prefix(&format!("refs/remotes/{remote}/")) else {
        return Ok(None);
    };
    let remote = RemoteName::parse(remote)
        .map_err(|why| format!("git for-each-ref named an invalid push remote: {why}"))?;
    let branch = ShortBranch::parse(there)
        .map_err(|why| format!("git for-each-ref named an invalid push branch: {why}"))?;
    Ok(Some(RemoteBranch { remote, branch }))
}

fn default_heard(common: &OsDir, remote: &RemoteName) -> Result<Option<ShortBranch>, String> {
    let pointed = git::pointed(
        |command| Git::of(common, command),
        git::Symbolic::RemoteHead(remote.as_str()),
        GIT_SAYS,
    )?;
    pointed
        .map(|name| {
            ShortBranch::parse(&name)
                .map_err(|why| format!("{remote}/HEAD points to an invalid branch: {why}"))
        })
        .transpose()
}

fn remote_default(common: &OsDir, remote: &RemoteName) -> Result<Option<ShortBranch>, String> {
    if let Some(default) = default_heard(common, remote)? {
        return Ok(Some(default));
    }
    let mut git = Git::of(common, "ls-remote");
    git.arg("--symref");
    let said = says(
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
            ShortBranch::parse(name)
                .map_err(|why| format!("ls-remote {remote} HEAD named an invalid branch: {why}"))
        })
        .transpose()
}

fn remote_heads(common: &OsDir, remote: &RemoteName) -> Result<HashMap<String, GitOid>, String> {
    let mut git = Git::of(common, "ls-remote");
    git.arg("--heads");
    let said = says(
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
        let head = GitOid::parse(head)
            .map_err(|why| format!("ls-remote {remote} said {name} is at {why}"))?;
        heads.insert(name.to_owned(), head);
    }
    Ok(heads)
}

fn push_urls(common: &OsDir, remote: &RemoteName) -> Result<Vec<String>, String> {
    let mut git = Git::of(common, "config");
    git.args(["--get-regexp", r"^remote\..*\.(pushurl|url)$"]);
    let said = says(git.run(GIT_SAYS), "config")?;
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
        return Err(format!("{remote} has no url"));
    }
    Ok(urls)
}

struct Remotes<'a> {
    common: &'a OsDir,
    heads: HashMap<RemoteName, Result<HashMap<String, GitOid>, String>>,
    urls: HashMap<RemoteName, Result<Vec<String>, String>>,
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

trait PruneSource: Sync {
    fn client(&self) -> &GitHubClient;

    fn viewed_repository(
        &self,
        asker: &Asker,
        dir: &Dir,
        common: &OsDir,
    ) -> Result<Option<ViewedRepository>, GitHubError>;

    fn pull_of(
        &self,
        asker: &mut Asker,
        dir: &Dir,
        common: &OsDir,
        branch: &said::Said,
    ) -> Result<Option<Pulled>, String>;

    fn open_on_parent(
        &self,
        asker: &mut Asker,
        dir: &Dir,
        common: &OsDir,
        branch: &said::Said,
    ) -> Result<Option<PullNumber>, String>;

    fn based_on(
        &self,
        dir: &Dir,
        repository: &RepositoryName,
        branch: &str,
    ) -> Result<Based, String>;

    fn default_branch(&self, dir: &Dir) -> Result<String, String>;
}

struct LivePruneSource;

impl PruneSource for LivePruneSource {
    fn client(&self) -> &GitHubClient {
        github::client()
    }

    fn viewed_repository(
        &self,
        asker: &Asker,
        dir: &Dir,
        common: &OsDir,
    ) -> Result<Option<ViewedRepository>, GitHubError> {
        asker.viewed_repository(dir, common)
    }

    fn pull_of(
        &self,
        asker: &mut Asker,
        dir: &Dir,
        common: &OsDir,
        branch: &said::Said,
    ) -> Result<Option<Pulled>, String> {
        asker.pull_of(dir, common, branch)
    }

    fn open_on_parent(
        &self,
        asker: &mut Asker,
        dir: &Dir,
        common: &OsDir,
        branch: &said::Said,
    ) -> Result<Option<PullNumber>, String> {
        asker.open_on_parent(dir, common, branch)
    }

    fn based_on(
        &self,
        dir: &Dir,
        repository: &RepositoryName,
        branch: &str,
    ) -> Result<Based, String> {
        github::based_on(dir, repository, branch)
    }

    fn default_branch(&self, dir: &Dir) -> Result<String, String> {
        github::default_branch(dir)
    }
}

pub(crate) fn plan(
    dir: &Dir,
    occupied: impl FnOnce() -> Result<Occupied, String>,
) -> Result<Planned, String> {
    plan_with(dir, occupied, &LivePruneSource)
}

fn plan_with(
    dir: &Dir,
    occupied: impl FnOnce() -> Result<Occupied, String>,
    source: &impl PruneSource,
) -> Result<Planned, String> {
    let occupied = occupied().map_err(|why| untold(&why))?;
    let common = git::common_dir(dir)?;
    let repository = git::holder(common.as_str())
        .ok_or_else(|| format!("no directory holds the repository {common}"))?;
    let listed = worktrees(&common)?;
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
    let Some(first) = askable.first() else {
        return Ok(Planned(PlannedInner::Nothing(plan)));
    };
    let asker = Asker::default();
    let viewed = match source.viewed_repository(&asker, first.folder, &common) {
        Ok(viewed) => viewed,
        Err(GitHubError::RateLimited(hit)) => {
            let why = hit.to_string();
            for on in askable {
                plan.unasked.push(Unasked {
                    folder: on.listed.path.as_str().to_owned(),
                    why: why.clone(),
                });
            }
            return Ok(Planned(PlannedInner::Nothing(plan)));
        }
        Err(GitHubError::Failed(_)) => None,
    };
    let client = source.client();
    let snapshot = match &viewed {
        Some(viewed) => match client.batch_prune_pulls(
            viewed.own(),
            "prunes::batch",
            github::LIMIT,
            client.pr_cache_ttl(),
        ) {
            Ok(PruneBatchOutcome::Fetched(snapshot)) => Some(snapshot),
            Ok(PruneBatchOutcome::Unsupported) | Err(GitHubError::Failed(_)) => None,
            Err(GitHubError::RateLimited(hit)) => {
                let why = hit.to_string();
                for on in askable {
                    plan.unasked.push(Unasked {
                        folder: on.listed.path.as_str().to_owned(),
                        why: why.clone(),
                    });
                }
                return Ok(Planned(PlannedInner::Nothing(plan)));
            }
        },
        None => None,
    };
    let is_fork = viewed.as_ref().is_none_or(ViewedRepository::is_fork);
    let mut merged: Vec<(OnBranch<'_>, Pulled)> = Vec::new();
    let mut fallback_pull: Vec<OnBranch<'_>> = Vec::new();
    for on in askable {
        if let Some(snapshot) = &snapshot {
            match snapshot.pull_for_branch(on.branch.as_str(), is_fork) {
                PruneBranchMatch::Merged(pulled) => merged.push((on, *pulled)),
                PruneBranchMatch::Open | PruneBranchMatch::None => {}
                PruneBranchMatch::Unresolved => fallback_pull.push(on),
            }
        } else {
            fallback_pull.push(on);
        }
    }
    if !fallback_pull.is_empty() {
        let answers = at_once(
            &fallback_pull,
            || asker.clone(),
            |asker, on: &OnBranch<'_>| {
                source.pull_of(asker, on.folder, &common, on.branch.as_said())
            },
        );
        let answers = answers
            .into_iter()
            .map(|answer| answer.and_then(|pulled| pulled));
        for (on, answer) in fallback_pull.into_iter().zip(answers) {
            match answer {
                Ok(Some(pulled)) if pulled.pull_request.is_merged() => {
                    merged.push((on, pulled));
                }
                Ok(_) => {}
                Err(why) => plan.unasked.push(Unasked {
                    folder: on.listed.path.as_str().to_owned(),
                    why,
                }),
            }
        }
    }
    let known_default = viewed.as_ref().and_then(ViewedRepository::default_branch);
    let Sorted::Going { going, protected } = sorted_out(
        &mut plan,
        merged,
        &listed,
        &occupied,
        &common,
        known_default,
        source,
    )?
    else {
        return Ok(Planned(PlannedInner::Nothing(plan)));
    };
    let mut resolved_others: Vec<Option<Result<Others, String>>> =
        (0..going.len()).map(|_| None).collect();
    let mut fallback_others: Vec<(usize, Option<Based>)> = Vec::new();
    for (index, (_, pulled, _)) in going.iter().enumerate() {
        let pre_based = match &pulled.head_repository {
            None => Some(Based::Neither),
            Some(repository) => snapshot
                .as_ref()
                .and_then(|snapshot| snapshot.based_on(repository, &pulled.head_name)),
        };
        if !is_fork && let Some(based) = pre_based {
            resolved_others[index] = Some(Ok(others_from_based(based)));
        } else {
            fallback_others.push((index, pre_based));
        }
    }
    if !fallback_others.is_empty() {
        let others = at_once(
            &fallback_others,
            || asker.clone(),
            |asker, &(index, pre_based)| {
                let (on, pulled, _) = &going[index];
                others_of(source, asker, &common, on, pulled, is_fork, pre_based)
            },
        );
        for ((index, _), answer) in fallback_others.into_iter().zip(others) {
            resolved_others[index] = Some(answer.and_then(|others| others));
        }
    }
    let mut remotes = Remotes {
        common: &common,
        heads: HashMap::new(),
        urls: HashMap::new(),
        logins: HashMap::new(),
    };
    let mut goes = Vec::new();
    for ((on, pulled, target), others) in going.into_iter().zip(resolved_others) {
        let others = others.expect("every going worktree resolves others");
        let (folder, number) = (on.folder.clone(), pulled.pull_request.number());
        let merged_into = match others {
            Ok(Others::Leave) => None,
            Ok(Others::MergedInto(merged)) => Some(merged),
            Ok(Others::Need(why)) => {
                plan.kept.push(Kept {
                    folder: folder.into(),
                    number,
                    why,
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
        return Ok(Planned(PlannedInner::Nothing(plan)));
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
    Ok(Planned(PlannedInner::Deletes {
        plan,
        common,
        protected,
    }))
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

fn others_from_based(based: Based) -> Others {
    match based {
        Based::Open(open) => Others::Need(format!("{open} is based on it")),
        Based::Merged(merged) => Others::MergedInto(merged),
        Based::Neither => Others::Leave,
    }
}

fn others_of(
    source: &impl PruneSource,
    asker: &mut Asker,
    common: &OsDir,
    on: &OnBranch<'_>,
    pulled: &Pulled,
    is_fork: bool,
    pre_based: Option<Based>,
) -> Result<Others, String> {
    let dir = on.folder;
    if is_fork && let Some(open) = source.open_on_parent(asker, dir, common, on.branch.as_said())? {
        return Ok(Others::Need(format!("{open} is open on its parent")));
    }
    if let Some(based) = pre_based {
        return Ok(others_from_based(based));
    }
    let Some(repository) = &pulled.head_repository else {
        return Ok(Others::Leave);
    };
    Ok(others_from_based(source.based_on(
        dir,
        repository,
        &pulled.head_name,
    )?))
}

fn sorted_out<'a>(
    plan: &mut Plan,
    merged: Vec<(OnBranch<'a>, Pulled)>,
    all: &[Listed],
    occupied: &Occupied,
    common: &OsDir,
    known_default: Option<&str>,
    source: &impl PruneSource,
) -> Result<Sorted<'a>, String> {
    let merged_count = merged.len();
    let mut protected: Option<ProtectedBranches> = None;
    let mut defaults: HashMap<RemoteName, Result<Option<ShortBranch>, String>> = HashMap::new();
    let mut going = Vec::new();
    for (on, pulled) in merged {
        let (folder, number) = (on.folder.as_str().to_owned(), pulled.pull_request.number());
        let why = match stays(
            on.listed,
            on.folder,
            all,
            common,
            &pulled.head,
            Removal::Prune(occupied),
        ) {
            Ok(why) => why,
            Err(why) => {
                plan.unasked.push(Unasked { folder, why });
                continue;
            }
        };
        if let Some(why) = why {
            plan.kept.push(Kept {
                folder,
                number,
                why,
            });
            continue;
        }
        let protected = if let Some(protected) = &mut protected {
            protected
        } else {
            let raw_default = match known_default {
                Some(default) => default.to_owned(),
                None => source.default_branch(on.folder)?,
            };
            let default = ShortBranch::parse(&raw_default)
                .map_err(|why| format!("repository default branch is invalid: {why}"))?;
            protected.insert(ProtectedBranches::new(default))
        };
        let target = push_target(common, on.branch)?;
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
                plan.unasked.push(Unasked { folder, why });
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
    let protected = protected.expect("non-empty going worktrees resolved the default branch");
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
    fn agree(planned: Planned, agreed: &BTreeSet<Deleting>) -> Agreement {
        if planned.plan().deletes() != *agreed {
            return Agreement::Changed(planned.into_plan());
        }
        match planned.0 {
            PlannedInner::Nothing(_) => Agreement::Agreed(AgreedPlan::Nothing),
            PlannedInner::Deletes {
                plan,
                common,
                protected,
            } => Agreement::Agreed(AgreedPlan::Delete {
                goes: plan.goes,
                common,
                protected,
            }),
        }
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

fn deleted(agreed: AgreedPlan, occupied: impl Fn() -> Result<Occupied, String>) -> Vec<Outcome> {
    let AgreedPlan::Delete {
        goes,
        common,
        protected,
    } = agreed
    else {
        return Vec::new();
    };
    let outcome = |goes: Goes| {
        let came = match removed(&common, &goes, &protected, &occupied) {
            Ok(()) => match branch_deleted(&common, &goes, &protected) {
                Ok(()) => Came::Gone,
                Err(why) => Came::WentBut(why),
            },
            Err(why) => Came::Stays(why),
        };
        Outcome {
            folder: goes.folder.into(),
            came,
        }
    };
    goes.into_iter().map(outcome).collect()
}

pub(crate) fn deleted_as_agreed(
    dir: &Dir,
    agreed: &BTreeSet<Deleting>,
    occupied: impl Fn() -> Result<Occupied, String>,
) -> Result<Pruned, String> {
    deleted_as_agreed_with(dir, agreed, occupied, &LivePruneSource)
}

fn deleted_as_agreed_with(
    dir: &Dir,
    agreed: &BTreeSet<Deleting>,
    occupied: impl Fn() -> Result<Occupied, String>,
    source: &impl PruneSource,
) -> Result<Pruned, String> {
    let planned = plan_with(dir, &occupied, source)?;
    match AgreedPlan::agree(planned, agreed) {
        Agreement::Changed(plan) => Ok(Pruned::Changed(plan)),
        Agreement::Agreed(plan) => Ok(Pruned::Went(deleted(plan, occupied))),
    }
}

fn removed(
    common: &OsDir,
    goes: &Goes,
    protected: &ProtectedBranches,
    occupied: &impl Fn() -> Result<Occupied, String>,
) -> Result<(), String> {
    assert!(
        !protected.protects_local(&goes.branch, goes.pushed_remote()),
        "refusing to prune default branch {}",
        goes.branch
    );
    let verified = stands_as_planned(common, goes, occupied)?;
    let Pushed::Goes(far) = &goes.pushed else {
        return worktree_removed(common, verified);
    };
    let _ = verified;
    far_branch_deleted(common, &goes.head, far, protected)?;
    stands_as_planned(common, goes, occupied)
        .and_then(|verified| worktree_removed(common, verified))
        .map_err(|why| format!("{why}; its branch on {} has gone", far.remote))
}

fn stands_as_planned<'a>(
    common: &OsDir,
    goes: &'a Goes,
    occupied: &impl Fn() -> Result<Occupied, String>,
) -> Result<VerifiedWorktree<'a>, String> {
    let occupied = occupied().map_err(|why| format!("lune cannot tell its views: {why}"))?;
    verify_listed_worktree(
        common,
        &goes.folder,
        &goes.branch,
        &goes.head,
        Removal::Prune(&occupied),
    )
}

fn verify_listed_worktree<'a>(
    common: &OsDir,
    folder: &'a Dir,
    branch: &ShortBranch,
    head: &GitOid,
    removal: Removal<'_>,
) -> Result<VerifiedWorktree<'a>, String> {
    let all = worktrees(common)?;
    let listed = all
        .iter()
        .find(|listed| listed.path.keepable() == Some(folder))
        .ok_or_else(|| "git lists no such worktree now".to_owned())?;
    if listed.prunable {
        return Err("git marks it prunable now".to_owned());
    }
    if listed.branch() != Some(branch) {
        return Err(format!("it is no longer on {branch}"));
    }
    if let Some(why) = stays(listed, folder, &all, common, head, removal)? {
        return Err(why);
    }
    Ok(VerifiedWorktree { folder })
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "consumes the one-shot VerifiedWorktree witness produced by stands_as_planned"
)]
fn worktree_removed(common: &OsDir, target: VerifiedWorktree<'_>) -> Result<(), String> {
    assert_worktree_path_lexical(common, target.folder);
    let mut git = Git::of(common, "worktree");
    git.configured(&[("status.showUntrackedFiles", "normal")])
        .arg("remove");
    says(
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

fn landed_default(checkout: &LandingCheckout) -> Result<bool, String> {
    let location = &checkout.location;
    if git::default_branch_in(&location.common_dir, GIT_SAYS)?.branch() == location.branch.as_str()
    {
        return Ok(true);
    }
    let Some(target) = push_target(&location.common_dir, &location.branch)? else {
        return Ok(false);
    };
    Ok(remote_default(&location.common_dir, &target.remote)?.as_ref() == Some(&location.branch))
}

fn git_operation(folder: &Path) -> Result<Option<&'static str>, String> {
    let mut git = Git::at(folder, "rev-parse");
    git.arg("--absolute-git-dir");
    let path = git::one_line(says(git.run(GIT_SAYS), "rev-parse --absolute-git-dir")?)
        .ok_or_else(|| "git gave no worktree git directory".to_owned())?;
    let admin = OsDir::parse(&path)?;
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
            .map_err(|why| format!("{}: {why}", path.display()))?
        {
            return Ok(Some(operation));
        }
    }
    Ok(None)
}

pub(crate) fn remove_landed(checkout: &LandingCheckout, occupied: &Occupied) -> Result<(), String> {
    let location = &checkout.location;
    let folder = &location.folder;
    let common = &location.common_dir;
    match fs::symlink_metadata(folder) {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            if common
                .as_path()
                .try_exists()
                .map_err(|why| why.to_string())?
                && worktrees(common)?
                    .iter()
                    .any(|tree| tree.path.keepable() == Some(folder))
            {
                return Err("git still lists the missing worktree".to_owned());
            }
            return Ok(());
        }
        Err(error) => return Err(error.to_string()),
    }
    if git::common_dir(folder)? != *common {
        return Err("the worktree now belongs to another repository".to_owned());
    }
    if landed_default(checkout)? {
        return Err(DEFAULT.to_owned());
    }
    if let Some(operation) = git_operation(folder.as_path())? {
        return Err(format!("git {operation} is in progress"));
    }
    let verified = verify_listed_worktree(
        common,
        folder,
        &location.branch,
        &checkout.head,
        Removal::AfterMerge(occupied),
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
    if landed_default(checkout).map_err(BranchError::Retry)? {
        return Err(BranchError::Kept(DEFAULT.to_owned()));
    }
    let listed = worktrees(common).map_err(BranchError::Retry)?;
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
) -> Result<(), String> {
    let RemoteBranch { remote, branch } = far;
    assert!(
        !protected.protects_remote(far),
        "refusing to delete default branch {branch} on {remote}"
    );
    let mut git = Git::of(common, "push");
    git.leased(branch, git::Lease::At(head));
    says(
        git.named([remote.as_str(), &format!(":refs/heads/{branch}")])
            .run_alone(GIT_SAYS),
        "push",
    )
    .map(|_| ())
    .map_err(|why| format!("its branch on {remote} stays: {why}"))
}

fn branch_deleted(
    common: &OsDir,
    goes: &Goes,
    protected: &ProtectedBranches,
) -> Result<(), String> {
    assert!(
        !protected.protects_local(&goes.branch, goes.pushed_remote()),
        "refusing to delete default branch {}",
        goes.branch
    );
    let listed =
        worktrees(common).map_err(|why| format!("its branch {} stays: {why}", goes.branch))?;
    delete_local_tip(common, &goes.branch, &goes.head, &listed).map_err(BranchError::reason)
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
        let operation =
            git_operation(tree.path.as_path()).map_err(|why| BranchError::Kept(stays(&why)))?;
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
    match says(
        git.named([name.as_str(), head.as_str()]).run(GIT_SAYS),
        "update-ref -d",
    ) {
        Ok(_) => {}
        Err(why) if why.contains(MOVED) => return Err(BranchError::Kept(stays("it has moved"))),
        Err(why) => return Err(BranchError::Retry(stays(&why))),
    }
    unset(common, branch).map_err(|why| {
        BranchError::Kept(format!(
            "its branch {branch} went, but its settings stay: {why}"
        ))
    })
}

fn unset(common: &OsDir, branch: &ShortBranch) -> Result<(), String> {
    let mut git = Git::of(common, "config");
    git.arg("--remove-section");
    let ran = git.named([format!("branch.{branch}")]).run(GIT_SAYS);
    match ran.map_err(|error| format!("git config could not be run: {error}"))? {
        Ran::Ended { status, stderr, .. } if !status.success() && stderr.starts_with(UNSET) => {
            Ok(())
        }
        ran => ran
            .answer()
            .map(drop)
            .map_err(|why| format!("git config: {why}")),
    }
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
        assert_eq!(plan(&dir, untold).err(), Some(why.to_owned()));
        let pruned = deleted_as_agreed(&dir, &BTreeSet::new(), untold);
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
                (remote("gone"), Err("no key".to_owned())),
                (remote("unsaid"), ok("unsaid", ABC)),
                (remote("fork"), ok("fork", ABC)),
                (remote("mirrored"), ok("mirrored", ABC)),
            ]),
            urls: HashMap::from([
                (
                    remote("origin"),
                    Ok(vec!["git@github.com:o/n.git".to_owned()]),
                ),
                (remote("unsaid"), Err("no key".to_owned())),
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
        assert_eq!(said("none"), Err("none has no url".to_owned()));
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
        let admin = root.join(".git/worktrees/feature");
        let merging = admin.join("MERGE_HEAD");
        fs::write(&merging, checkout.head.as_str()).unwrap();
        assert_eq!(
            unclean_reason(&folder, CleanCheck::PreserveIgnored).unwrap(),
            None
        );
        assert_eq!(
            remove_landed(&checkout, &occupied),
            Err("git merge is in progress".to_owned())
        );
        fs::remove_file(merging).unwrap();
        let busy = Occupied {
            views: Vec::new(),
            agents: vec![path.clone()],
            lunes: Vec::new(),
        };
        assert_eq!(remove_landed(&checkout, &busy), Err(AN_AGENT.to_owned()));
        fs::write(root.join(".git/info/exclude"), "private.local\n").unwrap();
        fs::write(path.join("private.local"), "local settings").unwrap();
        assert_eq!(
            remove_landed(&checkout, &occupied),
            Err("it has ignored files: private.local".to_owned())
        );
        assert_eq!(
            fs::read(path.join("private.local")).unwrap(),
            b"local settings"
        );
        fs::remove_file(path.join("private.local")).unwrap();
        fs::write(path.join("new-file"), "uncommitted").unwrap();
        assert_eq!(
            remove_landed(&checkout, &occupied),
            Err(format!("{CHANGED}: new-file"))
        );
        ran(&path, &["add", "new-file"]);
        ran(&path, &["commit", "-qm", "later work"]);
        assert_eq!(
            remove_landed(&checkout, &occupied),
            Err(NOT_AT_HEAD.to_owned())
        );
        ran(&path, &["switch", "-qc", "other", checkout.head.as_str()]);
        assert!(
            matches!(remove_landed(&checkout, &occupied), Err(why) if why.contains("no longer on feature"))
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
        fs::write(root.join("tracked"), "local edit").unwrap();
        ran(&root, &["update-index", "--assume-unchanged", "tracked"]);
        assert_eq!(
            unclean_reason(&folder, CleanCheck::WorkingTree).unwrap(),
            None
        );
        assert_eq!(
            unclean_reason(&folder, CleanCheck::PreserveIgnored).unwrap(),
            Some(format!("{CHANGED}: tracked"))
        );
        ran(&root, &["update-index", "--no-assume-unchanged", "tracked"]);
        ran(&root, &["update-index", "--skip-worktree", "tracked"]);
        assert_eq!(
            unclean_reason(&folder, CleanCheck::WorkingTree).unwrap(),
            None
        );
        assert_eq!(
            unclean_reason(&folder, CleanCheck::PreserveIgnored).unwrap(),
            Some(format!("{CHANGED}: tracked"))
        );
        fs::remove_file(root.join("tracked")).unwrap();
        assert_eq!(
            unclean_reason(&folder, CleanCheck::PreserveIgnored).unwrap(),
            None
        );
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
        assert_eq!(remove_landed(&checkout, &occupied), Ok(()));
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
            "/target\n/.env\n/node_modules\n/.direnv\n/result\n/result-*\n/extra-*\n/bad*\n",
        )
        .unwrap();
        fs::write(root.join("tracked.txt"), "hello\n").unwrap();
        ran(&root, &["add", ".gitignore", "tracked.txt"]);
        ran(&root, &["commit", "-qm", "init"]);

        let (wt, checkout) = landed_checkout_for(&root, "feature");
        let occupied = Occupied::of(&empty_local(), Lunes::none()).unwrap();

        fs::create_dir(wt.join("target")).unwrap();
        fs::write(
            wt.join("target/CACHEDIR.TAG"),
            "Signature: 8a477f597d28d172789f06886806bc55\n",
        )
        .unwrap();
        fs::write(wt.join(".env"), "SECRET=1\n").unwrap();
        assert_eq!(
            remove_landed(&checkout, &occupied),
            Err("it has ignored files: .env".to_owned())
        );
        assert!(wt.exists());
        fs::remove_file(wt.join(".env")).unwrap();

        fs::remove_file(wt.join("target/CACHEDIR.TAG")).unwrap();
        assert_eq!(
            remove_landed(&checkout, &occupied),
            Err("it has ignored files: target/".to_owned())
        );

        for invalid in [
            b"not a tag\n".as_slice(),
            b"Signature: 8a477f597d28d172789f06886806bc5",
            b"Signature: 8A477F597D28D172789F06886806BC55\n",
            b"Signature: 8a477f597d28d172789f06886806bc55extra\n",
            b"Signature: 8a477f597d28d172789f06886806bc55\r",
        ] {
            fs::write(wt.join("target/CACHEDIR.TAG"), invalid).unwrap();
            assert_eq!(
                remove_landed(&checkout, &occupied),
                Err("it has ignored files: target/".to_owned())
            );
        }

        fs::remove_file(wt.join("target/CACHEDIR.TAG")).unwrap();
        fs::create_dir(wt.join("target/CACHEDIR.TAG")).unwrap();
        assert_eq!(
            remove_landed(&checkout, &occupied),
            Err("it has ignored files: target/".to_owned())
        );
        fs::remove_dir(wt.join("target/CACHEDIR.TAG")).unwrap();

        let outside_tag = scratch.join("outside-tag");
        fs::write(
            &outside_tag,
            "Signature: 8a477f597d28d172789f06886806bc55\n",
        )
        .unwrap();
        symlink(&outside_tag, wt.join("target/CACHEDIR.TAG")).unwrap();
        assert_eq!(
            remove_landed(&checkout, &occupied),
            Err("it has ignored files: target/".to_owned())
        );
        fs::remove_dir_all(wt.join("target")).unwrap();

        for name in ["node_modules", ".direnv", "result", "result-bin"] {
            fs::write(wt.join(name), "not a folder or link").unwrap();
            assert_eq!(
                remove_landed(&checkout, &occupied),
                Err(format!("it has ignored files: {name}"))
            );
            fs::remove_file(wt.join(name)).unwrap();
        }

        fs::create_dir(wt.join("result")).unwrap();
        fs::write(wt.join("result/data.csv"), "1,2,3\n").unwrap();
        assert_eq!(
            remove_landed(&checkout, &occupied),
            Err("it has ignored files: result/".to_owned())
        );
        fs::remove_dir_all(wt.join("result")).unwrap();

        ran(&wt, &["mv", "tracked.txt", "renamed.txt"]);
        fs::write(wt.join(".env"), "SECRET=1\n").unwrap();
        assert_eq!(
            remove_landed(&checkout, &occupied),
            Err(format!("{CHANGED}: renamed.txt; ignored files: .env"))
        );
        ran(&wt, &["mv", "renamed.txt", "tracked.txt"]);
        fs::remove_file(wt.join(".env")).unwrap();

        for idx in 0..10 {
            fs::write(wt.join(format!("extra-{idx:02}")), "x").unwrap();
        }
        assert_eq!(
            remove_landed(&checkout, &occupied),
            Err(
                "it has ignored files: extra-00, extra-01, extra-02, extra-03, extra-04, \
                 extra-05, extra-06, extra-07, and 2 more"
                    .to_owned()
            )
        );
        for idx in 0..10 {
            fs::remove_file(wt.join(format!("extra-{idx:02}"))).unwrap();
        }

        fs::write(wt.join("bad\nname"), "x").unwrap();
        assert_eq!(
            remove_landed(&checkout, &occupied),
            Err("it has ignored files: bad\\nname".to_owned())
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

        for name in ["target", "node_modules", ".direnv", "sub", "result-"] {
            symlink(&outside, wt.join(name)).unwrap();
            assert_eq!(
                remove_landed(&checkout, &occupied),
                Err(format!("it has ignored files: {name}"))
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
            remove_landed(&checkout, &occupied),
            Err("git still lists the missing worktree".to_owned())
        );
        fs::rename(away, &path).unwrap();
        ran(&root, &["worktree", "remove", folder.as_str()]);
        assert_eq!(remove_landed(&checkout, &occupied), Ok(()));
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
        assert_eq!(remove_landed(&checkout, &occupied), Ok(()));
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
            Err(why.to_owned())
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
        assert_eq!(branch_deleted(common, &goes, &protected), Err(why.clone()));
        fs::remove_dir_all(&other).unwrap();
        assert_eq!(
            branch_deleted(common, &goes, &protected),
            Err(why),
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
            let views = if remote_heads(common, &origin)?.contains_key("fix") {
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
        let planned = Planned(PlannedInner::Deletes {
            plan,
            common: common.clone(),
            protected: protected_main(),
        });
        let Agreement::Agreed(agreed) = AgreedPlan::agree(planned, &agreed) else {
            panic!("exact agreed plan did not agree");
        };
        let outcomes = deleted(agreed, occupied);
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
        let planned = Planned(PlannedInner::Deletes {
            plan: plan_of(vec![fix_goes.clone()]),
            common: common.clone(),
            protected,
        });
        assert!(
            matches!(
                AgreedPlan::agree(planned, &BTreeSet::new()),
                Agreement::Changed(_)
            ),
            "unagreed plan returns Changed rather than deleting"
        );

        fs::remove_dir_all(&folder).unwrap();
        let prunable = stands_as_planned(&common, &fix_goes, &|| {
            Ok(Occupied {
                views: Vec::new(),
                agents: Vec::new(),
                lunes: Vec::new(),
            })
        });
        assert_eq!(prunable.err().as_deref(), Some("git marks it prunable now"));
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
        let planned = Planned(PlannedInner::Deletes {
            plan,
            common: common.clone(),
            protected: protected_main(),
        });
        let Agreement::Agreed(agreed) = AgreedPlan::agree(planned, &agreed) else {
            panic!("exact agreed plan did not agree");
        };
        let outcomes = deleted(agreed, || {
            Ok(Occupied {
                views: Vec::new(),
                agents: Vec::new(),
                lunes: Vec::new(),
            })
        });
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
        let planned = Planned(PlannedInner::Deletes {
            plan,
            common,
            protected: protected_main(),
        });
        let Agreement::Agreed(agreed) = AgreedPlan::agree(planned, &agreed) else {
            panic!("exact agreed plan did not agree");
        };
        let outcomes = deleted(agreed, || {
            Ok(Occupied {
                views: Vec::new(),
                agents: Vec::new(),
                lunes: Vec::new(),
            })
        });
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

    struct MockPruneSource {
        client: GitHubClient,
        viewed: Option<ViewedRepository>,
        viewed_calls: AtomicUsize,
        default_calls: AtomicUsize,
        pull_calls: AtomicUsize,
        parent_open_calls: AtomicUsize,
        based_calls: AtomicUsize,
        fallback_pulls: HashMap<String, Pulled>,
        parent_open: HashMap<String, PullNumber>,
    }

    impl PruneSource for MockPruneSource {
        fn client(&self) -> &GitHubClient {
            &self.client
        }

        fn viewed_repository(
            &self,
            _asker: &Asker,
            _dir: &Dir,
            _common: &OsDir,
        ) -> Result<Option<ViewedRepository>, GitHubError> {
            self.viewed_calls.fetch_add(1, Ordering::SeqCst);
            Ok(self.viewed.clone())
        }

        fn pull_of(
            &self,
            _asker: &mut Asker,
            _dir: &Dir,
            _common: &OsDir,
            branch: &said::Said,
        ) -> Result<Option<Pulled>, String> {
            self.pull_calls.fetch_add(1, Ordering::SeqCst);
            Ok(self.fallback_pulls.get(branch.as_str()).cloned())
        }

        fn open_on_parent(
            &self,
            _asker: &mut Asker,
            _dir: &Dir,
            _common: &OsDir,
            branch: &said::Said,
        ) -> Result<Option<PullNumber>, String> {
            self.parent_open_calls.fetch_add(1, Ordering::SeqCst);
            Ok(self.parent_open.get(branch.as_str()).copied())
        }

        fn based_on(
            &self,
            _dir: &Dir,
            _repository: &RepositoryName,
            _branch: &str,
        ) -> Result<Based, String> {
            self.based_calls.fetch_add(1, Ordering::SeqCst);
            Ok(Based::Neither)
        }

        fn default_branch(&self, _dir: &Dir) -> Result<String, String> {
            self.default_calls.fetch_add(1, Ordering::SeqCst);
            Ok("main".to_owned())
        }
    }

    struct PruneGraphQlTransport {
        calls: AtomicUsize,
        open_pages: Vec<String>,
        merged_pages: Vec<String>,
    }

    impl crate::github::client::Transport for PruneGraphQlTransport {
        fn execute(
            &self,
            request: &crate::github::client::RestRequest<'_>,
            _limit: Duration,
        ) -> Result<crate::github::client::RawResponse, String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let crate::github::client::RestRequest::GraphQl { query, fields, .. } = request else {
                return Err("unexpected non-GraphQL request".to_owned());
            };
            let after = fields.iter().find_map(|(k, v)| match (k, v) {
                (&"after", crate::github::client::GraphQlField::String(cursor)) => {
                    Some(cursor.as_str())
                }
                _ => None,
            });
            let page_index: usize = after
                .and_then(|cursor| cursor.strip_prefix("page-"))
                .and_then(|num| num.parse().ok())
                .unwrap_or(0);
            let body = if query.contains("states: [OPEN]") {
                self.open_pages
                    .get(page_index)
                    .cloned()
                    .ok_or_else(|| format!("missing open page {page_index}"))?
            } else {
                self.merged_pages
                    .get(page_index)
                    .cloned()
                    .ok_or_else(|| format!("missing merged page {page_index}"))?
            };
            Ok(crate::github::client::RawResponse {
                status: Some(200),
                headers: crate::github::client::ResponseHeaders::default(),
                body: body.into_bytes(),
                stderr: Vec::new(),
                success: true,
            })
        }
    }

    fn graphql_pr_node(
        number: u32,
        state: &str,
        head: &str,
        base: &str,
        head_oid: &str,
    ) -> serde_json::Value {
        serde_json::json!({
            "number": number,
            "state": state,
            "isDraft": false,
            "url": format!("https://github.com/o/n/pull/{number}"),
            "baseRefName": base,
            "headRefName": head,
            "headRefOid": head_oid,
            "author": { "login": "me" },
            "headRepository": { "name": "n" },
            "headRepositoryOwner": { "login": "o" },
        })
    }

    fn graphql_pr_page(
        nodes: &[serde_json::Value],
        has_next: bool,
        next_cursor: Option<&str>,
    ) -> String {
        serde_json::json!({
            "data": {
                "rateLimit": {
                    "limit": 5000,
                    "remaining": 4990,
                    "resetAt": "2026-12-25T10:00:00Z",
                    "cost": 1
                },
                "repository": {
                    "pullRequests": {
                        "pageInfo": {
                            "hasNextPage": has_next,
                            "endCursor": next_cursor
                        },
                        "nodes": nodes
                    }
                }
            }
        })
        .to_string()
    }

    #[test]
    fn batch_prune_deletes_127_of_150_worktrees_within_burst_budget() {
        let scratch = tempfile::tempdir().unwrap();
        let scratch = scratch.path().canonicalize().unwrap();
        let repo_dir = scratch.join("main");
        ran(
            &scratch,
            &["init", "-q", "-b", "main", repo_dir.to_str().unwrap()],
        );
        ran(&repo_dir, &["commit", "-q", "--allow-empty", "-m", "init"]);
        let head = String::from_utf8(git::scratch(&repo_dir, &["rev-parse", "HEAD"]).unwrap())
            .unwrap()
            .trim()
            .to_owned();
        let other_head = "0000000000000000000000000000000000000000";

        let mut merged_nodes = Vec::new();
        let mut open_nodes = Vec::new();
        let mut clean_paths = Vec::new();
        let mut protected_paths = vec![repo_dir.clone()];
        let mut occupied_views = Vec::new();
        let mut next_pr = 1_u32;

        let add_wt = |name: &str| -> PathBuf {
            let wt = scratch.join(name);
            ran(
                &repo_dir,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    name,
                    wt.to_str().unwrap(),
                    "main",
                ],
            );
            wt
        };

        for i in 0..127 {
            let name = format!("merged-{i:03}");
            let wt = add_wt(&name);
            clean_paths.push(wt);
            merged_nodes.push(graphql_pr_node(next_pr, "MERGED", &name, "main", &head));
            next_pr += 1;
        }
        for i in 0..5 {
            let name = format!("open-{i}");
            let wt = add_wt(&name);
            protected_paths.push(wt);
            open_nodes.push(graphql_pr_node(next_pr, "OPEN", &name, "main", &head));
            next_pr += 1;
        }
        for i in 0..5 {
            let name = format!("moved-{i}");
            let wt = add_wt(&name);
            protected_paths.push(wt);
            merged_nodes.push(graphql_pr_node(
                next_pr, "MERGED", &name, "main", other_head,
            ));
            next_pr += 1;
        }
        for i in 0..5 {
            let name = format!("dirty-{i}");
            let wt = add_wt(&name);
            fs::write(wt.join("untracked"), "wip").unwrap();
            protected_paths.push(wt);
            merged_nodes.push(graphql_pr_node(next_pr, "MERGED", &name, "main", &head));
            next_pr += 1;
        }
        for i in 0..4 {
            let name = format!("occupied-{i}");
            let wt = add_wt(&name);
            occupied_views.push(wt.clone());
            protected_paths.push(wt);
            merged_nodes.push(graphql_pr_node(next_pr, "MERGED", &name, "main", &head));
            next_pr += 1;
        }
        for i in 0..3 {
            let name = format!("base-{i}");
            let wt = add_wt(&name);
            protected_paths.push(wt);
            merged_nodes.push(graphql_pr_node(next_pr, "MERGED", &name, "main", &head));
            next_pr += 1;
            open_nodes.push(graphql_pr_node(
                next_pr,
                "OPEN",
                &format!("child-{i}"),
                &name,
                &head,
            ));
            next_pr += 1;
        }
        assert_eq!(clean_paths.len() + protected_paths.len(), 150);

        let transport = Arc::new(PruneGraphQlTransport {
            calls: AtomicUsize::new(0),
            open_pages: vec![graphql_pr_page(&open_nodes, false, None)],
            merged_pages: vec![
                graphql_pr_page(&merged_nodes[..100], true, Some("page-1")),
                graphql_pr_page(&merged_nodes[100..], false, None),
            ],
        });
        let repo = RepositoryName::parse("github.com", "o", "n").unwrap();
        let source = MockPruneSource {
            client: GitHubClient::new(
                crate::github::client::BudgetConfig::default(),
                transport.clone(),
            ),
            viewed: Some(ViewedRepository::for_test(repo, None, "main")),
            viewed_calls: AtomicUsize::new(0),
            default_calls: AtomicUsize::new(0),
            pull_calls: AtomicUsize::new(0),
            parent_open_calls: AtomicUsize::new(0),
            based_calls: AtomicUsize::new(0),
            fallback_pulls: HashMap::new(),
            parent_open: HashMap::new(),
        };
        let make_occupied = || {
            Ok(Occupied {
                views: occupied_views.clone(),
                agents: Vec::new(),
                lunes: Vec::new(),
            })
        };
        let main_dir = dir(repo_dir.to_str().unwrap());

        let planned = plan_with(&main_dir, make_occupied, &source).unwrap();
        let plan = planned.plan();
        assert!(plan.unasked.is_empty(), "unasked: {:?}", plan.unasked);
        assert_eq!(plan.goes.len(), 127);
        assert_eq!(plan.kept.len(), 17);
        assert_eq!(source.viewed_calls.load(Ordering::SeqCst), 1);
        assert_eq!(source.default_calls.load(Ordering::SeqCst), 0);
        assert_eq!(source.pull_calls.load(Ordering::SeqCst), 0);
        assert_eq!(source.parent_open_calls.load(Ordering::SeqCst), 0);
        assert_eq!(source.based_calls.load(Ordering::SeqCst), 0);
        assert_eq!(transport.calls.load(Ordering::SeqCst), 3);
        assert_eq!(source.client.snapshot().rate_limit_hits, 0);

        let agreed = plan.deletes();
        let pruned = deleted_as_agreed_with(&main_dir, &agreed, make_occupied, &source).unwrap();
        let Pruned::Went(outcomes) = pruned else {
            panic!("expected Pruned::Went, got {pruned:?}");
        };
        assert_eq!(outcomes.len(), 127);
        assert!(
            outcomes.iter().all(|o| o.came == Came::Gone),
            "every agreed worktree must be deleted: {outcomes:?}"
        );
        assert_eq!(
            transport.calls.load(Ordering::SeqCst),
            3,
            "second plan inside deleted_as_agreed must reuse cached PR snapshot"
        );
        assert!(source.client.snapshot().cache_hits >= 1);
        assert_eq!(source.client.snapshot().rate_limit_hits, 0);
        for gone in &clean_paths {
            assert!(!gone.exists(), "{} must be deleted", gone.display());
        }
        for kept in &protected_paths {
            assert!(kept.exists(), "{} must stay", kept.display());
        }
    }

    #[test]
    fn batch_prune_falls_back_for_fork_parent_and_old_merged_prs() {
        let scratch = tempfile::tempdir().unwrap();
        let scratch = scratch.path().canonicalize().unwrap();
        let repo_dir = scratch.join("main");
        ran(
            &scratch,
            &["init", "-q", "-b", "main", repo_dir.to_str().unwrap()],
        );
        ran(&repo_dir, &["commit", "-q", "--allow-empty", "-m", "init"]);
        let head = String::from_utf8(git::scratch(&repo_dir, &["rev-parse", "HEAD"]).unwrap())
            .unwrap()
            .trim()
            .to_owned();

        let add_wt = |name: &str| -> PathBuf {
            let wt = scratch.join(name);
            ran(
                &repo_dir,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    name,
                    wt.to_str().unwrap(),
                    "main",
                ],
            );
            wt
        };
        let open_parent_wt = add_wt("open-parent");
        let merged_parent_wt = add_wt("merged-parent");
        let old_merged_wt = add_wt("old-merged");

        let mut merged_parent_pulled = pulled(Some("me"), &head);
        merged_parent_pulled.head_name = "merged-parent".to_owned();
        merged_parent_pulled.pull_request.page =
            PullPage::parse("https://github.com/upstream/n/pull/40").unwrap();

        let mut old_merged_pulled = pulled(Some("me"), &head);
        old_merged_pulled.head_name = "old-merged".to_owned();
        old_merged_pulled.pull_request.page =
            PullPage::parse("https://github.com/o/n/pull/41").unwrap();

        let transport = Arc::new(PruneGraphQlTransport {
            calls: AtomicUsize::new(0),
            open_pages: vec![graphql_pr_page(&[], false, None)],
            merged_pages: vec![graphql_pr_page(
                &[graphql_pr_node(1, "MERGED", "open-parent", "main", &head)],
                true,
                None,
            )],
        });
        let own = RepositoryName::parse("github.com", "o", "n").unwrap();
        let parent = RepositoryName::parse("github.com", "upstream", "n").unwrap();
        let source = MockPruneSource {
            client: GitHubClient::new(
                crate::github::client::BudgetConfig::default(),
                transport.clone(),
            ),
            viewed: Some(ViewedRepository::for_test(own, Some(parent), "main")),
            viewed_calls: AtomicUsize::new(0),
            default_calls: AtomicUsize::new(0),
            pull_calls: AtomicUsize::new(0),
            parent_open_calls: AtomicUsize::new(0),
            based_calls: AtomicUsize::new(0),
            fallback_pulls: HashMap::from([
                ("merged-parent".to_owned(), merged_parent_pulled),
                ("old-merged".to_owned(), old_merged_pulled),
            ]),
            parent_open: HashMap::from([("open-parent".to_owned(), PullNumber::of(10).unwrap())]),
        };
        let empty_occupied = || {
            Ok(Occupied {
                views: Vec::new(),
                agents: Vec::new(),
                lunes: Vec::new(),
            })
        };
        let main_dir = dir(repo_dir.to_str().unwrap());

        let planned = plan_with(&main_dir, empty_occupied, &source).unwrap();
        let plan = planned.plan();
        assert!(plan.unasked.is_empty(), "unasked: {:?}", plan.unasked);
        assert_eq!(plan.kept.len(), 1);
        assert_eq!(plan.kept[0].folder, open_parent_wt.to_str().unwrap());
        assert_eq!(plan.kept[0].why, "!10 is open on its parent");

        let goes_branches: BTreeSet<&str> = plan.goes.iter().map(|g| g.branch.as_str()).collect();
        assert_eq!(
            goes_branches,
            BTreeSet::from(["merged-parent", "old-merged"])
        );
        assert_eq!(source.based_calls.load(Ordering::SeqCst), 0);
        assert_eq!(source.parent_open_calls.load(Ordering::SeqCst), 3);

        let agreed = plan.deletes();
        let pruned = deleted_as_agreed_with(&main_dir, &agreed, empty_occupied, &source).unwrap();
        assert!(matches!(pruned, Pruned::Went(_)));
        assert!(open_parent_wt.exists());
        assert!(!merged_parent_wt.exists());
        assert!(!old_merged_wt.exists());
    }
}

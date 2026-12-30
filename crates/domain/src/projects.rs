use std::cmp::Reverse;
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fmt;
use std::io;
use std::num::NonZeroU64;
use std::path::{Component, Path};
use std::str::FromStr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use lune_protocol::github::{PullRequest, State, Verdict};
use lune_protocol::v1 as api;

use crate::mux::TerminalKey;
use crate::names::SessionName;

mod kept;
pub mod layout;
mod spot;
mod view;

pub use kept::{FILE_BYTES_MAX, parse, written};
pub use layout::{FRAME_CELLS, LAYOUT_VIEWS_MAX, Side, Size};
pub use spot::CLONE_WORKTREES_MAX;
pub use spot::{
    BARE, Bareness, CloneRoot, GIT, Listed, Spot, clone_root, porcelain, porcelain_git,
};
pub use view::LINE_BYTES_MAX;
pub use view::View;
pub use view::{
    ASK_BY_BYTES_MAX, ASK_WHY_BYTES_MAX, ASK_WHY_RAW_BYTES_MAX, AskOutcome, AskState, AskView,
    Role, SHIP_LOG_NAME, Terminal, TerminalViewId,
};
pub use view::{
    Argv, Arranged, Grouped, Laid, Layout, LayoutRef, Line, Opens, Placed, Prompted, Runs, SplitAt,
    insert_harness_args, quoted,
};
pub use view::{Focus, KeptTab, Tab};

pub const PROJECTS_MAX: usize = 64;

pub const WORKTREES_MAX: usize = 512;

pub const VIEWS_MAX: usize = 1024;

pub const NAME_CHARS_MAX: usize = 64;

pub const PATH_BYTES_MAX: usize = 4096;

pub const USED_MILLIS_MAX: u64 = u64::MAX / 2;

const CLOCK_MILLIS_MAX: u64 = 253_402_300_799_999;

const _: () = assert!(CLOCK_MILLIS_MAX < USED_MILLIS_MAX);

const FRESH_TRIES: u32 = 8;

const UNNAMED: &str = "a path holds a part that is no name: empty, `.` or `..`";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Id(NonZeroU64);

impl Id {
    #[must_use]
    pub fn of(id: u64) -> Option<Id> {
        NonZeroU64::new(id).map(Id)
    }

    #[must_use]
    pub fn get(self) -> u64 {
        self.0.get()
    }
}

impl fmt::Display for Id {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:016x}", self.0)
    }
}

impl FromStr for Id {
    type Err = String;

    fn from_str(text: &str) -> Result<Id, String> {
        let digit = |byte: u8| matches!(byte, b'0'..=b'9' | b'a'..=b'f');
        let hex = text.len() == 16 && text.bytes().all(digit);
        let parsed = || u64::from_str_radix(text, 16).expect("16 hex digits fit a u64");
        let id = hex.then(parsed).and_then(Id::of);
        id.ok_or_else(|| format!("{text:?} is no id: an id is 16 hex digits, not all 0"))
    }
}

macro_rules! id_of {
    ($kind:ident) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $kind(Id);

        impl $kind {
            #[must_use]
            pub fn new(id: Id) -> $kind {
                $kind(id)
            }

            #[must_use]
            pub fn of(id: u64) -> Option<$kind> {
                Id::of(id).map($kind)
            }

            #[must_use]
            pub fn id(self) -> Id {
                self.0
            }

            #[must_use]
            pub fn get(self) -> u64 {
                self.0.get()
            }
        }

        impl fmt::Display for $kind {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(f)
            }
        }

        impl FromStr for $kind {
            type Err = String;

            fn from_str(text: &str) -> Result<$kind, String> {
                text.parse().map($kind)
            }
        }
    };
}

id_of!(ProjectId);
id_of!(WorktreeId);
id_of!(ViewId);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Name(String);

impl Name {
    pub fn parse(text: &str) -> Result<Name, String> {
        if text.is_empty() {
            return Err("a name is empty".to_owned());
        }
        if text.trim() != text {
            return Err(format!("the name {text:?} begins or ends with a space"));
        }
        if text.chars().count() > NAME_CHARS_MAX {
            return Err(format!(
                "the name {text:?} is longer than {NAME_CHARS_MAX} characters"
            ));
        }
        if text.chars().any(char::is_control) {
            return Err(format!("the name {text:?} holds a control character"));
        }
        Ok(Name(text.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ProjectName(SessionName);

impl ProjectName {
    pub fn parse(text: &str) -> Result<ProjectName, String> {
        Name::parse(text)?;
        let listed = SessionName::listed(text);
        listed
            .map(ProjectName)
            .map_err(|why| format!("{text:?} names no project: {why}"))
    }

    pub fn of_folder(dir: &Dir) -> Result<ProjectName, String> {
        ProjectName::parse(dir.last())
    }

    #[must_use]
    pub fn free(&self, taken: &[&str]) -> ProjectName {
        let free = self.0.free(taken);
        let parsed = ProjectName::parse(free.as_str());
        parsed.expect("a project's name, cut short and given a -n, still names a project")
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }

    #[must_use]
    pub fn session(&self) -> &SessionName {
        &self.0
    }

    #[must_use]
    pub fn to_subfolder(&self) -> Subfolder {
        Subfolder::parse(self.as_str()).expect("a project name is a valid subfolder")
    }
}

impl fmt::Display for ProjectName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Used(u64);

impl Used {
    #[must_use]
    pub fn at(time: SystemTime) -> Used {
        let since = time.duration_since(UNIX_EPOCH).unwrap_or(Duration::ZERO);
        let millis = u64::try_from(since.as_millis()).unwrap_or(u64::MAX);
        Used::of_millis(millis.min(CLOCK_MILLIS_MAX))
    }

    pub fn read(millis: u64) -> Result<Used, String> {
        if millis <= USED_MILLIS_MAX {
            Ok(Used(millis))
        } else {
            Err(format!("a use at {millis} ms is past {USED_MILLIS_MAX} ms"))
        }
    }

    #[must_use]
    pub fn of_millis(millis: u64) -> Used {
        assert!(
            millis <= USED_MILLIS_MAX,
            "a use at {millis} ms is past {USED_MILLIS_MAX} ms"
        );
        Used(millis)
    }

    pub fn of_api(at: prost_types::Timestamp) -> Result<Used, String> {
        let time = SystemTime::try_from(at).map_err(|why| format!("a use at no time: {why}"))?;
        let since = time
            .duration_since(UNIX_EPOCH)
            .map_err(|_| "a use before 1970".to_owned())?;
        let millis = u64::try_from(since.as_millis())
            .ok()
            .filter(|it| *it <= USED_MILLIS_MAX);
        let millis = millis.ok_or_else(|| format!("a use past {USED_MILLIS_MAX} ms"))?;
        if Duration::from_millis(millis) != since {
            return Err(format!(
                "a use at {since:?} past 1970 is no whole millisecond"
            ));
        }
        Ok(Used(millis))
    }

    #[must_use]
    pub fn millis(self) -> u64 {
        self.0
    }

    #[must_use]
    pub fn time(self) -> SystemTime {
        UNIX_EPOCH + Duration::from_millis(self.0)
    }

    fn next_millisecond(self) -> Option<Used> {
        (self.0 < USED_MILLIS_MAX).then(|| Used(self.0 + 1))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Dir(String);

impl Dir {
    pub fn parse(text: &str) -> Result<Dir, String> {
        if text.len() > PATH_BYTES_MAX {
            return Err(format!("a path is longer than {PATH_BYTES_MAX} bytes"));
        }
        let Some(rest) = text.strip_prefix('/') else {
            return Err(format!("{text:?} is no absolute path"));
        };
        if rest.is_empty() {
            return Err("/ holds every folder, and so is no project's".to_owned());
        }
        Below::parse(rest).map_err(|why| format!("{text:?}: {why}"))?;
        Ok(Dir(text.to_owned()))
    }

    pub fn parse_normalized(text: &str) -> Result<Dir, String> {
        let candidate = if text.len() > 1 && text.ends_with('/') && !text.ends_with("//") {
            &text[..text.len() - 1]
        } else {
            text
        };
        Dir::parse(candidate)
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    #[must_use]
    pub fn as_path(&self) -> &Path {
        Path::new(&self.0)
    }

    #[must_use]
    pub fn last(&self) -> &str {
        self.0
            .rsplit('/')
            .next()
            .expect("rsplit yields at least once")
    }

    #[must_use]
    pub fn below(&self, folder: &Dir) -> Option<Below> {
        if folder == self {
            return Some(Below::OWN);
        }
        let rest = folder.0.strip_prefix(&self.0)?.strip_prefix('/')?;
        assert!(
            !rest.is_empty(),
            "a dir ends in no /, and so {folder:?} names a part below it"
        );
        let below = Below(rest.to_owned());
        assert_eq!(&self.join(&below), folder);
        Some(below)
    }

    #[must_use]
    pub fn subfolder(&self, folder: &Dir) -> Option<Subfolder> {
        self.below(folder).and_then(Subfolder::of)
    }

    #[must_use]
    pub(crate) fn at(&self, subfolder: &Subfolder) -> Dir {
        self.join(&subfolder.0)
    }

    pub fn try_at(&self, subfolder: &Subfolder) -> Result<Dir, String> {
        self.try_join(&subfolder.0)
    }

    pub fn try_join(&self, below: &Below) -> Result<Dir, String> {
        if below.is_own() {
            return Ok(self.clone());
        }
        let joined_len = self.0.len() + 1 + below.0.len();
        if joined_len > PATH_BYTES_MAX {
            return Err(format!(
                "{}/{}: a path is longer than {PATH_BYTES_MAX} bytes",
                self.0, below.0
            ));
        }
        Ok(self.join(below))
    }

    #[must_use]
    pub(crate) fn join(&self, below: &Below) -> Dir {
        if below.is_own() {
            return self.clone();
        }
        assert!(
            self.0.len() + 1 + below.0.len() <= PATH_BYTES_MAX,
            "{}/{}: a Dir stays within {PATH_BYTES_MAX} bytes",
            self.0,
            below.0
        );
        Dir(format!("{}/{}", self.0, below.0))
    }

    #[must_use]
    pub fn below_home(path: &str) -> Option<&str> {
        path.strip_prefix('~')
            .filter(|below| below.is_empty() || below.starts_with('/'))
    }

    #[must_use]
    pub fn nests(&self, other: &Dir) -> bool {
        self.below(other).is_some() || other.below(self).is_some()
    }
}

impl fmt::Display for Dir {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<Dir> for String {
    fn from(dir: Dir) -> Self {
        dir.0
    }
}

impl AsRef<Path> for Dir {
    fn as_ref(&self) -> &Path {
        self.as_path()
    }
}

impl AsRef<OsStr> for Dir {
    fn as_ref(&self) -> &OsStr {
        OsStr::new(&self.0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Cwd {
    Root,
    Folder(Dir),
}

impl Cwd {
    pub fn parse(text: &str) -> Result<Cwd, String> {
        if text == "/" {
            return Ok(Cwd::Root);
        }
        Dir::parse(text).map(Cwd::Folder)
    }

    pub fn parse_normalized(text: &str) -> Result<Cwd, String> {
        if text == "/" {
            return Ok(Cwd::Root);
        }
        Dir::parse_normalized(text).map(Cwd::Folder)
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Cwd::Root => "/",
            Cwd::Folder(dir) => dir.as_str(),
        }
    }

    #[must_use]
    pub fn as_path(&self) -> &Path {
        Path::new(self.as_str())
    }

    #[must_use]
    pub fn is_root(&self) -> bool {
        matches!(self, Cwd::Root)
    }

    #[must_use]
    pub fn folder(&self) -> Option<&Dir> {
        match self {
            Cwd::Root => None,
            Cwd::Folder(dir) => Some(dir),
        }
    }

    #[must_use]
    pub fn into_folder(self) -> Option<Dir> {
        match self {
            Cwd::Root => None,
            Cwd::Folder(dir) => Some(dir),
        }
    }
}

impl fmt::Display for Cwd {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl From<Dir> for Cwd {
    fn from(dir: Dir) -> Self {
        Cwd::Folder(dir)
    }
}

impl From<Cwd> for String {
    fn from(cwd: Cwd) -> Self {
        match cwd {
            Cwd::Root => "/".to_owned(),
            Cwd::Folder(dir) => dir.0,
        }
    }
}

impl AsRef<Path> for Cwd {
    fn as_ref(&self) -> &Path {
        self.as_path()
    }
}

impl AsRef<OsStr> for Cwd {
    fn as_ref(&self) -> &OsStr {
        OsStr::new(self.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AskedFolder {
    Home(Below),
    At(Dir),
}

impl AskedFolder {
    pub fn parse(text: &str) -> Result<AskedFolder, String> {
        if let Some(below) = Dir::below_home(text) {
            let trimmed = below.strip_prefix('/').unwrap_or(below);
            let normalized =
                if trimmed.len() > 1 && trimmed.ends_with('/') && !trimmed.ends_with("//") {
                    &trimmed[..trimmed.len() - 1]
                } else {
                    trimmed
                };
            return Below::parse(normalized).map(AskedFolder::Home);
        }
        Dir::parse_normalized(text).map(AskedFolder::At)
    }
}

impl fmt::Display for AskedFolder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AskedFolder::Home(below) if below.is_own() => f.write_str("~"),
            AskedFolder::Home(below) => write!(f, "~/{}", below.as_str()),
            AskedFolder::At(dir) => dir.fmt(f),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnedFolder {
    named: Dir,
    leads: Option<Dir>,
}

impl OwnedFolder {
    #[must_use]
    pub fn of(named: Dir, leads: Option<Dir>) -> OwnedFolder {
        let leads = leads.filter(|leads| *leads != named);
        OwnedFolder { named, leads }
    }

    pub fn folders(&self) -> impl Iterator<Item = &Dir> {
        std::iter::once(&self.named).chain(&self.leads)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Below(String);

impl Below {
    pub const OWN: Below = Below(String::new());

    pub fn parse(text: &str) -> Result<Below, String> {
        if text.is_empty() {
            return Ok(Below::OWN);
        }
        if text.len() > PATH_BYTES_MAX {
            return Err(format!("a path is longer than {PATH_BYTES_MAX} bytes"));
        }
        if text.chars().any(char::is_control) {
            return Err("a path holds a control character".to_owned());
        }
        let mut rebuilt = String::with_capacity(text.len());
        for component in Path::new(text).components() {
            let Component::Normal(part) = component else {
                return Err(UNNAMED.to_owned());
            };
            if !rebuilt.is_empty() {
                rebuilt.push('/');
            }
            rebuilt.push_str(part.to_str().expect("a part of a str is a str"));
        }
        if rebuilt != text {
            return Err(UNNAMED.to_owned());
        }
        Ok(Below(rebuilt))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    #[must_use]
    pub fn is_own(&self) -> bool {
        self.0.is_empty()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Subfolder(Below);

impl Subfolder {
    pub fn parse(text: &str) -> Result<Subfolder, String> {
        let rooted = || "a worktree is below its clone's root, and never the root".to_owned();
        Subfolder::of(Below::parse(text)?).ok_or_else(rooted)
    }

    #[must_use]
    pub fn of(below: Below) -> Option<Subfolder> {
        (!below.is_own()).then_some(Subfolder(below))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }

    #[must_use]
    pub fn named_for(&self, branch: &str) -> bool {
        let wt_named = branch
            .bytes()
            .map(|byte| if byte == b'/' { b'-' } else { byte });
        self.as_str().bytes().eq(wt_named)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Holds {
    Folder(Worktree<Layout>),
    Clone(Vec<(Subfolder, Worktree<Laid>)>),
    Git(Vec<(Dir, Worktree<Laid>)>),
    Scratch(Worktree<Laid>),
    Visit(Worktree<Laid>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Within {
    Worktree(WorktreeId),
    Unmade(Subfolder),
    UnmadeGit(Dir),
    Project,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EphemeralKind {
    Scratch,
    Visit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Landed {
    Worktree(WorktreeId),
    Found(WorktreeId),
}

impl Landed {
    fn id(self) -> WorktreeId {
        match self {
            Landed::Worktree(id) | Landed::Found(id) => id,
        }
    }

    fn into_made(self) -> Made {
        match self {
            Landed::Worktree(id) => Made::Worktree(id),
            Landed::Found(id) => Made::Found(id),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Project {
    id: ProjectId,
    name: ProjectName,
    dir: Dir,
    holds: Holds,
}

impl Project {
    #[must_use]
    pub fn id(&self) -> ProjectId {
        self.id
    }

    #[must_use]
    pub fn name(&self) -> &ProjectName {
        &self.name
    }

    #[must_use]
    pub fn dir(&self) -> &Dir {
        &self.dir
    }

    #[must_use]
    pub fn holds(&self) -> &Holds {
        &self.holds
    }

    #[must_use]
    pub fn is_persistent(&self) -> bool {
        matches!(
            self.holds,
            Holds::Folder(_) | Holds::Clone(_) | Holds::Git(_)
        )
    }

    #[must_use]
    pub fn is_scratch(&self) -> bool {
        matches!(self.holds, Holds::Scratch(_))
    }

    #[must_use]
    pub fn is_visit(&self) -> bool {
        matches!(self.holds, Holds::Visit(_))
    }

    pub fn worktrees(&self) -> impl Iterator<Item = WorktreeRef<'_>> {
        type CloneRows<'a> = &'a [(Subfolder, Worktree<Laid>)];
        type GitRows<'a> = &'a [(Dir, Worktree<Laid>)];
        let (own, clone_rows, git_rows): (_, CloneRows<'_>, GitRows<'_>) = match &self.holds {
            Holds::Folder(own) => (Some(own.as_ref()), &[], &[]),
            Holds::Scratch(own) | Holds::Visit(own) => (Some(own.as_ref()), &[], &[]),
            Holds::Clone(rows) => (None, rows, &[]),
            Holds::Git(rows) => (None, &[], rows),
        };
        own.into_iter()
            .chain(clone_rows.iter().map(|(_, it)| it.as_ref()))
            .chain(git_rows.iter().map(|(_, it)| it.as_ref()))
    }

    pub fn placed(&self) -> impl Iterator<Item = (Dir, WorktreeRef<'_>)> {
        type CloneRows<'a> = &'a [(Subfolder, Worktree<Laid>)];
        type GitRows<'a> = &'a [(Dir, Worktree<Laid>)];
        let (own, clone_rows, git_rows): (_, CloneRows<'_>, GitRows<'_>) = match &self.holds {
            Holds::Folder(own) => (Some((self.dir.clone(), own.as_ref())), &[], &[]),
            Holds::Scratch(own) | Holds::Visit(own) => {
                (Some((self.dir.clone(), own.as_ref())), &[], &[])
            }
            Holds::Clone(rows) => (None, rows, &[]),
            Holds::Git(rows) => (None, &[], rows),
        };
        own.into_iter()
            .chain(
                clone_rows
                    .iter()
                    .map(|(subfolder, it)| (self.dir.at(subfolder), it.as_ref())),
            )
            .chain(git_rows.iter().map(|(dir, it)| (dir.clone(), it.as_ref())))
    }

    #[must_use]
    pub fn folder(&self, worktree: WorktreeId) -> Option<Dir> {
        self.placed()
            .find(|(_, it)| it.id == worktree)
            .map(|(folder, _)| folder)
    }

    #[must_use]
    pub fn subfolder(&self, worktree: WorktreeId) -> Option<&Subfolder> {
        let Holds::Clone(rows) = &self.holds else {
            return None;
        };
        assert!(
            rows.len() <= WORKTREES_MAX,
            "clone worktrees stay within WORKTREES_MAX"
        );
        rows.iter()
            .find(|(_, it)| it.id == worktree)
            .map(|(subfolder, _)| subfolder)
    }

    #[cfg(test)]
    #[must_use]
    fn worktree_at(&self, subfolder: &Subfolder) -> Option<WorktreeId> {
        let Holds::Clone(rows) = &self.holds else {
            return None;
        };
        assert!(
            rows.len() <= WORKTREES_MAX,
            "clone worktrees stay within WORKTREES_MAX"
        );
        rows.iter()
            .find(|(it, _)| it == subfolder)
            .map(|(_, it)| it.id)
    }

    fn alike_but_laid_out(&self, other: &Project) -> bool {
        let Project {
            id,
            name,
            dir,
            holds,
        } = self;
        let holds_alike = match (holds, &other.holds) {
            (Holds::Folder(one), Holds::Folder(two)) => {
                one.as_ref().alike_but_laid_out(two.as_ref())
            }
            (Holds::Scratch(one), Holds::Scratch(two)) | (Holds::Visit(one), Holds::Visit(two)) => {
                one.as_ref().alike_but_laid_out(two.as_ref())
            }
            (Holds::Clone(one), Holds::Clone(two)) => {
                let mut rows = one.iter().zip(two);
                one.len() == two.len()
                    && rows.all(|((at, one), (other_at, two))| {
                        at == other_at && one.as_ref().alike_but_laid_out(two.as_ref())
                    })
            }
            (Holds::Git(one), Holds::Git(two)) => {
                let mut rows = one.iter().zip(two);
                one.len() == two.len()
                    && rows.all(|((at, one), (other_at, two))| {
                        at == other_at && one.as_ref().alike_but_laid_out(two.as_ref())
                    })
            }
            (
                Holds::Folder(_)
                | Holds::Clone(_)
                | Holds::Git(_)
                | Holds::Scratch(_)
                | Holds::Visit(_),
                _,
            ) => false,
        };
        *id == other.id && *name == other.name && *dir == other.dir && holds_alike
    }

    fn last_used(&self) -> Option<WorktreeId> {
        last_used(self.worktrees().map(|it| (it.id, it.used)))
    }

    fn within(&self, spot: &Spot) -> Option<Within> {
        match &self.holds {
            Holds::Folder(own) => {
                self.dir.below(&spot.place())?;
                Some(Within::Worktree(own.id))
            }
            Holds::Clone(rows) => {
                self.dir.below(&spot.place())?;
                let subfolder = spot.subfolder().filter(|_| *spot.dir() == self.dir);
                let Some(subfolder) = subfolder else {
                    return Some(Within::Project);
                };
                let row = rows
                    .iter()
                    .find(|(it, _)| it == subfolder)
                    .map(|(_, it)| it.id);
                Some(row.map_or_else(|| Within::Unmade(subfolder.clone()), Within::Worktree))
            }
            Holds::Git(rows) => {
                if let Some(worktree) = spot.worktree_dir().filter(|_| *spot.dir() == self.dir) {
                    let row = rows
                        .iter()
                        .find(|(it, _)| it == worktree)
                        .map(|(_, it)| it.id);
                    return Some(
                        row.map_or_else(|| Within::UnmadeGit(worktree.clone()), Within::Worktree),
                    );
                }
                self.dir.below(&spot.place())?;
                Some(Within::Project)
            }
            Holds::Scratch(_) | Holds::Visit(_) => None,
        }
    }

    fn unplaced(&self, spot: &Spot) -> String {
        let (dir, place) = (&self.dir.0, spot.place());
        match self.holds {
            Holds::Folder(_) | Holds::Scratch(_) | Holds::Visit(_) => {
                format!("{} is not in {dir}, the project's folder", place.0)
            }
            Holds::Clone(_) | Holds::Git(_) => format!(
                "{} is in no worktree of {dir}, the project's clone",
                place.0
            ),
        }
    }

    #[must_use]
    pub fn plain(&self) -> Option<Plain> {
        match self.holds {
            Holds::Folder(_) => Some(Plain {
                dir: self.dir.clone(),
                name: self.name.clone(),
            }),
            Holds::Clone(_) | Holds::Git(_) | Holds::Scratch(_) | Holds::Visit(_) => None,
        }
    }

    fn view_count(&self) -> usize {
        self.worktrees().map(|it| it.layout.len()).sum()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloneTarget {
    Existing(ProjectId),
    New,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plain {
    pub dir: Dir,
    pub name: ProjectName,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Holders {
    pub plain: Vec<Plain>,
    pub clones: Vec<Dir>,
}

impl Holders {
    pub fn of_api(projects: &[api::Project]) -> Result<Holders, String> {
        let mut holders = Holders::default();
        for project in projects {
            let dir = || {
                let dir = Dir::parse(&project.dir);
                dir.map_err(|why| format!("project {}: {why}", project.name))
            };
            match &project.holds {
                Some(api::project::Holds::Folder(_)) => {
                    let name = ProjectName::parse(&project.name)?;
                    holders.plain.push(Plain { dir: dir()?, name });
                }
                Some(api::project::Holds::Clone(_)) => holders.clones.push(dir()?),
                Some(api::project::Holds::Scratch(_) | api::project::Holds::Visit(_)) => {}
                None => {
                    return Err(format!(
                        "luned says not what project {} holds",
                        project.name
                    ));
                }
            }
        }
        Ok(holders)
    }
}

#[must_use]
pub fn last_used(uses: impl IntoIterator<Item = (WorktreeId, Option<Used>)>) -> Option<WorktreeId> {
    let mut last: Option<(WorktreeId, Option<Used>)> = None;
    let mut count = 0;
    for (worktree, used) in uses {
        count += 1;
        assert!(
            count <= WORKTREES_MAX,
            "{count} worktrees are given, over {WORKTREES_MAX}"
        );
        if last.is_none_or(|(_, used_last)| used > used_last) {
            last = Some((worktree, used));
        }
    }
    assert_eq!(
        last.is_some(),
        count > 0,
        "one of the worktrees given is the one used last"
    );
    last.map(|(worktree, _)| worktree)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Worktree<L = Layout> {
    id: WorktreeId,
    renamed: Option<Name>,
    layout: L,
    used: Option<Used>,
}

impl Worktree<Layout> {
    fn new(id: WorktreeId, renamed: Option<Name>) -> Worktree<Layout> {
        Worktree {
            id,
            renamed,
            layout: Layout::default(),
            used: None,
        }
    }

    fn into_laid(self) -> Option<Worktree<Laid>> {
        let Worktree {
            id,
            renamed,
            layout,
            used,
        } = self;
        Some(Worktree {
            id,
            renamed,
            layout: layout.into_laid()?,
            used,
        })
    }

    #[must_use]
    pub fn as_ref(&self) -> WorktreeRef<'_> {
        WorktreeRef {
            id: self.id,
            renamed: self.renamed.as_ref(),
            layout: self.layout.as_ref(),
            used: self.used,
        }
    }
}

impl Worktree<Laid> {
    fn laid(id: WorktreeId, renamed: Option<Name>, layout: Laid) -> Worktree<Laid> {
        Worktree {
            id,
            renamed,
            layout,
            used: None,
        }
    }

    #[must_use]
    pub fn as_ref(&self) -> WorktreeRef<'_> {
        WorktreeRef {
            id: self.id,
            renamed: self.renamed.as_ref(),
            layout: self.layout.as_layout(),
            used: self.used,
        }
    }
}

impl<L> Worktree<L> {
    #[must_use]
    pub fn id(&self) -> WorktreeId {
        self.id
    }

    #[must_use]
    pub fn renamed(&self) -> Option<&Name> {
        self.renamed.as_ref()
    }

    #[must_use]
    pub fn layout(&self) -> &L {
        &self.layout
    }

    #[must_use]
    pub fn used(&self) -> Option<Used> {
        self.used
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorktreeRef<'a, L = LayoutRef<'a>> {
    id: WorktreeId,
    renamed: Option<&'a Name>,
    layout: L,
    used: Option<Used>,
}

impl<'a> WorktreeRef<'a> {
    fn alike_but_laid_out(self, other: WorktreeRef<'_>) -> bool {
        self.id == other.id
            && self.renamed == other.renamed
            && self.used == other.used
            && self.layout.views().eq(other.layout.views())
    }

    #[must_use]
    pub fn laid(self) -> Option<WorktreeRef<'a, &'a Laid>> {
        let laid = self.layout.laid()?;
        Some(WorktreeRef {
            id: self.id,
            renamed: self.renamed,
            layout: laid,
            used: self.used,
        })
    }
}

impl<'a> WorktreeRef<'a, &'a Laid> {
    #[must_use]
    pub fn as_layout(self) -> WorktreeRef<'a> {
        WorktreeRef {
            id: self.id,
            renamed: self.renamed,
            layout: self.layout.as_layout(),
            used: self.used,
        }
    }
}

impl<'a, L: Copy> WorktreeRef<'a, L> {
    #[must_use]
    pub fn id(self) -> WorktreeId {
        self.id
    }

    #[must_use]
    pub fn renamed(self) -> Option<&'a Name> {
        self.renamed
    }

    #[must_use]
    pub fn layout(self) -> L {
        self.layout
    }

    #[must_use]
    pub fn used(self) -> Option<Used> {
        self.used
    }
}

enum WorktreeMut<'a> {
    Folder(&'a mut Worktree<Layout>),
    Clone(&'a mut Worktree<Laid>),
}

impl WorktreeMut<'_> {
    fn renamed_mut(&mut self) -> &mut Option<Name> {
        match self {
            WorktreeMut::Folder(own) => &mut own.renamed,
            WorktreeMut::Clone(row) => &mut row.renamed,
        }
    }

    fn used(&self) -> Option<Used> {
        match self {
            WorktreeMut::Folder(own) => own.used,
            WorktreeMut::Clone(row) => row.used,
        }
    }

    fn used_mut(&mut self) -> &mut Option<Used> {
        match self {
            WorktreeMut::Folder(own) => &mut own.used,
            WorktreeMut::Clone(row) => &mut row.used,
        }
    }

    fn opened(&mut self, view: View, placed: Placed, size: Size) -> Result<(), String> {
        match self {
            WorktreeMut::Folder(own) => own.layout.opened(view, placed, size),
            WorktreeMut::Clone(row) => match placed {
                Placed::Alone => Err("the layout holds views already".to_owned()),
                Placed::Beside { at, towards } => {
                    row.layout.opened(view, SplitAt { at, towards }, size)
                }
                Placed::Tab => row.layout.opened_tab(view),
            },
        }
    }

    fn focused(&mut self, view: ViewId) {
        match self {
            WorktreeMut::Folder(own) => own.layout.focused(view),
            WorktreeMut::Clone(row) => row.layout.focused(view),
        }
    }

    fn arranged_as(&mut self, arranged: Arranged) -> Result<(), String> {
        match self {
            WorktreeMut::Folder(own) => own.layout.arranged_as(arranged),
            WorktreeMut::Clone(row) => {
                row.layout.arranged_as(arranged);
                Ok(())
            }
        }
    }

    fn filled(&mut self, full: Option<ViewId>) -> Result<(), String> {
        match self {
            WorktreeMut::Folder(own) => own.layout.filled(full),
            WorktreeMut::Clone(row) => row.layout.filled(full),
        }
    }

    fn reordered(&mut self, terminals: &[ViewId]) -> Result<(), String> {
        match self {
            WorktreeMut::Folder(own) => own.layout.reordered(terminals),
            WorktreeMut::Clone(row) => row.layout.reordered(terminals),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Projects {
    projects: Vec<Project>,
}

enum FirstView {
    ShipLog,
    Terminal(Opens),
}

impl FirstView {
    fn at(self, folder: Dir, view: ViewId) -> View {
        match self {
            Self::ShipLog => View::Terminal(Terminal::ship_log(TerminalViewId::new(view), folder)),
            Self::Terminal(opens) => View::Terminal(Terminal::new(
                TerminalViewId::new(view),
                folder,
                opens.runs(),
            )),
        }
    }
}

#[derive(Debug)]
pub enum ShipAt {
    Start,
    Join,
    Pull(Name),
}

#[derive(Debug)]
pub enum Change {
    PrepareShip {
        spot: Spot,
        target: ShipAt,
    },
    LogShip {
        view: ViewId,
    },
    AddProject {
        spot: Spot,
        name: Option<ProjectName>,
    },
    AddWorktree {
        project: ProjectId,
        spot: Spot,
        name: Option<Name>,
        opens: Opens,
    },
    Start {
        spot: Spot,
        name: Option<ProjectName>,
    },
    Pull {
        spot: Spot,
        name: Name,
        agent: Option<Argv>,
    },
    Join {
        spot: Spot,
        opens: Opens,
    },
    OpenScratch {
        dir: Dir,
        name: Option<ProjectName>,
        opens: Opens,
    },
    OpenVisit {
        dir: Dir,
        opens: Opens,
    },
    Listed {
        root: Dir,
        listed: Listed,
        seen: BTreeSet<WorktreeId>,
    },
    Rooted {
        root: Dir,
        listed: Listed,
    },
    RenameProject {
        project: ProjectId,
        to: ProjectName,
    },
    RenameWorktree {
        worktree: WorktreeId,
        to: Option<Name>,
    },
    ReorderProjects {
        seen: Vec<ProjectId>,
        projects: Vec<ProjectId>,
    },
    ReorderWorktrees {
        project: ProjectId,
        seen: Vec<WorktreeId>,
        worktrees: Vec<WorktreeId>,
    },
    ReorderTerminals {
        worktree: WorktreeId,
        seen: Vec<ViewId>,
        terminals: Vec<ViewId>,
    },
    ForgetProject {
        project: ProjectId,
    },
    Went {
        worktree: WorktreeId,
        at: Used,
    },
    RenameTerminal {
        terminal: ViewId,
        to: Option<Name>,
    },
    SetRole {
        terminal: ViewId,
        role: Option<Role>,
    },
    SetAsk {
        terminal: ViewId,
        ask: Option<AskView>,
    },
    Open {
        worktree: WorktreeId,
        view: View,
        placed: Placed,
        size: Size,
    },
    Close {
        view: ViewId,
    },
    Unopen {
        terminal: TerminalViewId,
    },
    Swap {
        one: ViewId,
        other: ViewId,
    },
    Arrange {
        worktree: WorktreeId,
        arranged: Arranged,
    },
    Ran(Vec<Ran>),
}

#[derive(Clone, Copy, Debug)]
pub enum Relaid {
    Resize {
        view: ViewId,
        sides: layout::Sides,
        growth: layout::Growth,
        size: Size,
    },
    Fill {
        worktree: WorktreeId,
        full: Option<ViewId>,
    },
    Focus {
        view: ViewId,
    },
}

#[derive(Debug)]
pub struct ReviveWorktree {
    pub project: ProjectId,
    pub listed: Listed,
    pub subfolder: Subfolder,
    pub name: Option<Name>,
    pub view: View,
}

#[derive(Debug)]
pub struct ReviveGitWorktree {
    pub project: ProjectId,
    pub listed: Listed,
    pub folder: Dir,
    pub name: Option<Name>,
    pub view: View,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MovePlacement {
    FitOrTab,
    TabOnly,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MoveTo {
    Worktree(WorktreeId),
    Made {
        project: ProjectId,
        subfolder: Subfolder,
    },
    MadeGit {
        project: ProjectId,
        folder: Dir,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Made {
    Project(ProjectId),
    Worktree(WorktreeId),
    Found(WorktreeId),
    Taken(WorktreeId),
    Untaken,
}

#[derive(Debug)]
pub struct Ran {
    pub terminal: TerminalViewId,
    pub folder: Dir,
    pub runs: Runs,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Closing {
    Worktree(WorktreeId),
    Project(ProjectId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseTarget {
    Terminal(TerminalKey),
    ViewById(ViewId),
}

#[derive(Debug)]
pub enum Ask {
    Change(Change),
    CloseWorktree {
        worktree: WorktreeId,
        seen: BTreeSet<ViewId>,
    },
    CloseProject {
        project: ProjectId,
        worktrees: BTreeSet<WorktreeId>,
        seen: BTreeSet<ViewId>,
    },
    Bring {
        worktree: WorktreeId,
        from: TerminalKey,
    },
    CloseView(CloseTarget),
    RenameByKey {
        terminal: TerminalKey,
        to: Option<Name>,
    },
    ReviveView,
    SleepView(ViewId),
    WakeView(ViewId),
    MoveView {
        view: ViewId,
        worktree: WorktreeId,
    },
}

impl Ask {
    pub fn of_api(
        change: api::change_projects_request::Change,
        mut spot: impl FnMut(&str) -> Result<Spot, String>,
    ) -> Result<Ask, String> {
        use api::change_projects_request::{self as asked, Change as Asked};
        let field = |field: &'static str| move |why: String| format!("{field}: {why}");
        let id =
            |field: &'static str, id: u64| Id::of(id).ok_or_else(|| format!("{field}: no id is 0"));
        let name = |name: Option<String>| name.as_deref().map(Name::parse).transpose();
        let change = match change {
            Asked::AddProject(asked::AddProject { dir, name: named }) => Change::AddProject {
                spot: spot(&dir).map_err(field("dir"))?,
                name: named
                    .as_deref()
                    .map(ProjectName::parse)
                    .transpose()
                    .map_err(field("name"))?,
            },
            Asked::AddWorktree(asked::AddWorktree {
                project,
                folder,
                name: named,
                opens,
            }) => Change::AddWorktree {
                project: id("project", project).map(ProjectId)?,
                spot: spot(&folder).map_err(field("folder"))?,
                name: name(named).map_err(field("name"))?,
                opens: Opens::of_api(opens).map_err(field("opens"))?,
            },
            Asked::Start(asked::Start {
                folder,
                name,
                prepare_ship,
            }) => {
                let spot = spot(&folder).map_err(field("folder"))?;
                match (prepare_ship, name) {
                    (true, None) => Change::PrepareShip {
                        spot,
                        target: ShipAt::Start,
                    },
                    (true, Some(_)) => {
                        return Err("name: a ship start cannot name a project".to_owned());
                    }
                    (false, named) => Change::Start {
                        spot,
                        name: named
                            .as_deref()
                            .map(ProjectName::parse)
                            .transpose()
                            .map_err(field("name"))?,
                    },
                }
            }
            Asked::Pull(asked::Pull {
                folder,
                name,
                agent,
                prepare_ship,
            }) => {
                let spot = spot(&folder).map_err(field("folder"))?;
                let name = Name::parse(&name).map_err(field("name"))?;
                match (prepare_ship, agent) {
                    (true, None) => Change::PrepareShip {
                        spot,
                        target: ShipAt::Pull(name),
                    },
                    (true, Some(_)) => {
                        return Err("agent: a ship pull cannot open an agent".to_owned());
                    }
                    (false, agent) => Change::Pull {
                        spot,
                        name,
                        agent: agent
                            .map(Argv::of_api)
                            .transpose()
                            .map_err(field("agent"))?,
                    },
                }
            }
            Asked::Join(asked::Join {
                folder,
                opens,
                prepare_ship,
            }) => {
                let spot = spot(&folder).map_err(field("folder"))?;
                let opens = Opens::of_api(opens).map_err(field("opens"))?;
                match (prepare_ship, opens) {
                    (true, Opens::Shell) => Change::PrepareShip {
                        spot,
                        target: ShipAt::Join,
                    },
                    (true, _) => return Err("opens: a ship join cannot open a command".to_owned()),
                    (false, opens) => Change::Join { spot, opens },
                }
            }
            Asked::RenameProject(asked::RenameProject { project, to }) => Change::RenameProject {
                project: id("project", project).map(ProjectId)?,
                to: ProjectName::parse(&to).map_err(field("to"))?,
            },
            Asked::RenameWorktree(asked::RenameWorktree { worktree, to }) => {
                Change::RenameWorktree {
                    worktree: id("worktree", worktree).map(WorktreeId)?,
                    to: name(to).map_err(field("to"))?,
                }
            }
            Asked::ReorderProjects(asked::ReorderProjects { seen, projects }) => {
                let ids = |field, ids: Vec<u64>| -> Result<Vec<ProjectId>, String> {
                    ids.into_iter()
                        .map(|it| id(field, it).map(ProjectId))
                        .collect()
                };
                let (seen, projects) = (ids("seen", seen)?, ids("projects", projects)?);
                Change::ReorderProjects { seen, projects }
            }
            Asked::ReorderWorktrees(asked::ReorderWorktrees {
                project,
                seen,
                worktrees,
            }) => {
                let project = id("project", project).map(ProjectId)?;
                let ids = |field, ids: Vec<u64>| -> Result<Vec<WorktreeId>, String> {
                    ids.into_iter()
                        .map(|it| id(field, it).map(WorktreeId))
                        .collect()
                };
                let (seen, worktrees) = (ids("seen", seen)?, ids("worktrees", worktrees)?);
                Change::ReorderWorktrees {
                    project,
                    seen,
                    worktrees,
                }
            }
            Asked::ReorderTerminals(asked::ReorderTerminals {
                worktree,
                seen,
                terminals,
            }) => {
                let worktree = id("worktree", worktree).map(WorktreeId)?;
                let ids = |field, ids: Vec<u64>| -> Result<Vec<ViewId>, String> {
                    ids.into_iter()
                        .map(|it| id(field, it).map(ViewId))
                        .collect()
                };
                let (seen, terminals) = (ids("seen", seen)?, ids("terminals", terminals)?);
                Change::ReorderTerminals {
                    worktree,
                    seen,
                    terminals,
                }
            }
            Asked::ForgetProject(asked::ForgetProject { project }) => Change::ForgetProject {
                project: id("project", project).map(ProjectId)?,
            },
            Asked::CloseWorktree(asked::CloseWorktree { worktree, seen }) => {
                let worktree = id("worktree", worktree).map(WorktreeId)?;
                let seen = seen.into_iter().map(|it| id("seen", it).map(ViewId));
                let seen = seen.collect::<Result<BTreeSet<ViewId>, String>>()?;
                return Ok(Ask::CloseWorktree { worktree, seen });
            }
            Asked::CloseProject(asked::CloseProject {
                project,
                worktrees,
                seen,
            }) => {
                let project = id("project", project).map(ProjectId)?;
                let held = worktrees
                    .into_iter()
                    .map(|it| id("worktree", it).map(WorktreeId));
                let worktrees = held.collect::<Result<BTreeSet<WorktreeId>, String>>()?;
                let seen = seen.into_iter().map(|it| id("seen", it).map(ViewId));
                let seen = seen.collect::<Result<BTreeSet<ViewId>, String>>()?;
                return Ok(Ask::CloseProject {
                    project,
                    worktrees,
                    seen,
                });
            }
            Asked::Bring(asked::Bring { worktree, from }) => {
                let worktree = id("worktree", worktree).map(WorktreeId)?;
                let from = from.ok_or("from: it names no terminal")?;
                let from = TerminalKey::of(&from).map_err(field("from"))?;
                return Ok(Ask::Bring { worktree, from });
            }
            Asked::CloseView(asked::CloseView { terminal, view }) => {
                return match (terminal, view) {
                    (Some(terminal), None) => TerminalKey::of(&terminal)
                        .map_err(field("terminal"))
                        .map(CloseTarget::Terminal)
                        .map(Ask::CloseView),
                    (None, Some(view)) => id("view", view)
                        .map(ViewId)
                        .map(CloseTarget::ViewById)
                        .map(Ask::CloseView),
                    (Some(_), Some(_)) => {
                        Err("close_view: it names both a terminal and a view".to_owned())
                    }
                    (None, None) => Err("close_view: it names no view".to_owned()),
                };
            }
            Asked::RenameByKey(asked::RenameByKey { terminal, to }) => {
                let terminal = terminal.ok_or("terminal: it names no terminal")?;
                return Ok(Ask::RenameByKey {
                    terminal: TerminalKey::of(&terminal).map_err(field("terminal"))?,
                    to: name(to).map_err(field("to"))?,
                });
            }
            Asked::RenameTerminal(asked::RenameTerminal { terminal, to }) => {
                Change::RenameTerminal {
                    terminal: id("terminal", terminal).map(ViewId)?,
                    to: name(to).map_err(field("to"))?,
                }
            }
            Asked::ReviveView(asked::ReviveView {}) => return Ok(Ask::ReviveView),
            Asked::SleepView(asked::SleepView { view }) => {
                return id("view", view).map(ViewId).map(Ask::SleepView);
            }
            Asked::WakeView(asked::WakeView { view }) => {
                return id("view", view).map(ViewId).map(Ask::WakeView);
            }
            Asked::MoveView(asked::MoveView { view, worktree }) => {
                let view = id("view", view).map(ViewId)?;
                let worktree = id("worktree", worktree).map(WorktreeId)?;
                return Ok(Ask::MoveView { view, worktree });
            }
            Asked::OpenVisit(asked::OpenVisit { dir, opens }) => {
                let spot = spot(&dir).map_err(field("dir"))?;
                let opens = Opens::of_api(opens).map_err(field("opens"))?;
                Change::OpenVisit {
                    dir: spot.place(),
                    opens,
                }
            }
            Asked::OpenScratch(asked::OpenScratch { dir, name, opens }) => {
                let spot = spot(&dir).map_err(field("dir"))?;
                let name = name
                    .map(|it| ProjectName::parse(&it))
                    .transpose()
                    .map_err(field("name"))?;
                let opens = Opens::of_api(opens).map_err(field("opens"))?;
                Change::OpenScratch {
                    dir: spot.place(),
                    name,
                    opens,
                }
            }
        };
        Ok(Ask::Change(change))
    }
}

impl Change {
    #[must_use]
    pub fn opens(&self) -> Option<Opens> {
        match self {
            Change::AddWorktree { opens, .. }
            | Change::Join { opens, .. }
            | Change::OpenScratch { opens, .. }
            | Change::OpenVisit { opens, .. } => Some(opens.clone()),
            Change::Start { .. } => Some(Opens::Shell),
            Change::Pull { agent, .. } => Some(Opens::first(agent.clone())),
            _ => None,
        }
    }

    #[must_use]
    pub fn kept_at_once(&self) -> bool {
        match self {
            Change::AddProject { .. }
            | Change::AddWorktree { .. }
            | Change::PrepareShip { .. }
            | Change::LogShip { .. }
            | Change::Start { .. }
            | Change::Pull { .. }
            | Change::Join { .. }
            | Change::OpenScratch { .. }
            | Change::OpenVisit { .. }
            | Change::Listed { .. }
            | Change::Rooted { .. }
            | Change::RenameProject { .. }
            | Change::RenameWorktree { .. }
            | Change::ReorderProjects { .. }
            | Change::ReorderWorktrees { .. }
            | Change::ReorderTerminals { .. }
            | Change::ForgetProject { .. }
            | Change::RenameTerminal { .. }
            | Change::SetRole { .. }
            | Change::SetAsk { .. }
            | Change::Open { .. }
            | Change::Close { .. }
            | Change::Unopen { .. } => true,
            Change::Went { .. } | Change::Swap { .. } | Change::Arrange { .. } | Change::Ran(_) => {
                false
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    NoBranch,
    Working,
    PullRequestOpen,
    ChecksFailing,
    Merged,
}

impl Stage {
    #[must_use]
    pub fn of(branch: Option<&str>, pull_request: Option<&PullRequest>) -> Stage {
        if branch.is_none() {
            return Stage::NoBranch;
        }
        let Some(pull_request) = pull_request else {
            return Stage::Working;
        };
        match (pull_request.state, pull_request.verdict()) {
            (State::Merged, _) => Stage::Merged,
            (State::Closed, _) => Stage::Working,
            (State::Open { .. }, Some(Verdict::Failing)) => Stage::ChecksFailing,
            (State::Open { .. }, Some(Verdict::Pending | Verdict::Passing) | None) => {
                Stage::PullRequestOpen
            }
        }
    }

    #[must_use]
    pub fn to_api(self) -> api::Stage {
        match self {
            Stage::NoBranch => api::Stage::NoBranch,
            Stage::Working => api::Stage::Working,
            Stage::PullRequestOpen => api::Stage::PullRequestOpen,
            Stage::ChecksFailing => api::Stage::ChecksFailing,
            Stage::Merged => api::Stage::Merged,
        }
    }

    #[must_use]
    pub fn of_api(stage: api::Stage) -> Option<Stage> {
        match stage {
            api::Stage::Unspecified => None,
            api::Stage::NoBranch => Some(Stage::NoBranch),
            api::Stage::Working => Some(Stage::Working),
            api::Stage::PullRequestOpen => Some(Stage::PullRequestOpen),
            api::Stage::ChecksFailing => Some(Stage::ChecksFailing),
            api::Stage::Merged => Some(Stage::Merged),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Seen {
    Missing,
    Unread,
    Read(Stage),
}

impl Seen {
    #[must_use]
    pub fn to_api(self) -> api::worktree::Seen {
        match self {
            Seen::Missing => api::worktree::Seen::Missing(()),
            Seen::Unread => api::worktree::Seen::Unread(()),
            Seen::Read(stage) => api::worktree::Seen::Stage(stage.to_api().into()),
        }
    }

    #[must_use]
    pub fn of_api(seen: api::worktree::Seen) -> Option<Seen> {
        match seen {
            api::worktree::Seen::Missing(()) => Some(Seen::Missing),
            api::worktree::Seen::Unread(()) => Some(Seen::Unread),
            api::worktree::Seen::Stage(stage) => {
                let stage = api::Stage::try_from(stage).ok()?;
                Some(Seen::Read(Stage::of_api(stage)?))
            }
        }
    }
}

impl Projects {
    pub fn checked(projects: Vec<Project>) -> Result<Projects, String> {
        if projects.len() > PROJECTS_MAX {
            return Err(format!("it holds over {PROJECTS_MAX} projects"));
        }
        let projects = Projects { projects };
        if projects.worktree_count() > WORKTREES_MAX {
            return Err(format!("it holds over {WORKTREES_MAX} worktrees"));
        }
        for project in &projects.projects {
            if let Holds::Clone(rows) = &project.holds {
                for (subfolder, _) in rows {
                    let _folder = project.dir.try_at(subfolder)?;
                }
            }
        }
        if projects.view_count() > VIEWS_MAX {
            return Err(format!("it holds over {VIEWS_MAX} views"));
        }
        let Projects { projects } = projects;
        let mut ids = BTreeSet::new();
        let mut names = BTreeSet::new();
        let mut main_orchestrators: usize = 0;
        for (at, project) in projects.iter().enumerate() {
            if !names.insert(project.name.as_str()) {
                return Err(format!("two projects are named {}", project.name));
            }
            let mut project_orchestrators: usize = 0;
            for worktree in project.worktrees() {
                let mut ship_logs: usize = 0;
                for terminal in worktree.layout.terminals() {
                    terminal
                        .check_ask_allowed()
                        .map_err(|why| format!("terminal {}: {why}", terminal.id()))?;
                    if terminal.is_ship_log() {
                        ship_logs += 1;
                    }
                    match terminal.role() {
                        Some(Role::ProjectOrchestrator) => project_orchestrators += 1,
                        Some(Role::MainOrchestrator) => {
                            project_orchestrators += 1;
                            main_orchestrators += 1;
                        }
                        None => {}
                    }
                }
                if ship_logs > 1 {
                    return Err(format!(
                        "worktree {} holds more than one ship log",
                        worktree.id
                    ));
                }
            }
            if project_orchestrators > 1 {
                return Err(format!(
                    "project {} holds more than one orchestrator view",
                    project.name
                ));
            }
            let worktrees = project.worktrees().map(|worktree| worktree.id.0);
            let terminals = project
                .worktrees()
                .flat_map(|worktree| worktree.layout.views().map(|view| layout::Leaf::id(view).0));
            for id in std::iter::once(project.id.0)
                .chain(worktrees)
                .chain(terminals)
            {
                if !ids.insert(id) {
                    return Err(format!("the id {id} comes twice"));
                }
            }
            if let Some(other) = projects[..at]
                .iter()
                .find(|other| dir_conflicts(other, &project.dir, project.is_persistent()))
            {
                return Err(nested(&project.dir, other));
            }
            shaped(project)?;
        }
        if main_orchestrators > 1 {
            return Err("more than one main orchestrator view is kept".to_owned());
        }
        Ok(Projects { projects })
    }

    #[must_use]
    pub fn all(&self) -> &[Project] {
        &self.projects
    }

    #[must_use]
    pub fn persistent(&self) -> Projects {
        let persistent = Projects {
            projects: self
                .projects
                .iter()
                .filter(|project| project.is_persistent())
                .cloned()
                .collect(),
        };
        Projects::kept_as(&persistent);
        persistent
    }

    pub fn folders(&self) -> impl Iterator<Item = Dir> + '_ {
        self.projects
            .iter()
            .map(|project| project.dir.clone())
            .chain(self.worktree_folders())
    }

    pub fn clones(&self) -> impl Iterator<Item = (Dir, BTreeSet<WorktreeId>)> + '_ {
        let clones = self
            .projects
            .iter()
            .filter(|project| matches!(project.holds, Holds::Clone(_) | Holds::Git(_)));
        clones.map(|project| {
            let seen = project.worktrees().map(WorktreeRef::id).collect();
            (project.dir.clone(), seen)
        })
    }

    pub fn plain(&self) -> impl Iterator<Item = Dir> + '_ {
        let plain = self
            .projects
            .iter()
            .filter(|project| matches!(project.holds, Holds::Folder(_)));
        plain.map(|project| project.dir.clone())
    }

    pub fn worktree_folders(&self) -> impl Iterator<Item = Dir> + '_ {
        self.projects
            .iter()
            .flat_map(|project| project.placed().map(|(folder, _)| folder))
    }

    #[must_use]
    pub fn alike_but_laid_out(&self, other: &Projects) -> bool {
        let Projects { projects } = self;
        let mut pairs = projects.iter().zip(&other.projects);
        projects.len() == other.projects.len()
            && pairs.all(|(one, two)| one.alike_but_laid_out(two))
    }

    pub fn clone_target(
        &self,
        root: &Dir,
        owned: Option<&OwnedFolder>,
    ) -> Result<CloneTarget, String> {
        if let Some(project) = self.projects.iter().find(|it| it.dir == *root) {
            return match project.holds {
                Holds::Clone(_) | Holds::Git(_) => Ok(CloneTarget::Existing(project.id)),
                Holds::Folder(_) | Holds::Scratch(_) | Holds::Visit(_) => {
                    Err(folder_has_one_worktree(&project.name))
                }
            };
        }
        if let Some(other) = self
            .projects
            .iter()
            .find(|other| dir_conflicts(other, root, true))
        {
            return Err(nested(root, other));
        }
        let mut owned = owned.into_iter().flat_map(OwnedFolder::folders);
        if let Some(owned) = owned.find(|it| root.below(it).is_some()) {
            return Err(holds_owned(root, owned));
        }
        if self.projects.len() >= PROJECTS_MAX {
            return Err(format!(
                "there are {PROJECTS_MAX} projects, as many as are kept"
            ));
        }
        ProjectName::of_folder(root).map_err(|why| format!("name it: {why}"))?;
        Ok(CloneTarget::New)
    }

    pub fn changed(
        &self,
        change: Change,
        owned: Option<&OwnedFolder>,
        draw: impl FnMut() -> io::Result<Id>,
    ) -> Result<(Projects, Option<Made>), Refused> {
        if let Some(dir) = self.added_at(&change)
            && let Some(other) = self
                .projects
                .iter()
                .find(|other| dir_conflicts(other, dir, true))
        {
            return Err(Refused::Nests(nested(dir, other)));
        }
        let mut owned = owned.into_iter().flat_map(OwnedFolder::folders);
        if let Some(dir) = self.added_at(&change)
            && let Some(owned) = owned.find(|it| dir.below(it).is_some())
        {
            return Err(Refused::Said(holds_owned(dir, owned)));
        }
        if let Some(why) = self.stale(&change) {
            return Err(Refused::Stale(why));
        }
        self.changed_by(change, draw).map_err(Refused::Said)
    }

    fn added_at<'a>(&self, change: &'a Change) -> Option<&'a Dir> {
        match change {
            Change::AddProject { spot, .. } => Some(spot.dir()),
            Change::PrepareShip { spot, .. }
            | Change::Start { spot, .. }
            | Change::Pull { spot, .. }
            | Change::Join { spot, .. } => self.inside(spot).is_none().then_some(spot.dir()),
            _ => None,
        }
    }

    fn inside(&self, spot: &Spot) -> Option<(ProjectId, Within)> {
        let mut nearest: Option<((usize, bool), ProjectId, Within)> = None;
        for project in &self.projects {
            let Some(within) = project.within(spot) else {
                continue;
            };
            let folder = match &within {
                Within::UnmadeGit(folder) => Some(folder.clone()),
                Within::Worktree(id) => project.folder(*id),
                Within::Unmade(_) | Within::Project => None,
            };
            let depth = folder.as_ref().unwrap_or(&project.dir).as_str().len();
            let near = (depth, matches!(within, Within::Worktree(_)));
            if nearest.as_ref().is_none_or(|(held, _, _)| near > *held) {
                nearest = Some((near, project.id, within));
            }
        }
        nearest.map(|(_, project, within)| (project, within))
    }

    fn swallower(&self, spot: &Spot) -> Option<(Dir, Plain)> {
        let (project, _) = self.inside(spot)?;
        let holding = self
            .project_of(project)
            .expect("the project a spot is inside is held");
        let plain = holding.plain()?;
        let own = if spot.is_clone() {
            spot.place()
        } else {
            spot.repository()?.clone()
        };
        let Some(below) = plain.dir.below(&own) else {
            assert!(
                !spot.is_clone(),
                "{} holds {}, a clone's spot inside it",
                plain.dir.0,
                own.0
            );
            assert!(
                own.below(&plain.dir).is_some(),
                "{} holds {}",
                own.0,
                plain.dir.0
            );
            return None;
        };
        (below != Below::OWN).then_some((own, plain))
    }

    fn stale(&self, change: &Change) -> Option<String> {
        match change {
            Change::ReorderProjects { seen, .. } => {
                stale(self.projects.iter().map(Project::id), seen, "projects")
            }
            Change::ReorderWorktrees { project, seen, .. } => {
                let project = self.projects.iter().find(|it| it.id == *project)?;
                stale(project.worktrees().map(WorktreeRef::id), seen, "worktrees")
            }
            Change::ReorderTerminals { worktree, seen, .. } => {
                let (_, worktree) = self.find(*worktree)?;
                let views = worktree.layout().views().map(layout::Leaf::id);
                stale(views, seen, "views")
            }
            _ => None,
        }
    }

    fn changed_by(
        &self,
        change: Change,
        mut draw: impl FnMut() -> io::Result<Id>,
    ) -> Result<(Projects, Option<Made>), String> {
        let mut changed = self.clone();
        let made = match change {
            Change::PrepareShip { spot, target } => Some(match target {
                ShipAt::Start => {
                    self.start_at(&mut changed, &spot, None, FirstView::ShipLog, &mut draw)?
                }
                ShipAt::Join => self.join_at(&mut changed, &spot, FirstView::ShipLog, &mut draw)?,
                ShipAt::Pull(name) => {
                    self.pull_at(&mut changed, &spot, name, FirstView::ShipLog, &mut draw)?
                }
            }),
            Change::LogShip { view } => {
                changed.logs_ship(view)?;
                None
            }
            Change::AddProject { spot, name } => {
                Some(Made::Project(changed.with_project(&spot, name, &mut draw)?))
            }
            Change::AddWorktree {
                project,
                spot,
                name,
                opens,
            } => {
                let held = self
                    .project_of(project)
                    .ok_or_else(|| unknown("project", project))?;
                let within = held.within(&spot).ok_or_else(|| held.unplaced(&spot))?;
                let made = self.landed(
                    &mut changed,
                    project,
                    within,
                    name,
                    FirstView::Terminal(opens),
                    &mut draw,
                )?;
                Some(made.ok_or_else(|| held.unplaced(&spot))?.into_made())
            }
            Change::Start { spot, name } => Some(self.start_at(
                &mut changed,
                &spot,
                name,
                FirstView::Terminal(Opens::Shell),
                &mut draw,
            )?),
            Change::Pull { spot, name, agent } => Some(self.pull_at(
                &mut changed,
                &spot,
                name,
                FirstView::Terminal(Opens::first(agent)),
                &mut draw,
            )?),
            Change::Join { spot, opens } => {
                Some(self.join_at(&mut changed, &spot, FirstView::Terminal(opens), &mut draw)?)
            }
            Change::OpenScratch { dir, name, opens } => Some(changed.open_ephemeral(
                dir,
                name,
                FirstView::Terminal(opens),
                EphemeralKind::Scratch,
                &mut draw,
            )?),
            Change::OpenVisit { dir, opens } => Some(changed.open_ephemeral(
                dir,
                None,
                FirstView::Terminal(opens),
                EphemeralKind::Visit,
                &mut draw,
            )?),
            Change::Listed { root, listed, seen } => {
                changed.worktrees_listed(&root, &listed, &seen);
                None
            }
            Change::Rooted { root, listed } => {
                changed.rooted(&root, &listed)?;
                None
            }
            Change::RenameProject { project, to } => {
                if self
                    .projects
                    .iter()
                    .any(|other| other.id != project && other.name == to)
                {
                    return Err(named_already(&to));
                }
                changed.project(project)?.name = to;
                None
            }
            Change::RenameWorktree { worktree, to } => {
                *changed.worktree_mut(worktree)?.renamed_mut() = to;
                None
            }
            Change::ReorderProjects { projects, .. } => {
                reordered(&mut changed.projects, |it| it.id, &projects, "projects")?;
                None
            }
            Change::ReorderWorktrees {
                project, worktrees, ..
            } => {
                let asked = (&worktrees, "worktrees");
                match &mut changed.project(project)?.holds {
                    Holds::Folder(own) => {
                        reordered(std::slice::from_mut(own), |it| it.id, asked.0, asked.1)?;
                    }
                    Holds::Scratch(own) | Holds::Visit(own) => {
                        reordered(std::slice::from_mut(own), |it| it.id, asked.0, asked.1)?;
                    }
                    Holds::Clone(rows) => reordered(rows, |(_, it)| it.id, asked.0, asked.1)?,
                    Holds::Git(rows) => reordered(rows, |(_, it)| it.id, asked.0, asked.1)?,
                }
                None
            }
            Change::ReorderTerminals {
                worktree,
                terminals,
                ..
            } => {
                changed.worktree_mut(worktree)?.reordered(&terminals)?;
                None
            }
            Change::ForgetProject { project } => {
                let views = changed.project(project)?.view_count();
                if views > 0 {
                    return Err(format!("project {project} holds {views} views still"));
                }
                changed.projects.retain(|it| it.id != project);
                None
            }
            Change::Went { worktree, at } => {
                let others = self.worktrees().filter(|(_, it)| it.id != worktree);
                let newest = others.filter_map(|(_, it)| it.used).max();
                let mut went = changed.worktree_mut(worktree)?;
                let last = went
                    .used()
                    .is_some_and(|used| newest.is_none_or(|newest| used > newest));
                if !last {
                    let past = || format!("no worktree is used past {USED_MILLIS_MAX} ms");
                    let at = match newest {
                        None => at,
                        Some(newest) => at.max(newest.next_millisecond().ok_or_else(past)?),
                    };
                    assert!(
                        went.used().is_none_or(|used| used < at),
                        "a stamp is never set back"
                    );
                    *went.used_mut() = Some(at);
                }
                let used = went.used().expect("a worktree gone to is used");
                if let Some(newest) = newest {
                    assert!(
                        used > newest,
                        "worktree {worktree}, gone to last, is used last"
                    );
                }
                None
            }
            Change::RenameTerminal { terminal: view, to } => {
                let layout = changed.layout_of(view)?;
                let held = self.holding_terminal(view).map(|(_, it)| it.id());
                let terminal = held.ok_or_else(|| format!("view {view} runs no terminal"))?;
                layout.terminal_mut(terminal).renamed(to);
                None
            }
            Change::SetRole {
                terminal: view,
                role,
            } => {
                let Some((worktree, held)) = self.holding_terminal(view) else {
                    return Err(format!("view {view} runs no terminal"));
                };
                let terminal = held.id();
                if let Some(role) = role {
                    if held.ask().is_some() {
                        return Err(format!("view {view} is an ask view, not an orchestrator"));
                    }
                    let (project, _) = self
                        .find(worktree.id())
                        .ok_or_else(|| format!("no worktree has the id {}", worktree.id()))?;
                    self.role_allowed(project.id(), Some(view), role)?;
                }
                let layout = changed.layout_of(view)?;
                layout.terminal_mut(terminal).set_role(role);
                None
            }
            Change::SetAsk {
                terminal: view,
                ask,
            } => {
                let Some((_, held)) = self.holding_terminal(view) else {
                    return Err(format!("view {view} runs no terminal"));
                };
                if ask.is_some() {
                    if held.role().is_some() {
                        return Err(format!("view {view} is an orchestrator, not an ask view"));
                    }
                    if held.is_ship_log() {
                        return Err(format!("view {view} is a ship's log, not an ask view"));
                    }
                }
                let terminal = held.id();
                let layout = changed.layout_of(view)?;
                layout.terminal_mut(terminal).set_ask(ask);
                None
            }
            Change::Open {
                worktree,
                view,
                placed,
                size,
            } => {
                let id = layout::Leaf::id(&view);
                if self.holds(id.0) {
                    return Err(format!("the id {id} is taken"));
                }
                if self.view_count() >= VIEWS_MAX {
                    let many = format!("there are {VIEWS_MAX} views");
                    return Err(format!("{many}, as many as are kept"));
                }
                if let Some(terminal) = view.terminal() {
                    terminal.check_ask_allowed()?;
                    if terminal.is_ship_log()
                        && self
                            .find(worktree)
                            .is_some_and(|(_, held)| held.layout().ship_log().is_some())
                    {
                        return Err(format!("worktree {worktree} already shows a ship's log"));
                    }
                }
                if let Some(role) = view.terminal().and_then(Terminal::role) {
                    let (project, _) = self
                        .find(worktree)
                        .ok_or_else(|| format!("no worktree has the id {worktree}"))?;
                    self.role_allowed(project.id(), None, role)?;
                }
                let mut target = changed.worktree_mut(worktree)?;
                target.opened(view, placed, size)?;
                target.focused(id);
                None
            }
            Change::Close { view } => {
                self.close_view(&mut changed, view)?;
                None
            }
            Change::Unopen { terminal } => {
                self.close_view(&mut changed, terminal.view())?;
                None
            }
            Change::Swap { one, other } => {
                let layout = changed.layout_of(one)?;
                if !layout.holds(other) {
                    return Err(format!("terminals {one} and {other} are in two layouts"));
                }
                layout.swapped(one, other)?;
                None
            }
            Change::Arrange { worktree, arranged } => {
                changed.worktree_mut(worktree)?.arranged_as(arranged)?;
                None
            }
            Change::Ran(ran) => {
                for Ran {
                    terminal,
                    folder,
                    runs,
                } in ran
                {
                    changed
                        .layout_of(terminal.view())?
                        .terminal_mut(terminal)
                        .ran(folder, runs);
                }
                None
            }
        };
        Projects::kept_as(&changed);
        Ok((changed, made))
    }

    pub fn revive_worktree(
        &self,
        revive: ReviveWorktree,
        draw: impl FnMut() -> io::Result<Id>,
    ) -> Result<(Projects, WorktreeId), String> {
        let ReviveWorktree {
            project,
            listed,
            subfolder,
            name,
            view,
        } = revive;
        self.revive_entry(
            project,
            &listed,
            ReviveEntry::Clone(subfolder),
            name,
            view,
            draw,
        )
    }

    pub fn revive_git_worktree(
        &self,
        revive: ReviveGitWorktree,
        draw: impl FnMut() -> io::Result<Id>,
    ) -> Result<(Projects, WorktreeId), String> {
        let ReviveGitWorktree {
            project,
            listed,
            folder,
            name,
            view,
        } = revive;
        self.revive_entry(project, &listed, ReviveEntry::Git(folder), name, view, draw)
    }

    fn revive_entry(
        &self,
        project: ProjectId,
        listed: &Listed,
        entry: ReviveEntry,
        name: Option<Name>,
        view: View,
        mut draw: impl FnMut() -> io::Result<Id>,
    ) -> Result<(Projects, WorktreeId), String> {
        let id = layout::Leaf::id(&view);
        if self.holds(id.0) {
            return Err(format!("the id {id} is taken"));
        }
        if self.view_count() >= VIEWS_MAX {
            let many = format!("there are {VIEWS_MAX} views");
            return Err(format!("{many}, as many as are kept"));
        }
        if let Some(role) = view.terminal().and_then(Terminal::role) {
            self.role_allowed(project, None, role)?;
        }
        let mut changed = self.clone();
        let (already_held, is_listed, label) = match &entry {
            ReviveEntry::Clone(subfolder) => {
                let _folder = changed.project(project)?.dir.try_at(subfolder)?;
                let held = changed.rows(project)?.iter().any(|(it, _)| it == subfolder);
                let present = listed
                    .subfolders()
                    .is_some_and(|all| all.contains(subfolder));
                (held, present, subfolder.as_str())
            }
            ReviveEntry::Git(folder) => {
                let held = changed
                    .git_rows(project)?
                    .iter()
                    .any(|(it, _)| it == folder);
                let present = listed.dirs().is_some_and(|dirs| dirs.contains(folder));
                (held, present, folder.as_str())
            }
        };
        if already_held {
            return Err(format!(
                "project {project} already holds a worktree at {label}"
            ));
        }
        if !is_listed {
            return Err(format!(
                "project {project}'s clone holds no worktree at {label}"
            ));
        }
        let made = changed.drawn_excluding(id.0, &mut draw)?;
        assert_ne!(made.0, id.0, "revived worktree and view have distinct ids");
        let mut layout = Laid::first(view);
        layout.focused(id);
        let worktree = Worktree::laid(made, name, layout);
        match entry {
            ReviveEntry::Clone(subfolder) => changed.rows(project)?.push((subfolder, worktree)),
            ReviveEntry::Git(folder) => changed.git_rows(project)?.push((folder, worktree)),
        }
        let worktrees_count = changed.worktree_count();
        assert_eq!(
            worktrees_count,
            self.worktree_count() + 1,
            "reviving a worktree adds one worktree"
        );
        assert_eq!(
            changed.view_count(),
            self.view_count() + 1,
            "reviving a worktree adds one view"
        );
        assert!(
            worktrees_count <= WORKTREES_MAX,
            "{worktrees_count} worktrees are kept, over {WORKTREES_MAX}"
        );
        Projects::kept_as(&changed);
        Ok((changed, made))
    }

    pub fn moved(
        &self,
        view: ViewId,
        to: MoveTo,
        size: Size,
        focused: bool,
        placement: MovePlacement,
        mut draw: impl FnMut() -> io::Result<Id>,
    ) -> Result<(Projects, WorktreeId), String> {
        enum Destination {
            Existing(WorktreeId),
            Unmade(ProjectId, Subfolder),
            UnmadeGit(ProjectId, Dir),
        }
        let (held_in, moved) = self
            .holding_view(view)
            .ok_or_else(|| unknown("view", view))?;
        let from = held_in.id();
        let (from_project, _) = self.find(from).ok_or_else(|| unknown("worktree", from))?;
        let from_project = from_project.id();
        let moved = moved.clone();
        let mut changed = self.clone();
        let destination = match to {
            MoveTo::Worktree(to) => Destination::Existing(to),
            MoveTo::Made { project, subfolder } => {
                let found = changed
                    .rows(project)?
                    .iter()
                    .find(|(it, _)| *it == subfolder)
                    .map(|(_, it)| it.id);
                match found {
                    Some(found) => Destination::Existing(found),
                    None => Destination::Unmade(project, subfolder),
                }
            }
            MoveTo::MadeGit { project, folder } => {
                let found = changed
                    .git_rows(project)?
                    .iter()
                    .find(|(it, _)| *it == folder)
                    .map(|(_, it)| it.id);
                match found {
                    Some(found) => Destination::Existing(found),
                    None => Destination::UnmadeGit(project, folder),
                }
            }
        };
        let dest_project = match &destination {
            Destination::Existing(to) => {
                let (project, _) = changed.find(*to).ok_or_else(|| unknown("worktree", *to))?;
                project.id()
            }
            Destination::Unmade(project, _) | Destination::UnmadeGit(project, _) => *project,
        };
        if moved.terminal().is_some_and(Terminal::is_ship_log) {
            return Err(format!("ship log {view} cannot move to another worktree"));
        }
        if let Some(role) = moved.terminal().and_then(Terminal::role) {
            if dest_project != from_project {
                return Err(format!(
                    "orchestrator terminal {view} cannot move to another project"
                ));
            }
            self.role_allowed(dest_project, Some(view), role)?;
        }
        let to = match destination {
            Destination::Existing(to) => {
                if from == to {
                    return Err(format!("view {view} is in worktree {to} already"));
                }
                let (_, target) = changed.find(to).ok_or_else(|| unknown("worktree", to))?;
                let placed = match (target.layout.laid(), placement) {
                    (None, _) => Placed::Alone,
                    (Some(_), MovePlacement::TabOnly) => Placed::Tab,
                    (Some(laid), MovePlacement::FitOrTab) => laid
                        .room_for(view, None, size)
                        .map_or(Placed::Tab, SplitAt::placed),
                };
                changed.remove_view(view)?;
                let mut landed = changed.worktree_mut(to)?;
                landed.opened(moved, placed, size)?;
                if focused {
                    landed.focused(view);
                }
                to
            }
            Destination::Unmade(project, subfolder) => {
                let _folder = changed.project(project)?.dir.try_at(&subfolder)?;
                let made = changed.drawn(&mut draw)?;
                assert_ne!(
                    made.0, view.0,
                    "moved view and new worktree have distinct ids"
                );
                changed.remove_view(view)?;
                let mut layout = Laid::first(moved);
                if focused {
                    layout.focused(view);
                }
                changed
                    .rows(project)?
                    .push((subfolder, Worktree::laid(made, None, layout)));
                let worktrees_count = changed.worktree_count();
                assert!(
                    worktrees_count <= WORKTREES_MAX,
                    "{worktrees_count} worktrees are kept, over {WORKTREES_MAX}"
                );
                made
            }
            Destination::UnmadeGit(project, folder) => {
                let made = changed.drawn(&mut draw)?;
                assert_ne!(
                    made.0, view.0,
                    "moved view and new worktree have distinct ids"
                );
                changed.remove_view(view)?;
                let mut layout = Laid::first(moved);
                if focused {
                    layout.focused(view);
                }
                changed
                    .git_rows(project)?
                    .push((folder, Worktree::laid(made, None, layout)));
                let worktrees_count = changed.worktree_count();
                assert!(
                    worktrees_count <= WORKTREES_MAX,
                    "{worktrees_count} worktrees are kept, over {WORKTREES_MAX}"
                );
                made
            }
        };
        let held_in = changed.holding_view(view).map(|(it, _)| it.id());
        assert_eq!(held_in, Some(to), "view {view} moved to worktree {to}");
        Projects::kept_as(&changed);
        Ok((changed, to))
    }

    pub fn relaid(&self, relaid: Relaid) -> Result<Projects, String> {
        let mut changed = self.clone();
        match relaid {
            Relaid::Resize {
                view,
                sides,
                growth,
                size,
            } => {
                changed
                    .layout_of(view)?
                    .resized(view, sides, growth, size)?;
            }
            Relaid::Fill { worktree, full } => {
                changed.worktree_mut(worktree)?.filled(full)?;
            }
            Relaid::Focus { view } => changed.layout_of(view)?.focused(view),
        }
        Projects::kept_as(&changed);
        let alike = self.alike_but_laid_out(&changed);
        assert!(
            alike,
            "a layout relaid holds the views it held, and the projects are as they were"
        );
        Ok(changed)
    }

    pub fn closed(&self, closing: Closing) -> Result<Projects, String> {
        let mut changed = self.clone();
        match closing {
            Closing::Worktree(worktree) => {
                enum ClosedWorktree {
                    Folder(Option<Laid>),
                    Clone(Laid),
                }
                assert!(
                    changed.projects.len() <= PROJECTS_MAX,
                    "projects stay within PROJECTS_MAX"
                );
                let closed = if let Some(at) = changed.projects.iter().position(|project| {
                    matches!(
                        &project.holds,
                        Holds::Scratch(own) | Holds::Visit(own) if own.id == worktree
                    )
                }) {
                    let removed = changed.projects.remove(at);
                    match removed.holds {
                        Holds::Scratch(own) | Holds::Visit(own) => {
                            ClosedWorktree::Clone(own.layout)
                        }
                        Holds::Folder(_) | Holds::Clone(_) | Holds::Git(_) => {
                            unreachable!("matched Scratch or Visit above")
                        }
                    }
                } else {
                    changed
                        .projects
                        .iter_mut()
                        .find_map(|project| match &mut project.holds {
                            Holds::Folder(own) if own.id == worktree => Some(
                                ClosedWorktree::Folder(std::mem::take(&mut own.layout).into_laid()),
                            ),
                            Holds::Folder(_) | Holds::Scratch(_) | Holds::Visit(_) => None,
                            Holds::Clone(rows) => {
                                assert!(
                                    rows.len() <= WORKTREES_MAX,
                                    "clone worktrees stay within WORKTREES_MAX"
                                );
                                let at = rows.iter().position(|(_, it)| it.id == worktree)?;
                                Some(ClosedWorktree::Clone(rows.remove(at).1.layout))
                            }
                            Holds::Git(rows) => {
                                assert!(
                                    rows.len() <= WORKTREES_MAX,
                                    "clone worktrees stay within WORKTREES_MAX"
                                );
                                let at = rows.iter().position(|(_, it)| it.id == worktree)?;
                                Some(ClosedWorktree::Clone(rows.remove(at).1.layout))
                            }
                        })
                        .ok_or_else(|| unknown("worktree", worktree))?
                };
                let laid = match closed {
                    ClosedWorktree::Folder(laid) => {
                        assert!(
                            changed
                                .find(worktree)
                                .is_some_and(|(_, it)| it.layout().is_empty()),
                            "a folder's worktree stays empty when closed"
                        );
                        laid
                    }
                    ClosedWorktree::Clone(laid) => {
                        assert!(
                            changed.find(worktree).is_none(),
                            "a clone's worktree goes when closed"
                        );
                        Some(laid)
                    }
                };
                for view in laid.iter().flat_map(Laid::views) {
                    let id = layout::Leaf::id(view);
                    assert!(
                        !changed.holds(id.0),
                        "view {id} goes with its worktree's layout"
                    );
                }
            }
            Closing::Project(project) => {
                let at = changed.projects.iter().position(|it| it.id == project);
                let at = at.ok_or_else(|| unknown("project", project))?;
                let closed = changed.projects.remove(at);
                let count = closed.worktrees().count();
                assert!(count <= WORKTREES_MAX, "{WORKTREES_MAX} at most");
                assert!(
                    changed.project_of(project).is_none(),
                    "project {project} is closed"
                );
                for worktree in closed.worktrees() {
                    let id = worktree.id;
                    assert!(
                        changed.find(id).is_none(),
                        "worktree {id} goes with its project"
                    );
                    for view in worktree.layout.views() {
                        let id = layout::Leaf::id(view);
                        assert!(!changed.holds(id.0), "view {id} goes with its project");
                    }
                }
            }
        }
        Projects::kept_as(&changed);
        Ok(changed)
    }

    fn open_ephemeral(
        &mut self,
        dir: Dir,
        name: Option<ProjectName>,
        first: FirstView,
        kind: EphemeralKind,
        draw: &mut impl FnMut() -> io::Result<Id>,
    ) -> Result<Made, String> {
        if let Some(existing) = self.projects.iter().find(|project| project.dir == dir) {
            return match existing.worktrees().next() {
                Some(wt) => Ok(Made::Found(wt.id)),
                None => Ok(Made::Project(existing.id)),
            };
        }
        if self.projects.len() >= PROJECTS_MAX {
            return Err(format!(
                "there are {PROJECTS_MAX} projects, as many as are kept"
            ));
        }
        if self.worktree_count() >= WORKTREES_MAX {
            let many = format!("there are {WORKTREES_MAX} worktrees");
            return Err(format!("{many}, as many as are kept"));
        }
        if self.view_count() >= VIEWS_MAX {
            return Err(format!("there are {VIEWS_MAX} views, as many as are kept"));
        }
        let taken: Vec<&str> = self
            .projects
            .iter()
            .map(|project| project.name.as_str())
            .collect();
        let base_name = match name {
            Some(name) => name,
            None => ProjectName::of_folder(&dir).map_err(|why| format!("name it: {why}"))?,
        };
        let name = base_name.free(&taken);
        let project_id = ProjectId(self.fresh(draw)?);
        let worktree_id = self.drawn_excluding(project_id.0, draw)?;
        let view_id = ViewId(self.fresh_excluding_pair(project_id.0, worktree_id.0, draw)?);
        let layout = Laid::first(first.at(dir.clone(), view_id));
        let worktree = Worktree {
            id: worktree_id,
            renamed: None,
            layout,
            used: None,
        };
        let holds = match kind {
            EphemeralKind::Scratch => Holds::Scratch(worktree),
            EphemeralKind::Visit => Holds::Visit(worktree),
        };
        self.projects.push(Project {
            id: project_id,
            name,
            dir,
            holds,
        });
        Ok(Made::Worktree(worktree_id))
    }

    fn with_project(
        &mut self,
        spot: &Spot,
        name: Option<ProjectName>,
        draw: &mut impl FnMut() -> io::Result<Id>,
    ) -> Result<ProjectId, String> {
        let dir = spot.dir().clone();
        let taken: Vec<&str> = self
            .projects
            .iter()
            .map(|project| project.name.as_str())
            .collect();
        let name = match name {
            Some(name) if taken.contains(&name.as_str()) => return Err(named_already(&name)),
            Some(name) => name,
            None => {
                let named =
                    ProjectName::of_folder(&dir).map_err(|why| format!("name it: {why}"))?;
                named.free(&taken)
            }
        };
        if self.projects.len() >= PROJECTS_MAX {
            return Err(format!(
                "there are {PROJECTS_MAX} projects, as many as are kept"
            ));
        }
        let id = ProjectId(self.fresh(draw)?);
        let holds = if spot.is_git() {
            Holds::Git(Vec::new())
        } else if spot.is_clone() {
            Holds::Clone(Vec::new())
        } else {
            Holds::Folder(Worktree::new(self.drawn(draw)?, None))
        };
        self.projects.push(Project {
            id,
            name,
            dir,
            holds,
        });
        Ok(id)
    }

    fn made_inside(
        &mut self,
        spot: &Spot,
        name: Option<ProjectName>,
        draw: &mut impl FnMut() -> io::Result<Id>,
    ) -> Result<(ProjectId, Within), String> {
        let made = self.with_project(spot, name, draw)?;
        let (place, dir) = (spot.place(), spot.dir());
        let outside = || format!("project {made}, made in {}, holds no {}", dir.0, place.0);
        self.inside(spot).ok_or_else(outside)
    }

    fn start_at(
        &self,
        changed: &mut Projects,
        spot: &Spot,
        name: Option<ProjectName>,
        first: FirstView,
        draw: &mut impl FnMut() -> io::Result<Id>,
    ) -> Result<Made, String> {
        let (project, within) = match self.inside(spot) {
            Some(found) => found,
            None => changed.made_inside(spot, name, draw)?,
        };
        let made = self.landed(changed, project, within, None, first, draw)?;
        Ok(match made {
            Some(made) => made.into_made(),
            None => match changed.project_of(project).and_then(Project::last_used) {
                Some(last) => Made::Found(last),
                None => Made::Project(project),
            },
        })
    }

    fn pull_at(
        &self,
        changed: &mut Projects,
        spot: &Spot,
        name: Name,
        first: FirstView,
        draw: &mut impl FnMut() -> io::Result<Id>,
    ) -> Result<Made, String> {
        let (project, within) = match self.inside(spot) {
            Some(found) => found,
            None => changed.made_inside(spot, None, draw)?,
        };
        if let Within::Worktree(found) = within {
            let held = changed
                .project_of(project)
                .ok_or_else(|| unknown("project", project))?;
            let place = spot.place();
            if held.folder(found).as_ref() != Some(&place) {
                let plain = held.plain();
                let plain = plain.expect("a clone's worktree is at the folder pulled");
                return Err(held_by_folder(&place, &plain));
            }
        }

        let made = self.landed(changed, project, within, Some(name), first, draw)?;
        let held = changed
            .project_of(project)
            .ok_or_else(|| unknown("project", project))?;
        Ok(made.ok_or_else(|| held.unplaced(spot))?.into_made())
    }

    fn join_at(
        &self,
        changed: &mut Projects,
        spot: &Spot,
        first: FirstView,
        draw: &mut impl FnMut() -> io::Result<Id>,
    ) -> Result<Made, String> {
        if let Some((own, plain)) = self.swallower(spot) {
            return Err(held_by_folder(&own, &plain));
        }
        let (project, within) = match self.inside(spot) {
            Some(found) => found,
            None => changed.made_inside(spot, None, draw)?,
        };
        let made = self.landed(changed, project, within, None, first, draw)?;
        let held = changed
            .project_of(project)
            .ok_or_else(|| unknown("project", project))?;
        let joined = made.ok_or_else(|| held.unplaced(spot))?;
        let at = held
            .folder(joined.id())
            .expect("a joined worktree has a folder");
        if spot.is_clone() {
            assert_eq!(
                at,
                spot.place(),
                "a clone's worktree is joined at its folder"
            );
        } else if let Some(top) = spot.repository() {
            assert!(
                top.nests(&at),
                "{} is joined at {}, in its repository",
                top.0,
                at.0
            );
        }
        Ok(joined.into_made())
    }

    fn landed(
        &self,
        changed: &mut Projects,
        project: ProjectId,
        within: Within,
        name: Option<Name>,
        first: FirstView,
        draw: &mut impl FnMut() -> io::Result<Id>,
    ) -> Result<Option<Landed>, String> {
        match within {
            Within::Worktree(found) => {
                changed.named(found, name)?;
                assert!(
                    changed.find(found).is_some(),
                    "a worktree landed on is held"
                );
                if self.find(found).is_some() {
                    Ok(Some(Landed::Found(found)))
                } else {
                    changed.first_opened_folder(found, first, draw)?;
                    assert!(
                        changed
                            .find(found)
                            .is_some_and(|(_, it)| !it.layout().is_empty()),
                        "a newly opened folder worktree holds its first view"
                    );
                    Ok(Some(Landed::Worktree(found)))
                }
            }
            Within::Unmade(subfolder) => {
                let made = changed.worktree_made(
                    project,
                    &subfolder,
                    name,
                    false,
                    |folder, view| first.at(folder, view),
                    draw,
                )?;
                assert!(
                    changed.find(made).is_some(),
                    "a newly made worktree is held"
                );
                Ok(Some(Landed::Worktree(made)))
            }
            Within::UnmadeGit(folder) => {
                let made = changed.worktree_made_git(
                    project,
                    &folder,
                    name,
                    false,
                    |dir, view| first.at(dir, view),
                    draw,
                )?;
                assert!(
                    changed.find(made).is_some(),
                    "a newly made worktree is held"
                );
                Ok(Some(Landed::Worktree(made)))
            }
            Within::Project => Ok(None),
        }
    }

    fn worktree_made(
        &mut self,
        project: ProjectId,
        subfolder: &Subfolder,
        name: Option<Name>,
        focused: bool,
        first: impl FnOnce(Dir, ViewId) -> View,
        draw: &mut impl FnMut() -> io::Result<Id>,
    ) -> Result<WorktreeId, String> {
        let folder = self.project(project)?.dir.try_at(subfolder)?;
        let rows = self.rows(project)?;
        assert!(
            !rows.iter().any(|(it, _)| it == subfolder),
            "worktree_made is called only for an unmade subfolder"
        );
        let made = self.drawn(draw)?;
        if self.view_count() >= VIEWS_MAX {
            return Err(format!("there are {VIEWS_MAX} views, as many as are kept"));
        }
        let view = ViewId(self.fresh_excluding(made.0, draw)?);
        assert_ne!(
            made.0, view.0,
            "a new worktree and its first view have distinct ids"
        );
        let mut layout = Laid::first(first(folder, view));
        if focused {
            layout.focused(view);
        }
        self.rows(project)?
            .push((subfolder.clone(), Worktree::laid(made, name, layout)));
        let count = self.worktree_count();
        assert!(
            count <= WORKTREES_MAX,
            "{count} worktrees are kept, over {WORKTREES_MAX}"
        );
        let views_count = self.view_count();
        assert!(
            views_count <= VIEWS_MAX,
            "{views_count} views are kept, over {VIEWS_MAX}"
        );
        Ok(made)
    }

    fn worktree_made_git(
        &mut self,
        project: ProjectId,
        folder: &Dir,
        name: Option<Name>,
        focused: bool,
        first: impl FnOnce(Dir, ViewId) -> View,
        draw: &mut impl FnMut() -> io::Result<Id>,
    ) -> Result<WorktreeId, String> {
        let rows = self.git_rows(project)?;
        assert!(
            !rows.iter().any(|(it, _)| it == folder),
            "worktree_made_git is called only for an unmade folder"
        );
        let made = self.drawn(draw)?;
        if self.view_count() >= VIEWS_MAX {
            return Err(format!("there are {VIEWS_MAX} views, as many as are kept"));
        }
        let view = ViewId(self.fresh_excluding(made.0, draw)?);
        assert_ne!(
            made.0, view.0,
            "a new worktree and its first view have distinct ids"
        );
        let mut layout = Laid::first(first(folder.clone(), view));
        if focused {
            layout.focused(view);
        }
        self.git_rows(project)?
            .push((folder.clone(), Worktree::laid(made, name, layout)));
        let count = self.worktree_count();
        assert!(
            count <= WORKTREES_MAX,
            "{count} worktrees are kept, over {WORKTREES_MAX}"
        );
        let views_count = self.view_count();
        assert!(
            views_count <= VIEWS_MAX,
            "{views_count} views are kept, over {VIEWS_MAX}"
        );
        Ok(made)
    }

    fn first_opened_folder(
        &mut self,
        worktree: WorktreeId,
        first: FirstView,
        draw: &mut impl FnMut() -> io::Result<Id>,
    ) -> Result<(), String> {
        if self.view_count() >= VIEWS_MAX {
            return Err(format!("there are {VIEWS_MAX} views, as many as are kept"));
        }
        let view = ViewId(self.fresh(draw)?);
        let (folder, own) = self
            .projects
            .iter_mut()
            .find_map(|project| match &mut project.holds {
                Holds::Folder(own) if own.id == worktree => Some((project.dir.clone(), own)),
                Holds::Folder(_)
                | Holds::Clone(_)
                | Holds::Git(_)
                | Holds::Scratch(_)
                | Holds::Visit(_) => None,
            })
            .expect("a newly made folder worktree is held by its folder");
        assert!(
            own.layout.is_empty(),
            "worktree {worktree} is made with no view yet"
        );
        own.layout = Layout::first(first.at(folder, view));
        assert!(
            own.layout.holds(view),
            "newly opened folder worktree holds its first view"
        );
        Ok(())
    }

    fn named(&mut self, worktree: WorktreeId, name: Option<Name>) -> Result<(), String> {
        let mut row = self.worktree_mut(worktree)?;
        let renamed = row.renamed_mut();
        if renamed.is_none() {
            *renamed = name;
        }
        Ok(())
    }

    fn drawn(&self, draw: &mut impl FnMut() -> io::Result<Id>) -> Result<WorktreeId, String> {
        if self.worktree_count() >= WORKTREES_MAX {
            let many = format!("there are {WORKTREES_MAX} worktrees");
            return Err(format!("{many}, as many as are kept"));
        }
        self.fresh(draw).map(WorktreeId)
    }

    fn drawn_excluding(
        &self,
        excluded: Id,
        draw: &mut impl FnMut() -> io::Result<Id>,
    ) -> Result<WorktreeId, String> {
        if self.worktree_count() >= WORKTREES_MAX {
            let many = format!("there are {WORKTREES_MAX} worktrees");
            return Err(format!("{many}, as many as are kept"));
        }
        self.fresh_excluding(excluded, draw).map(WorktreeId)
    }

    fn fresh_excluding(
        &self,
        excluded: Id,
        draw: &mut impl FnMut() -> io::Result<Id>,
    ) -> Result<Id, String> {
        for _ in 0..FRESH_TRIES {
            let candidate = draw().map_err(|error| format!("no id is drawn: {error}"))?;
            if candidate != excluded && !self.holds(candidate) {
                return Ok(candidate);
            }
        }
        Err(format!("{FRESH_TRIES} ids drawn were all taken"))
    }

    fn fresh_excluding_pair(
        &self,
        first: Id,
        second: Id,
        draw: &mut impl FnMut() -> io::Result<Id>,
    ) -> Result<Id, String> {
        for _ in 0..FRESH_TRIES {
            let candidate = draw().map_err(|error| format!("no id is drawn: {error}"))?;
            if candidate != first && candidate != second && !self.holds(candidate) {
                return Ok(candidate);
            }
        }
        Err(format!("{FRESH_TRIES} ids drawn were all taken"))
    }

    fn rows(
        &mut self,
        project: ProjectId,
    ) -> Result<&mut Vec<(Subfolder, Worktree<Laid>)>, String> {
        let held = self.project(project)?;
        match &mut held.holds {
            Holds::Clone(rows) => Ok(rows),
            Holds::Folder(_) | Holds::Git(_) | Holds::Scratch(_) | Holds::Visit(_) => {
                let (name, dir) = (held.name.as_str(), &held.dir.0);
                Err(format!(
                    "project {name} in {dir} is a folder, which holds no worktree"
                ))
            }
        }
    }

    fn git_rows(&mut self, project: ProjectId) -> Result<&mut Vec<(Dir, Worktree<Laid>)>, String> {
        let held = self.project(project)?;
        match &mut held.holds {
            Holds::Git(rows) => Ok(rows),
            Holds::Folder(_) | Holds::Clone(_) | Holds::Scratch(_) | Holds::Visit(_) => {
                let (name, dir) = (held.name.as_str(), &held.dir.0);
                Err(format!(
                    "project {name} in {dir} is no git clone, which holds no linked worktree"
                ))
            }
        }
    }

    fn worktrees_listed(&mut self, root: &Dir, listed: &Listed, seen: &BTreeSet<WorktreeId>) {
        let held = |worktree: &Worktree<Laid>| worktree.layout.terminals().count();
        let Some(project) = self.projects.iter_mut().find(|it| it.dir == *root) else {
            return;
        };
        match &mut project.holds {
            Holds::Clone(rows) => {
                let Some(subfolders) = listed.subfolders() else {
                    return;
                };
                let terminals: usize = rows.iter().map(|(_, it)| held(it)).sum();
                rows.retain(|(subfolder, it)| {
                    !seen.contains(&it.id) || subfolders.contains(subfolder) || held(it) > 0
                });
                let kept: usize = rows.iter().map(|(_, it)| held(it)).sum();
                assert_eq!(kept, terminals, "a listing of worktrees drops no terminal");
            }
            Holds::Git(rows) => {
                let Some(dirs) = listed.dirs() else {
                    return;
                };
                let terminals: usize = rows.iter().map(|(_, it)| held(it)).sum();
                rows.retain(|(dir, it)| {
                    !seen.contains(&it.id) || dirs.contains(dir) || held(it) > 0
                });
                let kept: usize = rows.iter().map(|(_, it)| held(it)).sum();
                assert_eq!(kept, terminals, "a listing of worktrees drops no terminal");
            }
            Holds::Folder(_) | Holds::Scratch(_) | Holds::Visit(_) => {}
        }
    }

    fn rooted(&mut self, root: &Dir, listed: &Listed) -> Result<(), String> {
        let Some(project) = self.projects.iter_mut().find(|it| it.dir == *root) else {
            return Ok(());
        };
        let Holds::Folder(own) = &project.holds else {
            return Ok(());
        };
        if let Some(dirs) = listed.dirs() {
            if !dirs.contains(root) {
                return Ok(());
            }
            let views = project.view_count();
            let rows: Vec<(Dir, Worktree<Laid>)> = own
                .clone()
                .into_laid()
                .into_iter()
                .map(|laid| (root.clone(), laid))
                .collect();
            project.holds = Holds::Git(rows);
            assert_eq!(
                project.view_count(),
                views,
                "a folder rooted keeps every view"
            );
            assert_eq!(
                project.worktrees().count(),
                usize::from(views > 0),
                "its own, if it holds any"
            );
            return Ok(());
        }
        let Some(subfolders) = listed.subfolders().filter(|all| !all.is_empty()) else {
            return Ok(());
        };
        let mut best: Option<(usize, Reverse<usize>, &Subfolder)> = None;
        let mut first_error: Option<String> = None;
        for (at, subfolder) in subfolders.iter().enumerate() {
            let folder = match root.try_at(subfolder) {
                Ok(folder) => folder,
                Err(why) => {
                    first_error.get_or_insert(why);
                    continue;
                }
            };
            let held = own
                .layout
                .terminals()
                .filter(|it| folder.below(it.folder()).is_some())
                .count();
            if best.is_none_or(|(best_held, best_at, _)| (held, Reverse(at)) > (best_held, best_at))
            {
                best = Some((held, Reverse(at), subfolder));
            }
        }
        let Some((_, _, home)) = best else {
            return Err(
                first_error.expect("a non-empty listing with no fitting subfolder failed try_at")
            );
        };
        let views = project.view_count();
        let rows: Vec<(Subfolder, Worktree<Laid>)> = own
            .clone()
            .into_laid()
            .into_iter()
            .map(|laid| (home.clone(), laid))
            .collect();
        project.holds = Holds::Clone(rows);
        assert_eq!(
            project.view_count(),
            views,
            "a folder rooted keeps every view"
        );
        assert_eq!(
            project.worktrees().count(),
            usize::from(views > 0),
            "its own, if it holds any"
        );
        Ok(())
    }

    fn kept_as(changed: &Projects) {
        assert_eq!(
            Projects::checked(changed.projects.clone()).as_ref(),
            Ok(changed)
        );
    }

    pub fn fresh(&self, draw: &mut impl FnMut() -> io::Result<Id>) -> Result<Id, String> {
        for _ in 0..FRESH_TRIES {
            let id = draw().map_err(|error| format!("no id is drawn: {error}"))?;
            if !self.holds(id) {
                return Ok(id);
            }
        }
        Err(format!("{FRESH_TRIES} ids drawn were all taken"))
    }

    pub fn fresh_terminal(
        &self,
        draw: &mut impl FnMut() -> io::Result<Id>,
    ) -> Result<TerminalViewId, String> {
        self.fresh(draw)
            .map(|id| TerminalViewId::new(ViewId::new(id)))
    }

    fn worktree_count(&self) -> usize {
        self.projects
            .iter()
            .map(|project| project.worktrees().count())
            .sum()
    }

    fn view_count(&self) -> usize {
        self.worktrees()
            .map(|(_, worktree)| worktree.layout.len())
            .sum()
    }

    pub fn worktrees(&self) -> impl Iterator<Item = (&Project, WorktreeRef<'_>)> {
        self.projects
            .iter()
            .flat_map(|project| project.worktrees().map(move |it| (project, it)))
    }

    #[must_use]
    pub fn project_of(&self, project: ProjectId) -> Option<&Project> {
        self.projects.iter().find(|it| it.id == project)
    }

    #[must_use]
    pub fn find(&self, worktree: WorktreeId) -> Option<(&Project, WorktreeRef<'_>)> {
        self.worktrees().find(|(_, it)| it.id == worktree)
    }

    #[must_use]
    pub fn home(&self, terminal: TerminalViewId, spot: &Spot) -> Option<MoveTo> {
        let (from, held) = self.holding_terminal(terminal.view())?;
        if held.role().is_some() || held.is_ship_log() {
            return None;
        }
        let (project, _) = self.find(from.id)?;
        if project.folder(from.id).as_ref() == Some(&spot.place()) {
            return None;
        }
        match self.inside(spot) {
            Some((_, Within::Worktree(home))) if home != from.id => Some(MoveTo::Worktree(home)),
            Some((project, Within::Unmade(subfolder))) => Some(MoveTo::Made { project, subfolder }),
            Some((project, Within::UnmadeGit(folder))) => Some(MoveTo::MadeGit { project, folder }),
            Some((_, Within::Worktree(_) | Within::Project)) | None => None,
        }
    }

    #[must_use]
    pub fn holding_view(&self, view: ViewId) -> Option<(WorktreeRef<'_, &Laid>, &View)> {
        self.worktrees().find_map(|(_, worktree)| {
            let laid = worktree.laid()?;
            let held = laid.layout.get(view)?;
            Some((laid, held))
        })
    }

    #[must_use]
    pub fn holding_terminal(
        &self,
        terminal: ViewId,
    ) -> Option<(WorktreeRef<'_, &Laid>, &Terminal)> {
        let (worktree, view) = self.holding_view(terminal)?;
        Some((worktree, view.terminal()?))
    }

    pub fn terminals(&self) -> impl Iterator<Item = (WorktreeRef<'_>, &Terminal)> {
        self.worktrees()
            .flat_map(|(_, worktree)| worktree.layout.terminals().map(move |it| (worktree, it)))
    }

    #[must_use]
    pub fn project_named(&self, name: &str) -> Option<&Project> {
        self.projects
            .iter()
            .find(|project| project.name.as_str() == name)
    }

    #[must_use]
    pub fn project_at(&self, dir: &Dir) -> Option<&Project> {
        self.projects.iter().find(|project| project.dir == *dir)
    }

    #[must_use]
    pub fn project_holding(&self, spot: &Spot) -> Option<&Project> {
        let (project, _) = self.inside(spot)?;
        self.project_of(project)
    }

    #[must_use]
    pub fn orchestrator_in(&self, project: ProjectId) -> Option<(WorktreeId, &Terminal)> {
        let project = self.project_of(project)?;
        project.worktrees().find_map(|worktree| {
            worktree
                .layout
                .terminals()
                .find(|terminal| terminal.role().is_some())
                .map(|terminal| (worktree.id(), terminal))
        })
    }

    #[must_use]
    pub fn main_orchestrator(&self) -> Option<(&Project, WorktreeId, &Terminal)> {
        self.projects.iter().find_map(|project| {
            project.worktrees().find_map(|worktree| {
                worktree
                    .layout
                    .terminals()
                    .find(|terminal| terminal.role() == Some(Role::MainOrchestrator))
                    .map(|terminal| (project, worktree.id(), terminal))
            })
        })
    }

    pub fn orchestrators(&self) -> impl Iterator<Item = (&Project, WorktreeId, &Terminal, Role)> {
        self.projects.iter().flat_map(|project| {
            project.worktrees().flat_map(move |worktree| {
                worktree.layout.terminals().filter_map(move |terminal| {
                    let role = terminal.role()?;
                    Some((project, worktree.id(), terminal, role))
                })
            })
        })
    }

    fn role_allowed(
        &self,
        project: ProjectId,
        updating: Option<ViewId>,
        role: Role,
    ) -> Result<(), String> {
        let same_project = self.project_of(project).and_then(|held| {
            held.worktrees().find_map(|worktree| {
                worktree.layout.terminals().find(|terminal| {
                    terminal.role().is_some() && Some(terminal.id().view()) != updating
                })
            })
        });
        if same_project.is_some() {
            let name = self
                .project_of(project)
                .map_or("this project", |held| held.name.as_str());
            return Err(format!("project {name} already holds an orchestrator view"));
        }
        if role == Role::MainOrchestrator
            && let Some((_, _, existing)) = self.main_orchestrator()
            && Some(existing.id().view()) != updating
        {
            return Err("lune already holds a main orchestrator view".to_owned());
        }
        Ok(())
    }

    #[must_use]
    pub fn holds(&self, id: Id) -> bool {
        self.projects.iter().any(|project| {
            project.id.0 == id
                || project
                    .worktrees()
                    .any(|worktree| worktree.id.0 == id || worktree.layout.holds(ViewId(id)))
        })
    }

    fn close_view(&self, changed: &mut Projects, view: ViewId) -> Result<(), String> {
        assert_eq!(
            self.projects.len(),
            changed.projects.len(),
            "closing a view starts from the current projects"
        );
        changed.remove_view(view)?;
        assert!(!changed.holds(view.0), "view {view} left its layout");
        Ok(())
    }

    fn remove_view(&mut self, view: ViewId) -> Result<(), String> {
        assert!(
            self.projects.len() <= PROJECTS_MAX,
            "projects stay within PROJECTS_MAX"
        );
        if let Some(at) = self.projects.iter().position(|project| {
            matches!(
                &project.holds,
                Holds::Scratch(own) | Holds::Visit(own) if own.layout.holds(view)
            )
        }) {
            let project = self.projects.remove(at);
            let Project {
                id,
                name,
                dir,
                holds,
            } = project;
            let (is_scratch, own) = match holds {
                Holds::Scratch(own) => (true, own),
                Holds::Visit(own) => (false, own),
                Holds::Folder(_) | Holds::Clone(_) | Holds::Git(_) => {
                    unreachable!("matched Scratch or Visit above")
                }
            };
            let Worktree {
                id: wt_id,
                renamed,
                layout,
                used,
            } = own;
            match layout.closed(view) {
                view::Closed::Last => {
                    return Ok(());
                }
                view::Closed::Kept { laid, .. } => {
                    let wt = Worktree {
                        id: wt_id,
                        renamed,
                        layout: laid,
                        used,
                    };
                    let holds = if is_scratch {
                        Holds::Scratch(wt)
                    } else {
                        Holds::Visit(wt)
                    };
                    self.projects.insert(
                        at,
                        Project {
                            id,
                            name,
                            dir,
                            holds,
                        },
                    );
                    return Ok(());
                }
            }
        }
        let outcome = self
            .projects
            .iter_mut()
            .find_map(|project| match &mut project.holds {
                Holds::Folder(own) => {
                    if own.layout.holds(view) {
                        own.layout.closed(view);
                        Some(RemovedFrom::Folder)
                    } else {
                        None
                    }
                }
                Holds::Scratch(_) | Holds::Visit(_) => None,
                Holds::Clone(rows) => remove_view_from_rows(rows, view),
                Holds::Git(rows) => remove_view_from_rows(rows, view),
            });
        let outcome = outcome.ok_or_else(|| unknown("view", view))?;
        if let RemovedFrom::CloneRemoved(removed) = outcome {
            assert!(
                self.find(removed).is_none(),
                "a clone's worktree goes with its last view"
            );
        }
        assert!(!self.holds(view.0), "view {view} left its layout");
        Ok(())
    }

    fn logs_ship(&mut self, view: ViewId) -> Result<(), String> {
        let (held_in, held) = self
            .holding_view(view)
            .ok_or_else(|| format!("no layout holds the view {view}"))?;
        if held_in.layout().as_layout().ship_log().is_some() {
            return Err(format!("the worktree of view {view} shows a ship's log"));
        }
        let folder = match held {
            View::Welcome(_) => self.folder_of(held_in.id()),
            View::Terminal(step) if step.role().is_none() => self.folder_of(held_in.id()),
            View::Terminal(_)
            | View::Review(_)
            | View::Findings(_)
            | View::Dashboard(_)
            | View::File { .. }
            | View::Board(_) => {
                return Err(format!("view {view} cannot show a ship's log"));
            }
        };
        let folder = folder.ok_or_else(|| format!("view {view} has no worktree folder"))?;
        let log = Terminal::ship_log(TerminalViewId::new(view), folder);
        self.layout_of(view)?.turned(View::Terminal(log));
        Ok(())
    }

    fn folder_of(&self, worktree: WorktreeId) -> Option<Dir> {
        let (project, _) = self.find(worktree)?;
        project.folder(worktree)
    }

    fn layout_of(&mut self, view: ViewId) -> Result<&mut Laid, String> {
        assert!(
            self.projects.len() <= PROJECTS_MAX,
            "projects stay within PROJECTS_MAX"
        );
        for project in &mut self.projects {
            match &mut project.holds {
                Holds::Folder(own) => {
                    if let Some(laid) = own.layout.laid_mut()
                        && laid.holds(view)
                    {
                        return Ok(laid);
                    }
                }
                Holds::Scratch(own) | Holds::Visit(own) => {
                    if own.layout.holds(view) {
                        return Ok(&mut own.layout);
                    }
                }
                Holds::Clone(rows) => {
                    assert!(
                        rows.len() <= WORKTREES_MAX,
                        "clone worktrees stay within WORKTREES_MAX"
                    );
                    if let Some((_, row)) = rows.iter_mut().find(|(_, it)| it.layout.holds(view)) {
                        return Ok(&mut row.layout);
                    }
                }
                Holds::Git(rows) => {
                    assert!(
                        rows.len() <= WORKTREES_MAX,
                        "clone worktrees stay within WORKTREES_MAX"
                    );
                    if let Some((_, row)) = rows.iter_mut().find(|(_, it)| it.layout.holds(view)) {
                        return Ok(&mut row.layout);
                    }
                }
            }
        }
        Err(unknown("terminal", view))
    }

    fn project(&mut self, id: ProjectId) -> Result<&mut Project, String> {
        let project = self.projects.iter_mut().find(|project| project.id == id);
        project.ok_or_else(|| unknown("project", id))
    }

    fn worktree_mut(&mut self, id: WorktreeId) -> Result<WorktreeMut<'_>, String> {
        assert!(
            self.projects.len() <= PROJECTS_MAX,
            "projects stay within PROJECTS_MAX"
        );
        for project in &mut self.projects {
            match &mut project.holds {
                Holds::Folder(own) if own.id == id => return Ok(WorktreeMut::Folder(own)),
                Holds::Scratch(own) | Holds::Visit(own) if own.id == id => {
                    return Ok(WorktreeMut::Clone(own));
                }
                Holds::Folder(_) | Holds::Scratch(_) | Holds::Visit(_) => {}
                Holds::Clone(rows) => {
                    assert!(
                        rows.len() <= WORKTREES_MAX,
                        "clone worktrees stay within WORKTREES_MAX"
                    );
                    if let Some((_, row)) = rows.iter_mut().find(|(_, it)| it.id == id) {
                        return Ok(WorktreeMut::Clone(row));
                    }
                }
                Holds::Git(rows) => {
                    assert!(
                        rows.len() <= WORKTREES_MAX,
                        "clone worktrees stay within WORKTREES_MAX"
                    );
                    if let Some((_, row)) = rows.iter_mut().find(|(_, it)| it.id == id) {
                        return Ok(WorktreeMut::Clone(row));
                    }
                }
            }
        }
        Err(unknown("worktree", id))
    }
}

fn dir_conflicts(one: &Project, dir: &Dir, is_persistent: bool) -> bool {
    if one.is_persistent() && is_persistent {
        one.dir.nests(dir)
    } else {
        one.dir == *dir
    }
}

fn shaped(project: &Project) -> Result<(), String> {
    match &project.holds {
        Holds::Folder(_) | Holds::Scratch(_) | Holds::Visit(_) => Ok(()),
        Holds::Clone(rows) => {
            let mut subfolders = BTreeSet::new();
            for (subfolder, _) in rows {
                if !subfolders.insert(subfolder) {
                    let (folder, name) = (project.dir.at(subfolder), project.name.as_str());
                    return Err(format!(
                        "{} holds two of project {name}'s worktrees",
                        folder.0
                    ));
                }
            }
            Ok(())
        }
        Holds::Git(rows) => {
            let mut dirs = BTreeSet::new();
            for (folder, _) in rows {
                if !dirs.insert(folder) {
                    let name = project.name.as_str();
                    return Err(format!(
                        "{} holds two of project {name}'s worktrees",
                        folder.0
                    ));
                }
            }
            Ok(())
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refused {
    Nests(String),
    Stale(String),
    Said(String),
}

impl fmt::Display for Refused {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refused::Nests(why) | Refused::Stale(why) | Refused::Said(why) => {
                formatter.write_str(why)
            }
        }
    }
}

fn named_already(name: &ProjectName) -> String {
    format!("a project is named {name} already")
}

fn holds_owned(dir: &Dir, owned: &Dir) -> String {
    format!(
        "{} holds {}, where lune keeps clones, and so is no project's",
        dir.0, owned.0
    )
}

fn nested(dir: &Dir, other: &Project) -> String {
    let (other_dir, name) = (&other.dir.0, other.name.as_str());
    if *dir == other.dir {
        return format!("{} is project {name}'s folder already", dir.0);
    }
    if other.dir.below(dir).is_some() {
        return format!("{} is inside {other_dir}, project {name}'s folder", dir.0);
    }
    format!("{} holds {other_dir}, project {name}'s folder", dir.0)
}

#[must_use]
pub fn folder_has_one_worktree(name: impl fmt::Display) -> String {
    format!("{name} is a folder, and its own is its one worktree")
}

#[must_use]
pub fn held_by_folder(place: &Dir, folder: &Plain) -> String {
    let Plain { dir, name } = folder;
    assert!(dir.below(place).is_some(), "{} holds {}", dir.0, place.0);
    let one = folder_has_one_worktree(name);
    format!(
        "{} is in {}, project {name}'s folder; {one}",
        place.0, dir.0
    )
}

enum ReviveEntry {
    Clone(Subfolder),
    Git(Dir),
}

enum RemovedFrom {
    Folder,
    CloneKept,
    CloneRemoved(WorktreeId),
}

fn remove_view_from_rows<K>(
    rows: &mut Vec<(K, Worktree<Laid>)>,
    view: ViewId,
) -> Option<RemovedFrom> {
    assert!(
        rows.len() <= WORKTREES_MAX,
        "clone worktrees stay within WORKTREES_MAX"
    );
    let at = rows.iter().position(|(_, row)| row.layout.holds(view))?;
    let (key, row) = rows.remove(at);
    let Worktree {
        id,
        renamed,
        layout,
        used,
    } = row;
    match layout.closed(view) {
        view::Closed::Last => Some(RemovedFrom::CloneRemoved(id)),
        view::Closed::Kept { laid, .. } => {
            rows.insert(
                at,
                (
                    key,
                    Worktree {
                        id,
                        renamed,
                        layout: laid,
                        used,
                    },
                ),
            );
            Some(RemovedFrom::CloneKept)
        }
    }
}

fn unknown(what: &str, id: impl fmt::Display) -> String {
    format!("no {what} has the id {id}")
}

fn stale<I: Eq + Copy>(kept: impl Iterator<Item = I>, seen: &[I], kind: &str) -> Option<String> {
    let fresh = kept.eq(seen.iter().copied());
    (!fresh).then(|| format!("the {kind} kept are not in the order seen: they changed since"))
}

fn reordered<T, I: Ord + Copy>(
    items: &mut [T],
    id: impl Fn(&T) -> I,
    wanted: &[I],
    kind: &str,
) -> Result<(), String> {
    let mut kept: Vec<I> = items.iter().map(&id).collect();
    let mut asked = wanted.to_vec();
    kept.sort_unstable();
    asked.sort_unstable();
    assert!(
        kept.windows(2).all(|pair| pair[0] < pair[1]),
        "the {kind} kept have no id twice"
    );
    if kept != asked {
        return Err(format!("the {kind} asked for are not the {kind} kept"));
    }
    items.sort_by_key(|it| wanted.iter().position(|wanted| *wanted == id(it)));
    assert!(
        items.iter().map(&id).eq(wanted.iter().copied()),
        "the {kind} are as asked"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use lune_protocol::github::{Checks, PullPage};

    use super::*;

    fn add_in(project: ProjectId, spot: Spot) -> Change {
        Change::AddWorktree {
            project,
            spot,
            name: None,
            opens: Opens::Shell,
        }
    }

    fn add_named(project: ProjectId, spot: Spot, name: Option<Name>) -> Change {
        Change::AddWorktree {
            project,
            spot,
            name,
            opens: Opens::Shell,
        }
    }

    fn starting(spot: Spot) -> Change {
        Change::Start { spot, name: None }
    }

    fn joining(spot: Spot) -> Change {
        Change::Join {
            spot,
            opens: Opens::Shell,
        }
    }

    fn dir(text: &str) -> Dir {
        Dir::parse(text).unwrap()
    }

    fn name(text: &str) -> Name {
        Name::parse(text).unwrap()
    }

    fn project_name(text: &str) -> ProjectName {
        ProjectName::parse(text).unwrap()
    }

    fn counting() -> impl FnMut() -> io::Result<Id> {
        let mut next = 0;
        move || {
            next += 1;
            Ok(Id::of(next).unwrap())
        }
    }

    fn refused(projects: &Projects, change: Change) -> Result<(Projects, Option<Made>), Refused> {
        let mut drawn = counting();
        let taken = |id: &Id| projects.holds(*id);
        projects.changed(change, None, || {
            loop {
                let id = drawn()?;
                if !taken(&id) {
                    return Ok(id);
                }
            }
        })
    }

    fn change(projects: &Projects, change: Change) -> Result<(Projects, Option<Made>), String> {
        refused(projects, change).map_err(|refused| refused.to_string())
    }

    fn add(projects: &mut Projects, change_of: Change) -> Made {
        let (changed, made) = change(projects, change_of).unwrap();
        *projects = changed;
        made.unwrap()
    }

    fn folder(at: &str) -> Spot {
        Spot::in_folder(dir(at), None)
    }

    fn tree(at: &str) -> Subfolder {
        Subfolder::parse(at).unwrap()
    }

    fn listing(at: &[&str]) -> Listed {
        Listed::of(at.iter().copied().map(tree).collect()).unwrap()
    }

    fn spot_at(root: &str, at: &str) -> Spot {
        Spot::in_clone(dir(root), listing(&[at]), Some(tree(at)))
    }

    fn clone_of(root: &str, subfolders: &[&str]) -> Spot {
        Spot::in_clone(dir(root), listing(subfolders), None)
    }

    fn is_clone(project: &Project) -> bool {
        matches!(project.holds(), Holds::Clone(_))
    }

    fn added(projects: &mut Projects, spot: Spot) -> ProjectId {
        let Made::Project(made) = add(projects, Change::AddProject { spot, name: None }) else {
            panic!("an added project is made");
        };
        made
    }

    fn project(projects: &mut Projects, at: &str) -> ProjectId {
        added(projects, folder(at))
    }

    fn clone(projects: &mut Projects, root: &str, subfolders: &[&str]) -> ProjectId {
        let made = added(projects, clone_of(root, subfolders));
        assert_eq!(
            projects.project_of(made).unwrap().worktrees().count(),
            0,
            "none is opened"
        );
        for subfolder in subfolders.iter().copied().collect::<BTreeSet<_>>() {
            add(projects, add_in(made, spot_at(root, subfolder)));
        }
        made
    }

    fn own(projects: &Projects, project: ProjectId) -> WorktreeId {
        let Holds::Folder(own) = projects.project_of(project).unwrap().holds() else {
            panic!("a folder's project holds one worktree");
        };
        own.id()
    }

    fn at(projects: &Projects, folder: &str) -> Option<WorktreeId> {
        let mut placed = projects.all().iter().flat_map(Project::placed);
        placed
            .find(|(at, _)| *at == dir(folder))
            .map(|(_, it)| it.id())
    }

    fn worktree(projects: &mut Projects, project: ProjectId, at: &str) -> WorktreeId {
        let root = projects
            .project_of(project)
            .unwrap()
            .dir()
            .as_str()
            .to_owned();
        let below = at
            .strip_prefix(&root)
            .and_then(|it| it.strip_prefix('/'))
            .unwrap();
        let added = add_in(project, spot_at(&root, below));
        let (Made::Worktree(it) | Made::Found(it)) = add(projects, added) else {
            panic!("a worktree added is made or found");
        };
        it
    }

    #[test]
    fn a_name_is_said_text_of_bounded_length() {
        assert_eq!(
            Name::parse("bitwarden backup").unwrap().as_str(),
            "bitwarden backup"
        );
        assert!(Name::parse(&"a".repeat(NAME_CHARS_MAX)).is_ok());
        for refused in ["", " a", "a ", "a\nb", &"a".repeat(NAME_CHARS_MAX + 1)] {
            assert!(Name::parse(refused).is_err(), "{refused:?}");
        }
    }

    #[test]
    fn a_project_s_name_is_one_a_session_may_have() {
        assert_eq!(
            ProjectName::parse("bitwarden backup").unwrap().as_str(),
            "bitwarden backup"
        );
        assert!(ProjectName::parse("a\nb").is_err());
        for listed_by_none in ["api/v2", ".", ".."] {
            assert!(Name::parse(listed_by_none).is_ok(), "{listed_by_none:?}");
            let refused = ProjectName::parse(listed_by_none).unwrap_err();
            assert!(refused.contains("names no project"), "{refused}");
        }
    }

    #[test]
    fn a_dir_is_an_absolute_path_made_only_of_names() {
        let lune = dir("/home/me/lune");
        assert_eq!(lune.last(), "lune");
        assert_eq!(lune.as_path(), Path::new("/home/me/lune"));
        assert_eq!(AsRef::<Path>::as_ref(&lune), Path::new("/home/me/lune"));
        assert_eq!(AsRef::<OsStr>::as_ref(&lune), OsStr::new("/home/me/lune"));
        assert_eq!(lune.to_string(), "/home/me/lune");
        assert_eq!(String::from(lune.clone()), "/home/me/lune");
        let hashed = |value: &Dir| {
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            std::hash::Hash::hash(value, &mut hasher);
            std::hash::Hasher::finish(&hasher)
        };
        assert_eq!(hashed(&lune), hashed(&dir("/home/me/lune")));
        for refused in ["/", "home", "/a/", "/a//b", "/a/./b", "/a/../b", "/a\tb"] {
            assert!(Dir::parse(refused).is_err(), "{refused:?}");
        }
        assert_eq!(Dir::parse_normalized("/home/me/lune/"), Ok(lune.clone()));
        assert_eq!(Dir::parse_normalized("/home/me/lune"), Ok(lune.clone()));
        for refused in ["/", "//", "/a//", "", "home/", "/a/./b/", "/a\tb/"] {
            assert!(Dir::parse_normalized(refused).is_err(), "{refused:?}");
        }
        assert_eq!(Cwd::parse("/"), Ok(Cwd::Root));
        assert_eq!(Cwd::parse_normalized("/"), Ok(Cwd::Root));
        assert!(Cwd::Root.is_root());
        assert_eq!(Cwd::Root.as_str(), "/");
        assert_eq!(Cwd::Root.as_path(), Path::new("/"));
        assert_eq!(Cwd::Root.folder(), None);
        assert_eq!(Cwd::Root.into_folder(), None);
        let in_lune = Cwd::parse_normalized("/home/me/lune/").unwrap();
        assert!(!in_lune.is_root());
        assert_eq!(in_lune.folder(), Some(&lune));
        assert_eq!(in_lune.as_str(), "/home/me/lune");
        assert_eq!(String::from(in_lune.clone()), "/home/me/lune");
        assert_eq!(in_lune.into_folder(), Some(lune.clone()));
        for refused in ["//", "/a//", "", "home", "/a/./b", "/a/../b", "/a\tb"] {
            assert!(Cwd::parse_normalized(refused).is_err(), "{refused:?}");
        }
        assert_eq!(AskedFolder::parse("~"), Ok(AskedFolder::Home(Below::OWN)));
        assert_eq!(AskedFolder::parse("~/"), Ok(AskedFolder::Home(Below::OWN)));
        assert_eq!(
            AskedFolder::parse("~/lune/"),
            Ok(AskedFolder::Home(Below::parse("lune").unwrap()))
        );
        assert_eq!(
            AskedFolder::parse("/home/me/lune/"),
            Ok(AskedFolder::At(lune.clone()))
        );
        for refused in [
            "", "   ", "/", "//", "relative", "~me/lune", "~//", "~///", "~//a", "~//a/",
            "~/../etc", "~/a//",
        ] {
            assert!(AskedFolder::parse(refused).is_err(), "{refused:?}");
        }
        let project_name = ProjectName::parse("lune").unwrap();
        assert_eq!(
            project_name.to_subfolder(),
            Subfolder::parse("lune").unwrap()
        );
        assert_eq!(Below::parse(""), Ok(Below::OWN));
        assert!(Below::parse("/a").is_err());
    }

    #[test]
    fn a_subfolder_is_named_for_the_branch_wt_makes_it_for() {
        for (subfolder, branch) in [("main", "main"), ("fix-x", "fix/x"), ("fix-x", "fix-x")] {
            assert!(
                tree(subfolder).named_for(branch),
                "{subfolder} for {branch}"
            );
        }
        for (subfolder, branch) in [("issue-489", "other"), ("fix-x", "fix/y"), ("fix", "fix/x")] {
            assert!(
                !tree(subfolder).named_for(branch),
                "{subfolder} not for {branch}"
            );
        }
    }

    #[test]
    fn a_folder_is_below_a_dir_only_by_whole_names() {
        let lune = dir("/w/lune");
        assert_eq!(lune.below(&dir("/w/lune")), Some(Below::OWN));
        assert_eq!(lune.join(&Below::OWN), lune);
        assert_eq!(
            lune.below(&dir("/w/lune/issue-1/src")).unwrap().as_str(),
            "issue-1/src"
        );
        assert_eq!(lune.below(&dir("/w/lune-old")), None);
        assert_eq!(lune.below(&dir("/w")), None);
        assert_eq!(
            lune.join(&lune.below(&dir("/w/lune/a")).unwrap()),
            dir("/w/lune/a")
        );
    }

    #[test]
    fn an_id_reads_back_as_it_is_written() {
        let id = Id::of(0x9e37_79b9_7f4a_7c15).unwrap();
        assert_eq!(id.to_string().parse::<Id>(), Ok(id));
        assert_eq!(Id::of(0x1f).unwrap().to_string(), "000000000000001f");
        for refused in [
            "0000000000000000",
            "1f",
            "000000000000001F",
            "+00000000000001f",
        ] {
            assert!(refused.parse::<Id>().is_err(), "{refused:?}");
        }
    }

    #[test]
    fn a_project_is_named_after_its_folder_until_named_otherwise() {
        let mut projects = Projects::default();
        let vault = project(&mut projects, "/home/me/Documents/Vault");
        assert_eq!(projects.all()[0].name().as_str(), "Vault");
        let to = project_name("bitwarden backup");
        (projects, _) = change(&projects, Change::RenameProject { project: vault, to }).unwrap();
        assert_eq!(projects.all()[0].name().as_str(), "bitwarden backup");
        assert_eq!(projects.all()[0].dir().as_str(), "/home/me/Documents/Vault");
    }

    #[test]
    fn a_folder_s_project_is_the_one_that_holds_it_whatever_either_is_named() {
        let mut projects = Projects::default();
        let vault = project(&mut projects, "/home/me/Vault");
        let lune = added(&mut projects, clone_of("/w/lune", &["main"]));
        let to = project_name("notes");
        (projects, _) = change(&projects, Change::RenameProject { project: vault, to }).unwrap();
        let holding = |spot: Spot| projects.project_holding(&spot).map(Project::id);
        assert_eq!(holding(folder("/home/me/Vault/2026")), Some(vault));
        assert_eq!(holding(spot_at("/w/lune", "main")), Some(lune));
        assert_eq!(holding(spot_at("/w/lune", "unopened")), Some(lune));
        assert_eq!(holding(folder("/w/other")), None);
    }

    #[test]
    fn projects_never_nest() {
        let mut projects = Projects::default();
        project(&mut projects, "/w/lune");
        for (at, why) in [
            ("/w/lune", "is project lune's folder already"),
            ("/w/lune/main", "is inside /w/lune"),
            ("/w", "holds /w/lune"),
        ] {
            let refused = refused(
                &projects,
                Change::AddProject {
                    spot: folder(at),
                    name: None,
                },
            );
            let Err(Refused::Nests(said)) = refused else {
                panic!("{at} is refused as nested: {refused:?}");
            };
            assert!(said.contains(why), "{at}: {said}");
        }
        project(&mut projects, "/w/lune-old");
        assert_eq!(projects.all().len(), 2);
    }

    #[test]
    fn no_project_holds_the_folder_where_lune_keeps_clones() {
        let projects = Projects::default();
        let owned = OwnedFolder::of(dir("/home/me/lune"), None);
        let add = |at: &str| {
            let change = Change::AddProject {
                spot: folder(at),
                name: None,
            };
            projects.changed(change, Some(&owned), counting())
        };
        for at in ["/home/me", "/home/me/lune"] {
            let Err(Refused::Said(said)) = add(at) else {
                panic!("{at} is refused")
            };
            assert!(said.contains("where lune keeps clones"), "{at}: {said}");
        }
        assert!(
            add("/home/me/lune/api").is_ok(),
            "a clone lune keeps is below it"
        );
        assert!(add("/home/me/notes").is_ok());
    }

    #[test]
    fn a_clone_s_worktrees_are_git_s_one_per_folder() {
        let mut projects = Projects::default();
        let lune = clone(&mut projects, "/w/lune", &["main", "feat"]);
        let held = &projects.all()[0];
        assert_eq!((held.dir(), is_clone(held)), (&dir("/w/lune"), true));
        let folders: Vec<Dir> = projects.worktree_folders().collect();
        assert_eq!(folders, ["/w/lune/feat", "/w/lune/main"].map(dir));
        let main = at(&projects, "/w/lune/main").unwrap();
        let (_, found) = change(&projects, add_in(lune, spot_at("/w/lune", "main"))).unwrap();
        assert_eq!(found, Some(Made::Found(main)), "one per folder");
        let Made::Worktree(fix) = add(&mut projects, add_in(lune, spot_at("/w/lune", "fix")))
        else {
            panic!("a worktree git lists that has no row yet is made");
        };
        assert_eq!(at(&projects, "/w/lune/fix"), Some(fix));
        assert_eq!(projects.all()[0].worktrees().count(), 3);
        let root = add_in(lune, clone_of("/w/lune", &[]));
        assert!(
            change(&projects, root)
                .unwrap_err()
                .contains("is in no worktree of /w/lune")
        );
        let elsewhere = add_in(lune, spot_at("/w/elo", "main"));
        let refused = change(&projects, elsewhere).unwrap_err();
        assert!(
            refused.contains("is in no worktree of /w/lune"),
            "{refused}"
        );
        let plain = add_in(lune, folder("/w/lune/main"));
        assert!(
            change(&projects, plain)
                .unwrap_err()
                .contains("is in no worktree")
        );
        let named = Some(name("issue 7"));
        let again = add_named(lune, spot_at("/w/lune", "fix"), named);
        (projects, _) = change(&projects, again).unwrap();
        let renamed = projects.find(fix).unwrap().1.renamed();
        assert_eq!(
            renamed,
            Some(&name("issue 7")),
            "a name is given to one that has none"
        );
        let other = add_named(lune, spot_at("/w/lune", "fix"), Some(name("x")));
        (projects, _) = change(&projects, other).unwrap();
        assert_eq!(
            projects.find(fix).unwrap().1.renamed(),
            Some(&name("issue 7")),
            "and kept"
        );
    }

    #[test]
    fn a_folder_s_project_holds_one_worktree_there_whatever_is_asked_below_it() {
        let mut projects = Projects::default();
        let vault = project(&mut projects, "/w/vault");
        let held = &projects.all()[0];
        let own = own(&projects, vault);
        assert_eq!(held.folder(own), Some(dir("/w/vault")));
        let below = add_in(vault, folder("/w/vault/notes"));
        let (same, found) = change(&projects, below).unwrap();
        assert_eq!((same == projects, found), (true, Some(Made::Found(own))));
        let outside = add_in(vault, folder("/w/elo"));
        assert!(
            change(&projects, outside)
                .unwrap_err()
                .contains("is not in /w/vault")
        );
    }

    #[test]
    fn a_start_at_a_clone_s_root_opens_its_last_used_and_makes_none() {
        let mut projects = Projects::default();
        let bare = clone(&mut projects, "/w/bare", &[]);
        let start = |at: &str| starting(clone_of(at, &[]));
        let (same, found) = change(&projects, start("/w/bare")).unwrap();
        assert_eq!(
            (same == projects, found),
            (true, Some(Made::Project(bare))),
            "it holds none"
        );
        clone(&mut projects, "/w/lune", &["main", "feat"]);
        let feat = at(&projects, "/w/lune/feat").unwrap();
        let main = at(&projects, "/w/lune/main").unwrap();
        let (same, found) = change(&projects, start("/w/lune")).unwrap();
        let first = (true, Some(Made::Found(feat)));
        assert_eq!((same == projects, found), first, "none used: the first");
        let went = Change::Went {
            worktree: main,
            at: Used::of_millis(5),
        };
        projects = change(&projects, went).unwrap().0;
        let (same, found) = change(&projects, start("/w/lune")).unwrap();
        assert_eq!((same == projects, found), (true, Some(Made::Found(main))));
    }

    #[test]
    fn a_clone_s_project_opens_none_of_its_worktrees_until_one_is_asked_for() {
        let mut projects = Projects::default();
        let lune = added(&mut projects, clone_of("/w/lune", &["main", "feat"]));
        assert_eq!(projects.project_of(lune).unwrap().worktrees().count(), 0);
        let root = starting(clone_of("/w/lune", &["main", "feat"]));
        let (same, made) = change(&projects, root).unwrap();
        assert_eq!(
            (same == projects, made),
            (true, Some(Made::Project(lune))),
            "none opened"
        );
        let feat = starting(spot_at("/w/lune", "feat"));
        let Made::Worktree(feat) = add(&mut projects, feat) else {
            panic!("a start in a worktree opens it");
        };
        let held = projects.project_of(lune).unwrap();
        let opened: Vec<_> = held.worktrees().map(|it| it.id).collect();
        assert_eq!(opened, [feat], "only the one asked for");
    }

    #[test]
    fn a_start_goes_to_its_worktree_and_in_no_project_makes_one() {
        let mut projects = Projects::default();
        clone(&mut projects, "/w/lune", &["main"]);
        let main = at(&projects, "/w/lune/main").unwrap();
        let start = |root: &str, at: &str| starting(spot_at(root, at));
        let (same, found) = change(&projects, start("/w/lune", "main")).unwrap();
        assert_eq!((same == projects, found), (true, Some(Made::Found(main))));
        let feat = add(&mut projects, start("/w/lune", "feat"));
        assert_eq!(
            Some(feat),
            at(&projects, "/w/lune/feat").map(Made::Worktree)
        );
        assert_eq!(projects.all().len(), 1);

        let spot = Spot::in_clone(dir("/w/elo"), listing(&["fix", "main"]), Some(tree("main")));
        let named = Change::Start {
            spot,
            name: Some(project_name("elo-app")),
        };
        let Made::Worktree(elo_main) = add(&mut projects, named) else {
            panic!("a start in a worktree of no project makes its project and goes there");
        };
        let (held, there) = projects.find(elo_main).unwrap();
        let held_as = (held.name(), held.dir(), held.folder(there.id()));
        assert_eq!(
            held_as,
            (
                &project_name("elo-app"),
                &dir("/w/elo"),
                Some(dir("/w/elo/main"))
            )
        );
        assert_eq!(
            held.worktrees().count(),
            1,
            "the one started in, and no other of git's"
        );

        let vault = starting(folder("/w/vault"));
        let Made::Worktree(notes) = add(&mut projects, vault) else {
            panic!("a start in a folder of no project makes its project");
        };
        let inside = starting(folder("/w/vault/notes"));
        assert_eq!(
            change(&projects, inside).unwrap().1,
            Some(Made::Found(notes))
        );
        let refused = refused(&projects, starting(folder("/w")));
        let Err(Refused::Nests(said)) = refused else {
            panic!("a start in a folder that holds a project is refused: {refused:?}");
        };
        assert!(said.contains("holds /w/"), "{said}");
    }

    #[test]
    fn a_join_finds_its_worktree_or_says_it_made_one() {
        let mut projects = Projects::default();
        clone(&mut projects, "/w/lune", &["main"]);
        let main = at(&projects, "/w/lune/main").unwrap();
        let join = |root: &str, at: &str| joining(spot_at(root, at));
        let (same, found) = change(&projects, join("/w/lune", "main")).unwrap();
        assert_eq!((same == projects, found), (true, Some(Made::Found(main))));
        let Made::Worktree(feat) = add(&mut projects, join("/w/lune", "feat")) else {
            panic!("a join where no worktree is makes one");
        };
        assert_eq!(at(&projects, "/w/lune/feat"), Some(feat));
        let (_, again) = change(&projects, join("/w/lune", "feat")).unwrap();
        assert_eq!(again, Some(Made::Found(feat)), "joined again, it is found");

        let Made::Worktree(elo) = add(&mut projects, join("/w/elo", "main")) else {
            panic!("a join in a clone of no project makes its project and its worktree");
        };
        let (held, _) = projects.find(elo).unwrap();
        assert_eq!(
            (held.name(), held.dir()),
            (&project_name("elo"), &dir("/w/elo"))
        );
        let root = joining(clone_of("/w/lune", &["main", "feat"]));
        assert!(
            change(&projects, root)
                .unwrap_err()
                .contains("is in no worktree of /w/lune")
        );
        let around = refused(&projects, join("/w", "fix"));
        assert!(matches!(around, Err(Refused::Nests(_))), "{around:?}");
    }

    #[test]
    fn preparing_a_ship_leaves_existing_views_and_needs_no_shell_on_a_new_worktree() {
        use api::change_projects_request::{Change as Asked, Join, Pull, Start};

        let mut projects = Projects::default();
        clone(&mut projects, "/w/lune", &["main"]);
        let main = at(&projects, "/w/lune/main").unwrap();
        let join = Change::PrepareShip {
            spot: spot_at("/w/lune", "main"),
            target: ShipAt::Join,
        };
        assert!(join.opens().is_none());
        let (same, found) = change(&projects, join).unwrap();
        assert_eq!(found, Some(Made::Found(main)));
        assert_eq!(same, projects);

        let start = Asked::Start(Start {
            folder: "/w/notes".to_owned(),
            name: None,
            prepare_ship: true,
        });
        let join = Asked::Join(Join {
            folder: "/w/lune/feat".to_owned(),
            opens: Some(Opens::Shell.to_api()),
            prepare_ship: true,
        });
        let pull = Asked::Pull(Pull {
            folder: "/w/lune/issue-7".to_owned(),
            name: "#7".to_owned(),
            agent: None,
            prepare_ship: true,
        });
        for (request, spot, expected_name) in [
            (start, folder("/w/notes"), None),
            (join, spot_at("/w/lune", "feat"), None),
            (pull, spot_at("/w/lune", "issue-7"), Some(name("#7"))),
        ] {
            let Ask::Change(prepare) = Ask::of_api(request, |path| {
                assert_eq!(path, spot.place().as_str());
                Ok(spot.clone())
            })
            .unwrap() else {
                panic!("a ship prepares a worktree");
            };
            assert!(prepare.opens().is_none());
            let Made::Worktree(made) = add(&mut projects, prepare) else {
                panic!("the ship makes a worktree");
            };
            let (_, row) = projects.find(made).unwrap();
            assert_eq!(row.renamed(), expected_name.as_ref());
            assert_eq!(row.layout().len(), 1);
            let log = row.layout().ship_log().expect("the ship shows its log");
            assert_eq!(Some(log.folder()), projects.folder_of(made).as_ref());
        }
    }

    #[test]
    fn preparing_a_ship_refuses_conflicting_landing_options() {
        use api::change_projects_request::{Change as Asked, Join, Pull, Start};
        let agent = Argv::parse(vec!["claude".to_owned()]).unwrap();
        let requests = [
            Asked::Start(Start {
                folder: "/w".to_owned(),
                name: Some("named".to_owned()),
                prepare_ship: true,
            }),
            Asked::Join(Join {
                folder: "/w".to_owned(),
                opens: Some(Opens::Command(agent.clone()).to_api()),
                prepare_ship: true,
            }),
            Asked::Pull(Pull {
                folder: "/w".to_owned(),
                name: "#7".to_owned(),
                agent: Some(agent.to_api()),
                prepare_ship: true,
            }),
        ];
        for request in requests {
            assert!(Ask::of_api(request, |path| Ok(folder(path))).is_err());
        }
    }

    #[test]
    fn one_view_of_a_worktree_turns_into_its_ship_s_log_where_it_is() {
        let mut projects = Projects::default();
        let join = Change::Join {
            spot: spot_at("/w/lune", "topic"),
            opens: Opens::Shell,
        };
        let Made::Worktree(worktree) = add(&mut projects, join) else {
            panic!("a join makes a worktree");
        };
        let held = layout(&projects, worktree).last_focus().unwrap();
        opened(&mut projects, worktree, 101, Placed::Tab);
        let turn = |view| Change::LogShip { view };
        let (logged, made) = change(&projects, turn(held)).unwrap();
        assert!(made.is_none());
        let views = |of: &Projects| {
            let views = layout(of, worktree).views().map(layout::Leaf::id);
            views.collect::<Vec<_>>()
        };
        assert_eq!(views(&logged), views(&projects));
        let log = layout(&logged, worktree).ship_log().unwrap();
        assert_eq!(log.id().view(), held);
        assert_eq!(log.folder(), &dir("/w/lune/topic"));
        assert_eq!(parse(&written(&logged)).unwrap(), logged);
        let earlier = written(&logged).replace("\"version\": 23", "\"version\": 19");
        assert!(parse(&earlier).unwrap_err().contains("no ship's log"));
        for refused in [held, terminal_view(101).view(), terminal_view(999).view()] {
            assert!(change(&logged, turn(refused)).is_err());
        }
    }

    #[test]
    fn a_pull_makes_its_worktree_in_its_clone_s_project_or_in_one_made_there_named_for_it() {
        let mut projects = Projects::default();
        let lune = clone(&mut projects, "/w/lune", &[]);
        let pull = |root: &str| Change::Pull {
            spot: spot_at(root, "pr-7"),
            name: name("pr-7"),
            agent: None,
        };
        let Made::Worktree(held) = add(&mut projects, pull("/w/lune")) else {
            panic!("a pull makes a worktree");
        };
        let (project, worktree) = projects.find(held).unwrap();
        assert_eq!(
            (project.id(), worktree.renamed()),
            (lune, Some(&name("pr-7")))
        );
        assert_eq!(
            projects.all().len(),
            1,
            "a pull into a held clone makes no project"
        );
        let Made::Worktree(made) = add(&mut projects, pull("/w/elo")) else {
            panic!("a pull makes a worktree");
        };
        let (project, worktree) = projects.find(made).unwrap();
        let (name, folder) = (project_name("elo"), dir("/w/elo"));
        assert_eq!(
            (project.name(), project.dir()),
            (&name, &folder),
            "its clone's"
        );
        assert_eq!(project.folder(worktree.id()), Some(dir("/w/elo/pr-7")));
        assert!(matches!(
            refused(&projects, pull("/w")),
            Err(Refused::Nests(_))
        ));
    }

    #[test]
    fn a_listing_s_holders_are_its_folders_and_its_clones_and_one_it_reads_not_refuses_it() {
        let folder = |name: &str, dir: &str| api::Project {
            name: name.to_owned(),
            dir: dir.to_owned(),
            holds: Some(api::project::Holds::Folder(api::Worktree::default())),
            ..api::Project::default()
        };
        let clone = api::project::Holds::Clone(api::project::Clone::default());
        let lune = api::Project {
            holds: Some(clone),
            ..folder("lune", "/w/lune")
        };
        let holders = Holders::of_api(&[folder("notes", "/n"), lune.clone()]).unwrap();
        let plain = vec![Plain {
            dir: dir("/n"),
            name: project_name("notes"),
        }];
        assert_eq!(
            holders,
            Holders {
                plain,
                clones: vec![dir("/w/lune")]
            }
        );
        let unsaid = api::Project {
            holds: None,
            ..lune.clone()
        };
        let said = Holders::of_api(&[folder("notes", "/n"), unsaid]);
        assert_eq!(
            said,
            Err("luned says not what project lune holds".to_owned())
        );
        let relative = Holders::of_api(&[folder("notes", "n")]).unwrap_err();
        assert!(relative.starts_with("project notes: "), "{relative}");
        let cloned_relative = api::Project {
            dir: "w/lune".to_owned(),
            ..lune
        };
        let relative = Holders::of_api(&[cloned_relative]).unwrap_err();
        assert!(relative.starts_with("project lune: "), "{relative}");
    }

    #[test]
    fn a_pull_into_a_clone_inside_a_folder_s_project_is_refused_and_changes_nothing() {
        let mut projects = Projects::default();
        let notes = project(&mut projects, "/n");
        let before = projects.clone();
        let pull = Change::Pull {
            spot: spot_at("/n/cdk", "fix"),
            name: name("fix"),
            agent: Some(Argv::parse(vec!["claude".to_owned()]).unwrap()),
        };
        let said = change(&projects, pull).unwrap_err();
        let one = "n is a folder, and its own is its one worktree";
        assert_eq!(
            said,
            format!("/n/cdk/fix is in /n, project n's folder; {one}")
        );
        assert_eq!(
            projects, before,
            "the folder's worktree is neither renamed nor opened"
        );
        assert_eq!(projects.project_of(notes).unwrap().worktrees().count(), 1);
    }

    #[test]
    fn a_join_of_a_clone_inside_a_folder_s_project_is_refused_and_a_folder_in_it_found() {
        let mut projects = Projects::default();
        let notes = project(&mut projects, "/n");
        let said = change(&projects, joining(spot_at("/n/cdk", "fix"))).unwrap_err();
        let one = "n is a folder, and its own is its one worktree";
        assert_eq!(
            said,
            format!("/n/cdk/fix is in /n, project n's folder; {one}")
        );
        let said = change(&projects, joining(clone_of("/n/cdk", &["fix"]))).unwrap_err();
        assert_eq!(said, format!("/n/cdk is in /n, project n's folder; {one}"));
        let own = projects
            .project_of(notes)
            .unwrap()
            .worktrees()
            .next()
            .unwrap()
            .id();
        let (same, found) = change(&projects, joining(folder("/n/drafts"))).unwrap();
        assert_eq!((same == projects, found), (true, Some(Made::Found(own))));
        let fix = project(&mut projects, "/m/cdk/fix");
        let own = projects
            .project_of(fix)
            .unwrap()
            .worktrees()
            .next()
            .unwrap()
            .id();
        let (_, found) = change(&projects, joining(spot_at("/m/cdk", "fix"))).unwrap();
        assert_eq!(
            found,
            Some(Made::Found(own)),
            "a folder's project at the worktree holds it"
        );
    }

    #[test]
    fn a_join_of_a_repository_inside_a_folder_s_project_is_refused_and_its_own_found() {
        let mut projects = Projects::default();
        let notes = project(&mut projects, "/n");
        let before = projects.clone();
        let repository = Spot::in_folder(dir("/n/foo/src"), Some(dir("/n/foo")));
        let said = change(&projects, joining(repository)).unwrap_err();
        let one = "n is a folder, and its own is its one worktree";
        assert_eq!(said, format!("/n/foo is in /n, project n's folder; {one}"));
        let top = change(
            &projects,
            joining(Spot::in_folder(dir("/n/foo"), Some(dir("/n/foo")))),
        );
        assert_eq!(
            top.unwrap_err(),
            said,
            "the repository's top is refused as its subfolder is"
        );
        assert_eq!(projects, before);
        let own = projects
            .project_of(notes)
            .unwrap()
            .worktrees()
            .next()
            .unwrap()
            .id();
        let src = Spot::in_folder(dir("/n/src"), Some(dir("/n")));
        let (_, found) = change(&projects, joining(src)).unwrap();
        assert_eq!(
            found,
            Some(Made::Found(own)),
            "a subfolder of the folder's own repository"
        );
        let foo = project(&mut projects, "/m/foo/docs");
        let own = projects
            .project_of(foo)
            .unwrap()
            .worktrees()
            .next()
            .unwrap()
            .id();
        let inside = Spot::in_folder(dir("/m/foo/docs/a"), Some(dir("/m/foo")));
        let (_, found) = change(&projects, joining(inside)).unwrap();
        assert_eq!(
            found,
            Some(Made::Found(own)),
            "a folder's project inside the repository"
        );
    }

    #[test]
    fn a_rename_of_a_worktree_is_kept_until_taken_back() {
        let mut projects = Projects::default();
        let lune = clone(&mut projects, "/w/lune", &[]);
        let main = worktree(&mut projects, lune, "/w/lune/main");
        let to = Some(Name::parse("release").unwrap());
        let rename = Change::RenameWorktree { worktree: main, to };
        (projects, _) = change(&projects, rename).unwrap();
        let renamed = projects.all()[0].worktrees().next().unwrap().renamed();
        assert_eq!(renamed.map(Name::as_str), Some("release"));
        let back = Change::RenameWorktree {
            worktree: main,
            to: None,
        };
        (projects, _) = change(&projects, back).unwrap();
        assert_eq!(
            projects.all()[0].worktrees().next().unwrap().renamed(),
            None
        );
    }

    #[test]
    fn a_reorder_takes_the_whole_order_and_only_on_the_order_kept() {
        let mut projects = Projects::default();
        let a = clone(&mut projects, "/a", &[]);
        let b = project(&mut projects, "/b");
        let c = project(&mut projects, "/c");
        let order =
            |projects: &Projects| projects.all().iter().map(Project::id).collect::<Vec<_>>();
        let reorder = Change::ReorderProjects {
            seen: vec![a, b, c],
            projects: vec![b, c, a],
        };
        (projects, _) = change(&projects, reorder).unwrap();
        assert_eq!(order(&projects), [b, c, a]);
        let is_stale = |it| matches!(it, Err(Refused::Stale(why)) if why.contains("since"));
        for seen in [vec![a, b, c], vec![b, c], vec![b, c, a, a], vec![]] {
            let stale = Change::ReorderProjects {
                seen,
                projects: vec![c, a, b],
            };
            assert!(is_stale(refused(&projects, stale)));
        }
        for wanted in [vec![a, b], vec![a, b, b], vec![c, b, a, a]] {
            let unlike = Change::ReorderProjects {
                seen: vec![b, c, a],
                projects: wanted,
            };
            let refused = change(&projects, unlike).unwrap_err();
            assert!(
                refused.contains("asked for are not the projects kept"),
                "{refused}"
            );
        }
        assert_eq!(order(&projects), [b, c, a]);

        let one = worktree(&mut projects, a, "/a/one");
        let two = worktree(&mut projects, a, "/a/two");
        let swap = |project, seen| Change::ReorderWorktrees {
            project,
            seen,
            worktrees: vec![two, one],
        };
        (projects, _) = change(&projects, swap(a, vec![one, two])).unwrap();
        let ids: Vec<_> = projects.all()[2].worktrees().map(WorktreeRef::id).collect();
        assert_eq!(ids, [two, one]);
        assert!(is_stale(refused(&projects, swap(a, vec![one, two]))));
        assert!(is_stale(refused(&projects, swap(b, vec![one, two]))));
        let unknown = ProjectId::of(99).unwrap();
        let nowhere = refused(&projects, swap(unknown, vec![one, two]));
        assert!(matches!(nowhere, Err(Refused::Said(why)) if why.contains("no project")));
        let elsewhere = change(&projects, swap(b, vec![own(&projects, b)])).unwrap_err();
        assert!(
            elsewhere.contains("asked for are not the worktrees kept"),
            "{elsewhere}"
        );
    }

    #[test]
    fn a_project_is_forgotten_by_hand_only_while_it_holds_no_terminal() {
        let mut projects = Projects::default();
        let lune = clone(&mut projects, "/w/lune", &[]);
        let main = worktree(&mut projects, lune, "/w/lune/main");
        let refused = change(&projects, Change::ForgetProject { project: lune });
        assert!(refused.unwrap_err().contains("holds 1 views still"));
        let vault = project(&mut projects, "/w/vault");
        (projects, _) = change(&projects, Change::ForgetProject { project: vault }).unwrap();
        assert_eq!(
            projects.project_of(vault),
            None,
            "a project with no terminal is forgotten"
        );
        assert!(projects.project_of(lune).is_some());
        let gone = change(&projects, Change::ForgetProject { project: vault });
        assert!(gone.unwrap_err().contains("no project has the id"));
        assert!(projects.find(main).is_some());
    }

    #[test]
    fn a_project_closes_with_all_its_worktrees_and_terminals_in_one_change() {
        let mut projects = Projects::default();
        let lune = clone(&mut projects, "/w/lune", &[]);
        let main = worktree(&mut projects, lune, "/w/lune/main");
        let fix = worktree(&mut projects, lune, "/w/lune/fix");
        let vault = clone(&mut projects, "/w/vault", &[]);
        let notes = worktree(&mut projects, vault, "/w/vault/notes");
        let [one, two, three] = [main, fix, notes].map(|it| first(&projects, it));
        projects = projects.closed(Closing::Project(lune)).unwrap();
        assert_eq!(projects.project_of(lune), None);
        assert_eq!((projects.find(main), projects.find(fix)), (None, None));
        assert!(
            projects.holding_terminal(one).is_none(),
            "its terminals go with it"
        );
        assert!(
            projects.holding_terminal(two).is_none(),
            "its terminals go with it"
        );
        assert!(projects.find(notes).is_some(), "another project stays");
        assert!(
            projects.holding_terminal(three).is_some(),
            "another project's terminal stays"
        );
        let gone = projects.closed(Closing::Project(lune));
        assert!(gone.unwrap_err().contains("no project has the id"));

        let empty = project(&mut projects, "/w/empty");
        projects = projects.closed(Closing::Project(empty)).unwrap();
        assert_eq!(
            projects.project_of(empty),
            None,
            "a project with no worktree closes too"
        );
        assert!(projects.project_of(vault).is_some());
    }

    #[test]
    fn a_project_stays_with_its_worktrees_closed() {
        let mut projects = Projects::default();
        let lune = clone(&mut projects, "/w/lune", &[]);
        let main = worktree(&mut projects, lune, "/w/lune/main");
        let fix = worktree(&mut projects, lune, "/w/lune/fix");
        projects = projects.closed(Closing::Worktree(main)).unwrap();
        projects = projects.closed(Closing::Worktree(fix)).unwrap();
        assert!(
            projects.find(main).is_none(),
            "a worktree closes with its terminals"
        );
        let held = projects.project_of(lune).map(Project::holds);
        assert_eq!(
            held,
            Some(&Holds::Clone(Vec::new())),
            "and its project stays, holding none"
        );
        let gone = projects.closed(Closing::Worktree(main));
        assert!(gone.unwrap_err().contains("no worktree has the id"));
    }

    #[test]
    fn a_drawn_id_already_taken_is_drawn_again() {
        let mut projects = Projects::default();
        let first = project(&mut projects, "/a");
        let mut draws = [first.0, first.0, Id::of(7).unwrap(), Id::of(8).unwrap()].into_iter();
        let change = Change::AddProject {
            spot: folder("/b"),
            name: None,
        };
        let (_, made) = projects
            .changed(change, None, || Ok(draws.next().unwrap()))
            .unwrap();
        assert_eq!(made, Some(Made::Project(ProjectId(Id::of(7).unwrap()))));
        let always = Change::AddProject {
            spot: folder("/b"),
            name: None,
        };
        let refused = projects.changed(always, None, || Ok(first.0));
        assert!(refused.unwrap_err().to_string().contains("were all taken"));
    }

    #[test]
    fn the_projects_and_worktrees_kept_are_bounded() {
        let mut projects = Projects::default();
        for at in 0..PROJECTS_MAX {
            project(&mut projects, &format!("/p{at}"));
        }
        let over = refused(
            &projects,
            Change::AddProject {
                spot: folder("/over"),
                name: None,
            },
        );
        let Err(Refused::Said(said)) = over else {
            panic!("a project over the bound is no nested one: {over:?}");
        };
        assert!(said.contains("as many as are kept"));
        let mut projects = Projects::default();
        let first = clone(&mut projects, "/c", &[]);
        for at in 0..WORKTREES_MAX {
            worktree(&mut projects, first, &format!("/c/w{at}"));
        }
        let over = add_in(first, spot_at("/c", "over"));
        assert!(
            change(&projects, over)
                .unwrap_err()
                .contains("as many as are kept")
        );
    }

    #[test]
    fn a_welcome_view_counts_toward_the_views_kept() {
        let mut projects = Projects::default();
        let lune = clone(&mut projects, "/c", &[]);
        let size = Size::of(1000, 1000).unwrap();
        let mut next = 1_000_000;
        let rows = VIEWS_MAX / LAYOUT_VIEWS_MAX;
        for at in 0..rows {
            let main = worktree(&mut projects, lune, &format!("/c/w{at}"));
            for _ in 1..LAYOUT_VIEWS_MAX {
                let view = ViewId::of(next).unwrap();
                next += 1;
                let tree = layout(&projects, main).laid().unwrap().active_tab().tree();
                let (at, towards, _) = tree.room_beside_largest(view, size).unwrap();
                let (worktree, view) = (main, View::Welcome(view));
                let placed = Placed::Beside { at, towards };
                let open = Change::Open {
                    worktree,
                    view,
                    placed,
                    size,
                };
                (projects, _) = change(&projects, open).unwrap();
            }
        }
        assert_eq!(
            projects.terminals().count(),
            rows,
            "each worktree's first alone"
        );
        let refused = change(&projects, add_in(lune, spot_at("/c", "last"))).unwrap_err();
        assert!(
            refused.contains(&format!("there are {VIEWS_MAX} views")),
            "{refused}"
        );
        assert!(
            at(&projects, "/c/last").is_none(),
            "a worktree with no room for a view is unmade"
        );
    }

    fn opening(worktree: WorktreeId, id: u64, placed: Placed) -> Change {
        let made = Terminal::new(terminal_view(id), dir("/w/lune"), Runs::Shell);
        let size = Size::of(80, 24).unwrap();
        Change::Open {
            worktree,
            view: View::Terminal(made),
            placed,
            size,
        }
    }

    fn opened(projects: &mut Projects, worktree: WorktreeId, id: u64, placed: Placed) -> ViewId {
        (*projects, _) = change(projects, opening(worktree, id, placed)).unwrap();
        ViewId::of(id).unwrap()
    }

    fn welcomed_alone(projects: &mut Projects, worktree: WorktreeId, id: u64) {
        let one = first(projects, worktree);
        let (view, size) = (
            View::Welcome(ViewId::of(id).unwrap()),
            Size::of(80, 24).unwrap(),
        );
        let placed = Placed::Beside {
            at: one,
            towards: layout::Towards::Right,
        };
        let open = Change::Open {
            worktree,
            view,
            placed,
            size,
        };
        (*projects, _) = change(projects, open).unwrap();
        (*projects, _) = change(projects, Change::Close { view: one }).unwrap();
        assert_eq!(
            layout(projects, worktree).terminals().count(),
            0,
            "a welcome view alone"
        );
    }

    fn first(projects: &Projects, worktree: WorktreeId) -> ViewId {
        let mut terminals = layout(projects, worktree).terminals();
        let first = terminals
            .next()
            .expect("a clone's worktree is made with a terminal");
        assert!(terminals.next().is_none(), "and with that one alone");
        first.id().view()
    }

    fn terminal_view(id: u64) -> TerminalViewId {
        TerminalViewId::new(ViewId::of(id).unwrap())
    }

    fn layout(projects: &Projects, worktree: WorktreeId) -> LayoutRef<'_> {
        projects.find(worktree).unwrap().1.layout()
    }

    fn views_of(projects: &Projects, worktree: WorktreeId) -> Vec<ViewId> {
        layout(projects, worktree)
            .views()
            .map(layout::Leaf::id)
            .collect()
    }

    fn arranged(projects: &mut Projects, worktree: WorktreeId, arranged: Arranged) {
        (*projects, _) = change(projects, Change::Arrange { worktree, arranged }).unwrap();
        let grouped = layout(projects, worktree).grouped();
        assert!(grouped.is_some_and(|it| it.is(arranged)), "{grouped:?}");
    }

    #[test]
    fn a_layout_opens_closes_and_fills_itself_with_one_of_its_terminals() {
        let mut projects = Projects::default();
        let lune = clone(&mut projects, "/w/lune", &[]);
        let main = worktree(&mut projects, lune, "/w/lune/main");
        let one = first(&projects, main);
        let refused = change(&projects, opening(main, 100, Placed::Alone));
        assert!(
            refused.unwrap_err().contains("holds views already"),
            "it opens with one"
        );
        let right = Placed::Beside {
            at: one,
            towards: layout::Towards::Right,
        };
        let two = opened(&mut projects, main, 101, right);
        assert_eq!(views_of(&projects, main), [one, two]);
        assert_eq!(
            projects.holding_terminal(two).map(|(it, _)| it.id()),
            Some(main)
        );
        let fill = |full| Relaid::Fill {
            worktree: main,
            full,
        };
        arranged(&mut projects, main, Arranged::Panes);

        (projects, _) = change(&projects, Change::Swap { one, other: two }).unwrap();
        assert_eq!(views_of(&projects, main), [two, one]);
        projects = projects.relaid(fill(Some(two))).unwrap();
        assert_eq!(layout(&projects, main).full(), Some(two));
        let swap = change(&projects, Change::Swap { one, other: two });
        assert!(
            swap.unwrap_err().contains("moves none"),
            "a full layout moves no terminal"
        );
        let (sides, grow) = (
            layout::Sides::One(layout::Direction::Left),
            layout::Growth::Grow,
        );
        let size = Size::of(80, 24).unwrap();
        let resize = Relaid::Resize {
            view: one,
            sides,
            growth: grow,
            size,
        };
        assert!(
            projects
                .relaid(resize)
                .unwrap_err()
                .contains("resized by none")
        );
        let gone = ViewId::of(7).unwrap();
        assert!(
            projects
                .relaid(fill(Some(gone)))
                .unwrap_err()
                .contains("holds no view")
        );

        (projects, _) = change(&projects, Change::Close { view: two }).unwrap();
        assert_eq!(
            layout(&projects, main).full(),
            None,
            "a layout of one fills itself with none"
        );
        assert!(
            projects
                .relaid(fill(Some(one)))
                .unwrap_err()
                .contains("whole already")
        );
        (projects, _) = change(&projects, Change::Close { view: one }).unwrap();
        assert!(
            projects.find(main).is_none(),
            "a worktree goes with its last terminal"
        );
    }

    #[test]
    fn a_layout_relaid_is_alike_but_laid_out_and_a_change_is_not() {
        let mut projects = Projects::default();
        let lune = clone(&mut projects, "/w/lune", &[]);
        let main = worktree(&mut projects, lune, "/w/lune/main");
        let one = first(&projects, main);
        let right = Placed::Beside {
            at: one,
            towards: layout::Towards::Right,
        };
        let two = opened(&mut projects, main, 101, right);
        arranged(&mut projects, main, Arranged::Panes);
        let (sides, growth) = (
            layout::Sides::One(layout::Direction::Left),
            layout::Growth::Grow,
        );
        let size = Size::of(80, 24).unwrap();
        let relaid = [
            Relaid::Focus { view: one },
            Relaid::Resize {
                view: two,
                sides,
                growth,
                size,
            },
            Relaid::Fill {
                worktree: main,
                full: Some(two),
            },
        ];
        for relaid in relaid {
            let said = format!("{relaid:?}");
            let changed = projects.relaid(relaid).unwrap();
            assert_ne!(
                changed, projects,
                "{said} changes the projects, alike but laid out"
            );
        }
        let name = |name: &str| Some(Name::parse(name).unwrap());
        let terminal = TerminalViewId::new(two);
        let asks = [
            Change::Swap { one, other: two },
            Change::RenameTerminal {
                terminal: two,
                to: name("vim"),
            },
            Change::RenameWorktree {
                worktree: main,
                to: name("trunk"),
            },
            Change::Went {
                worktree: main,
                at: Used::of_millis(5),
            },
            Change::Ran(vec![Ran {
                terminal,
                folder: dir("/w/lune/main"),
                runs: Runs::Shell,
            }]),
            Change::Close { view: two },
        ];
        for asked in asks {
            let said = format!("{asked:?}");
            let (changed, _) = change(&projects, asked).unwrap();
            assert!(!projects.alike_but_laid_out(&changed), "{said}");
        }
        let closed = projects.closed(Closing::Worktree(main)).unwrap();
        assert!(
            !projects.alike_but_laid_out(&closed),
            "a closing takes views and a row"
        );
    }

    #[test]
    fn a_clone_s_worktree_goes_with_its_last_view_and_a_folder_s_stays() {
        let mut projects = Projects::default();
        let lune = clone(&mut projects, "/w/lune", &[]);
        let main = worktree(&mut projects, lune, "/w/lune/main");
        let one = first(&projects, main);
        let right = Placed::Beside {
            at: one,
            towards: layout::Towards::Right,
        };
        let two = opened(&mut projects, main, 101, right);
        (projects, _) = change(&projects, Change::Close { view: one }).unwrap();
        let held_in = projects.holding_terminal(two).map(|(it, _)| it.id());
        assert_eq!(
            held_in,
            Some(main),
            "a terminal not its layout's last leaves the worktree"
        );
        (projects, _) = change(&projects, Change::Close { view: two }).unwrap();
        assert_eq!(
            projects.all()[0].worktrees().count(),
            0,
            "its last view takes its row"
        );
        assert_eq!(projects.all().len(), 1, "and the project stays with no row");
        assert_eq!(projects.terminals().count(), 0);
        let gone = change(&projects, Change::Close { view: two });
        assert!(gone.unwrap_err().contains("no view has the id"));

        let vault = project(&mut projects, "/w/vault");
        let own = own(&projects, vault);
        let three = opened(&mut projects, own, 102, Placed::Alone);
        (projects, _) = change(&projects, Change::Close { view: three }).unwrap();
        assert!(
            layout(&projects, own).is_empty(),
            "a folder's worktree is its project, and stays"
        );
    }

    #[test]
    fn terminals_reorder_into_the_slots_of_the_tabs_they_are_laid_in() {
        let mut projects = Projects::default();
        let lune = clone(&mut projects, "/w/lune", &[]);
        let main = worktree(&mut projects, lune, "/w/lune/main");
        let one = first(&projects, main);
        let tabs = |projects: &Projects| -> Vec<Vec<ViewId>> {
            let laid = layout(projects, main).laid().unwrap();
            let ids = |tab: &Tab| tab.views().map(layout::Leaf::id).collect();
            laid.tabs().iter().map(ids).collect()
        };
        let two = opened(&mut projects, main, 101, Placed::Tab);
        let right = Placed::Beside {
            at: two,
            towards: layout::Towards::Right,
        };
        let three = opened(&mut projects, main, 102, right);
        let welcome = ViewId::of(103).unwrap();
        let open_welcome = Change::Open {
            worktree: main,
            view: View::Welcome(welcome),
            placed: Placed::Tab,
            size: Size::of(80, 24).unwrap(),
        };
        (projects, _) = change(&projects, open_welcome).unwrap();
        projects = projects.relaid(Relaid::Focus { view: three }).unwrap();
        let fill = Relaid::Fill {
            worktree: main,
            full: Some(three),
        };
        projects = projects.relaid(fill).unwrap();
        assert_eq!(
            tabs(&projects),
            [vec![one], vec![two, three], vec![welcome]]
        );
        let reorder = |seen: &[ViewId], terminals: &[ViewId]| Change::ReorderTerminals {
            worktree: main,
            seen: seen.to_vec(),
            terminals: terminals.to_vec(),
        };

        (projects, _) = change(
            &projects,
            reorder(&[one, two, three, welcome], &[one, three, two, welcome]),
        )
        .unwrap();
        assert_eq!(
            tabs(&projects),
            [vec![one], vec![three, two], vec![welcome]],
            "views reordered in one tab trade panes"
        );
        assert_eq!(
            layout(&projects, main).full(),
            Some(three),
            "and a tab that holds the same views stays filled"
        );

        (projects, _) = change(
            &projects,
            reorder(&[one, three, two, welcome], &[three, welcome, one, two]),
        )
        .unwrap();
        assert_eq!(
            tabs(&projects),
            [vec![three], vec![welcome, one], vec![two]],
            "any view moved past a tab's edge trades tabs, welcome included"
        );
        let laid = layout(&projects, main).laid().unwrap();
        assert_eq!(
            laid.last_focus(),
            three,
            "the view shown stays shown in its new tab"
        );
        assert_eq!(laid.active(), 0);
        let split = laid.tab_of(one).unwrap();
        assert_eq!(
            split.full(),
            None,
            "a tab whose views change is filled by none"
        );
        assert_eq!(
            split.focus(),
            welcome,
            "and focuses the view in its focus's slot"
        );

        let is_stale = |it| matches!(it, Err(Refused::Stale(why)) if why.contains("since"));
        for seen in [
            vec![one, three, two, welcome],
            vec![three, welcome, one],
            vec![],
        ] {
            assert!(is_stale(refused(
                &projects,
                reorder(&seen, &[one, two, three, welcome])
            )));
        }
        let gone = ViewId::of(99).unwrap();
        for wanted in [
            vec![one, two],
            vec![one, two, two, welcome],
            vec![one, two, three, welcome, gone],
        ] {
            let unlike =
                change(&projects, reorder(&[three, welcome, one, two], &wanted)).unwrap_err();
            assert!(
                unlike.contains("asked for are not the views laid"),
                "{unlike}"
            );
        }
        let nowhere = Change::ReorderTerminals {
            worktree: WorktreeId::of(99).unwrap(),
            seen: vec![],
            terminals: vec![],
        };
        assert!(change(&projects, nowhere).is_err());
        assert_eq!(
            tabs(&projects),
            [vec![three], vec![welcome, one], vec![two]],
            "a reorder refused moves nothing"
        );
    }

    #[test]
    fn a_tab_holds_a_split_of_its_own_and_goes_with_its_last_view() {
        let mut projects = Projects::default();
        let lune = clone(&mut projects, "/w/lune", &[]);
        let main = worktree(&mut projects, lune, "/w/lune/main");
        let one = first(&projects, main);
        let tabs = |projects: &Projects| -> Vec<Vec<ViewId>> {
            let laid = layout(projects, main).laid().unwrap();
            let ids = |tab: &Tab| tab.views().map(layout::Leaf::id).collect();
            laid.tabs().iter().map(ids).collect()
        };
        let active = |projects: &Projects| layout(projects, main).laid().unwrap().active();
        let two = opened(&mut projects, main, 101, Placed::Tab);
        assert_eq!(
            tabs(&projects),
            [vec![one], vec![two]],
            "a tab opens after the active one"
        );
        assert_eq!(active(&projects), 1, "and is focused");
        let right = Placed::Beside {
            at: two,
            towards: layout::Towards::Right,
        };
        let three = opened(&mut projects, main, 102, right);
        assert_eq!(
            tabs(&projects),
            [vec![one], vec![two, three]],
            "a split opens in the tab of the view it is beside"
        );
        projects = projects.relaid(Relaid::Focus { view: one }).unwrap();
        assert_eq!(active(&projects), 0);
        let four = opened(&mut projects, main, 103, Placed::Tab);
        assert_eq!(
            tabs(&projects),
            [vec![one], vec![four], vec![two, three]],
            "a tab opens right after the active one"
        );
        projects = projects.relaid(Relaid::Focus { view: three }).unwrap();
        projects = projects.relaid(Relaid::Focus { view: four }).unwrap();
        let laid = layout(&projects, main).laid().unwrap();
        assert_eq!(
            laid.tab_of(two).map(Tab::focus),
            Some(three),
            "a tab keeps its own focus while another is active"
        );
        assert_eq!(laid.tab_in_order(four, layout::Order::Next), Some(three));
        assert_eq!(laid.tab_in_order(one, layout::Order::Previous), Some(three));
        assert_eq!(
            laid.beside(two, layout::Direction::Right, Size::of(80, 24).unwrap()),
            Some(three),
            "a step between panes stays in the tab"
        );
        assert_eq!(
            laid.beside(four, layout::Direction::Right, Size::of(80, 24).unwrap()),
            None
        );
        let across = change(&projects, Change::Swap { one, other: two });
        assert!(
            across.unwrap_err().contains("two tabs"),
            "a swap stays in a tab"
        );

        (projects, _) = change(&projects, Change::Close { view: four }).unwrap();
        assert_eq!(
            tabs(&projects),
            [vec![one], vec![two, three]],
            "a tab goes with its last view"
        );
        assert_eq!(
            layout(&projects, main).last_focus(),
            Some(three),
            "and the next tab is active"
        );
        projects = projects.relaid(Relaid::Focus { view: one }).unwrap();
        (projects, _) = change(&projects, Change::Close { view: one }).unwrap();
        assert_eq!(tabs(&projects), [vec![two, three]]);
        assert_eq!(layout(&projects, main).last_focus(), Some(three));
        (projects, _) = change(&projects, Change::Close { view: three }).unwrap();
        assert_eq!(
            layout(&projects, main).last_focus(),
            Some(two),
            "a pane closed gives its tab's focus to its heir"
        );

        let five = opened(&mut projects, main, 104, Placed::Tab);
        let six = opened(&mut projects, main, 105, Placed::Tab);
        projects = projects.relaid(Relaid::Focus { view: six }).unwrap();
        (projects, _) = change(&projects, Change::Close { view: six }).unwrap();
        assert_eq!(
            layout(&projects, main).last_focus(),
            Some(five),
            "the last tab closed makes the one before it active"
        );
        arranged(&mut projects, main, Arranged::Panes);
        assert_eq!(
            tabs(&projects),
            [vec![two, five]],
            "panes gather every tab into one"
        );
        assert_eq!(layout(&projects, main).last_focus(), Some(five));
        arranged(&mut projects, main, Arranged::Tabs);
        assert_eq!(
            tabs(&projects),
            [vec![two], vec![five]],
            "tabs give each view its own"
        );
        assert_eq!(active(&projects), 1);
    }

    #[test]
    fn a_terminal_moved_splits_the_active_tab_where_there_is_room_and_else_opens_a_tab() {
        let mut projects = Projects::default();
        let lune = clone(&mut projects, "/w/lune", &[]);
        let main = worktree(&mut projects, lune, "/w/lune/main");
        let feat = worktree(&mut projects, lune, "/w/lune/feat");
        let one = first(&projects, main);
        let two = opened(&mut projects, main, 101, Placed::Tab);
        let three = opened(&mut projects, main, 102, Placed::Tab);
        let tabs = |projects: &Projects| layout(projects, feat).tabs().len();
        let moving = |projects: &Projects, terminal: ViewId, size| {
            projects
                .moved(
                    terminal,
                    MoveTo::Worktree(feat),
                    size,
                    false,
                    MovePlacement::FitOrTab,
                    counting(),
                )
                .unwrap()
                .0
        };
        projects = moving(&projects, one, Size::of(80, 24).unwrap());
        assert_eq!(
            tabs(&projects),
            1,
            "a view moved splits the active tab with room"
        );
        assert_eq!(layout(&projects, feat).len(), 2);
        projects = moving(&projects, two, Size::of(5, 3).unwrap());
        assert_eq!(tabs(&projects), 2, "and with none opens a tab");
        assert!(layout(&projects, feat).holds(two));
        assert_eq!(views_of(&projects, main), [three]);
    }

    #[test]
    fn a_moved_terminal_leaves_its_layout_whole_for_another() {
        let mut projects = Projects::default();
        let lune = clone(&mut projects, "/w/lune", &[]);
        let main = worktree(&mut projects, lune, "/w/lune/main");
        let feat = worktree(&mut projects, lune, "/w/lune/feat");
        let (one, three) = (first(&projects, main), first(&projects, feat));
        let right = Placed::Beside {
            at: one,
            towards: layout::Towards::Right,
        };
        let two = opened(&mut projects, main, 101, right);
        let name = Some(Name::parse("tests").unwrap());
        (projects, _) = change(
            &projects,
            Change::RenameTerminal {
                terminal: two,
                to: name,
            },
        )
        .unwrap();
        let size = Size::of(80, 24).unwrap();
        let mut drawn = counting();
        let mut moving = |projects: &Projects, terminal: ViewId, to| {
            let taken = |id: &Id| projects.holds(*id);
            projects.moved(terminal, to, size, false, MovePlacement::FitOrTab, || {
                loop {
                    let id = drawn()?;
                    if !taken(&id) {
                        return Ok(id);
                    }
                }
            })
        };
        let to;
        (projects, to) = moving(&projects, two, MoveTo::Worktree(feat)).unwrap();
        assert_eq!(to, feat, "a move into a worktree there lands in it");
        assert_eq!(views_of(&projects, main), [one]);
        assert_eq!(views_of(&projects, feat), [three, two]);
        let (_, moved) = projects.holding_terminal(two).unwrap();
        assert_eq!(
            moved.name().map(Name::as_str),
            Some("tests"),
            "a terminal moves whole"
        );
        let again = moving(&projects, two, MoveTo::Worktree(feat));
        assert!(again.unwrap_err().contains("already"));
        let nowhere = MoveTo::Worktree(WorktreeId::of(99).unwrap());
        assert!(
            moving(&projects, two, nowhere)
                .unwrap_err()
                .contains("no worktree")
        );

        let fix = MoveTo::Made {
            project: lune,
            subfolder: tree("fix"),
        };
        let (moved, fix) = moving(&projects, one, fix).unwrap();
        projects = moved;
        assert_eq!(views_of(&projects, fix), [one], "holding the one moved");
        assert!(
            projects.find(main).is_none(),
            "a worktree goes with its last terminal moved out"
        );
        let vault = project(&mut projects, "/w/vault");
        let into_folder = MoveTo::Made {
            project: vault,
            subfolder: tree("sub"),
        };
        assert!(
            moving(&projects, two, into_folder)
                .unwrap_err()
                .contains("holds no worktree")
        );
        let too_long = MoveTo::Made {
            project: lune,
            subfolder: tree(&"a".repeat(PATH_BYTES_MAX)),
        };
        assert!(
            moving(&projects, two, too_long)
                .unwrap_err()
                .contains("longer than"),
            "an overlong combined worktree path is refused cleanly"
        );
    }

    #[test]
    fn a_layout_s_last_focus_is_the_view_opened_or_focused_last_and_goes_to_the_heir_of_one_gone() {
        let mut projects = Projects::default();
        let lune = clone(&mut projects, "/w/lune", &[]);
        let main = worktree(&mut projects, lune, "/w/lune/main");
        let feat = worktree(&mut projects, lune, "/w/lune/feat");
        let (one, four) = (first(&projects, main), first(&projects, feat));
        let last_focus = |projects: &Projects, worktree| layout(projects, worktree).last_focus();
        assert_eq!(
            last_focus(&projects, main),
            Some(one),
            "a new worktree focuses its first view"
        );
        let right = Placed::Beside {
            at: one,
            towards: layout::Towards::Right,
        };
        let two = opened(&mut projects, main, 101, right);
        assert_eq!(
            last_focus(&projects, main),
            Some(two),
            "a view opened takes the focus"
        );
        projects = projects.relaid(Relaid::Focus { view: one }).unwrap();
        assert_eq!(last_focus(&projects, main), Some(one));
        let down = Placed::Beside {
            at: two,
            towards: layout::Towards::Down,
        };
        let three = opened(&mut projects, main, 102, down);
        projects = projects.relaid(Relaid::Focus { view: two }).unwrap();

        (projects, _) = change(&projects, Change::Close { view: two }).unwrap();
        assert_eq!(
            last_focus(&projects, main),
            Some(three),
            "a closed view's heir takes it"
        );
        let size = Size::of(80, 24).unwrap();
        let (terminal, to) = (TerminalViewId::new(three), MoveTo::Worktree(feat));
        (projects, _) = projects
            .moved(
                terminal.view(),
                to,
                size,
                false,
                MovePlacement::FitOrTab,
                counting(),
            )
            .unwrap();
        assert_eq!(
            last_focus(&projects, main),
            Some(one),
            "and a moved view's heir"
        );
        assert_eq!(
            last_focus(&projects, feat),
            Some(four),
            "a moved view takes no focus where it goes"
        );
        projects = projects.relaid(Relaid::Focus { view: four }).unwrap();
        (projects, _) = projects
            .moved(
                terminal.view(),
                MoveTo::Worktree(main),
                size,
                true,
                MovePlacement::FitOrTab,
                counting(),
            )
            .unwrap();
        let both = (last_focus(&projects, main), last_focus(&projects, feat));
        assert_eq!(
            both,
            (Some(three), Some(four)),
            "unless a client followed it there"
        );

        let fill = |full| Relaid::Fill {
            worktree: main,
            full,
        };
        let shown =
            |projects: &Projects| (layout(projects, main).full(), last_focus(projects, main));
        projects = projects.relaid(Relaid::Focus { view: one }).unwrap();
        arranged(&mut projects, main, Arranged::Panes);
        assert_eq!(
            last_focus(&projects, main),
            Some(one),
            "panes keep the tab focused last"
        );
        projects = projects.relaid(fill(Some(three))).unwrap();
        assert_eq!(
            shown(&projects),
            (Some(three), Some(three)),
            "a view that fills is the focus"
        );
        projects = projects.relaid(fill(None)).unwrap();
        assert_eq!(
            shown(&projects),
            (None, Some(three)),
            "and stays it once tiled again"
        );
        projects = projects.relaid(fill(Some(three))).unwrap();
        projects = projects.relaid(Relaid::Focus { view: three }).unwrap();
        assert_eq!(
            shown(&projects),
            (Some(three), Some(three)),
            "a focus on it keeps it full"
        );
        projects = projects.relaid(Relaid::Focus { view: one }).unwrap();
        assert_eq!(
            shown(&projects),
            (None, Some(one)),
            "and a focus on another tiles the rest"
        );
        let gone = projects.relaid(Relaid::Focus { view: two });
        assert!(
            gone.unwrap_err().contains("has the id"),
            "a view gone takes no focus"
        );
    }

    fn git_at(root: &str, dirs: &[&str], at: &str) -> Spot {
        let dirs = dirs.iter().map(|it| dir(it)).collect();
        Spot::in_git(dir(root), Listed::of_dirs(dirs).unwrap(), dir(at)).unwrap()
    }

    #[test]
    fn a_git_clone_s_linked_worktree_is_its_own_whatever_project_is_around_it() {
        let linked = "/home/me/.local/lune/app-1/feat";
        let dirs = ["/w/app", linked];
        let mut projects = Projects::default();
        let around = project(&mut projects, "/home/me/.local");
        let add = |spot: Spot| Change::AddProject { spot, name: None };
        let change = add(git_at("/w/app", &dirs, "/w/app"));
        (projects, _) = refused(&projects, change).unwrap();
        let app = projects.all()[1].id();
        assert_ne!(app, around);

        let (joined, made) = refused(&projects, joining(git_at("/w/app", &dirs, linked))).unwrap();
        let Some(Made::Worktree(feat)) = made else {
            panic!("a worktree is made: {made:?}");
        };
        let (held_by, _) = joined.find(feat).unwrap();
        assert_eq!(held_by.id(), app);
        assert_eq!(held_by.folder(feat), Some(dir(linked)));
    }

    #[test]
    fn a_linked_worktree_kept_as_its_own_project_keeps_its_terminals() {
        let linked = "/w/app-feat";
        let dirs = ["/w/app", linked];
        for legacy_first in [true, false] {
            let mut projects = Projects::default();
            let add = |spot: Spot| Change::AddProject { spot, name: None };
            let app = add(git_at("/w/app", &dirs, "/w/app"));
            let app = if legacy_first {
                Some(app)
            } else {
                (projects, _) = refused(&projects, app).unwrap();
                None
            };
            let legacy = project(&mut projects, linked);
            if let Some(app) = app {
                (projects, _) = refused(&projects, app).unwrap();
            }
            let own = own(&projects, legacy);
            let terminal = opened(&mut projects, own, 90, Placed::Alone);
            let terminal = TerminalViewId::new(terminal);
            let there = || git_at("/w/app", &dirs, linked);
            assert_eq!(projects.home(terminal, &there()), None, "{legacy_first}");
            let (_, joined) = refused(&projects, joining(there())).unwrap();
            assert_eq!(joined, Some(Made::Found(own)), "{legacy_first}");
        }
    }

    #[test]
    fn a_folder_is_rooted_as_a_git_clone_only_at_its_main_worktree() {
        let mut projects = Projects::default();
        project(&mut projects, "/w/app");
        let rooted = |dirs: &[&str]| {
            let dirs = dirs.iter().map(|it| dir(it)).collect();
            let change = Change::Rooted {
                root: dir("/w/app"),
                listed: Listed::of_dirs(dirs).unwrap(),
            };
            let (changed, _) = refused(&projects, change).unwrap();
            matches!(changed.all()[0].holds(), Holds::Git(_))
        };
        assert!(!rooted(&["/w/app-feat"]));
        assert!(rooted(&["/w/app", "/w/app-feat"]));
    }

    #[test]
    fn a_terminal_s_home_is_the_worktree_its_folder_is_in() {
        let mut projects = Projects::default();
        let lune = clone(&mut projects, "/w/lune", &["main", "feat"]);
        let vault = project(&mut projects, "/w/vault");
        let main = at(&projects, "/w/lune/main").unwrap();
        let feat = at(&projects, "/w/lune/feat").unwrap();
        let terminal = TerminalViewId::new(first(&projects, main));
        let home = |spot: Spot| projects.home(terminal, &spot);
        assert_eq!(home(spot_at("/w/lune", "main")), None);
        assert_eq!(
            home(spot_at("/w/lune", "feat")),
            Some(MoveTo::Worktree(feat))
        );
        let fix = MoveTo::Made {
            project: lune,
            subfolder: tree("fix"),
        };
        assert_eq!(home(spot_at("/w/lune", "fix")), Some(fix));
        assert_eq!(
            home(clone_of("/w/lune", &[])),
            None,
            "no worktree holds the root"
        );
        assert_eq!(
            home(folder("/w/vault/notes")),
            Some(MoveTo::Worktree(own(&projects, vault)))
        );
        assert_eq!(home(folder("/home/me")), None, "outside every project");
        assert_eq!(home(spot_at("/home/me/elo", "main")), None);
        let gone = TerminalViewId::new(ViewId::of(7).unwrap());
        assert_eq!(projects.home(gone, &spot_at("/w/lune", "feat")), None);
    }

    #[test]
    fn an_open_taken_back_takes_its_worktree_with_it() {
        let mut projects = Projects::default();
        let lune = clone(&mut projects, "/w/lune", &[]);
        let main = worktree(&mut projects, lune, "/w/lune/main");
        let one = first(&projects, main);
        let unopen = || Change::Unopen {
            terminal: TerminalViewId::new(one),
        };
        (projects, _) = change(&projects, unopen()).unwrap();
        assert!(
            projects.find(main).is_none(),
            "a worktree goes with the last open taken back"
        );
        let gone = change(&projects, unopen());
        assert!(gone.unwrap_err().contains("no view has the id"));
    }

    #[test]
    fn a_worktree_closes_with_its_terminals() {
        let mut projects = Projects::default();
        let lune = clone(&mut projects, "/w/lune", &[]);
        let main = worktree(&mut projects, lune, "/w/lune/main");
        let kept = worktree(&mut projects, lune, "/w/lune/fix");
        let one = first(&projects, main);
        let right = Placed::Beside {
            at: one,
            towards: layout::Towards::Right,
        };
        opened(&mut projects, main, 101, right);
        projects = projects.closed(Closing::Worktree(main)).unwrap();
        let left = projects.all()[0].worktrees().map(|it| it.id);
        assert_eq!(left.collect::<Vec<_>>(), [kept], "a closed worktree goes");
        assert_eq!(projects.terminals().count(), 1, "the other keeps its own");
        projects = projects.closed(Closing::Worktree(kept)).unwrap();
        assert_eq!(
            projects.all()[0].worktrees().count(),
            0,
            "and goes too, closed"
        );
        let vault = project(&mut projects, "/w/vault");
        let own = own(&projects, vault);
        opened(&mut projects, own, 102, Placed::Alone);
        projects = projects.closed(Closing::Worktree(own)).unwrap();
        assert!(
            layout(&projects, own).is_empty(),
            "a folder's worktree stays, empty"
        );
        let unknown = projects.closed(Closing::Worktree(WorktreeId::of(99).unwrap()));
        assert!(unknown.unwrap_err().contains("no worktree has the id"));
    }

    #[test]
    fn the_worktree_gone_to_last_is_the_one_used_last_whatever_the_clock_says() {
        let mut projects = Projects::default();
        let lune = clone(&mut projects, "/w/lune", &[]);
        let one = worktree(&mut projects, lune, "/w/lune/one");
        let two = worktree(&mut projects, lune, "/w/lune/two");
        let used = |projects: &Projects, worktree| projects.find(worktree).unwrap().1.used();
        assert_eq!(
            used(&projects, one),
            None,
            "a worktree never gone to is used never"
        );
        let went = |worktree, millis| Change::Went {
            worktree,
            at: Used::of_millis(millis),
        };
        (projects, _) = change(&projects, went(one, 5_000)).unwrap();
        assert_eq!(used(&projects, one), Some(Used::of_millis(5_000)));
        (projects, _) = change(&projects, went(two, 4_000)).unwrap();
        assert_eq!(
            used(&projects, two),
            Some(Used::of_millis(5_001)),
            "a clock set back"
        );
        (projects, _) = change(&projects, went(one, 9_000)).unwrap();
        assert_eq!(used(&projects, one), Some(Used::of_millis(9_000)));
        let (same, _) = change(&projects, went(one, 8_000)).unwrap();
        assert_eq!(
            same, projects,
            "a go to the worktree used last changes nothing"
        );
        let (same, _) = change(&projects, went(one, 10_000)).unwrap();
        assert_eq!(same, projects, "however late the clock says it is");
        let unknown = went(WorktreeId::of(7).unwrap(), 1);
        assert!(
            change(&projects, unknown)
                .unwrap_err()
                .contains("no worktree has the id")
        );
        let at = SystemTime::UNIX_EPOCH + Duration::from_millis(1_234);
        assert_eq!(
            (Used::at(at).millis(), Used::of_millis(1_234).time()),
            (1_234, at)
        );
        let far = SystemTime::UNIX_EPOCH + Duration::from_millis(u64::MAX);
        assert_eq!(
            Used::at(far).millis(),
            CLOCK_MILLIS_MAX,
            "a clock past 9999 is held there"
        );
        assert_eq!(
            Used::read(USED_MILLIS_MAX),
            Ok(Used::of_millis(USED_MILLIS_MAX))
        );
        let past = Used::read(USED_MILLIS_MAX + 1).unwrap_err();
        assert!(past.contains("is past"), "{past}");
        (projects, _) = change(&projects, went(two, 1)).unwrap();
        (projects, _) = change(&projects, went(one, USED_MILLIS_MAX)).unwrap();
        let refused = change(&projects, went(two, 1)).unwrap_err();
        assert!(refused.contains("no worktree is used past"), "{refused}");
        let (same, _) = change(&projects, went(one, 1)).unwrap();
        assert_eq!(same, projects, "the worktree used last is gone to still");
    }

    #[test]
    fn a_use_said_over_the_api_is_read_back_as_the_millisecond_it_was() {
        let used = Used::of_millis(1_763_460_000_123);
        assert_eq!(Used::of_api(used.time().into()), Ok(used));
        let at = |seconds, nanos| prost_types::Timestamp { seconds, nanos };
        let between = Used::of_api(at(1, 500)).unwrap_err();
        assert!(between.contains("no whole millisecond"), "{between}");
        let before = Used::of_api(at(-1, 0)).unwrap_err();
        assert!(before.contains("before 1970"), "{before}");
        let latest = Used::of_millis(USED_MILLIS_MAX);
        assert_eq!(
            Used::of_api(latest.time().into()),
            Ok(latest),
            "the latest a use is kept at"
        );
        let later = SystemTime::UNIX_EPOCH + Duration::from_millis(USED_MILLIS_MAX + 1);
        let past = Used::of_api(later.into()).unwrap_err();
        assert!(past.contains("a use past"), "{past}");
    }

    #[test]
    fn the_newest_use_is_the_last_none_is_older_than_any_and_a_tie_goes_to_the_first() {
        let worktree = |id: usize| WorktreeId::of(u64::try_from(id).unwrap()).unwrap();
        let (one, two) = (worktree(1), worktree(2));
        let used = |millis| Some(Used::of_millis(millis));
        assert_eq!(last_used([]), None);
        assert_eq!(last_used([(one, used(4)), (two, used(5))]), Some(two));
        assert_eq!(last_used([(one, used(5)), (two, used(4))]), Some(one));
        assert_eq!(last_used([(one, None), (two, used(0))]), Some(two));
        assert_eq!(last_used([(one, used(0)), (two, None)]), Some(one));
        assert_eq!(last_used([(one, used(5)), (two, used(5))]), Some(one));
        assert_eq!(last_used([(one, None), (two, None)]), Some(one));
        let kept = (1..=WORKTREES_MAX).map(|id| (worktree(id), None));
        assert_eq!(last_used(kept), Some(one), "as many as are kept");
    }

    #[test]
    #[should_panic(expected = "worktrees are given, over")]
    fn more_worktrees_than_are_kept_are_never_given_to_pick_from() {
        let worktree = |id: usize| WorktreeId::of(u64::try_from(id).unwrap()).unwrap();
        let _ = last_used((1..=WORKTREES_MAX + 1).map(|id| (worktree(id), None)));
    }

    #[test]
    fn a_worktree_stays_in_its_folder_wherever_its_terminals_go() {
        let mut projects = Projects::default();
        let lune = clone(&mut projects, "/w/lune", &[]);
        let main = worktree(&mut projects, lune, "/w/lune/main");
        let one = first(&projects, main);
        let terminal = TerminalViewId::new(one);
        let ran = Ran {
            terminal,
            folder: dir("/w/lune/fix/src"),
            runs: Runs::Shell,
        };
        (projects, _) = change(&projects, Change::Ran(vec![ran])).unwrap();
        let (project, worktree) = projects.find(main).unwrap();
        assert_eq!(project.folder(worktree.id()), Some(dir("/w/lune/main")));
        assert_eq!(
            projects.holding_terminal(one).unwrap().1.folder(),
            &dir("/w/lune/fix/src")
        );
    }

    #[test]
    fn a_listing_of_a_clone_s_worktrees_adds_none_and_forgets_the_unlisted_with_no_terminal() {
        let mut projects = Projects::default();
        let lune = clone(&mut projects, "/w/lune", &["main", "gone", "held"]);
        let vault = project(&mut projects, "/w/vault");
        let gone = at(&projects, "/w/lune/gone").unwrap();
        welcomed_alone(&mut projects, gone, 100);
        let main = at(&projects, "/w/lune/main").unwrap();
        let listed = |projects: &Projects, root: &str, at: &[&str]| {
            let mut clones = projects.clones();
            let seen = clones
                .find(|(it, _)| *it == dir(root))
                .map(|(_, seen)| seen);
            let seen = seen.unwrap_or_default();
            Change::Listed {
                root: dir(root),
                listed: listing(at),
                seen,
            }
        };
        let stale = listed(&projects, "/w/lune", &["main", "new"]);
        let late = worktree(&mut projects, lune, "/w/lune/late");
        welcomed_alone(&mut projects, late, 101);
        (projects, _) = change(&projects, stale).unwrap();
        assert_eq!(
            at(&projects, "/w/lune/gone"),
            None,
            "seen, not listed and no terminal: gone"
        );
        assert!(
            at(&projects, "/w/lune/held").is_some(),
            "unlisted, its terminal keeps it"
        );
        let kept = at(&projects, "/w/lune/late");
        assert_eq!(kept, Some(late), "one made since it was listed stays");
        let again = listed(&projects, "/w/lune", &["main", "new"]);
        (projects, _) = change(&projects, again).unwrap();
        assert_eq!(
            at(&projects, "/w/lune/late"),
            None,
            "seen and not listed, it goes"
        );
        let held = projects.project_of(lune).unwrap();
        let folders: Vec<Dir> = held.placed().map(|(folder, _)| folder).collect();
        assert_eq!(
            folders,
            ["/w/lune/held", "/w/lune/main"].map(dir),
            "new is opened by hand"
        );
        assert_eq!(
            at(&projects, "/w/lune/main"),
            Some(main),
            "listed again, it keeps its own"
        );
        let (same, _) = change(&projects, listed(&projects, "/w/vault", &[])).unwrap();
        assert_eq!(same, projects, "a folder's project lists no worktrees");
        assert_eq!(own(&projects, vault), own(&same, vault));
        let unknown = change(&projects, listed(&projects, "/w/elo", &["main"]))
            .unwrap()
            .0;
        assert_eq!(unknown, projects, "a clone of no project");
    }

    #[test]
    fn a_worktree_gone_from_git_goes_if_it_holds_welcome_views_alone() {
        let mut projects = Projects::default();
        clone(&mut projects, "/w/lune", &["main", "welcomed", "both"]);
        let welcome = |projects: &mut Projects, worktree, id, placed| {
            let view = View::Welcome(ViewId::of(id).unwrap());
            let size = Size::of(80, 24).unwrap();
            let open = Change::Open {
                worktree,
                view,
                placed,
                size,
            };
            (*projects, _) = change(projects, open).unwrap();
        };
        let welcomed = at(&projects, "/w/lune/welcomed").unwrap();
        welcomed_alone(&mut projects, welcomed, 100);
        let both = at(&projects, "/w/lune/both").unwrap();
        let one = first(&projects, both);
        let right = Placed::Beside {
            at: one,
            towards: layout::Towards::Right,
        };
        welcome(&mut projects, both, 102, right);
        let seen = projects
            .clones()
            .find(|(it, _)| *it == dir("/w/lune"))
            .unwrap()
            .1;
        let listed = Change::Listed {
            root: dir("/w/lune"),
            listed: listing(&["main"]),
            seen,
        };
        (projects, _) = change(&projects, listed).unwrap();
        assert_eq!(
            at(&projects, "/w/lune/welcomed"),
            None,
            "a welcome view holds nothing"
        );
        assert!(
            projects.holding_view(ViewId::of(100).unwrap()).is_none(),
            "it goes with it"
        );
        assert_eq!(
            at(&projects, "/w/lune/both"),
            Some(both),
            "a terminal keeps it"
        );
        assert_eq!(layout(&projects, both).len(), 2, "with its welcome view");
    }

    #[test]
    fn a_folder_s_project_becomes_its_clone_s_with_its_worktree_where_its_terminals_are() {
        let mut projects = Projects::default();
        let lune = project(&mut projects, "/w/lune");
        let own = own(&projects, lune);
        let one = opened(&mut projects, own, 100, Placed::Alone);
        let right = Placed::Beside {
            at: one,
            towards: layout::Towards::Right,
        };
        let two = opened(&mut projects, own, 101, right);
        let ran = |terminal: ViewId, at: &str| Ran {
            terminal: TerminalViewId::new(terminal),
            folder: dir(at),
            runs: Runs::Shell,
        };
        let both = vec![ran(one, "/w/lune/feat/src"), ran(two, "/w/lune/feat")];
        (projects, _) = change(&projects, Change::Ran(both)).unwrap();
        let rooted = |root: &str, at: &[&str]| Change::Rooted {
            root: dir(root),
            listed: listing(at),
        };
        let (same, _) = change(&projects, rooted("/w/lune", &[])).unwrap();
        assert_eq!(same, projects, "with no worktree yet, it stays a folder's");
        let (same, _) = change(&projects, rooted("/w/elo", &["main"])).unwrap();
        assert_eq!(same, projects, "a clone of no project");

        (projects, _) = change(&projects, rooted("/w/lune", &["feat", "main"])).unwrap();
        let held = projects.project_of(lune).unwrap();
        assert!(is_clone(held));
        assert_eq!(
            held.folder(own),
            Some(dir("/w/lune/feat")),
            "it goes where its terminals are"
        );
        let homes = [one, two].map(|it| projects.holding_terminal(it).map(|(home, _)| home.id()));
        assert_eq!(homes, [Some(own), Some(own)]);
        assert_eq!(held.worktrees().count(), 1, "the others are opened by hand");
        let again = rooted("/w/lune", &["feat", "fix", "main"]);
        let (same, _) = change(&projects, again).unwrap();
        assert_eq!(
            same, projects,
            "a clone's project is rooted once, and listed after"
        );

        let elo = project(&mut projects, "/w/elo");
        (projects, _) = change(&projects, rooted("/w/elo", &["main"])).unwrap();
        let held = projects.project_of(elo).unwrap().holds();
        assert_eq!(
            held,
            &Holds::Clone(Vec::new()),
            "a folder rooted with no view opens none"
        );
    }

    #[test]
    fn an_opens_reads_back_what_it_says_and_a_command_names_its_program() {
        let argv = ["cargo", "test", "it's"].map(str::to_owned).to_vec();
        let command = Opens::Command(Argv::parse(argv).unwrap());
        assert_eq!(Opens::of_api(Some(command.to_api())), Ok(command));
        assert_eq!(Opens::of_api(Some(Opens::Shell.to_api())), Ok(Opens::Shell));
        let nothing = "it says nothing to open".to_owned();
        assert_eq!(Opens::of_api(None), Err(nothing.clone()));
        assert_eq!(Opens::of_api(Some(api::Opens { runs: None })), Err(nothing));
        let empty = api::opens::Runs::Command(api::Argv { words: Vec::new() });
        let empty = Opens::of_api(Some(api::Opens { runs: Some(empty) }));
        assert_eq!(empty, Err("an argv names no program".to_owned()));
        let unnamed = Argv::parse(vec![String::new(), "x".to_owned()]);
        assert_eq!(
            unnamed,
            Err("an argv names its program with an empty word".to_owned())
        );
    }

    #[test]
    fn a_worktree_is_made_with_its_first_terminal_running_what_was_asked() {
        let mut projects = Projects::default();
        let clone_id = clone(&mut projects, "/w/lune", &[]);
        let argv = ["cargo", "test", "it's"].map(str::to_owned).to_vec();
        let opens = Opens::Command(Argv::parse(argv).unwrap());
        let spot = spot_at("/w/lune", "fix");
        let fixing = Change::AddWorktree {
            project: clone_id,
            spot,
            name: None,
            opens,
        };
        let Made::Worktree(fix) = add(&mut projects, fixing) else {
            panic!("a worktree with no row is made");
        };
        let (_, first) = projects.holding_terminal(first(&projects, fix)).unwrap();
        assert_eq!(
            first.folder(),
            &dir("/w/lune/fix"),
            "it starts in the worktree's folder"
        );
        let line = Line::parse("cargo test 'it'\\''s'").unwrap();
        assert_eq!(first.runs(), &Runs::Command(line));
        let (same, found) = change(&projects, add_in(clone_id, spot_at("/w/lune", "fix"))).unwrap();
        assert_eq!(
            (same == projects, found),
            (true, Some(Made::Found(fix))),
            "opens no other"
        );
        assert!(
            Argv::parse(vec!["\u{7}".to_owned()])
                .unwrap_err()
                .contains("control character")
        );

        let start = starting(folder("/w/vault"));
        let Made::Worktree(own) = add(&mut projects, start) else {
            panic!("a start in a folder of no project makes it");
        };
        assert_eq!(
            layout(&projects, own).len(),
            1,
            "a folder made by a start opens its shell"
        );
        let notes = project(&mut projects, "/w/notes");
        let own = self::own(&projects, notes);
        assert!(
            layout(&projects, own).is_empty(),
            "a folder's project added by hand opens none"
        );
    }

    #[test]
    fn a_clone_s_project_is_checked_to_hold_one_worktree_per_folder() {
        let mut projects = Projects::default();
        let lune = clone(&mut projects, "/w/lune", &["main"]);
        project(&mut projects, "/w/vault");
        let with = |projects: &Projects, at: &str| {
            let mut all = projects.all().to_vec();
            let held = all.iter_mut().find(|it| it.id == lune).unwrap();
            let Holds::Clone(rows) = &mut held.holds else {
                panic!("lune is a clone")
            };
            let mut copy = rows[0].1.clone();
            copy.id = WorktreeId::of(999).unwrap();
            copy.layout = Laid::first(View::Welcome(ViewId::of(998).unwrap()));
            rows.push((tree(at), copy));
            Projects::checked(all)
        };
        let twice = with(&projects, "main").unwrap_err();
        assert_eq!(twice, "/w/lune/main holds two of project lune's worktrees");
        assert!(with(&projects, "fix").is_ok());
    }

    #[test]
    fn no_two_projects_kept_share_a_name() {
        let mut projects = Projects::default();
        project(&mut projects, "/w/one/notes");
        let other = project(&mut projects, "/w/two/notes");
        let names: Vec<&str> = projects.all().iter().map(|it| it.name.as_str()).collect();
        assert_eq!(names, ["notes", "notes-2"]);
        let mut all = projects.all().to_vec();
        all.iter_mut().find(|it| it.id == other).unwrap().name = project_name("notes");
        assert_eq!(
            Projects::checked(all).unwrap_err(),
            "two projects are named notes"
        );
    }

    #[test]
    fn a_name_freed_for_a_project_still_names_a_project() {
        let long = "n".repeat(NAME_CHARS_MAX);
        let freed = project_name(&long).free(&[long.as_str()]);
        assert_eq!(freed.as_str(), format!("{}-2", "n".repeat(58)));
        assert_eq!(
            project_name("-dash").free(&["-dash", "-dash-2"]).as_str(),
            "-dash-3"
        );
    }

    #[test]
    fn a_terminal_keeps_the_name_it_is_given_until_taken_back() {
        let mut projects = Projects::default();
        let lune = clone(&mut projects, "/w/lune", &[]);
        let main = worktree(&mut projects, lune, "/w/lune/main");
        let one = first(&projects, main);
        let name = |projects: &Projects| projects.holding_terminal(one).unwrap().1.name().cloned();
        assert_eq!(name(&projects), None);
        let to = Some(Name::parse("tests").unwrap());
        (projects, _) = change(&projects, Change::RenameTerminal { terminal: one, to }).unwrap();
        assert_eq!(name(&projects).as_ref().map(Name::as_str), Some("tests"));
        let terminal = TerminalViewId::new(one);
        let ran = Ran {
            terminal,
            folder: dir("/w/lune/src"),
            runs: Runs::Shell,
        };
        (projects, _) = change(&projects, Change::Ran(vec![ran])).unwrap();
        assert!(
            name(&projects).is_some(),
            "a terminal keeps its name whatever it runs"
        );
        let back = Change::RenameTerminal {
            terminal: one,
            to: None,
        };
        (projects, _) = change(&projects, back).unwrap();
        assert_eq!(name(&projects), None);
        let other = ViewId::of(7).unwrap();
        let unknown = Change::RenameTerminal {
            terminal: other,
            to: None,
        };
        assert!(
            change(&projects, unknown)
                .unwrap_err()
                .contains("no terminal has the id")
        );
    }

    #[test]
    fn a_welcome_view_is_laid_out_and_closed_as_a_terminal_is_but_runs_nothing() {
        let mut projects = Projects::default();
        let lune = project(&mut projects, "/w/lune");
        let main = worktree(&mut projects, lune, "/w/lune/main");
        let one = opened(&mut projects, main, 100, Placed::Alone);
        let welcome = ViewId::of(101).unwrap();
        let placed = Placed::Beside {
            at: one,
            towards: layout::Towards::Right,
        };
        let size = Size::of(80, 24).unwrap();
        let open = Change::Open {
            worktree: main,
            view: View::Welcome(welcome),
            placed,
            size,
        };
        (projects, _) = change(&projects, open).unwrap();
        assert_eq!(views_of(&projects, main), [one, welcome]);
        let terminals = projects.terminals().map(|(_, it)| it.id().view());
        let terminals: Vec<ViewId> = terminals.collect();
        assert_eq!(terminals, [one], "a welcome view is no terminal");
        assert!(projects.holding_terminal(welcome).is_none());
        assert_eq!(
            projects.holding_view(welcome).map(|(it, _)| it.id()),
            Some(main)
        );
        let rename = Change::RenameTerminal {
            terminal: welcome,
            to: None,
        };
        assert!(
            change(&projects, rename)
                .unwrap_err()
                .contains("runs no terminal")
        );
        let twice = Change::Open {
            worktree: main,
            view: View::Welcome(welcome),
            placed,
            size,
        };
        assert!(change(&projects, twice).unwrap_err().contains("is taken"));

        (projects, _) = change(&projects, Change::Close { view: one }).unwrap();
        assert_eq!(views_of(&projects, main), [welcome]);
        (projects, _) = change(&projects, Change::Close { view: welcome }).unwrap();
        assert!(
            layout(&projects, main).is_empty(),
            "a worktree stays with its last view gone"
        );
    }

    #[test]
    fn a_terminal_is_placed_only_where_its_layout_has_it_and_its_id_is_free() {
        let mut projects = Projects::default();
        let lune = clone(&mut projects, "/w/lune", &[]);
        let main = worktree(&mut projects, lune, "/w/lune/main");
        let size = Size::of(80, 24).unwrap();
        let terminal = |id| Terminal::new(terminal_view(id), dir("/w/lune"), Runs::Shell);
        let open = |id, placed| Change::Open {
            worktree: main,
            view: View::Terminal(terminal(id)),
            placed,
            size,
        };
        let at = ViewId::of(9).unwrap();
        let nowhere = Placed::Beside {
            at,
            towards: layout::Towards::Down,
        };
        let vault = project(&mut projects, "/w/vault");
        let own = own(&projects, vault);
        let view = View::Terminal(terminal(100));
        let empty = Change::Open {
            worktree: own,
            view,
            placed: nowhere,
            size,
        };
        assert!(
            change(&projects, empty)
                .unwrap_err()
                .contains("layout is empty")
        );
        let one = first(&projects, main);
        assert!(
            change(&projects, open(101, Placed::Alone))
                .unwrap_err()
                .contains("already")
        );
        assert!(
            change(&projects, open(one.get(), nowhere))
                .unwrap_err()
                .contains("is taken")
        );
        assert!(
            change(&projects, open(main.get(), nowhere))
                .unwrap_err()
                .contains("is taken")
        );
        let tiny = Size::of(5, 3).unwrap();
        let beside = Placed::Beside {
            at: one,
            towards: layout::Towards::Right,
        };
        let cramped = || {
            let view = View::Terminal(terminal(102));
            Change::Open {
                worktree: main,
                view,
                placed: beside,
                size: tiny,
            }
        };
        let new = terminal_view(103).view();
        let room = |projects: &Projects, size| layout(projects, main).room_for(new, None, size);
        let towards = |towards| Some(SplitAt { at: one, towards });
        assert_eq!(
            room(&projects, tiny),
            None,
            "a split needs room on the client"
        );
        assert_eq!(
            room(&projects, size),
            towards(layout::Towards::Right),
            "it splits as it looks"
        );
        let tall = Size::of(20, 60).unwrap();
        assert_eq!(
            room(&projects, tall),
            towards(layout::Towards::Down),
            "on any client"
        );
        assert!(
            change(&projects, cramped())
                .unwrap_err()
                .contains("no room")
        );
        let tab = Change::Open {
            worktree: main,
            view: View::Terminal(terminal(102)),
            placed: Placed::Tab,
            size: tiny,
        };
        (projects, _) = change(&projects, tab).unwrap();
        assert_eq!(
            layout(&projects, main).tabs().len(),
            2,
            "a tab needs no room on the client"
        );
        let drawn = projects.fresh(&mut || Ok(one.0));
        assert!(
            drawn.unwrap_err().contains("were all taken"),
            "a terminal's id is drawn once"
        );
    }

    fn pull_request(state: State) -> PullRequest {
        let page = PullPage::parse("https://github.com/o/r/pull/1").unwrap();
        PullRequest {
            page,
            state,
            stale: false,
        }
    }

    #[test]
    fn what_is_seen_of_a_worktree_comes_back_from_the_api_as_it_went() {
        let stages = [
            Stage::NoBranch,
            Stage::Working,
            Stage::PullRequestOpen,
            Stage::ChecksFailing,
            Stage::Merged,
        ];
        let read = stages.map(Seen::Read);
        for seen in [Seen::Missing, Seen::Unread].into_iter().chain(read) {
            assert_eq!(Seen::of_api(seen.to_api()), Some(seen));
        }
        let unspecified = api::worktree::Seen::Stage(api::Stage::Unspecified.into());
        assert_eq!(Seen::of_api(unspecified), None);
        assert_eq!(Seen::of_api(api::worktree::Seen::Stage(i32::MAX)), None);
    }

    #[test]
    fn the_stage_is_read_off_the_branch_and_its_pull_request() {
        let branch = Some("issue-1");
        let open = |draft, failed| State::Open {
            draft,
            checks: Some(Checks {
                pending: 0,
                failed,
                passed: 1,
            }),
            mergeability: None,
        };
        let stage = |state| Stage::of(branch, Some(&pull_request(state)));
        assert_eq!(Stage::of(None, None), Stage::NoBranch);
        assert_eq!(
            Stage::of(None, Some(&pull_request(State::Merged))),
            Stage::NoBranch
        );
        assert_eq!(Stage::of(branch, None), Stage::Working);
        assert_eq!(stage(open(false, 0)), Stage::PullRequestOpen);
        assert_eq!(stage(open(true, 0)), Stage::PullRequestOpen);
        assert_eq!(stage(open(false, 1)), Stage::ChecksFailing);
        assert_eq!(stage(State::Closed), Stage::Working);
        assert_eq!(stage(State::Merged), Stage::Merged);
    }

    #[test]
    fn close_view_parses_its_terminal_or_view_and_refuses_neither_or_both() {
        use api::change_projects_request::{Change as Asked, CloseView};

        let key = api::TerminalKey {
            id: 4,
            made_at: Some(prost_types::Timestamp::default()),
        };
        let terminal = Asked::CloseView(CloseView {
            terminal: Some(key),
            view: None,
        });
        let ask = Ask::of_api(terminal, |_| panic!("spot must not run")).unwrap();
        assert!(matches!(
            ask,
            Ask::CloseView(CloseTarget::Terminal(k)) if k == TerminalKey::of(&key).unwrap()
        ));

        let by_view = Asked::CloseView(CloseView {
            terminal: None,
            view: Some(9),
        });
        let ask = Ask::of_api(by_view, |_| panic!("spot must not run")).unwrap();
        assert!(matches!(
            ask,
            Ask::CloseView(CloseTarget::ViewById(v)) if v == ViewId::of(9).unwrap()
        ));

        let both = Asked::CloseView(CloseView {
            terminal: Some(key),
            view: Some(9),
        });
        assert!(
            Ask::of_api(both, |_| panic!("spot must not run"))
                .unwrap_err()
                .contains("both")
        );

        let zero = Asked::CloseView(CloseView {
            terminal: None,
            view: Some(0),
        });
        assert!(Ask::of_api(zero, |_| panic!("spot must not run")).is_err());

        let missing = Asked::CloseView(CloseView {
            terminal: None,
            view: None,
        });
        assert!(
            Ask::of_api(missing, |_| panic!("spot must not run"))
                .unwrap_err()
                .contains("names no view")
        );
    }

    #[test]
    fn revive_worktree_reopens_a_closed_clone_worktree_with_its_view_and_name() {
        use api::change_projects_request::{Change as Asked, ReviveView};

        let ask = Ask::of_api(Asked::ReviveView(ReviveView {}), |_| {
            panic!("spot must not run")
        })
        .unwrap();
        assert!(matches!(ask, Ask::ReviveView));

        let mut projects = Projects::default();
        let lune = clone(&mut projects, "/w/lune", &["main", "feat"]);
        let feat = at(&projects, "/w/lune/feat").unwrap();
        assert_eq!(
            projects.project_of(lune).unwrap().subfolder(feat),
            Some(&tree("feat"))
        );
        assert_eq!(
            projects
                .project_of(lune)
                .unwrap()
                .worktree_at(&tree("feat")),
            Some(feat)
        );
        let first_view = layout::Leaf::id(
            projects
                .find(feat)
                .unwrap()
                .1
                .layout()
                .views()
                .next()
                .unwrap(),
        );
        (projects, _) = change(&projects, Change::Close { view: first_view }).unwrap();
        assert!(projects.find(feat).is_none());
        assert_eq!(
            projects
                .project_of(lune)
                .unwrap()
                .worktree_at(&tree("feat")),
            None
        );

        let revive = |projects: &Projects, revive: ReviveWorktree| {
            let mut drawn = counting();
            let taken = |id: &Id| projects.holds(*id);
            projects.revive_worktree(revive, || {
                loop {
                    let id = drawn()?;
                    if !taken(&id) {
                        return Ok(id);
                    }
                }
            })
        };

        let revived_view = ViewId::of(99).unwrap();
        let listed = listing(&["main", "feat"]);
        let reopened;
        (projects, reopened) = revive(
            &projects,
            ReviveWorktree {
                project: lune,
                listed: listed.clone(),
                subfolder: tree("feat"),
                name: Some(name("feature work")),
                view: View::Welcome(revived_view),
            },
        )
        .unwrap();
        let (revived_project, revived_worktree) = projects.find(reopened).unwrap();
        assert_eq!(revived_project.id(), lune);
        assert_eq!(revived_project.subfolder(reopened), Some(&tree("feat")));
        assert_eq!(revived_project.worktree_at(&tree("feat")), Some(reopened));
        assert_eq!(revived_worktree.renamed(), Some(&name("feature work")));
        assert_eq!(revived_worktree.layout().tabs().len(), 1);
        assert_eq!(revived_worktree.layout().last_focus(), Some(revived_view));

        let duplicate = revive(
            &projects,
            ReviveWorktree {
                project: lune,
                listed: listed.clone(),
                subfolder: tree("feat"),
                name: None,
                view: View::Review(ViewId::of(100).unwrap()),
            },
        );
        assert!(duplicate.unwrap_err().contains("already holds a worktree"));

        let unlisted = revive(
            &projects,
            ReviveWorktree {
                project: lune,
                listed: listed.clone(),
                subfolder: tree("removed"),
                name: None,
                view: View::Review(ViewId::of(100).unwrap()),
            },
        );
        assert!(unlisted.unwrap_err().contains("clone holds no worktree"));

        let taken_id = revive(
            &projects,
            ReviveWorktree {
                project: lune,
                listed: listing(&["main", "feat", "other"]),
                subfolder: tree("other"),
                name: None,
                view: View::Review(revived_view),
            },
        );
        assert!(taken_id.unwrap_err().contains("is taken"));

        let plain = project(&mut projects, "/w/plain");
        let in_plain = revive(
            &projects,
            ReviveWorktree {
                project: plain,
                listed: listing(&["sub"]),
                subfolder: tree("sub"),
                name: None,
                view: View::Welcome(ViewId::of(101).unwrap()),
            },
        );
        assert!(in_plain.unwrap_err().contains("holds no worktree"));

        let own_plain = own(&projects, plain);
        let alone_panes = opened(&mut projects, own_plain, 105, Placed::Alone);
        assert_eq!(layout(&projects, own_plain).tabs().len(), 1);
        assert_eq!(layout(&projects, own_plain).last_focus(), Some(alone_panes));

        let colliding_view = ViewId::of(102).unwrap();
        let mut draws = [colliding_view.0, Id::of(103).unwrap()].into_iter();
        let (reopened_projects, made) = projects
            .revive_worktree(
                ReviveWorktree {
                    project: lune,
                    listed: listing(&["main", "feat", "collide"]),
                    subfolder: tree("collide"),
                    name: None,
                    view: View::Welcome(colliding_view),
                },
                || Ok(draws.next().unwrap()),
            )
            .unwrap();
        assert_eq!(
            made,
            WorktreeId::of(103).unwrap(),
            "revived worktree skips drawing the view's own id"
        );
        assert!(reopened_projects.holding_view(colliding_view).is_some());

        let always_collides = projects.revive_worktree(
            ReviveWorktree {
                project: lune,
                listed: listing(&["main", "feat", "collide-all"]),
                subfolder: tree("collide-all"),
                name: None,
                view: View::Welcome(colliding_view),
            },
            || Ok(colliding_view.0),
        );
        assert!(always_collides.unwrap_err().contains("were all taken"));

        let long_subfolder = Subfolder::parse(&"a".repeat(PATH_BYTES_MAX - 2)).unwrap();
        assert!(
            dir("/w/lune")
                .try_at(&long_subfolder)
                .unwrap_err()
                .contains("longer than")
        );
        let too_long = revive(
            &projects,
            ReviveWorktree {
                project: lune,
                listed,
                subfolder: long_subfolder.clone(),
                name: None,
                view: View::Welcome(ViewId::of(104).unwrap()),
            },
        );
        assert!(too_long.unwrap_err().contains("longer than"));

        let overlong_listed = Listed::of(BTreeSet::from([long_subfolder.clone()])).unwrap();
        let overlong_spot = Spot::in_clone(
            dir("/w/lune"),
            overlong_listed.clone(),
            Some(long_subfolder.clone()),
        );
        assert_eq!(
            overlong_spot.subfolder(),
            None,
            "a clone spot drops an overlong subfolder instead of building an illegal Dir"
        );
        assert_eq!(overlong_spot.place(), dir("/w/lune"));

        let mut rooted_projects = Projects::default();
        let plain_root = project(&mut rooted_projects, "/w/plain");
        let empty_rooted_err = change(
            &rooted_projects,
            Change::Rooted {
                root: dir("/w/plain"),
                listed: overlong_listed.clone(),
            },
        )
        .unwrap_err();
        assert!(
            empty_rooted_err.contains("longer than"),
            "{empty_rooted_err}"
        );

        let plain_own = own(&rooted_projects, plain_root);
        let _ = opened(&mut rooted_projects, plain_own, 106, Placed::Alone);
        let rooted_err = change(
            &rooted_projects,
            Change::Rooted {
                root: dir("/w/plain"),
                listed: overlong_listed,
            },
        )
        .unwrap_err();
        assert!(rooted_err.contains("longer than"), "{rooted_err}");

        let mixed_listed = Listed::of(BTreeSet::from([long_subfolder, tree("main")])).unwrap();
        let (rooted_mixed, _) = change(
            &rooted_projects,
            Change::Rooted {
                root: dir("/w/plain"),
                listed: mixed_listed,
            },
        )
        .unwrap();
        let held = rooted_mixed.project_of(plain_root).unwrap();
        assert!(is_clone(held));
        assert_eq!(
            held.folder(plain_own),
            Some(dir("/w/plain/main")),
            "rooting skips overlong subfolders and picks a fitting candidate"
        );
    }

    #[test]
    fn clone_target_matches_exact_clone_and_rejects_nested_owned_or_plain_folders() {
        let mut projects = Projects::default();
        let (projects_next, made) = change(
            &projects,
            Change::AddProject {
                spot: Spot::in_clone(dir("/w/parent"), Listed::of(BTreeSet::new()).unwrap(), None),
                name: None,
            },
        )
        .unwrap();
        let Some(Made::Project(parent)) = made else {
            panic!("expected clone project id");
        };
        projects = projects_next;
        let (projects, _) = change(
            &projects,
            Change::AddProject {
                spot: Spot::in_folder(dir("/w/plain"), None),
                name: None,
            },
        )
        .unwrap();

        assert_eq!(
            projects.clone_target(&dir("/w/parent"), None),
            Ok(CloneTarget::Existing(parent))
        );
        assert_eq!(
            projects.clone_target(&dir("/w/other"), None),
            Ok(CloneTarget::New)
        );
        let nested = projects
            .clone_target(&dir("/w/parent/nested"), None)
            .unwrap_err();
        assert!(nested.contains("parent"), "{nested}");
        let plain = projects.clone_target(&dir("/w/plain"), None).unwrap_err();
        assert!(plain.contains(&folder_has_one_worktree("plain")), "{plain}");
        let owned = OwnedFolder::of(dir("/w/owned"), None);
        assert_eq!(
            projects.clone_target(&dir("/w/owned/repo"), Some(&owned)),
            Ok(CloneTarget::New)
        );
        let holds_it = projects
            .clone_target(&dir("/w/owned"), Some(&owned))
            .unwrap_err();
        assert!(holds_it.contains("/w/owned"), "{holds_it}");
    }

    #[test]
    fn orchestrator_terminals_do_not_rehome_move_across_projects_or_revive_as_duplicates() {
        let mut projects = Projects::default();
        let first = clone(&mut projects, "/w/alpha", &["main", "feat"]);
        let second = clone(&mut projects, "/w/beta", &["main"]);
        let alpha_main = at(&projects, "/w/alpha/main").unwrap();
        let alpha_feat = at(&projects, "/w/alpha/feat").unwrap();
        let beta_main = at(&projects, "/w/beta/main").unwrap();
        let screen = Size::of(80, 24).unwrap();

        let alpha_orch = TerminalViewId::new(ViewId::of(201).unwrap());
        let alpha_view = View::Terminal(
            Terminal::new(alpha_orch, dir("/w/alpha/main"), Opens::Shell.runs())
                .roled(Some(Role::ProjectOrchestrator)),
        );
        (projects, _) = change(
            &projects,
            Change::Open {
                worktree: alpha_main,
                view: alpha_view,
                placed: Placed::Tab,
                size: screen,
            },
        )
        .unwrap();

        let beta_orch = TerminalViewId::new(ViewId::of(202).unwrap());
        let beta_view = View::Terminal(
            Terminal::new(beta_orch, dir("/w/beta/main"), Opens::Shell.runs())
                .roled(Some(Role::ProjectOrchestrator)),
        );
        (projects, _) = change(
            &projects,
            Change::Open {
                worktree: beta_main,
                view: beta_view,
                placed: Placed::Tab,
                size: screen,
            },
        )
        .unwrap();

        let beta_spot = Spot::in_clone(dir("/w/beta"), listing(&["main"]), Some(tree("main")));
        assert_eq!(
            projects.home(alpha_orch, &beta_spot),
            None,
            "orchestrator terminals stay pinned and never auto-rehome on cd"
        );
        let feat_spot = Spot::in_clone(
            dir("/w/alpha"),
            listing(&["main", "feat"]),
            Some(tree("feat")),
        );
        assert_eq!(
            projects.home(alpha_orch, &feat_spot),
            None,
            "orchestrator terminals do not rehome to another worktree either"
        );

        let cross_project = projects.moved(
            alpha_orch.view(),
            MoveTo::Worktree(beta_main),
            screen,
            false,
            MovePlacement::FitOrTab,
            counting(),
        );
        assert!(
            cross_project
                .unwrap_err()
                .contains("cannot move to another project"),
            "moving an orchestrator across projects returns Err instead of panicking"
        );

        let within_project = projects.moved(
            alpha_orch.view(),
            MoveTo::Worktree(alpha_feat),
            screen,
            false,
            MovePlacement::FitOrTab,
            counting(),
        );
        assert!(within_project.is_ok());

        let dup_revive = projects.revive_worktree(
            ReviveWorktree {
                project: first,
                listed: listing(&["main", "feat", "extra"]),
                subfolder: tree("extra"),
                name: None,
                view: View::Terminal(
                    Terminal::new(
                        TerminalViewId::new(ViewId::of(203).unwrap()),
                        dir("/w/alpha/extra"),
                        Opens::Shell.runs(),
                    )
                    .roled(Some(Role::ProjectOrchestrator)),
                ),
            },
            counting(),
        );
        assert!(
            dup_revive
                .unwrap_err()
                .contains("already holds an orchestrator"),
            "reviving a duplicate orchestrator returns Err instead of panicking"
        );
        assert_ne!(first, second);
    }

    #[test]
    fn scratch_and_visit_are_ephemeral_and_never_persisted_in_kept() {
        use crate::projects::layout::Leaf as _;
        let mut projects = Projects::default();
        let persistent = project(&mut projects, "/w/lune");
        let scratch_dir = dir("/home/u/lune/.scratch/2026-12-26-debug");
        let visit_dir = dir("/tmp/quick-folder");

        let Made::Worktree(scratch_wt) = add(
            &mut projects,
            Change::OpenScratch {
                dir: scratch_dir.clone(),
                name: None,
                opens: Opens::Shell,
            },
        ) else {
            panic!("OpenScratch returns a worktree");
        };
        let Made::Worktree(visit_wt) = add(
            &mut projects,
            Change::OpenVisit {
                dir: visit_dir.clone(),
                opens: Opens::Shell,
            },
        ) else {
            panic!("OpenVisit returns a worktree");
        };

        assert_eq!(projects.all().len(), 3);
        let (scratch_proj, scratch_tree) = projects.find(scratch_wt).unwrap();
        assert!(scratch_proj.is_scratch());
        assert!(!scratch_proj.is_persistent());
        let scratch_view = scratch_tree.layout.views().next().unwrap().id();

        let (visit_proj, visit_tree) = projects.find(visit_wt).unwrap();
        assert!(visit_proj.is_visit());
        assert!(!visit_proj.is_persistent());
        let visit_view = visit_tree.layout.views().next().unwrap().id();

        let json = kept::written(&projects);
        let reloaded = kept::parse(&json).unwrap();
        assert_eq!(reloaded.all().len(), 1);
        assert_eq!(reloaded.all()[0].id(), persistent);

        let _ = projects.remove_view(scratch_view);
        assert!(projects.find(scratch_wt).is_none());
        assert_eq!(projects.all().len(), 2);

        let _ = projects.remove_view(visit_view);
        assert!(projects.find(visit_wt).is_none());
        assert_eq!(projects.all().len(), 1);
        assert_eq!(projects.all()[0].id(), persistent);
    }

    #[test]
    fn ephemeral_projects_do_not_conflict_with_subfolders_but_refuse_duplicate_dirs() {
        let mut projects = Projects::default();
        let visit_dir = dir("/tmp/quick-folder");
        let Made::Worktree(_) = add(
            &mut projects,
            Change::OpenVisit {
                dir: visit_dir.clone(),
                opens: Opens::Shell,
            },
        ) else {
            panic!("OpenVisit returns a worktree");
        };

        let same_dir = refused(
            &projects,
            Change::AddProject {
                spot: Spot::in_folder(visit_dir.clone(), None),
                name: None,
            },
        );
        assert!(matches!(same_dir, Err(Refused::Nests(_))));
        assert!(projects.clone_target(&visit_dir, None).is_err());

        let clone_dir = dir("/w/empty-clone");
        let Made::Project(clone_id) = add(
            &mut projects,
            Change::AddProject {
                spot: clone_of("/w/empty-clone", &["main"]),
                name: None,
            },
        ) else {
            panic!("AddProject returns a project");
        };
        let visited_empty_clone = add(
            &mut projects,
            Change::OpenVisit {
                dir: clone_dir,
                opens: Opens::Shell,
            },
        );
        assert_eq!(visited_empty_clone, Made::Project(clone_id));
        assert_eq!(projects.persistent().all().len(), 1);
        assert_eq!(projects.persistent().all()[0].id(), clone_id);
    }

    #[test]
    fn move_view_tab_only_lands_as_tab_collapses_split_and_moves_non_terminal_views() {
        let mut projects = Projects::default();
        let lune = clone(&mut projects, "/w/lune", &[]);
        let main = worktree(&mut projects, lune, "/w/lune/main");
        let feat = worktree(&mut projects, lune, "/w/lune/feat");
        let empty_folder = project(&mut projects, "/w/empty");
        let empty_wt = projects
            .project_of(empty_folder)
            .unwrap()
            .worktrees()
            .next()
            .unwrap()
            .id();
        let one = first(&projects, main);
        let right = Placed::Beside {
            at: one,
            towards: layout::Towards::Right,
        };
        let split_mate = opened(&mut projects, main, 101, right);
        let file_view = ViewId::of(102).unwrap();
        let file_path = lune_protocol::diff::RelativePath::parse("src/lib.rs".to_owned()).unwrap();
        (projects, _) = change(
            &projects,
            Change::Open {
                worktree: main,
                view: View::File {
                    id: file_view,
                    path: file_path,
                },
                placed: Placed::Tab,
                size: Size::of(120, 40).unwrap(),
            },
        )
        .unwrap();
        assert_eq!(layout(&projects, main).tabs()[0].views().count(), 2);
        let room = Size::of(120, 40).unwrap();

        let (moved, landed) = projects
            .moved(
                split_mate,
                MoveTo::Worktree(feat),
                room,
                false,
                MovePlacement::TabOnly,
                counting(),
            )
            .unwrap();
        assert_eq!(landed, feat);
        assert_eq!(
            layout(&moved, main).tabs()[0].views().count(),
            1,
            "vacated split in source worktree collapses"
        );
        assert_eq!(
            layout(&moved, feat).tabs().len(),
            2,
            "tab-only move opens a new tab even when target has room to split"
        );
        assert_eq!(layout(&moved, feat).tabs()[0].views().count(), 1);
        assert_eq!(layout(&moved, feat).tabs()[1].views().count(), 1);

        let (moved, landed) = moved
            .moved(
                file_view,
                MoveTo::Worktree(empty_wt),
                room,
                true,
                MovePlacement::TabOnly,
                counting(),
            )
            .unwrap();
        assert_eq!(landed, empty_wt);
        assert_eq!(views_of(&moved, empty_wt), [file_view]);
        assert_eq!(layout(&moved, empty_wt).tabs().len(), 1);
        assert_eq!(layout(&moved, empty_wt).last_focus(), Some(file_view));

        let parsed = Ask::of_api(
            api::change_projects_request::Change::MoveView(
                api::change_projects_request::MoveView {
                    view: file_view.get(),
                    worktree: feat.get(),
                },
            ),
            |_| unreachable!(),
        )
        .unwrap();
        assert!(matches!(
            parsed,
            Ask::MoveView { view, worktree } if view == file_view && worktree == feat
        ));

        let zero_view = Ask::of_api(
            api::change_projects_request::Change::MoveView(
                api::change_projects_request::MoveView {
                    view: 0,
                    worktree: feat.get(),
                },
            ),
            |_| unreachable!(),
        );
        assert!(zero_view.is_err());

        let ship_log = TerminalViewId::new(ViewId::of(103).unwrap());
        let (with_log, _) = change(
            &moved,
            Change::Open {
                worktree: main,
                view: View::Terminal(Terminal::ship_log(
                    ship_log,
                    Dir::parse("/w/lune/main").unwrap(),
                )),
                placed: Placed::Tab,
                size: room,
            },
        )
        .unwrap();
        let moved_log = with_log.moved(
            ship_log.view(),
            MoveTo::Worktree(feat),
            room,
            false,
            MovePlacement::TabOnly,
            counting(),
        );
        assert!(
            moved_log.is_err(),
            "a ship log cannot move to another worktree: {moved_log:?}"
        );
        let second_log = TerminalViewId::new(ViewId::of(104).unwrap());
        let duplicate_log = change(
            &with_log,
            Change::Open {
                worktree: main,
                view: View::Terminal(Terminal::ship_log(
                    second_log,
                    Dir::parse("/w/lune/main").unwrap(),
                )),
                placed: Placed::Tab,
                size: room,
            },
        );
        assert!(
            duplicate_log.is_err(),
            "a worktree cannot hold two ship logs: {duplicate_log:?}"
        );
    }

    #[test]
    fn revive_git_worktree_reopens_a_closed_git_worktree_and_enforces_checks() {
        let linked = "/home/me/.local/lune/app/feat";
        let extra = "/home/me/.local/lune/app/extra";
        let dirs = ["/w/app", linked];
        let mut projects = Projects::default();
        (projects, _) = refused(
            &projects,
            Change::AddProject {
                spot: git_at("/w/app", &dirs, "/w/app"),
                name: None,
            },
        )
        .unwrap();
        let app = projects.all()[0].id();
        let (joined, made) = refused(&projects, joining(git_at("/w/app", &dirs, linked))).unwrap();
        projects = joined;
        let Some(Made::Worktree(feat)) = made else {
            panic!("a git worktree is made: {made:?}");
        };
        let first_view = layout::Leaf::id(
            projects
                .find(feat)
                .unwrap()
                .1
                .layout()
                .views()
                .next()
                .unwrap(),
        );
        (projects, _) = change(&projects, Change::Close { view: first_view }).unwrap();
        assert!(projects.find(feat).is_none());

        let revive = |projects: &Projects, revive: ReviveGitWorktree| {
            let mut drawn = counting();
            let taken = |id: &Id| projects.holds(*id);
            projects.revive_git_worktree(revive, || {
                loop {
                    let id = drawn()?;
                    if !taken(&id) {
                        return Ok(id);
                    }
                }
            })
        };

        let listed = Listed::of_dirs(BTreeSet::from([dir("/w/app"), dir(linked)])).unwrap();
        let revived_view = ViewId::of(99).unwrap();
        let reopened;
        (projects, reopened) = revive(
            &projects,
            ReviveGitWorktree {
                project: app,
                listed: listed.clone(),
                folder: dir(linked),
                name: Some(name("feature work")),
                view: View::Welcome(revived_view),
            },
        )
        .unwrap();
        let (revived_project, revived_worktree) = projects.find(reopened).unwrap();
        assert_eq!(revived_project.id(), app);
        assert_eq!(revived_project.folder(reopened), Some(dir(linked)));
        assert_eq!(revived_worktree.renamed(), Some(&name("feature work")));
        assert_eq!(revived_worktree.layout().tabs().len(), 1);
        assert_eq!(revived_worktree.layout().last_focus(), Some(revived_view));

        let duplicate = revive(
            &projects,
            ReviveGitWorktree {
                project: app,
                listed: listed.clone(),
                folder: dir(linked),
                name: None,
                view: View::Review(ViewId::of(100).unwrap()),
            },
        );
        assert!(duplicate.unwrap_err().contains("already holds a worktree"));

        let unlisted = revive(
            &projects,
            ReviveGitWorktree {
                project: app,
                listed: listed.clone(),
                folder: dir(extra),
                name: None,
                view: View::Review(ViewId::of(100).unwrap()),
            },
        );
        assert!(unlisted.unwrap_err().contains("clone holds no worktree"));

        let taken_id = revive(
            &projects,
            ReviveGitWorktree {
                project: app,
                listed: Listed::of_dirs(BTreeSet::from([dir("/w/app"), dir(linked), dir(extra)]))
                    .unwrap(),
                folder: dir(extra),
                name: None,
                view: View::Review(revived_view),
            },
        );
        assert!(taken_id.unwrap_err().contains("is taken"));

        let plain = project(&mut projects, "/w/plain");
        let in_plain = revive(
            &projects,
            ReviveGitWorktree {
                project: plain,
                listed: listed.clone(),
                folder: dir(linked),
                name: None,
                view: View::Welcome(ViewId::of(101).unwrap()),
            },
        );
        assert!(
            in_plain
                .unwrap_err()
                .contains("is no git clone, which holds no linked worktree")
        );

        let bare_clone = clone(&mut projects, "/w/bare", &["main"]);
        let in_clone = revive(
            &projects,
            ReviveGitWorktree {
                project: bare_clone,
                listed: listed.clone(),
                folder: dir(linked),
                name: None,
                view: View::Welcome(ViewId::of(102).unwrap()),
            },
        );
        assert!(
            in_clone
                .unwrap_err()
                .contains("is no git clone, which holds no linked worktree")
        );

        let colliding_view = ViewId::of(103).unwrap();
        let mut draws = [colliding_view.0, Id::of(104).unwrap()].into_iter();
        let (reopened_projects, made) = projects
            .revive_git_worktree(
                ReviveGitWorktree {
                    project: app,
                    listed: Listed::of_dirs(BTreeSet::from([
                        dir("/w/app"),
                        dir(linked),
                        dir(extra),
                    ]))
                    .unwrap(),
                    folder: dir(extra),
                    name: None,
                    view: View::Welcome(colliding_view),
                },
                || Ok(draws.next().unwrap()),
            )
            .unwrap();
        assert_eq!(made, WorktreeId::of(104).unwrap());
        assert!(reopened_projects.holding_view(colliding_view).is_some());

        let always_collides = projects.revive_git_worktree(
            ReviveGitWorktree {
                project: app,
                listed: Listed::of_dirs(BTreeSet::from([dir("/w/app"), dir(linked), dir(extra)]))
                    .unwrap(),
                folder: dir(extra),
                name: None,
                view: View::Welcome(colliding_view),
            },
            || Ok(colliding_view.0),
        );
        assert!(always_collides.unwrap_err().contains("were all taken"));

        let orch = View::Terminal(
            Terminal::new(
                TerminalViewId::new(ViewId::of(105).unwrap()),
                dir(linked),
                Opens::Shell.runs(),
            )
            .roled(Some(Role::ProjectOrchestrator)),
        );
        (projects, _) = change(
            &projects,
            Change::Open {
                worktree: reopened,
                view: orch,
                placed: Placed::Tab,
                size: Size::of(120, 40).unwrap(),
            },
        )
        .unwrap();
        let dup_orch = revive(
            &projects,
            ReviveGitWorktree {
                project: app,
                listed: Listed::of_dirs(BTreeSet::from([dir("/w/app"), dir(linked), dir(extra)]))
                    .unwrap(),
                folder: dir(extra),
                name: None,
                view: View::Terminal(
                    Terminal::new(
                        TerminalViewId::new(ViewId::of(106).unwrap()),
                        dir(extra),
                        Opens::Shell.runs(),
                    )
                    .roled(Some(Role::ProjectOrchestrator)),
                ),
            },
        );
        assert!(
            dup_orch
                .unwrap_err()
                .contains("already holds an orchestrator")
        );
    }

    #[test]
    fn closing_views_in_git_worktree_preserves_row_order_until_last_view() {
        let first_dir = "/home/me/.local/lune/app/first";
        let second_dir = "/home/me/.local/lune/app/second";
        let dirs = ["/w/app", first_dir, second_dir];
        let mut projects = Projects::default();
        (projects, _) = refused(
            &projects,
            Change::AddProject {
                spot: git_at("/w/app", &dirs, "/w/app"),
                name: None,
            },
        )
        .unwrap();
        let app = projects.all()[0].id();
        let (joined, made_first) =
            refused(&projects, joining(git_at("/w/app", &dirs, first_dir))).unwrap();
        projects = joined;
        let Some(Made::Worktree(first_wt)) = made_first else {
            panic!("first git worktree is made: {made_first:?}");
        };
        let (joined, made_second) =
            refused(&projects, joining(git_at("/w/app", &dirs, second_dir))).unwrap();
        projects = joined;
        let Some(Made::Worktree(second_wt)) = made_second else {
            panic!("second git worktree is made: {made_second:?}");
        };

        let first_view = layout::Leaf::id(
            projects
                .find(first_wt)
                .unwrap()
                .1
                .layout()
                .views()
                .next()
                .unwrap(),
        );
        let second_view = opened(&mut projects, first_wt, 120, Placed::Tab);
        let worktree_ids = |projects: &Projects| -> Vec<WorktreeId> {
            projects
                .project_of(app)
                .unwrap()
                .worktrees()
                .map(WorktreeRef::id)
                .collect()
        };
        assert_eq!(worktree_ids(&projects), vec![first_wt, second_wt]);

        (projects, _) = change(&projects, Change::Close { view: first_view }).unwrap();
        assert!(!projects.holds(first_view.0));
        assert!(projects.holding_view(second_view).is_some());
        assert_eq!(worktree_ids(&projects), vec![first_wt, second_wt]);

        (projects, _) = change(&projects, Change::Close { view: second_view }).unwrap();
        assert!(!projects.holds(second_view.0));
        assert!(projects.find(first_wt).is_none());
        assert_eq!(worktree_ids(&projects), vec![second_wt]);
    }
}

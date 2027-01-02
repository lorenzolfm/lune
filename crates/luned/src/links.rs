use std::collections::{HashMap, HashSet};
use std::env;
use std::fmt;
use std::fs;
use std::io::{self, ErrorKind};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use lune_domain::flows::GitOid;
use lune_domain::projects::{
    BARE, CloneRoot, Dir, GIT, Holders, ProjectName, Subfolder, held_by_folder,
};
use lune_protocol::github::{
    GitHubIssuePage, GitHubOwner, GitHubPullPage, ISSUE_PREFIX, IssueNumber, IssuePage,
    NameWithOwner, PULL_PREFIX, PullNumber, PullPage, WorkNumber,
};
use lune_protocol::linear::{LinearIssuePage, LinearKey, on_linear};
use lune_protocol::said::Said;
use lune_protocol::status::RefusalScope;
use serde::Deserialize;
use tokio::time::timeout_at;
use tonic::{Code, Status};
use wt::cmd::add::{self, Fetch, Plan};
use wt::cmd::follow::Upstream;
use wt::repo::Repo;

use crate::api::paste_request::{
    self, File as AskedFile, Linear as AskedLinear, Worked as AskedWorked,
};
use crate::api::paste_response;
use crate::api::{On, PasteRequest, PasteResponse};
use crate::git::{self, Common, Git, NamedBranch, Symbolic, directory_gone, one_line};
use crate::program::{self, Ran};
use crate::projects::{self, SPOT_ASKED};
use crate::tools::{self, Tool};
use crate::{Destination, github, log, remote, zoxide};

mod doing;
pub(crate) mod sync;

pub use doing::{DOINGS_MAX, Doing, Doings, STEP_BYTES_MAX};

const GITHUB: &str = "github.com";

const MAKING: Duration = Duration::from_mins(3);

const ANSWER: Duration = SPOT_ASKED;

const READ_BY_WORKTREES: &str = "lune reads a bare repository only through its worktrees, as \
                                 a clone can hold one committed as plain files";

const ASKING: Duration = Duration::from_secs(30);

const _: () = assert!(ANSWER.as_millis() < ASKING.as_millis());

pub const PATIENCE: Duration =
    Duration::from_secs(BASING_MOST.as_secs() + MAKING.as_secs() + ASKING.as_secs() + 60);

pub const WORKTREE_PATIENCE: Duration = Duration::from_secs(MAKING.as_secs() + 60);

const WORKED_MAX: usize = 1024;

const CLONE_PROBE_WORKERS_MAX: usize = 8;

const _: () = assert!(CLONE_PROBE_WORKERS_MAX > 0);

const ORIGIN: &str = "origin";

const MAKING_WORKTREE: &str = "making the worktree";

pub(crate) const TELLS_MAX: u32 = 64;

pub const WHY: &str = "luned: ";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    repository: NameWithOwner,
    number: WorkNumber,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Pull,
    Issue,
}

impl Kind {
    const ALL: [Kind; 2] = [Kind::Pull, Kind::Issue];

    const fn path(self) -> &'static str {
        match self {
            Kind::Pull => "pull",
            Kind::Issue => "issues",
        }
    }
}

impl Link {
    #[must_use]
    pub fn pull(repository: NameWithOwner, number: PullNumber) -> Link {
        Link {
            repository,
            number: WorkNumber::Pull(number),
        }
    }

    #[must_use]
    pub fn issue(repository: NameWithOwner, number: IssueNumber) -> Link {
        Link {
            repository,
            number: WorkNumber::Issue(number),
        }
    }

    #[must_use]
    pub fn of_issue(page: &IssuePage) -> Option<Link> {
        match page {
            IssuePage::GitHub(page) => Link::of_github_issue(page),
            IssuePage::Linear(_) => None,
        }
    }

    #[must_use]
    pub fn of_github_issue(page: &GitHubIssuePage) -> Option<Link> {
        let on_github = page.is_on_github();
        on_github.then(|| Link::issue(page.repository().clone(), page.number()))
    }

    #[must_use]
    pub fn of_pull(page: &PullPage) -> Option<Link> {
        let on_github = page.is_on_github();
        on_github.then(|| Link::pull(page.repository().clone(), page.number()))
    }

    #[must_use]
    pub fn issue_page(&self) -> Option<IssuePage> {
        match self.number {
            WorkNumber::Pull(_) => None,
            WorkNumber::Issue(number) => {
                Some(IssuePage::on_github(self.repository.clone(), number))
            }
        }
    }

    #[must_use]
    pub fn pull_page(&self) -> Option<GitHubPullPage> {
        match self.number {
            WorkNumber::Pull(number) => {
                Some(GitHubPullPage::on_github(self.repository.clone(), number))
            }
            WorkNumber::Issue(_) => None,
        }
    }

    #[must_use]
    pub fn parse(text: &str) -> Option<Link> {
        let rest = on_github(text)?;
        let path = rest.split(['?', '#']).next().unwrap_or_default();
        let mut parts = path.split('/');
        let (owner, name) = (parts.next()?, parts.next()?);
        let (page, number) = (parts.next()?, parts.next()?);
        let kind = Kind::ALL.into_iter().find(|kind| kind.path() == page)?;
        let digits = !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit());
        if !digits {
            return None;
        }
        let repository = NameWithOwner::parse(owner, name).ok()?;
        let number: NonZeroU32 = number.parse().ok()?;
        Some(match kind {
            Kind::Pull => Link::pull(repository, PullNumber::new(number)),
            Kind::Issue => Link::issue(repository, IssueNumber::new(number)),
        })
    }

    #[must_use]
    pub fn url(&self) -> String {
        format!(
            "https://{GITHUB}/{}/{}/{}",
            self.repository,
            self.kind().path(),
            self.number()
        )
    }

    #[must_use]
    pub const fn kind(&self) -> Kind {
        match self.number {
            WorkNumber::Pull(_) => Kind::Pull,
            WorkNumber::Issue(_) => Kind::Issue,
        }
    }

    #[must_use]
    pub const fn number(&self) -> NonZeroU32 {
        self.number.number()
    }

    fn branch(&self) -> Option<Branch> {
        match self.number {
            WorkNumber::Pull(_) => None,
            WorkNumber::Issue(number) => Some(Branch(format!("issue-{}", number.get()))),
        }
    }

    fn wt(&self) -> Of {
        match self.branch() {
            Some(branch) => Of::Branch(branch),
            None => Of::Pull(self.clone()),
        }
    }

    #[must_use]
    pub const fn label(&self) -> WorkNumber {
        self.number
    }

    #[must_use]
    pub fn tab(&self) -> String {
        self.label().to_string()
    }

    #[must_use]
    pub fn repository(&self) -> String {
        self.repository.to_string()
    }

    #[must_use]
    pub fn name_with_owner(&self) -> &NameWithOwner {
        &self.repository
    }

    #[must_use]
    pub fn is(&self, other: &Link) -> bool {
        self.number() == other.number() && self.repository == other.repository
    }

    fn of(&self, url: &str, ssh_host: impl FnOnce(&str) -> Option<String>) -> bool {
        let (owner, name) = (self.repository.owner(), self.repository.name());
        url_is_of(url, (GITHUB, owner, name), ssh_host)
    }
}

#[must_use]
pub fn repository_typed(text: &str) -> Option<NameWithOwner> {
    let text = text.trim();
    if text.is_empty() || text.chars().any(char::is_whitespace) {
        return None;
    }
    let (scheme, rest) = text
        .split_once("://")
        .filter(|(scheme, _)| !scheme.contains('/'))
        .map_or((None, text), |(scheme, rest)| (Some(scheme), rest));
    if let Some(scheme) = scheme {
        if scheme.eq_ignore_ascii_case("ssh") {
            return github_repository_of(text, |_| None);
        }
        if !scheme.eq_ignore_ascii_case("https") && !scheme.eq_ignore_ascii_case("http") {
            return None;
        }
    }
    let (host, path) = rest.split_once('/')?;
    if host.eq_ignore_ascii_case(GITHUB) || host.eq_ignore_ascii_case("www.github.com") {
        let path = path.split(['?', '#']).next()?;
        let mut parts = path.split('/');
        let (owner, name) = (parts.next()?, parts.next()?);
        let parent = |part: &str| {
            ["..", ".%2e", "%2e.", "%2e%2e"]
                .iter()
                .any(|up| part.eq_ignore_ascii_case(up))
        };
        if path.contains('\\') || parts.any(parent) {
            return None;
        }
        return NameWithOwner::parse(owner, name.strip_suffix(".git").unwrap_or(name)).ok();
    }
    if scheme.is_some() {
        return None;
    }
    if host.contains(':') {
        return github_repository_of(text, |_| None);
    }
    NameWithOwner::parse(host, path).ok()
}

pub(crate) fn remote_is_of(url: &str, repository: (&str, &str, &str)) -> bool {
    url_is_of(url, repository, ssh_host)
}

pub(crate) fn remote_owner_of(url: &str) -> Option<GitHubOwner> {
    let Spelled { owner, name, .. } = spelled(url)?;
    let repository = NameWithOwner::parse(owner, name).ok()?;
    Some(repository.github_owner().clone())
}

pub(crate) fn single_remote_url(listed: &str) -> Option<&str> {
    let mut only: Option<&str> = None;
    for line in listed.lines() {
        let Some((key, value)) = line.split_once(' ') else {
            continue;
        };
        if key
            .rsplit_once('.')
            .is_none_or(|(_, suffix)| suffix != "url")
        {
            continue;
        }
        if only.replace(value).is_some() {
            return None;
        }
    }
    only
}

pub(crate) fn github_repository_of(
    url: &str,
    ssh_host: impl FnOnce(&str) -> Option<String>,
) -> Option<NameWithOwner> {
    let Spelled {
        host,
        ssh,
        owner,
        name,
    } = spelled(url)?;
    let github = |host: &str| host.eq_ignore_ascii_case(GITHUB);
    let there = github(host) || (ssh && ssh_host(host).is_some_and(|host| github(&host)));
    there.then(|| NameWithOwner::parse(owner, name).ok())?
}

fn url_is_of(
    url: &str,
    (on, owner, name): (&str, &str, &str),
    ssh_host: impl FnOnce(&str) -> Option<String>,
) -> bool {
    let Some(Spelled {
        host,
        ssh,
        owner: spelled_owner,
        name: spelled_name,
    }) = spelled(url)
    else {
        return false;
    };
    let on = |host: &str| host.eq_ignore_ascii_case(on);
    spelled_owner.eq_ignore_ascii_case(owner)
        && spelled_name.eq_ignore_ascii_case(name)
        && (on(host) || (ssh && ssh_host(host).is_some_and(|host| on(&host))))
}

impl fmt::Display for Link {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}{}", self.repository, self.label())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkLabel {
    Work(WorkNumber),
    Linear(LinearKey),
}

impl fmt::Display for LinkLabel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LinkLabel::Work(number) => fmt::Display::fmt(number, f),
            LinkLabel::Linear(key) => fmt::Display::fmt(key, f),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PageLink {
    GitHub(Link),
    Linear(LinearIssuePage),
}

impl PageLink {
    #[must_use]
    pub fn of_pull(page: &PullPage) -> Option<PageLink> {
        Link::of_pull(page).map(PageLink::GitHub)
    }

    #[must_use]
    pub fn of_issue(page: &IssuePage) -> Option<PageLink> {
        match page {
            IssuePage::GitHub(page) => Link::of_github_issue(page).map(PageLink::GitHub),
            IssuePage::Linear(page) => Some(PageLink::Linear(page.clone())),
        }
    }

    #[must_use]
    pub fn url(&self) -> String {
        match self {
            PageLink::GitHub(link) => link.url(),
            PageLink::Linear(page) => page.url().to_owned(),
        }
    }

    #[must_use]
    pub fn label(&self) -> LinkLabel {
        match self {
            PageLink::GitHub(link) => LinkLabel::Work(link.label()),
            PageLink::Linear(page) => LinkLabel::Linear(page.key().clone()),
        }
    }
}

impl From<Link> for PageLink {
    fn from(link: Link) -> PageLink {
        PageLink::GitHub(link)
    }
}

impl From<LinearIssuePage> for PageLink {
    fn from(page: LinearIssuePage) -> PageLink {
        PageLink::Linear(page)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Linear {
    page: LinearIssuePage,
    from: Dir,
}

impl Linear {
    #[must_use]
    pub fn new(page: LinearIssuePage, from: Dir) -> Linear {
        Linear { page, from }
    }

    #[must_use]
    pub fn parse(text: &str, from: Dir) -> Option<Linear> {
        LinearIssuePage::parse_link(text).map(|page| Linear { page, from })
    }

    #[must_use]
    pub fn page(&self) -> &LinearIssuePage {
        &self.page
    }

    #[must_use]
    pub fn url(&self) -> &str {
        self.page.url()
    }

    #[must_use]
    pub fn workspace(&self) -> &str {
        self.page.workspace().as_str()
    }

    #[must_use]
    pub fn tab(&self) -> String {
        self.page.key().to_string()
    }

    fn branch(&self) -> Branch {
        Branch(self.page.branch())
    }

    fn repository(&self) -> Result<Dir, String> {
        let from = &self.from;
        match git::common_within(from, ANSWER) {
            Common::Of(_) => Ok(from.clone()),
            Common::NoRepository => Err(format!("{from} is in no repository")),
            Common::Unsaid(why) => Err(format!(
                "git did not say what repository {from} is in: {why}"
            )),
            Common::BareUnread(bare) => Err(format!("{from} is in {}", Common::bare_unread(&bare))),
            Common::Gone => Err(format!("{from} is gone")),
        }
    }
}

impl fmt::Display for Linear {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.page.fmt(f)
    }
}

const MARKDOWN: &str = ".md";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct File {
    path: String,
    from: Option<Dir>,
    stem: String,
}

impl File {
    #[must_use]
    pub fn parse(text: &str, from: Option<Dir>) -> Option<File> {
        let path = text.trim();
        let address =
            path.contains("://") || on_github(path).is_some() || on_linear(path).is_some();
        if address || path.chars().any(char::is_control) {
            return None;
        }
        let name = path.rsplit('/').next()?;
        let stem = slug(name.strip_suffix(MARKDOWN)?);
        (!stem.is_empty()).then(|| File {
            path: path.to_owned(),
            from,
            stem,
        })
    }

    fn branch(&self) -> String {
        format!("md-{}", self.stem)
    }

    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }

    fn real(&self) -> Result<String, String> {
        let real = fs::canonicalize(self.absolute()?).map_err(|error| match error.kind() {
            ErrorKind::NotFound => "no such file".to_owned(),
            _ => error.to_string(),
        })?;
        if !real.is_file() {
            return Err("it is no file".to_owned());
        }
        real.into_os_string()
            .into_string()
            .map_err(|_| "its real path is no text".to_owned())
    }

    fn absolute(&self) -> Result<PathBuf, String> {
        if let Some(rest) = self.path.strip_prefix("~/") {
            let home = env::var_os("HOME").map(PathBuf::from);
            let home = home.filter(|home| home.is_absolute());
            let home = home.ok_or("HOME is not set to an absolute path, for its ~/")?;
            return Ok(home.join(rest));
        }
        if self.path.starts_with('/') {
            return Ok(PathBuf::from(&self.path));
        }
        let from = self.from.as_ref().ok_or(
            "its path is relative, and the row highlighted works in no directory to go from",
        )?;
        Ok(from.as_path().join(&self.path))
    }

    fn repository(&self, real: &str) -> Result<Dir, String> {
        if let Some(parent) = Path::new(real).parent().and_then(Path::to_str)
            && parent != "/"
        {
            let beside = Dir::parse(parent)?;
            match git::common_within(&beside, ANSWER) {
                Common::Of(_) => return Ok(beside),
                Common::Unsaid(why) => {
                    return Err(format!("git did not say what repository it is in: {why}"));
                }
                Common::BareUnread(bare) => {
                    return Err(format!("it is in {}", Common::bare_unread(&bare)));
                }
                Common::Gone => return Err(format!("{beside} is gone")),
                Common::NoRepository => {}
            }
        }
        let from = self.from.as_ref().ok_or(
            "it is in no repository, and the row highlighted works in no directory to go by",
        )?;
        match git::common_within(from, ANSWER) {
            Common::Of(_) => Ok(from.clone()),
            Common::NoRepository => Err(format!(
                "it is in no repository, nor is {from}, the row highlighted"
            )),
            Common::Unsaid(why) => Err(format!(
                "it is in no repository, and git did not say what {from}, the row highlighted, \
                 is in: {why}"
            )),
            Common::BareUnread(bare) => Err(format!(
                "it is in no repository, and {from}, the row highlighted, is in {}",
                Common::bare_unread(&bare)
            )),
            Common::Gone => Err(format!(
                "it is in no repository, and {from}, the row highlighted, is gone"
            )),
        }
    }
}

fn slug(stem: &str) -> String {
    let mut slug = String::with_capacity(stem.len());
    for c in stem.chars() {
        if c.is_alphanumeric() || c == '_' {
            slug.extend(c.to_lowercase());
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    slug.truncate(slug.trim_end_matches('-').len());
    slug
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkFrom {
    pub file: Option<Dir>,
    pub linear: Option<Dir>,
}

impl WorkFrom {
    #[must_use]
    pub fn same(from: Option<Dir>) -> WorkFrom {
        WorkFrom {
            file: from.clone(),
            linear: from,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Work {
    Link(Link),
    Linear(Linear),
    File(File),
}

impl Work {
    #[must_use]
    pub fn parse(text: &str, from: Option<Dir>) -> Option<Work> {
        Work::parse_in(text, WorkFrom::same(from))
    }

    #[must_use]
    pub fn parse_in(text: &str, from: WorkFrom) -> Option<Work> {
        Link::parse(text)
            .map(Work::Link)
            .or_else(|| {
                let linear_from = from.linear?;
                Linear::parse(text, linear_from).map(Work::Linear)
            })
            .or_else(|| File::parse(text, from.file).map(Work::File))
    }

    #[must_use]
    pub fn tab(&self) -> String {
        match self {
            Work::Link(link) => link.tab(),
            Work::Linear(linear) => linear.tab(),
            Work::File(file) => file.stem.clone(),
        }
    }

    fn branch(&self) -> Option<String> {
        match self {
            Work::Link(link) => link.branch().map(|branch| branch.0),
            Work::Linear(linear) => Some(linear.branch().0),
            Work::File(file) => Some(file.branch()),
        }
    }

    #[must_use]
    pub fn off_branch(&self, checked_out: Option<&str>) -> String {
        let on = checked_out.map_or("on no branch".to_owned(), |branch| format!("on {branch}"));
        match self.branch() {
            Some(own) => format!("{on}, not {own}"),
            None => format!("{on}, not the pull request's head branch"),
        }
    }
}

impl fmt::Display for Work {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Work::Link(link) => link.fmt(f),
            Work::Linear(linear) => linear.fmt(f),
            Work::File(file) => f.write_str(&file.path),
        }
    }
}

fn on_github(text: &str) -> Option<&str> {
    let text = text.trim();
    let rest = text
        .strip_prefix("https://")
        .or_else(|| text.strip_prefix("http://"));
    let rest = rest.unwrap_or(text);
    let rest = rest.strip_prefix("www.").unwrap_or(rest);
    rest.strip_prefix(GITHUB)?.strip_prefix('/')
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Branch(String);

impl Branch {
    pub fn parse(text: &str) -> Result<Branch, String> {
        let text = text.trim();
        if text.is_empty() {
            return Err("it names no branch".to_owned());
        }
        let numbered = text
            .rsplit_once([ISSUE_PREFIX, PULL_PREFIX])
            .is_some_and(|(_, number)| {
                !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
            });
        if numbered {
            return Err(format!(
                "{text} names an issue or a pull request: paste its link"
            ));
        }
        Ok(Branch(text.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Branch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Of {
    Pull(Link),
    Branch(Branch),
}

impl Of {
    pub fn parse(text: &str) -> Result<Of, String> {
        if let Some(linear) = LinearIssuePage::parse_link(text) {
            return Err(format!(
                "{linear} is an issue: make the worktree of its branch, {}",
                linear.branch()
            ));
        }
        let Some(link) = Link::parse(text) else {
            if text.contains("://") || on_github(text).is_some() || on_linear(text).is_some() {
                return Err(format!(
                    "{} is no pull request's link on {GITHUB}",
                    text.trim()
                ));
            }
            return Branch::parse(text).map(Of::Branch);
        };
        match link.wt() {
            Of::Branch(branch) => Err(format!(
                "{link} is an issue: make the worktree of its branch, {branch}"
            )),
            pull @ Of::Pull(_) => Ok(pull),
        }
    }
}

impl fmt::Display for Of {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Of::Pull(link) => f.write_str(&link.url()),
            Of::Branch(branch) => f.write_str(branch.as_str()),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Spelled<'a> {
    host: &'a str,
    ssh: bool,
    owner: &'a str,
    name: &'a str,
}

fn spelled(url: &str) -> Option<Spelled<'_>> {
    let (scheme, rest) = url
        .split_once("://")
        .map_or((None, url), |(it, rest)| (Some(it), rest));
    let rest = match rest.split_once('@') {
        Some((user, host)) if !user.contains('/') => host,
        _ => rest,
    };
    let (host, path) = if scheme.is_some() {
        let (host, path) = rest.split_once('/')?;
        (host.split_once(':').map_or(host, |(host, _)| host), path)
    } else {
        rest.split_once(':')
            .filter(|(host, _)| !host.contains('/'))?
    };
    let ssh = matches!(scheme, None | Some("ssh" | "git+ssh" | "ssh+git"));
    let path = path.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let (owner, name) = path.split_once('/')?;
    NameWithOwner::parse(owner, name).ok()?;
    Some(Spelled {
        host,
        ssh,
        owner,
        name,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SshHostWithin {
    Resolved(Option<String>),
    TimedOut,
}

fn valid_ssh_host(host: &str) -> bool {
    let spelled = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_');
    !host.is_empty() && !host.starts_with('-') && host.chars().all(spelled)
}

fn parse_ssh_hostname(ran: Ran) -> Option<String> {
    let said = String::from_utf8(ran.answer().ok()?).ok()?;
    said.lines()
        .find_map(|line| line.strip_prefix("hostname "))
        .map(str::to_owned)
}

pub(crate) fn ssh_host(host: &str) -> Option<String> {
    if !valid_ssh_host(host) {
        return None;
    }
    let mut ssh = Command::new("ssh");
    ssh.args(["-G", host]);
    parse_ssh_hostname(program::run(&mut ssh, ANSWER).ok()?)
}

pub(crate) fn ssh_host_within(host: &str, deadline: Instant) -> SshHostWithin {
    if !valid_ssh_host(host) {
        return SshHostWithin::Resolved(None);
    }
    let Some(limit) = answer_limit(deadline) else {
        return SshHostWithin::TimedOut;
    };
    let mut ssh = Command::new("ssh");
    ssh.args(["-G", host]);
    let Ok(ran) = program::run(&mut ssh, limit) else {
        return SshHostWithin::Resolved(None);
    };
    if matches!(ran, Ran::Stuck) && Instant::now() >= deadline {
        return SshHostWithin::TimedOut;
    }
    SshHostWithin::Resolved(parse_ssh_hostname(ran))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Remote {
    Origin,
    Other,
}

impl Remote {
    fn of(name: &str) -> Remote {
        if name == ORIGIN {
            Remote::Origin
        } else {
            Remote::Other
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Layout {
    Wt(Dir),
    Git(Dir),
    WtRefused(String),
    BareElsewhere,
    InBare,
    Worked,
    Unsaid,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum RepoLayout {
    Wt(Dir),
    Git(Dir),
}

impl RepoLayout {
    fn root(&self) -> &Dir {
        match self {
            RepoLayout::Wt(root) | RepoLayout::Git(root) => root,
        }
    }

    fn makes(&self, branch: &str) -> Result<Dir, String> {
        match self {
            RepoLayout::Wt(root) => wt_makes(root, branch),
            RepoLayout::Git(root) => git_worktree_dest(root, branch),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Repository {
    by: Remote,
    layout: Layout,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Looked {
    Of(Repository, String),
    NotOf,
    Unsaid(String),
}

impl Looked {
    fn repository(&self) -> Option<&Repository> {
        match self {
            Looked::Of(repository, _) => Some(repository),
            Looked::NotOf | Looked::Unsaid(_) => None,
        }
    }

    fn remote(&self) -> Option<&str> {
        match self {
            Looked::Of(_, remote) => Some(remote),
            Looked::NotOf | Looked::Unsaid(_) => None,
        }
    }
}

#[derive(Default)]
struct SshHosts {
    known: Mutex<HashMap<String, Arc<OnceLock<Option<String>>>>>,
}

impl SshHosts {
    fn resolve(&self, host: &str) -> Option<String> {
        self.resolve_with(host, ssh_host)
    }

    fn resolve_with(
        &self,
        host: &str,
        lookup: impl FnOnce(&str) -> Option<String>,
    ) -> Option<String> {
        let slot = {
            let mut known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
            Arc::clone(known.entry(host.to_owned()).or_default())
        };
        slot.get_or_init(|| lookup(host)).clone()
    }
}

#[derive(Clone, Copy)]
struct GitCandidate<'a>(&'a Dir);

impl<'a> GitCandidate<'a> {
    fn dir(self) -> &'a Dir {
        self.0
    }
}

#[derive(Default)]
struct GitAncestors {
    known: HashMap<PathBuf, bool>,
}

impl GitAncestors {
    fn candidate<'a>(&mut self, dir: &'a Dir) -> Option<GitCandidate<'a>> {
        self.may_have_git(dir.as_path())
            .then_some(GitCandidate(dir))
    }

    fn may_have_git(&mut self, dir: &Path) -> bool {
        let resolved = match fs::canonicalize(dir) {
            Ok(canonical) => canonical,
            Err(error) if error.kind() == ErrorKind::NotFound => return false,
            Err(_) => return true,
        };
        match fs::metadata(&resolved) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) | Err(_) => return true,
        }
        let mut walked = Vec::new();
        let mut found = false;
        for above in resolved.ancestors() {
            if let Some(&known) = self.known.get(above) {
                found = known;
                break;
            }
            walked.push(above.to_path_buf());
            if is_git_root(above) {
                found = true;
                break;
            }
        }
        for above in walked {
            self.known.insert(above, found);
        }
        found
    }
}

fn path_may_exist(path: &Path) -> bool {
    match fs::symlink_metadata(path) {
        Ok(_) => true,
        Err(error) => !matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory),
    }
}

fn is_git_root(folder: &Path) -> bool {
    path_may_exist(&folder.join(GIT))
        || (path_may_exist(&folder.join("HEAD"))
            && (path_may_exist(&folder.join("config")) || path_may_exist(&folder.join("objects"))))
}

fn repository_with(
    dir: &Dir,
    link: &Link,
    ancestors: &mut GitAncestors,
    ssh_host: impl FnMut(&str) -> Option<String>,
) -> Looked {
    repository_of_remotes(dir, remotes_in_with(dir, ancestors), link, ssh_host)
}

fn repository_candidate(
    candidate: GitCandidate<'_>,
    link: &Link,
    ssh_host: impl FnMut(&str) -> Option<String>,
) -> Looked {
    repository_of_remotes(
        candidate.dir(),
        remotes_in_candidate(candidate),
        link,
        ssh_host,
    )
}

fn repository_of_remotes(
    dir: &Dir,
    remotes: Remotes,
    link: &Link,
    ssh_host: impl FnMut(&str) -> Option<String>,
) -> Looked {
    match remotes {
        Remotes::Listed(listed) => match remote(&listed, link, ssh_host) {
            Some(remote) => Looked::Of(
                Repository {
                    by: Remote::of(&remote),
                    layout: layout(dir),
                },
                remote,
            ),
            None => Looked::NotOf,
        },
        Remotes::InBare(listed) => match remote(&listed, link, ssh_host) {
            Some(remote) => Looked::Of(
                Repository {
                    by: Remote::of(&remote),
                    layout: Layout::InBare,
                },
                remote,
            ),
            None => Looked::NotOf,
        },
        Remotes::Unlisted => Looked::NotOf,
        Remotes::Unsaid(why) => Looked::Unsaid(why),
    }
}

fn remote(
    listed: &str,
    link: &Link,
    mut ssh_host: impl FnMut(&str) -> Option<String>,
) -> Option<String> {
    first_remote(listed, |url| link.of(url, &mut ssh_host))
}

pub(crate) fn first_remote(listed: &str, mut is_of: impl FnMut(&str) -> bool) -> Option<String> {
    let of = |line: &str| {
        let (key, url) = line.split_once(' ')?;
        let name = key.strip_prefix("remote.")?.strip_suffix(".url")?;
        is_of(url.trim()).then(|| name.to_owned())
    };
    listed
        .lines()
        .filter_map(of)
        .min_by_key(|name| Remote::of(name))
}

pub(crate) fn any_on_github(listed: &str) -> bool {
    first_remote(listed, |url| github_repository_of(url, ssh_host).is_some()).is_some()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RemotesWithin {
    Listed(String),
    Unlisted,
    TimedOut,
    Unsaid(String),
}

pub(crate) fn remotes(dir: &Dir) -> Result<Option<String>, String> {
    match remotes_in(dir) {
        Remotes::Listed(listed) | Remotes::InBare(listed) => Ok(Some(listed)),
        Remotes::Unlisted => Ok(None),
        Remotes::Unsaid(why) => Err(format!("git did not say the remotes of {dir}: {why}")),
    }
}

pub(crate) fn remotes_within(dir: &Dir, deadline: Instant) -> RemotesWithin {
    if !may_hold_git_repository(dir.as_path()) {
        return RemotesWithin::Unlisted;
    }
    match read_remotes_within(dir, deadline, r"^remote\..*\.url$") {
        RemotesWithin::Unsaid(why) => {
            RemotesWithin::Unsaid(format!("git did not say the remotes of {dir}: {why}"))
        }
        other => other,
    }
}

fn may_hold_git_repository(path: &Path) -> bool {
    let resolved = match fs::canonicalize(path) {
        Ok(canonical) => canonical,
        Err(error) if error.kind() == ErrorKind::NotFound => return false,
        Err(_) => return true,
    };
    resolved.ancestors().any(|ancestor| {
        fs::symlink_metadata(ancestor.join(GIT)).is_ok()
            || ancestor.join(BARE).is_dir()
            || (ancestor.join("HEAD").is_file() && ancestor.join("config").is_file())
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Worked {
    pub dir: Dir,
    pub pull: Option<Link>,
    pub here: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum At<P> {
    There(P),
    Unopened,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ready<P> {
    pub at: At<P>,
    pub folder: Dir,
    pub branch: Option<Said>,
    pub moved_off: bool,
    pub head_sha: Option<GitOid>,
    pub work: Readied,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Readied {
    Link(Link),
    Linear(LinearIssuePage),
    File { real: String },
}

impl Ready<usize> {
    pub fn placed<P: Clone>(self, among: &[P]) -> Result<Ready<P>, usize> {
        let Ready {
            at,
            folder,
            branch,
            moved_off,
            head_sha,
            work,
        } = self;
        let view = |at: usize| among.get(at).cloned().ok_or(at);
        let at = match at {
            At::There(at) => At::There(view(at)?),
            At::Unopened => At::Unopened,
        };
        Ok(Ready {
            at,
            folder,
            branch,
            moved_off,
            head_sha,
            work,
        })
    }

    #[must_use]
    pub fn answer(self) -> PasteResponse {
        let Ready {
            at,
            folder,
            branch,
            moved_off,
            head_sha,
            work,
        } = self;
        let place = |at: usize| u32::try_from(at).expect("Pasted::of caps worked at 1024");
        let at = match at {
            At::There(at) => paste_response::At::There(place(at)),
            At::Unopened => paste_response::At::Unopened(()),
        };
        let file = match work {
            Readied::Link(_) | Readied::Linear(_) => None,
            Readied::File { real } => Some(real),
        };
        let (folder, branch) = (folder.into(), branch.map(String::from));
        PasteResponse {
            at: Some(at),
            folder,
            branch,
            file,
            at_head: false,
            moved_off,
            doing: None,
            head_sha: head_sha.map(|sha| sha.as_str().to_owned()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unready {
    Nowhere(String),
    Failed(String),
    InDoubt(String),
}

impl Unready {
    pub(crate) fn of(on: Option<&Destination>, status: &Status) -> Unready {
        let why = remote::said_by(on, status);
        match status.code() {
            Code::NotFound => Unready::Nowhere(why),
            code if RefusalScope::Others.is_refusal_i32(code as i32) => Unready::Failed(why),
            _ => Unready::InDoubt(why),
        }
    }

    fn of_asked(on: Option<&Destination>, unasked: &crate::Unasked) -> Unready {
        match unasked {
            crate::Unasked::Unsent(unsent) => Unready::Failed(unsent.to_string()),
            crate::Unasked::Asked(status) => Unready::of(on, status),
        }
    }

    #[must_use]
    pub(crate) fn for_branch(self) -> Unready {
        match self {
            Unready::InDoubt(why) => {
                Unready::InDoubt(format!("{why}, so the worktree may be made"))
            }
            why @ (Unready::Nowhere(_) | Unready::Failed(_)) => why,
        }
    }
}

impl fmt::Display for Unready {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Unready::Nowhere(why) | Unready::Failed(why) | Unready::InDoubt(why) => {
                f.write_str(why)
            }
        }
    }
}

impl std::error::Error for Unready {}

impl From<String> for Unready {
    fn from(why: String) -> Self {
        Unready::Failed(why)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wanted {
    AsItIs,
    AtHead,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pasted {
    work: Work,
    wanted: Wanted,
    worked: Vec<Worked>,
    reads_moved_off: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Telling {
    Quiet,
    Doing,
}

impl Pasted {
    #[must_use]
    pub fn new(work: Work, worked: Vec<Worked>) -> Self {
        Pasted {
            work,
            wanted: Wanted::AsItIs,
            worked,
            reads_moved_off: true,
        }
    }

    pub fn wanting(self, wanted: Wanted) -> Result<Self, String> {
        let headed = matches!(&self.work, Work::Link(link) if link.kind() == Kind::Pull);
        if wanted == Wanted::AtHead && !headed {
            return Err("at_head: only a pull request has a head".to_owned());
        }
        Ok(Pasted { wanted, ..self })
    }

    pub fn of(request: PasteRequest) -> Result<(Option<On>, Telling, Pasted), String> {
        let PasteRequest {
            on,
            work,
            worked,
            at_head,
            reads_moved_off,
            tells_doing,
        } = request;
        let work = match work {
            Some(paste_request::Work::Link(link)) => {
                Work::Link(Link::parse(&link).ok_or_else(|| {
                    format!(
                        "link: {link:?} is no link of a pull request or of an issue on {GITHUB}"
                    )
                })?)
            }
            Some(paste_request::Work::Linear(AskedLinear { url, from })) => {
                let from = Dir::parse(&from).map_err(|why| format!("from: {why}"))?;
                let linear = Linear::parse(&url, from);
                Work::Linear(
                    linear
                        .ok_or_else(|| format!("linear: {url:?} is no link of a Linear issue"))?,
                )
            }
            Some(paste_request::Work::File(AskedFile { path, from })) => {
                let from = from.as_deref().map(Dir::parse).transpose();
                let from = from.map_err(|why| format!("from: {why}"))?;
                let file = File::parse(&path, from);
                Work::File(file.ok_or_else(|| format!("file: {path:?} is no path of a .md file"))?)
            }
            None => return Err("it says neither a link nor a file".to_owned()),
        };
        let wanted = if at_head {
            Wanted::AtHead
        } else {
            Wanted::AsItIs
        };
        if worked.len() > WORKED_MAX {
            return Err(format!("worked: more than {WORKED_MAX} views"));
        }
        let view = |AskedWorked { dir, pull, here }| {
            let dir = Dir::parse(&dir).map_err(|why| format!("worked: {why}"))?;
            let pull = pull
                .map(|page| Link::parse(&page).ok_or(page))
                .transpose()
                .map_err(|page| format!("worked: {page:?} is no pull request's page"))?;
            Ok(Worked { dir, pull, here })
        };
        let worked = worked
            .into_iter()
            .map(view)
            .collect::<Result<_, String>>()?;
        let pasted = Pasted {
            work,
            wanted: Wanted::AsItIs,
            worked,
            reads_moved_off,
        };
        let telling = if tells_doing {
            Telling::Doing
        } else {
            Telling::Quiet
        };
        Ok((on, telling, pasted.wanting(wanted)?))
    }

    #[must_use]
    pub fn asked(&self, on: Option<On>, telling: Telling) -> PasteRequest {
        let view = |Worked { dir, pull, here }: &Worked| AskedWorked {
            dir: dir.clone().into(),
            pull: pull.as_ref().map(Link::url),
            here: *here,
        };
        let worked = self.worked.iter().map(view).collect();
        let work = match &self.work {
            Work::Link(link) => paste_request::Work::Link(link.url()),
            Work::Linear(Linear { page, from }) => paste_request::Work::Linear(AskedLinear {
                url: page.url().to_owned(),
                from: from.clone().into(),
            }),
            Work::File(File { path, from, .. }) => {
                let from = from.clone().map(String::from);
                paste_request::Work::File(AskedFile {
                    path: path.clone(),
                    from,
                })
            }
        };
        let (at_head, reads_moved_off) = (self.wanted == Wanted::AtHead, self.reads_moved_off);
        PasteRequest {
            on,
            work: Some(work),
            worked,
            at_head,
            reads_moved_off,
            tells_doing: telling == Telling::Doing,
        }
    }

    pub(crate) fn ready(
        &self,
        holders: &Holders,
        doings: &Doings,
    ) -> Result<Ready<usize>, Unready> {
        let (worked, reads_moved_off) = (self.worked.as_slice(), self.reads_moved_off);
        match &self.work {
            Work::Link(link) => {
                let wanted = self.wanted;
                ready(link, wanted, reads_moved_off, worked, holders, doings)
            }
            Work::Linear(linear) => ready_linear(linear, reads_moved_off, worked, holders, doings),
            Work::File(file) => ready_file(file, reads_moved_off, worked, holders, doings),
        }
    }

    pub fn answer(&self, holders: &Holders, doings: &Doings) -> Result<PasteResponse, Unready> {
        let answer = self.ready(holders, doings)?.answer();
        Ok(PasteResponse {
            at_head: self.wanted == Wanted::AtHead,
            ..answer
        })
    }

    pub async fn ready_through(
        &self,
        daemon: &crate::Shared,
        on: Option<&Destination>,
        patience: crate::Answer,
        mut told: impl FnMut(Progress),
    ) -> Result<Ready<usize>, Unready> {
        let asked_on = on.map(|on| On {
            destination: on.to_string(),
        });
        let request = self.asked(asked_on, Telling::Doing);
        let minutes = PATIENCE.as_secs() / 60;
        let in_doubt = |why: String| Err(Unready::InDoubt(remote::told_by(on, &why)));
        let mut answer = daemon
            .paste(patience, request)
            .await
            .map_err(|unasked| Unready::of_asked(on, &unasked))?;
        let until = tokio::time::Instant::now() + PATIENCE + patience.waits();
        let mut tells: u32 = 0;
        for _ in 0..=TELLS_MAX {
            match timeout_at(until, answer.message()).await {
                Ok(Ok(Some(response))) => match heard(response) {
                    Ok(Heard::Doing(now)) => {
                        if tells == TELLS_MAX {
                            break;
                        }
                        tells += 1;
                        told(now);
                    }
                    Ok(Heard::Answered(answer)) => return self.answered(answer).or_else(in_doubt),
                    Err(why) => return in_doubt(why),
                },
                Ok(Ok(None)) => {
                    return in_doubt("luned's answer ended with nothing in it".to_owned());
                }
                Ok(Err(status)) => return Err(Unready::of(on, &status)),
                Err(_) => {
                    return in_doubt(format!("luned had found nothing after {minutes} minutes"));
                }
            }
        }
        assert_eq!(tells, TELLS_MAX, "only telling too much ends the reading");
        in_doubt(format!(
            "luned told what it does more than {TELLS_MAX} times without answering"
        ))
    }

    pub fn answered(&self, answer: PasteResponse) -> Result<Ready<usize>, String> {
        let PasteResponse {
            at,
            folder,
            branch,
            file,
            at_head,
            moved_off,
            doing: _,
            head_sha,
        } = answer;
        if self.wanted == Wanted::AtHead && !at_head {
            return Err(
                "started no review: its luned is too old to sync with the pull request".to_owned(),
            );
        }
        let head_sha = head_sha
            .map(|raw| GitOid::parse(&raw).map_err(|why| format!("head_sha: {why}")))
            .transpose()?;
        let folder = Dir::parse(&folder).map_err(|why| format!("folder: {why}"))?;
        let unnamed = || "branch: it names no branch".to_owned();
        let branch = branch
            .map(|branch| Said::new(branch).ok_or_else(unnamed))
            .transpose()?;
        let work = match (&self.work, file) {
            (Work::Link(link), None) => Readied::Link(link.clone()),
            (Work::Link(_), Some(file)) => return Err(format!("file: {file:?} is of no link")),
            (Work::Linear(linear), None) => Readied::Linear(linear.page.clone()),
            (Work::Linear(_), Some(file)) => {
                return Err(format!("file: {file:?} is of no Linear issue"));
            }
            (Work::File(_), Some(real)) if real.starts_with('/') => Readied::File { real },
            (Work::File(_), Some(real)) => {
                return Err(format!("file: {real:?} is no absolute path"));
            }
            (Work::File(_), None) => return Err("it does not say where the file is".to_owned()),
        };
        let at = match at {
            Some(paste_response::At::There(at)) => {
                let at = usize::try_from(at);
                At::There(at.map_err(|_| "there: it names a view lune did not send".to_owned())?)
            }
            Some(paste_response::At::Unopened(())) => At::Unopened,
            None => {
                return Err(
                    "it says where the key goes in words this lune cannot read, as a \
                            newer luned does"
                        .to_owned(),
                );
            }
        };
        Ok(Ready {
            at,
            folder,
            branch,
            moved_off,
            head_sha,
            work,
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Progress {
    now: Vec<Said>,
    stopped: Vec<Said>,
}

impl Progress {
    pub fn heard(now: Vec<String>, stopped: Vec<String>) -> Result<Progress, String> {
        let now = heard_steps(now, "done at once")?;
        let stopped = heard_steps(stopped, "stopped")?;
        if let Some(both) = stopped.iter().find(|it| now.contains(it)) {
            return Err(format!("luned told that {both} goes on and stopped"));
        }
        let twice = stopped
            .iter()
            .enumerate()
            .find(|(at, it)| stopped[..*at].contains(it));
        if let Some((_, twice)) = twice {
            return Err(format!("luned told twice that {twice} stopped"));
        }
        Ok(Progress { now, stopped })
    }

    #[must_use]
    pub fn doing(said: Said) -> Progress {
        Progress {
            now: vec![said],
            stopped: Vec::new(),
        }
    }

    #[must_use]
    pub fn on(self, destination: &Destination) -> Progress {
        let on = |said: Vec<Said>| -> Vec<Said> {
            let on = said
                .into_iter()
                .map(|it| Said::new(format!("{destination}: {it}")));
            on.collect::<Option<_>>()
                .expect("what luned does stays said with its machine before it")
        };
        Progress {
            now: on(self.now),
            stopped: on(self.stopped),
        }
    }

    #[must_use]
    pub fn now(&self) -> &[Said] {
        &self.now
    }

    #[must_use]
    pub fn parts(self) -> (Vec<Said>, Vec<Said>) {
        (self.now, self.stopped)
    }
}

#[derive(Debug, PartialEq)]
enum Heard {
    Doing(Progress),
    Answered(PasteResponse),
}

fn heard(mut response: PasteResponse) -> Result<Heard, String> {
    let Some(doing) = response.doing.take() else {
        return Ok(Heard::Answered(response));
    };
    if response != PasteResponse::default() {
        return Err("luned told what it does and answered in one message".to_owned());
    }
    let paste_response::Doing { now, stopped } = doing;
    Progress::heard(now, stopped).map(Heard::Doing)
}

fn heard_steps(steps: Vec<String>, how: &str) -> Result<Vec<Said>, String> {
    let count = steps.len();
    if count > DOINGS_MAX {
        return Err(format!(
            "luned told of {count} things {how}, more than {DOINGS_MAX}"
        ));
    }
    if let Some(long) = steps.iter().find(|it| it.len() > STEP_BYTES_MAX) {
        let bytes = long.len();
        return Err(format!(
            "luned told of a thing {how} in {bytes} bytes, more than {STEP_BYTES_MAX}"
        ));
    }
    let said = |text: String| {
        (!text.trim().is_empty())
            .then_some(text)
            .and_then(Said::new)
    };
    let steps: Option<Vec<Said>> = steps.into_iter().map(said).collect();
    steps.ok_or_else(|| "luned told of a thing it does without saying what".to_owned())
}

fn ready(
    link: &Link,
    wanted: Wanted,
    reads_moved_off: bool,
    worked: &[Worked],
    holders: &Holders,
    doings: &Doings,
) -> Result<Ready<usize>, Unready> {
    let looking = doings.doing(format!("looking for a clone of {}", link.repository()));
    let mut seen: HashMap<Dir, Looked> = HashMap::new();
    let hosts = SshHosts::default();
    let mut ancestors = GitAncestors::default();
    let found_session = {
        let mut repository_of = |dir: &Dir| {
            let looked = seen.entry(dir.clone()).or_insert_with(|| {
                repository_with(dir, link, &mut ancestors, |host| hosts.resolve(host))
            });
            looked.repository().cloned()
        };
        found(link, worked, &mut repository_of)
    };
    let (repository, root) = match found_session {
        Some(Found::There(at)) => {
            looking.finished();
            kind_holds(link, doings)?;
            let dir = &worked[at].dir;
            let head_sha = synced(dir, link, wanted, None, doings)?;
            let (folder, branch) = (dir.clone(), branch_of(dir)?);
            let work = Readied::Link(link.clone());
            return Ok(Ready {
                at: At::There(at),
                folder,
                branch,
                moved_off: false,
                head_sha,
                work,
            });
        }
        Some(Found::InClone(at, root)) => (worked[at].dir.clone(), root),
        None => match clone(link, &mut seen, &mut ancestors, &hosts)? {
            Some(cloned) => cloned,
            None => return Err(no_clone(link, &seen)),
        },
    };
    looking.finished();
    lands(&root, holders)?;
    let work = Readied::Link(link.clone());
    let remote = seen.get(&repository).and_then(Looked::remote);
    if let Some(branch) = link.branch() {
        if let Some(issue) = link.issue_page() {
            check_branch_issue(&repository, &branch, &issue)?;
        }
        let refusal = Refusal::default();
        let moved = thread::scope(|scope| {
            let vetting =
                scope.spawn(|| kind_holds(link, doings).inspect_err(|_| BASING.refuse(&refusal)));
            let footing = footing(
                &repository,
                branch.as_str(),
                remote,
                link,
                reads_moved_off,
                &refusal,
                doings,
            );
            joined(vetting)?;
            match footing? {
                Footing::MovedOff(moved) => Ok(Some(moved)),
                Footing::Asked(asked) => asked.map_or(Ok(()), branched).map(|()| None),
            }
        });
        if let Some(moved) = moved? {
            return Ok(moved.ready(worked, work));
        }
    } else {
        kind_holds(link, doings)?;
    }
    let making = doings.doing(match link.kind() {
        Kind::Pull => format!("fetching {} and making its worktree", link.tab()),
        Kind::Issue => MAKING_WORKTREE.to_owned(),
    });
    let taken = making.ended(match link.kind() {
        Kind::Pull if reads_moved_off => worktree_or_moved_off(&repository, &link.wt()),
        Kind::Pull | Kind::Issue => worktree(&repository, &link.wt()).map(Taken::OnBranch),
    })?;
    let folder = match taken {
        Taken::OnBranch(folder) => folder,
        Taken::MovedOff(folder) => {
            let on = branch_of(&folder)?;
            return Ok(MovedOff { folder, on }.ready(worked, work));
        }
    };
    let mut ready = opened_worktree(folder, worked, work)?;
    remember(&ready, link);
    ready.head_sha = synced(&ready.folder, link, wanted, remote, doings)?;
    Ok(ready)
}

fn remember(ready: &Ready<usize>, link: &Link) {
    let (Some(branch), Some(issue)) = (link.branch(), link.issue_page()) else {
        return;
    };
    remember_page(ready, &branch, &issue);
}

fn remember_page(ready: &Ready<usize>, branch: &Branch, issue: &IssuePage) {
    assert!(issue.url().starts_with("https://"));
    if ready.branch.as_ref().map(Said::as_str) != Some(branch.as_str()) {
        return;
    }
    let dir = &ready.folder;
    if let Err(why) = github::remember_issue(dir, branch.as_str(), issue) {
        log::say(&format!(
            "{dir} works on {} unremembered: {why}",
            issue.url()
        ));
    }
}

fn synced(
    dir: &Dir,
    link: &Link,
    wanted: Wanted,
    remote: Option<&str>,
    doings: &Doings,
) -> Result<Option<GitOid>, Unready> {
    match wanted {
        Wanted::AsItIs => Ok(None),
        Wanted::AtHead => {
            let syncing = doings.doing(format!("syncing with {}'s head", link.tab()));
            syncing
                .ended(sync::to_head(dir, link, remote))
                .map(Some)
                .map_err(|why| Unready::InDoubt(format!("started no review in {dir}: {why}")))
        }
    }
}

fn lands(root: &Dir, holders: &Holders) -> Result<(), String> {
    if let Some(held) = holders.plain.iter().find(|it| it.dir.below(root).is_some()) {
        return Err(format!("nothing made: {}", held_by_folder(root, held)));
    }
    projects::subfolders(root, SPOT_ASKED).map_err(|why| format!("nothing made: {why}"))?;
    if holders.clones.contains(root) {
        return Ok(());
    }
    match ProjectName::of_folder(root) {
        Ok(_) => Ok(()),
        Err(why) => Err(format!(
            "nothing made: no project holds {}, and one made for it cannot be named: {why}",
            root.as_str()
        )),
    }
}

fn kind_holds(link: &Link, doings: &Doings) -> Result<(), String> {
    if link.kind() == Kind::Issue {
        let asking = doings.doing(format!("asking GitHub what {} is", link.tab()));
        let page = asking.ended(page(link))?;
        if page.kind() == Kind::Pull {
            return Err(format!(
                "it is a pull request on GitHub: paste {}",
                page.url()
            ));
        }
    }
    Ok(())
}

fn check_branch_issue(repository: &Dir, branch: &Branch, issue: &IssuePage) -> Result<(), Unready> {
    match github::stored_issue(repository, branch.as_str()) {
        Ok(Some(existing)) if existing != *issue => Err(Unready::Failed(format!(
            "branch {branch} already works on {}",
            existing.url()
        ))),
        Ok(_) => Ok(()),
        Err(why) => Err(Unready::Failed(why)),
    }
}

fn ready_linear(
    linear: &Linear,
    reads_moved_off: bool,
    worked: &[Worked],
    holders: &Holders,
    doings: &Doings,
) -> Result<Ready<usize>, Unready> {
    let repository = linear.repository()?;
    let root = repo_layout(&repository)?.root().clone();
    lands(&root, holders)?;
    let branch = linear.branch();
    assert!(!branch.as_str().starts_with('-'));
    assert!(Branch::parse(branch.as_str()).is_ok());
    let issue = IssuePage::Linear(linear.page.clone());
    check_branch_issue(&repository, &branch, &issue)?;
    let work = Readied::Linear(linear.page.clone());
    if reads_moved_off && let Some(moved) = moved_off(&repository, branch.as_str())? {
        return Ok(moved.ready(worked, work));
    }
    let until = Instant::now() + BASING_MOST;
    asked(
        &repository,
        ORIGIN,
        branch.as_str(),
        until,
        &Refusal::default(),
        doings,
    )?
    .map_or(Ok(()), branched)?;
    let making = doings.doing(MAKING_WORKTREE);
    let folder = making.ended(worktree(&repository, &Of::Branch(branch.clone())))?;
    let ready = opened_worktree(folder, worked, work)?;
    remember_page(&ready, &branch, &issue);
    Ok(ready)
}

fn ready_file(
    file: &File,
    reads_moved_off: bool,
    worked: &[Worked],
    holders: &Holders,
    doings: &Doings,
) -> Result<Ready<usize>, Unready> {
    let real = file.real()?;
    let repository = file.repository(&real)?;
    let root = repo_layout(&repository)?.root().clone();
    lands(&root, holders)?;
    let branch = file.branch();
    let work = Readied::File { real };
    if reads_moved_off && let Some(moved) = moved_off(&repository, &branch)? {
        return Ok(moved.ready(worked, work));
    }
    let until = Instant::now() + BASING_MOST;
    asked(
        &repository,
        ORIGIN,
        &branch,
        until,
        &Refusal::default(),
        doings,
    )?
    .map_or(Ok(()), branched)?;
    let making = doings.doing(MAKING_WORKTREE);
    let folder = making.ended(worktree(&repository, &Of::Branch(Branch(branch))))?;
    opened_worktree(folder, worked, work)
}

struct MovedOff {
    folder: Dir,
    on: Option<Said>,
}

impl MovedOff {
    fn ready(self, worked: &[Worked], work: Readied) -> Ready<usize> {
        let MovedOff { folder, on: branch } = self;
        let at = opened_in(&folder, worked);
        Ready {
            at,
            folder,
            branch,
            moved_off: true,
            head_sha: None,
            work,
        }
    }
}

fn moved_off(dir: &Dir, own: &str) -> Result<Option<MovedOff>, String> {
    let there = repo_layout(dir)?.makes(own)?;
    sits_there(dir, there.as_str(), own)
}

fn sits_there(dir: &Dir, there: &str, own: &str) -> Result<Option<MovedOff>, String> {
    let mut git = Git::at(dir, "worktree");
    git.args(["list", "--porcelain"]);
    let ran = git
        .run(ANSWER)
        .map_err(|error| format!("git worktree list could not be run: {error}"))?;
    let listed = ran
        .answer()
        .map_err(|why| format!("git worktree list: {why}"))?;
    let listed = String::from_utf8_lossy(&listed);
    let Some(entry) = sits_off(&listed, there, own) else {
        return Ok(None);
    };
    let on = entry
        .lines()
        .find_map(|line| line.strip_prefix("branch refs/heads/"));
    let on = on.and_then(|on| Said::new(on.to_owned()));
    let folder = directory_checked(Path::new(there))?;
    Ok(Some(MovedOff { folder, on }))
}

fn wt_makes(root: &Dir, branch: &str) -> Result<Dir, String> {
    let subfolder = Subfolder::parse(branch)?;
    root.try_at(&subfolder)
}

fn sits_off<'a>(listed: &'a str, there: &str, own: &str) -> Option<&'a str> {
    let head = format!("branch refs/heads/{own}");
    if listed.lines().any(|line| line == head) {
        return None;
    }
    let first = format!("worktree {there}");
    listed
        .split("\n\n")
        .find(|entry| entry.lines().next() == Some(first.as_str()))
        .filter(|entry| !entry.lines().any(|line| line.starts_with("prunable")))
}

fn opened_worktree(folder: Dir, worked: &[Worked], work: Readied) -> Result<Ready<usize>, Unready> {
    let at = opened_in(&folder, worked);
    let branch = branch_of(&folder)?;
    Ok(Ready {
        at,
        branch,
        moved_off: false,
        head_sha: None,
        folder,
        work,
    })
}

fn branch_of(dir: &Dir) -> Result<Option<Said>, Unready> {
    let unread = |why| Unready::InDoubt(format!("no branch read {why}"));
    git::branch_within(dir, ANSWER).map_err(unread)
}

fn opened_in(folder: &Dir, worked: &[Worked]) -> At<usize> {
    let in_it = worked
        .iter()
        .enumerate()
        .filter(|(_, it)| it.dir == *folder);
    match in_it.min_by_key(|(at, it)| (!it.here, *at)) {
        Some((at, _)) => At::There(at),
        None => At::Unopened,
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Found {
    There(usize),
    InClone(usize, Dir),
}

fn found(
    link: &Link,
    worked: &[Worked],
    mut repository_of: impl FnMut(&Dir) -> Option<Repository>,
) -> Option<Found> {
    let checked_out = |(_, it): &(usize, &Worked)| it.pull.as_ref().is_some_and(|it| it.is(link));
    let there = worked.iter().enumerate().filter(checked_out);
    let there = there.min_by_key(|(at, it)| (!it.here, *at));
    if let Some((at, _)) = there {
        return Some(Found::There(at));
    }
    found_in(worked, true, &mut repository_of)
        .or_else(|| found_in(worked, false, &mut repository_of))
}

fn found_in(
    worked: &[Worked],
    here: bool,
    repository_of: &mut impl FnMut(&Dir) -> Option<Repository>,
) -> Option<Found> {
    let mut best: Option<(usize, Dir)> = None;
    for (at, it) in worked.iter().enumerate() {
        if it.here != here {
            continue;
        }
        if let Some(Repository {
            by,
            layout: Layout::Wt(root) | Layout::Git(root),
        }) = repository_of(&it.dir)
        {
            match by {
                Remote::Origin => return Some(Found::InClone(at, root)),
                Remote::Other => {
                    if best.is_none() {
                        best = Some((at, root));
                    }
                }
            }
        }
    }
    best.map(|(at, root)| Found::InClone(at, root))
}

fn clone(
    link: &Link,
    seen: &mut HashMap<Dir, Looked>,
    ancestors: &mut GitAncestors,
    hosts: &SshHosts,
) -> Result<Option<(Dir, Dir)>, String> {
    let repository = link.repository();
    let dirs = zoxide::visited().map_err(|why| {
        format!("no session works in {repository}, and lune cannot look for a clone: {why}")
    })?;
    Ok(clone_from(&dirs, link, seen, ancestors, hosts))
}

fn clone_from(
    dirs: &[Dir],
    link: &Link,
    seen: &mut HashMap<Dir, Looked>,
    ancestors: &mut GitAncestors,
    hosts: &SshHosts,
) -> Option<(Dir, Dir)> {
    let mut queued = HashSet::new();
    let mut candidates = Vec::new();
    for dir in dirs {
        if seen.contains_key(dir) || !queued.insert(dir) {
            continue;
        }
        let Some(candidate) = ancestors.candidate(dir) else {
            seen.insert(dir.clone(), Looked::NotOf);
            continue;
        };
        candidates.push(candidate);
    }
    let Probed { winner, results } = probe_candidates(&candidates, |candidate| {
        let looked = repository_candidate(*candidate, link, |host| hosts.resolve(host));
        (looked.repository().cloned(), (candidate.dir(), looked))
    });
    for (dir, looked) in results {
        seen.insert(dir.clone(), looked);
    }
    winner.map(|(slot, root)| (candidates[slot].dir().clone(), root))
}

fn no_clone(link: &Link, seen: &HashMap<Dir, Looked>) -> Unready {
    let repository = link.repository();
    let laid_out = |layout: Layout| {
        let of_it =
            move |(_, it): &(&Dir, &Looked)| it.repository().is_some_and(|it| it.layout == layout);
        seen.iter().filter(of_it).map(|(dir, _)| dir).min()
    };
    let unsaid = |(dir, it): (&'_ Dir, &'_ Looked)| match it {
        Looked::Unsaid(why) => Some((dir.clone(), why.clone())),
        Looked::Of(..) | Looked::NotOf => None,
    };
    let refused = |(dir, it): (&'_ Dir, &'_ Looked)| match &it.repository()?.layout {
        Layout::WtRefused(why) => Some((dir.clone(), why.clone())),
        Layout::Wt(_)
        | Layout::Git(_)
        | Layout::BareElsewhere
        | Layout::InBare
        | Layout::Worked
        | Layout::Unsaid => None,
    };
    if let Some(dir) = laid_out(Layout::Worked) {
        return Unready::Failed(tools::git_folder_apart(dir, Some(&repository)));
    }
    if let Some(dir) = laid_out(Layout::BareElsewhere) {
        return Unready::Failed(tools::bare_elsewhere(dir, Some(&repository)));
    }
    if let Some((dir, why)) = seen.iter().filter_map(refused).min() {
        return Unready::Failed(format!(
            "{dir} is in a clone of {repository} that wt made in a folder lune cannot keep: \
             {why}"
        ));
    }
    if let Some(dir) = laid_out(Layout::InBare) {
        return Unready::Failed(format!(
            "{dir} is in a bare repository of {repository}, not in a worktree of it; \
             {READ_BY_WORKTREES}"
        ));
    }
    if let Some(dir) = laid_out(Layout::Unsaid) {
        return Unready::Failed(format!(
            "git did not say whether {dir}, of {repository}, is in a clone wt made"
        ));
    }
    match seen.iter().filter_map(unsaid).min() {
        Some((dir, why)) => Unready::Failed(format!(
            "git did not say whether {dir} is of {repository}: {why}"
        )),
        None => Unready::Nowhere(tools::no_clone_found(&repository)),
    }
}

struct Probed<T> {
    winner: Option<(usize, Dir)>,
    results: Vec<T>,
}

struct WorkerProbe<T> {
    best: Option<(Remote, usize, Dir)>,
    results: Vec<T>,
}

#[cfg(test)]
fn cloned(
    dirs: &[Dir],
    repository_of: impl Fn(&Dir) -> Option<Repository> + Sync,
) -> Option<(usize, Dir)> {
    probe_candidates(dirs, |dir| (repository_of(dir), ())).winner
}

fn probe_candidates<C: Sync, T: Send>(
    candidates: &[C],
    probe: impl Fn(&C) -> (Option<Repository>, T) + Sync,
) -> Probed<T> {
    if candidates.is_empty() {
        return Probed {
            winner: None,
            results: Vec::new(),
        };
    }
    if candidates.len() == 1 {
        let (found, extra) = probe(&candidates[0]);
        let winner = match found {
            Some(Repository {
                layout: Layout::Wt(root) | Layout::Git(root),
                ..
            }) => Some((0, root)),
            _ => None,
        };
        return Probed {
            winner,
            results: vec![extra],
        };
    }
    let next = AtomicUsize::new(0);
    let first_origin = AtomicUsize::new(usize::MAX);
    let workers = candidates.len().min(CLONE_PROBE_WORKERS_MAX);
    let outcomes: Vec<WorkerProbe<T>> = thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers);
        for _ in 0..workers {
            handles.push(scope.spawn(|| {
                let mut best: Option<(Remote, usize, Dir)> = None;
                let mut results = Vec::new();
                loop {
                    let slot = next.fetch_add(1, Ordering::Relaxed);
                    let Some(candidate) = candidates.get(slot) else {
                        break;
                    };
                    if slot >= first_origin.load(Ordering::Acquire) {
                        break;
                    }
                    let (found, extra) = probe(candidate);
                    if let Some(Repository {
                        by,
                        layout: Layout::Wt(root) | Layout::Git(root),
                    }) = found
                    {
                        match by {
                            Remote::Origin => {
                                first_origin.fetch_min(slot, Ordering::AcqRel);
                            }
                            Remote::Other => {}
                        }
                        if best
                            .as_ref()
                            .is_none_or(|(was_by, was_at, _)| (by, slot) < (*was_by, *was_at))
                        {
                            best = Some((by, slot, root));
                        }
                    }
                    results.push(extra);
                }
                WorkerProbe { best, results }
            }));
        }
        handles.into_iter().map(joined).collect()
    });
    let mut best: Option<(Remote, usize, Dir)> = None;
    let mut results = Vec::new();
    for worker in outcomes {
        if let Some((by, slot, root)) = worker.best
            && best
                .as_ref()
                .is_none_or(|(was_by, was_at, _)| (by, slot) < (*was_by, *was_at))
        {
            best = Some((by, slot, root));
        }
        results.extend(worker.results);
    }
    Probed {
        winner: best.map(|(_, slot, root)| (slot, root)),
        results,
    }
}

enum ConfigRead {
    Listed(String),
    Unlisted,
    Unsaid(String),
}

impl ConfigRead {
    fn of(ran: io::Result<Ran>) -> Self {
        let ran = match ran {
            Ok(ran) => ran,
            Err(error) => return Self::Unsaid(format!("it could not be run: {error}")),
        };
        if let Ran::Ended { status, stderr, .. } = &ran
            && ((status.code() == Some(1) && stderr.is_empty()) || directory_gone(stderr))
        {
            return Self::Unlisted;
        }
        match ran.answer().map(String::from_utf8) {
            Ok(Ok(listed)) => Self::Listed(listed),
            Ok(Err(_)) => Self::Unsaid("it listed what is no text".to_owned()),
            Err(why) => Self::Unsaid(why),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Remotes {
    Listed(String),
    InBare(String),
    Unlisted,
    Unsaid(String),
}

impl Remotes {
    fn of(ran: io::Result<Ran>) -> Remotes {
        match ConfigRead::of(ran) {
            ConfigRead::Listed(listed) => Remotes::Listed(listed),
            ConfigRead::Unlisted => Remotes::Unlisted,
            ConfigRead::Unsaid(why) => Remotes::Unsaid(why),
        }
    }
}

const REMOTE_URL_KEYS: &str = r"^remote\..*\.url$";

fn remotes_in(dir: &Dir) -> Remotes {
    remote_keys_in(dir, REMOTE_URL_KEYS)
}

fn remotes_in_with(dir: &Dir, ancestors: &mut GitAncestors) -> Remotes {
    read_remotes_with(dir, ancestors, |mut git| {
        git.args(["--get-regexp", REMOTE_URL_KEYS]);
        Remotes::of(git.run(ANSWER))
    })
}

fn remotes_in_candidate(candidate: GitCandidate<'_>) -> Remotes {
    read_remotes_candidate(candidate, |mut git| {
        git.args(["--get-regexp", REMOTE_URL_KEYS]);
        Remotes::of(git.run(ANSWER))
    })
}

pub(crate) fn remotes_gh_reads(dir: &Dir) -> Remotes {
    remote_keys_in(dir, r"^remote\..*\.(url|gh-resolved)$")
}

pub(crate) const REPOSITORY_CONFIG_KEYS: &str =
    r"^(remote\..*\.url|include(if\..*)?\.path|extensions\.worktreeconfig)$";

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RepositoryConfig {
    Listed(String),
    SharedEmpty,
    UnsharedEmpty,
    Unread,
}

#[derive(Clone, Copy)]
enum EmptyConfig {
    Shared,
    Unshared,
}

pub(crate) fn repository_config(dir: &Dir) -> RepositoryConfig {
    let Some(candidate) = GitAncestors::default().candidate(dir) else {
        return RepositoryConfig::Unread;
    };
    let dir = candidate.dir();
    let list_in = |mut git: Git| {
        git.args(["--null", "--get-regexp", REPOSITORY_CONFIG_KEYS]);
        ConfigRead::of(git.run(ANSWER))
    };
    let has_remote = |text: &str| {
        text.split_terminator('\0')
            .any(|entry| entry.starts_with("remote."))
    };
    let empty_or_bare = |empty: EmptyConfig| {
        if !dir.as_path().is_dir() {
            return RepositoryConfig::Unread;
        }
        match git::common_within(dir, ANSWER) {
            Common::BareUnread(bare) => match list_in(Git::of(&bare, "config")) {
                ConfigRead::Listed(text) if has_remote(&text) => RepositoryConfig::Listed(text),
                ConfigRead::Listed(_) => RepositoryConfig::UnsharedEmpty,
                ConfigRead::Unlisted | ConfigRead::Unsaid(_) => RepositoryConfig::Unread,
            },
            Common::Of(_) => match empty {
                EmptyConfig::Shared => RepositoryConfig::SharedEmpty,
                EmptyConfig::Unshared => RepositoryConfig::UnsharedEmpty,
            },
            Common::NoRepository | Common::Gone | Common::Unsaid(_) => RepositoryConfig::Unread,
        }
    };
    match list_in(Git::at(dir, "config")) {
        ConfigRead::Listed(text) if has_remote(&text) => RepositoryConfig::Listed(text),
        ConfigRead::Listed(_) => empty_or_bare(EmptyConfig::Unshared),
        ConfigRead::Unlisted => empty_or_bare(EmptyConfig::Shared),
        ConfigRead::Unsaid(_) => RepositoryConfig::Unread,
    }
}

fn remote_keys_in(dir: &Dir, keys: &'static str) -> Remotes {
    read_remotes(dir, |mut git| {
        git.args(["--get-regexp", keys]);
        Remotes::of(git.run(ANSWER))
    })
}

fn answer_limit(deadline: Instant) -> Option<Duration> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        None
    } else {
        Some(left.min(ANSWER))
    }
}

fn read_remotes(dir: &Dir, listed: impl Fn(Git) -> Remotes) -> Remotes {
    read_remotes_with(dir, &mut GitAncestors::default(), listed)
}

fn read_remotes_with(
    dir: &Dir,
    ancestors: &mut GitAncestors,
    listed: impl Fn(Git) -> Remotes,
) -> Remotes {
    let Some(candidate) = ancestors.candidate(dir) else {
        return Remotes::Unlisted;
    };
    read_remotes_candidate(candidate, listed)
}

fn read_remotes_candidate(candidate: GitCandidate<'_>, listed: impl Fn(Git) -> Remotes) -> Remotes {
    let dir = candidate.dir();
    match listed(Git::at(dir, "config")) {
        Remotes::Unlisted if dir.as_path().is_dir() => match git::common_within(dir, ANSWER) {
            Common::BareUnread(bare) => match listed(Git::of(&bare, "config")) {
                Remotes::Listed(listed) => Remotes::InBare(listed),
                said => said,
            },
            Common::Of(_) | Common::NoRepository | Common::Gone | Common::Unsaid(_) => {
                Remotes::Unlisted
            }
        },
        said => said,
    }
}

fn run_remote_keys_within(mut git: Git, keys: &'static str, deadline: Instant) -> RemotesWithin {
    let Some(limit) = answer_limit(deadline) else {
        return RemotesWithin::TimedOut;
    };
    git.args(["--get-regexp", keys]);
    let ran = git.run(limit);
    if matches!(ran, Ok(Ran::Stuck)) && Instant::now() >= deadline {
        return RemotesWithin::TimedOut;
    }
    match Remotes::of(ran) {
        Remotes::Listed(listed) | Remotes::InBare(listed) => RemotesWithin::Listed(listed),
        Remotes::Unlisted => RemotesWithin::Unlisted,
        Remotes::Unsaid(why) => RemotesWithin::Unsaid(why),
    }
}

fn read_remotes_within(dir: &Dir, deadline: Instant, keys: &'static str) -> RemotesWithin {
    match run_remote_keys_within(Git::at(dir, "config"), keys, deadline) {
        RemotesWithin::Unlisted if dir.as_path().is_dir() => {
            let Some(common_limit) = answer_limit(deadline) else {
                return RemotesWithin::TimedOut;
            };
            match git::common_within(dir, common_limit) {
                Common::BareUnread(bare) => {
                    run_remote_keys_within(Git::of(&bare, "config"), keys, deadline)
                }
                Common::Unsaid(_) if Instant::now() >= deadline => RemotesWithin::TimedOut,
                Common::Of(_) | Common::NoRepository | Common::Gone | Common::Unsaid(_) => {
                    RemotesWithin::Unlisted
                }
            }
        }
        said => said,
    }
}

fn layout(dir: &Dir) -> Layout {
    let common = match git::common_within(dir, ANSWER) {
        Common::Of(common) => common,
        Common::BareUnread(_) => return Layout::InBare,
        Common::NoRepository | Common::Gone | Common::Unsaid(_) => return Layout::Unsaid,
    };
    match projects::clone_of(&common, ANSWER) {
        Ok(CloneRoot::Of(root)) => Layout::Wt(root),
        Ok(CloneRoot::Git(root)) => Layout::Git(root),
        Ok(CloneRoot::Worked) => Layout::Worked,
        Ok(CloneRoot::NoBare) => Layout::BareElsewhere,
        Ok(CloneRoot::Unparsed(why)) => Layout::WtRefused(why),
        Err(_) => Layout::Unsaid,
    }
}

fn said(ran: io::Result<Ran>) -> Option<String> {
    one_line(ran.ok()?.answer().ok()?)
}

fn page(link: &Link) -> Result<Link, String> {
    page_with("gh", link)
}

fn page_with(binary: &str, link: &Link) -> Result<Link, String> {
    let number = link.number().to_string();
    let repository = format!("{GITHUB}/{}", link.repository());
    let mut gh = Command::new(binary);
    gh.args([
        "issue",
        "view",
        &number,
        "--repo",
        &repository,
        "--json",
        "url",
        "--jq",
        ".url",
    ]);
    let ran = program::run(&mut gh, ASKING)
        .map_err(|error| tools::unrun(Tool::Gh, "gh issue view", &error))?;
    let said = ran
        .answer()
        .map_err(|why| tools::gh_failed("gh issue view", &why))?;
    let said = String::from_utf8_lossy(&said);
    let said = said.trim();
    Link::parse(said).ok_or_else(|| format!("gh issue view said {said}, which is no link"))
}

const BASING_MOST: Duration = Duration::from_secs(2 * MAKING.as_secs());

struct Basing {
    busy: Mutex<bool>,
    freed: Condvar,
}

static BASING: Basing = Basing {
    busy: Mutex::new(false),
    freed: Condvar::new(),
};

struct Based(&'static Basing);

#[derive(Default)]
struct Refusal(AtomicBool);

impl Refusal {
    fn refused(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

impl Basing {
    fn taken(&'static self, until: Instant) -> Result<Based, String> {
        self.taken_unless(until, &Refusal::default())
    }

    fn taken_unless(&'static self, until: Instant, refusal: &Refusal) -> Result<Based, String> {
        let busy = self.busy.lock().unwrap_or_else(PoisonError::into_inner);
        let wait = until.saturating_duration_since(Instant::now());
        let waiting = |busy: &mut bool| *busy && !refusal.refused();
        let waited = self.freed.wait_timeout_while(busy, wait, waiting);
        let (mut busy, _) = waited.unwrap_or_else(PoisonError::into_inner);
        if refusal.refused() {
            return Err(PASTE_REFUSED.to_owned());
        }
        if *busy {
            return Err(basing_ran_out());
        }
        *busy = true;
        Ok(Based(self))
    }

    fn refuse(&self, refusal: &Refusal) {
        refusal.0.store(true, Ordering::SeqCst);
        drop(self.busy.lock().unwrap_or_else(PoisonError::into_inner));
        self.freed.notify_all();
    }
}

const PASTE_REFUSED: &str = "nothing made: the paste was refused";

impl Drop for Based {
    fn drop(&mut self) {
        let Based(basing) = self;
        let mut busy = basing.busy.lock().unwrap_or_else(PoisonError::into_inner);
        assert!(*busy, "a branch is made by one at a time");
        *busy = false;
        drop(busy);
        basing.freed.notify_all();
    }
}

fn basing_ran_out() -> String {
    let minutes = BASING_MOST.as_secs() / 60;
    format!("nothing made: making the branch ran out of its {minutes} minutes")
}

fn basing_left(until: Instant) -> Result<Duration, String> {
    let left = until.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(basing_ran_out());
    }
    Ok(left.min(MAKING))
}

enum Footing<'a> {
    MovedOff(MovedOff),
    Asked(Option<Asked<'a>>),
}

fn footing<'a>(
    dir: &'a Dir,
    branch: &str,
    remote: Option<&'a str>,
    link: &Link,
    reads_moved_off: bool,
    refusal: &Refusal,
    doings: &'a Doings,
) -> Result<Footing<'a>, String> {
    if reads_moved_off && let Some(moved) = moved_off(dir, branch)? {
        return Ok(Footing::MovedOff(moved));
    }
    let remote = remote.ok_or_else(|| {
        format!(
            "git does not say a remote of {dir} is {}",
            link.repository()
        )
    })?;
    let until = Instant::now() + BASING_MOST;
    asked(dir, remote, branch, until, refusal, doings).map(Footing::Asked)
}

struct Asked<'a> {
    dir: &'a Dir,
    remote: &'a str,
    branch: String,
    head: String,
    until: Instant,
    base: Base,
    doings: &'a Doings,
}

enum Base {
    Pushed { untracked: Option<NamedBranch> },
    Tracked { default: NamedBranch, at: GitOid },
    Untracked { default: NamedBranch },
}

fn asked<'a>(
    dir: &'a Dir,
    remote: &'a str,
    branch: &str,
    until: Instant,
    refusal: &Refusal,
    doings: &'a Doings,
) -> Result<Option<Asked<'a>>, String> {
    let _based = BASING.taken_unless(until, refusal)?;
    let head = format!("refs/heads/{branch}");
    if branch_made(dir, &head) {
        return Ok(None);
    }
    let from_origin = remote == ORIGIN;
    let names = if from_origin {
        vec!["HEAD", head.as_str()]
    } else {
        vec!["HEAD"]
    };
    let known = known_default(dir, remote);
    let limit = basing_left(until)?;
    let (said_by_remote, said_by_origin, refreshed) = thread::scope(|scope| {
        let refreshing = known.map(|known| {
            let tracked = tracking(remote, &known);
            scope.spawn(move || {
                let fetching = doings.doing(format!("fetching {remote}/{known}"));
                match fetching.ended(fetch_all_or_none(dir, &[remote, tracked.as_str()], limit)) {
                    Ok(()) => Some(known),
                    Err(_) => None,
                }
            })
        });
        let by_origin = (!from_origin).then(|| {
            scope.spawn(|| {
                let asking = doings.doing(format!("asking {ORIGIN} whether {branch} is pushed"));
                asking.ended(advertised(dir, ORIGIN, &[&head], limit))
            })
        });
        let asking = doings.doing(format!("asking {remote} for its default branch"));
        let by_remote = asking.ended(advertised(dir, remote, &names, limit));
        let by_origin = by_origin.map(joined);
        let refreshed = refreshing.and_then(joined);
        (by_remote, by_origin, refreshed)
    });
    let said_by_remote = said_by_remote?;
    let said_by_origin = match said_by_origin {
        Some(said) => said?,
        None => said_by_remote.clone(),
    };
    let pushed = said_by_origin
        .lines()
        .any(|line| line.split('\t').nth(1) == Some(head.as_str()));
    let base = based(dir, remote, &said_by_remote, pushed, refreshed.as_ref())?;
    Ok(Some(Asked {
        dir,
        remote,
        branch: branch.to_owned(),
        head,
        until,
        base,
        doings,
    }))
}

fn based(
    dir: &Dir,
    remote: &str,
    said: &str,
    pushed: bool,
    refreshed: Option<&NamedBranch>,
) -> Result<Base, String> {
    let default = match default_branch(said) {
        Some(named) => NamedBranch::parse(dir, named, ANSWER)?.ok_or_else(|| {
            format!("{remote} said its HEAD is on {named:?}, which no branch is named")
        }),
        None => Err(format!("{remote} did not say which branch its HEAD is on")),
    };
    let default = match default {
        Ok(default) => default,
        Err(_) if pushed => return Ok(Base::Pushed { untracked: None }),
        Err(why) => return Err(why),
    };
    let at = |command| Git::at(dir, command);
    git::point(at, Symbolic::RemoteHead(remote), &default, ANSWER)?;
    let fresh = refreshed == Some(&default);
    if pushed {
        let untracked = (!fresh).then_some(default);
        return Ok(Base::Pushed { untracked });
    }
    if fresh
        && let Some(at) = tracked_at(dir, remote, &default)
        && advertised_head(said) == Some(at.as_str())
    {
        return Ok(Base::Tracked { default, at });
    }
    Ok(Base::Untracked { default })
}

fn branch_made(dir: &Dir, head: &str) -> bool {
    let mut git = Git::at(dir, "rev-parse");
    git.args(["--verify", "--quiet"]);
    said(git.named([head]).run(ANSWER)).is_some()
}

fn branched(asked: Asked<'_>) -> Result<(), String> {
    let Asked {
        dir,
        remote,
        branch,
        head,
        until,
        base,
        doings,
    } = asked;
    let _based = BASING.taken(until)?;
    if branch_made(dir, &head) {
        return Ok(());
    }
    let (default, at) = match base {
        Base::Pushed { untracked: None } => return Ok(()),
        Base::Pushed {
            untracked: Some(default),
        } => {
            let fetching = doings.doing(format!("fetching {remote}/{default}"));
            let tracked = tracking(remote, &default);
            let limit = basing_left(until)?;
            return fetching.ended(fetch_all_or_none(dir, &[remote, tracked.as_str()], limit));
        }
        Base::Tracked { default, at } => (default, Some(at)),
        Base::Untracked { default } => (default, None),
    };
    let making = doings.doing(format!(
        "making the branch {branch} from {remote}/{default}"
    ));
    if let Some(at) = at
        && (made_at(dir, remote, &default, &head, &at).is_ok() || branch_made(dir, &head))
    {
        making.finished();
        return Ok(());
    }
    let tracked = tracking(remote, &default);
    let made = format!("refs/heads/{default}:{head}");
    let fetched = [remote, tracked.as_str(), made.as_str()];
    let limit = basing_left(until)?;
    making.ended(fetch_all_or_none(dir, &fetched, limit))
}

fn advertised(dir: &Dir, remote: &str, names: &[&str], limit: Duration) -> Result<String, String> {
    assert!(!names.is_empty(), "ls-remote is asked for named refs only");
    let mut git = Git::at(dir, "ls-remote");
    git.arg("--symref");
    let ran = git
        .named(std::iter::once(remote).chain(names.iter().copied()))
        .run_alone(limit)
        .map_err(|error| format!("git ls-remote could not be run: {error}"))?;
    let said = ran
        .answer()
        .map_err(|why| format!("git ls-remote {remote}: {why}"))?;
    Ok(String::from_utf8_lossy(&said).into_owned())
}

fn joined<T>(handle: thread::ScopedJoinHandle<'_, T>) -> T {
    handle
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

fn known_default(dir: &Dir, remote: &str) -> Option<NamedBranch> {
    let at = |command| Git::at(dir, command);
    let known = git::pointed(at, Symbolic::RemoteHead(remote), ANSWER).ok()??;
    NamedBranch::parse(dir, &known, ANSWER).ok()?
}

fn tracking(remote: &str, default: &NamedBranch) -> String {
    format!("+refs/heads/{default}:refs/remotes/{remote}/{default}")
}

fn tracked_at(dir: &Dir, remote: &str, default: &NamedBranch) -> Option<GitOid> {
    let mut git = Git::at(dir, "rev-parse");
    git.args(["--verify", "--quiet"]);
    let said = said(git.named([tracked_ref(remote, default)]).run(ANSWER))?;
    GitOid::parse(&said).ok()
}

fn tracked_ref(remote: &str, default: &NamedBranch) -> String {
    format!("refs/remotes/{remote}/{default}")
}

fn advertised_head(said: &str) -> Option<&str> {
    said.lines().find_map(|line| {
        let (tip, name) = line.split_once('\t')?;
        (name == "HEAD" && !tip.starts_with("ref: ")).then_some(tip)
    })
}

fn made_at(
    dir: &Dir,
    remote: &str,
    default: &NamedBranch,
    head: &str,
    tip: &GitOid,
) -> Result<(), String> {
    let tracked = tracked_ref(remote, default);
    let asked = format!("verify {tracked}\0{tip}\0create {head}\0{tip}\0");
    let unrun = |error| format!("git update-ref could not be run: {error}");
    let asked = program::saying(&asked).map_err(unrun)?;
    let mut git = Git::at(dir, "update-ref");
    git.args([
        "-m",
        "luned: branch made from its remote's default",
        "--stdin",
        "-z",
    ]);
    let ran = git
        .named(std::iter::empty::<&str>())
        .run_reading(ANSWER, asked)
        .map_err(unrun)?;
    ran.answer()
        .map(drop)
        .map_err(|why| format!("git update-ref {head}: {why}"))
}

fn default_branch(said: &str) -> Option<&str> {
    said.lines().find_map(|line| {
        let (name, of) = line.strip_prefix("ref: refs/heads/")?.split_once('\t')?;
        (of == "HEAD" && !name.is_empty()).then_some(name)
    })
}

fn fetch_all_or_none(dir: &Dir, args: &[&str], limit: Duration) -> Result<(), String> {
    sync::raced(limit, |left| {
        let mut git = Git::at(dir, "fetch");
        git.saying_in_english()
            .args(["--atomic", "--quiet", "--refmap="]);
        git.named(args)
            .run_alone(left)
            .map_err(|error| format!("git fetch could not be run: {error}"))
    })
}

const MOVED_OFF: &str = "moved off: ";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Taken<P> {
    OnBranch(P),
    MovedOff(P),
}

pub fn worktree(dir: &Dir, of: &Of) -> Result<Dir, Unready> {
    on_branch(dir, of, &[])
}

pub(crate) fn overnight_clone(dir: &Dir) -> Result<Dir, String> {
    overnight_layout(dir).map(|layout| layout.root().clone())
}

fn overnight_layout(dir: &Dir) -> Result<RepoLayout, String> {
    let layout = repo_layout(dir)?;
    reaches_as_the_user_does(dir)?;
    Ok(layout)
}

fn create_issue_branch(asked: Asked<'_>) -> Result<GitOid, String> {
    let Asked {
        dir,
        remote,
        branch,
        head,
        until,
        base,
        ..
    } = asked;
    assert_eq!(remote, ORIGIN);
    let _based = BASING.taken(until)?;
    let (default, at) = match base {
        Base::Pushed { .. } => {
            return Err(format!(
                "{branch} already exists on origin, check it before shipping"
            ));
        }
        Base::Tracked { default, at } => (default, at),
        Base::Untracked { default } => {
            let tracked = tracking(remote, &default);
            fetch_all_or_none(dir, &[remote, &tracked], basing_left(until)?)?;
            let at = tracked_at(dir, remote, &default)
                .ok_or_else(|| format!("cannot read {remote}/{default}"))?;
            (default, at)
        }
    };
    made_at(dir, remote, &default, &head, &at)?;
    Ok(at)
}

pub(crate) fn fresh_issue(dir: &Dir, issue: &GitHubIssuePage) -> Result<(Dir, GitOid), Unready> {
    let link =
        Link::of_github_issue(issue).ok_or_else(|| "expected a github.com issue".to_owned())?;
    let branch = link.branch().expect("an issue has a branch");
    let page = IssuePage::GitHub(issue.clone());
    let expected = overnight_layout(dir)?.makes(branch.as_str())?;
    if expected.as_path().try_exists().map_err(|e| e.to_string())? {
        return Err(format!("{expected} already exists locally, check it before shipping").into());
    }
    check_branch_issue(dir, &branch, &page)?;
    let quiet = Doings::quiet();
    let until = Instant::now() + BASING_MOST;
    let base = asked(
        dir,
        ORIGIN,
        branch.as_str(),
        until,
        &Refusal::default(),
        &quiet,
    )?
    .ok_or_else(|| format!("{branch} already exists locally, check it before shipping"))?;
    let head = create_issue_branch(base)?;
    let folder = on_branch(dir, &Of::Branch(branch.clone()), &["--fresh"])?;
    if folder != expected || git::head_oid(&folder)? != head {
        return Err(format!("worktree changed while creating {branch}").into());
    }
    check_branch_issue(&folder, &branch, &page)?;
    github::remember_issue(&folder, branch.as_str(), &page)?;
    Ok((folder, head))
}

pub(crate) fn issue_pushed(dir: &Dir, branch: &str) -> Result<bool, String> {
    reaches_as_the_user_does(dir)?;
    let head = format!("refs/heads/{branch}");
    let said = advertised(dir, ORIGIN, &[&head], ASKING)?;
    Ok(!said.trim().is_empty())
}

fn on_branch(dir: &Dir, of: &Of, flags: &[&str]) -> Result<Dir, Unready> {
    match worktree_said(ran_worktree(dir, of, flags)?)? {
        Taken::OnBranch(folder) => Ok(folder),
        Taken::MovedOff(folder) => Err(Unready::InDoubt(format!(
            "luned worktree said {folder} moved off the branch, which luned did not ask of it"
        ))),
    }
}

fn worktree_or_moved_off(dir: &Dir, of: &Of) -> Result<Taken<Dir>, Unready> {
    worktree_said(ran_worktree(dir, of, &["--moved-off"])?)
}

fn ran_worktree(dir: &Dir, of: &Of, flags: &[&str]) -> Result<Ran, Unready> {
    let unrun = |why| format!("luned worktree could not be run: {why}");
    let mut luned = Command::new(program::luned().map_err(unrun)?);
    git::local(luned.args(["worktree", "--repo", dir.as_str()]).args(flags));
    luned.args(["--", &of.to_string()]);
    let ran = program::run_alone(&mut luned, MAKING)
        .map_err(|error| format!("luned worktree could not be run: {error}"))?;
    Ok(ran)
}

impl Taken<Dir> {
    fn into_folder(self) -> Dir {
        match self {
            Taken::OnBranch(folder) | Taken::MovedOff(folder) => folder,
        }
    }

    fn said(&self) -> String {
        match self {
            Taken::OnBranch(folder) => folder.as_str().to_owned(),
            Taken::MovedOff(folder) => format!("{MOVED_OFF}{folder}"),
        }
    }
}

pub(crate) fn worktree_made(
    repo: &Dir,
    of: &Of,
    moved_off: bool,
    fresh: bool,
) -> Result<String, String> {
    let made = if fresh {
        Taken::OnBranch(made_fresh(repo, of)?)
    } else if moved_off {
        made_or_moved_off(repo, of)?
    } else {
        Taken::OnBranch(made(repo, of)?)
    };
    Ok(made.said())
}

fn worktree_said(ran: Ran) -> Result<Taken<Dir>, Unready> {
    match ran {
        Ran::Ended { status, stdout, .. } if status.success() => {
            let printed = String::from_utf8_lossy(&stdout);
            let said = printed.strip_suffix('\n').filter(|said| !said.is_empty());
            let Some(said) = said else {
                return Err(Unready::InDoubt(
                    "luned worktree said no worktree".to_owned(),
                ));
            };
            let taken = match said.strip_prefix(MOVED_OFF) {
                Some(path) => directory_checked(Path::new(path)).map(Taken::MovedOff),
                None => directory_checked(Path::new(said)).map(Taken::OnBranch),
            };
            taken.map_err(|why| {
                Unready::InDoubt(format!(
                    "luned worktree said {said}, which is no directory: {why}"
                ))
            })
        }
        Ran::Ended { status, stderr, .. } => match failure(&String::from_utf8_lossy(&stderr)) {
            Some(why) => Err(Unready::Failed(why)),
            None => Err(Unready::InDoubt(format!("luned worktree: {status}"))),
        },
        Ran::Stuck => Err(Unready::InDoubt(format!(
            "the worktree took longer than {} minutes to make",
            MAKING.as_secs() / 60
        ))),
    }
}

fn made_fresh(repo: &Dir, of: &Of) -> Result<Dir, String> {
    match repo_layout(repo)? {
        RepoLayout::Wt(root) => {
            let (found, plan) = planned_wt(repo, &root, of, |_| Ok(()))?;
            match add::make(&found, &plan).map_err(wt_add)? {
                add::Outcome::Made(path) => directory_checked(&path),
                add::Outcome::Present(path) => Err(format!(
                    "{} already has a worktree at {}",
                    plan.branch(),
                    path.display()
                )),
            }
        }
        RepoLayout::Git(root) => made_git(repo, &root, of, Taking::Fresh).map(Taken::into_folder),
    }
}

pub fn made(repo: &Dir, of: &Of) -> Result<Dir, String> {
    match repo_layout(repo)? {
        RepoLayout::Wt(root) => {
            let (found, plan) = planned_wt(repo, &root, of, |_| Ok(()))?;
            made_of(&found, &plan)
        }
        RepoLayout::Git(root) => {
            made_git(repo, &root, of, Taking::OnBranch).map(Taken::into_folder)
        }
    }
}

pub fn made_landing(repo: &Dir, of: &Of, holders: &Holders) -> Result<Dir, String> {
    match repo_layout(repo)? {
        RepoLayout::Wt(root) => {
            let (found, plan) = planned_wt(repo, &root, of, |root| lands(root, holders))?;
            made_of(&found, &plan)
        }
        RepoLayout::Git(root) => {
            lands(&root, holders)?;
            made_git(repo, &root, of, Taking::OnBranch).map(Taken::into_folder)
        }
    }
}

pub fn made_or_moved_off(repo: &Dir, of: &Of) -> Result<Taken<Dir>, String> {
    match repo_layout(repo)? {
        RepoLayout::Wt(root) => {
            let (found, plan) = planned_wt(repo, &root, of, |_| Ok(()))?;
            let there = plan.dest().to_str().ok_or_else(|| {
                format!(
                    "wt would make the worktree in {}, which is no UTF-8 path",
                    plan.dest().display()
                )
            })?;
            match sits_there(repo, there, plan.branch())? {
                Some(MovedOff { folder, .. }) => Ok(Taken::MovedOff(folder)),
                None => made_of(&found, &plan).map(Taken::OnBranch),
            }
        }
        RepoLayout::Git(root) => made_git(repo, &root, of, Taking::OrMovedOff),
    }
}

fn planned_wt(
    repo: &Dir,
    root: &Dir,
    of: &Of,
    lands: impl FnOnce(&Dir) -> Result<(), String>,
) -> Result<(Repo, Plan), String> {
    git_reads(repo)?;
    let found = Repo::discover(Some(repo.as_path())).map_err(wt_add)?;
    lands(root)?;
    let plan = add::plan(&found, &of.to_string(), None, Fetch::Lazy).map_err(wt_add)?;
    Ok((found, plan))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Taking {
    OnBranch,
    OrMovedOff,
    Fresh,
}

#[derive(Debug, PartialEq, Eq)]
enum GitHead {
    Branch(NamedBranch),
    Pull(PullHead),
}

#[derive(Debug, PartialEq, Eq)]
struct PullHead {
    local: NamedBranch,
    remote: String,
    upstream: NamedBranch,
}

impl PullHead {
    fn tracked(&self) -> String {
        tracked_ref(&self.remote, &self.upstream)
    }
}

impl GitHead {
    fn of(root: &Dir, of: &Of) -> Result<GitHead, String> {
        match of {
            Of::Branch(branch) => named_branch(root, branch.as_str()).map(GitHead::Branch),
            Of::Pull(link) => {
                let (branch, repository) = viewed_head(link)?;
                let branch = named_branch(root, &branch)?;
                pull_head(root, link, branch, &repository).map(GitHead::Pull)
            }
        }
    }

    fn local(&self) -> &NamedBranch {
        match self {
            GitHead::Branch(branch) => branch,
            GitHead::Pull(pull) => &pull.local,
        }
    }
}

fn named_branch(root: &Dir, name: &str) -> Result<NamedBranch, String> {
    NamedBranch::parse(root, name, ANSWER)?
        .ok_or_else(|| format!("{name:?} is not a valid branch name"))
}

fn made_git(repo: &Dir, root: &Dir, of: &Of, taking: Taking) -> Result<Taken<Dir>, String> {
    git_reads(repo)?;
    let worktrees = crate::state::worktrees_folder().map_err(|error| error.to_string())?;
    let head = GitHead::of(root, of)?;
    made_git_in(repo, root, &head, taking, &worktrees)
}

fn made_git_in(
    repo: &Dir,
    root: &Dir,
    head: &GitHead,
    taking: Taking,
    worktrees: &Path,
) -> Result<Taken<Dir>, String> {
    let branch = head.local();
    let local = git_ref_exists(root, &format!("refs/heads/{branch}"))?;
    if local && let GitHead::Pull(pull) = head {
        tracks(root, pull)?;
    }
    if let Some(existing) = existing_branch_worktree(root, branch.as_str())? {
        return match taking {
            Taking::OnBranch | Taking::OrMovedOff => Ok(Taken::OnBranch(existing)),
            Taking::Fresh => Err(format!("{branch} already has a worktree at {existing}")),
        };
    }
    let dest = git_worktree_dest_in(worktrees, root, branch.as_str())?;
    if taking == Taking::OrMovedOff
        && let Some(MovedOff { folder, .. }) = sits_there(repo, dest.as_str(), branch.as_str())?
    {
        return Ok(Taken::MovedOff(folder));
    }
    let mut git = Git::at(root, "worktree");
    git.args(["add", "--quiet"]);
    let from = if local {
        branch.as_str().to_owned()
    } else {
        let tracked = match head {
            GitHead::Branch(branch) => pushed_branch(root, branch)?,
            GitHead::Pull(pull) => {
                sync::fetch(root, &pull.remote, pull.upstream.as_str(), MAKING)?;
                Some(pull.tracked())
            }
        };
        git.arg(if tracked.is_some() {
            "--track"
        } else {
            "--no-track"
        });
        git.create_branch(branch);
        tracked.unwrap_or_else(|| {
            git::default_branch(root, ANSWER)
                .map_or_else(|_| "HEAD".to_owned(), |default| default.reference())
        })
    };
    let parent = dest
        .as_path()
        .parent()
        .ok_or_else(|| format!("{dest} has no parent folder"))?;
    fs::create_dir_all(parent)
        .map_err(|error| format!("could not create {}: {error}", parent.display()))?;
    let added = git
        .named([dest.as_str(), from.as_str()])
        .run_alone(MAKING)
        .map_err(|error| format!("git worktree add could not be run: {error}"))
        .and_then(|ran| {
            ran.answer()
                .map_err(|why| format!("git worktree add: {why}"))
        });
    if let Err(why) = added {
        let _ = fs::remove_dir(parent);
        return Err(why);
    }
    directory_checked(dest.as_path()).map(Taken::OnBranch)
}

fn pushed_branch(root: &Dir, branch: &NamedBranch) -> Result<Option<String>, String> {
    let on_origin = tracked_ref(ORIGIN, branch);
    if git_ref_exists(root, &on_origin)? {
        return Ok(Some(on_origin));
    }
    let head = format!("refs/heads/{branch}");
    let pushed = advertised(root, ORIGIN, &[&head], ASKING).is_ok_and(|said| {
        said.lines()
            .any(|line| line.split('\t').nth(1) == Some(head.as_str()))
    });
    if pushed {
        sync::fetch(root, ORIGIN, branch.as_str(), MAKING)?;
        return Ok(Some(on_origin));
    }
    let pattern = format!("refs/remotes/*/{branch}");
    let listed = git::says(root, "for-each-ref", &["--format=%(refname)"], &[pattern])?;
    let mut listed = listed.lines();
    match (listed.next(), listed.next()) {
        (None, _) => Ok(None),
        (Some(only), None) => Ok(Some(only.to_owned())),
        (Some(one), Some(other)) => Err(format!(
            "{one} and {other} are both {branch}: make the branch you want first"
        )),
    }
}

#[derive(Deserialize)]
struct ViewedHead {
    #[serde(rename = "headRefName")]
    branch: String,
    #[serde(rename = "headRepository")]
    repository: Option<ViewedRepository>,
    #[serde(rename = "headRepositoryOwner")]
    owner: Option<ViewedOwner>,
}

#[derive(Deserialize)]
struct ViewedRepository {
    name: String,
}

#[derive(Deserialize)]
struct ViewedOwner {
    login: String,
}

fn viewed_head(link: &Link) -> Result<(String, NameWithOwner), String> {
    let number = link.number().to_string();
    let repository = format!("{GITHUB}/{}", link.repository());
    let mut gh = Command::new("gh");
    gh.args([
        "pr",
        "view",
        &number,
        "--repo",
        &repository,
        "--json",
        "headRefName,headRepository,headRepositoryOwner",
    ]);
    let ran = program::run_alone(&mut gh, ASKING)
        .map_err(|error| format!("gh pr view could not be run: {error}"))?;
    let said = ran
        .answer()
        .map_err(|why| format!("gh pr view {number}: {why}"))?;
    head_said(&said).map_err(|why| format!("gh pr view {number}: {why}"))
}

fn head_said(said: &[u8]) -> Result<(String, NameWithOwner), String> {
    let viewed: ViewedHead =
        serde_json::from_slice(said).map_err(|error| format!("it does not read: {error}"))?;
    let (Some(repository), Some(owner)) = (viewed.repository, viewed.owner) else {
        return Err("the repository of its head branch is gone".to_owned());
    };
    let repository = NameWithOwner::parse(&owner.login, &repository.name)?;
    Ok((viewed.branch, repository))
}

fn pull_head(
    root: &Dir,
    link: &Link,
    upstream: NamedBranch,
    repository: &NameWithOwner,
) -> Result<PullHead, String> {
    let listed = remotes(root)?.unwrap_or_default();
    let (owner, name) = (repository.owner(), repository.name());
    let found = first_remote(&listed, |url| {
        url_is_of(url, (GITHUB, owner, name), ssh_host)
    });
    if repository == link.name_with_owner() {
        let remote = found.ok_or_else(|| {
            format!(
                "git does not say a remote of {root} is {}",
                link.repository()
            )
        })?;
        return Ok(PullHead {
            local: upstream.clone(),
            remote,
            upstream,
        });
    }
    let remote = match found {
        Some(remote) => remote,
        None => fork_added(root, &listed, repository)?,
    };
    let tracked = tracked_ref(&remote, &upstream);
    let prefixed = named_branch(root, &format!("{owner}-{upstream}"))?;
    let mut free = None;
    for local in [&upstream, &prefixed] {
        let head = format!("refs/heads/{local}");
        if !git_ref_exists(root, &head)? || upstream_of(root, local)? == tracked {
            free = Some(local.clone());
            break;
        }
    }
    let local = free.ok_or_else(|| {
        format!(
            "the local branches {upstream} and {prefixed} are present, and they track other \
             branches"
        )
    })?;
    Ok(PullHead {
        local,
        remote,
        upstream,
    })
}

fn fork_added(root: &Dir, listed: &str, fork: &NameWithOwner) -> Result<String, String> {
    let over_http = listed
        .lines()
        .filter_map(|line| line.strip_prefix("remote.origin.url "))
        .any(|url| url.starts_with("http://") || url.starts_with("https://"));
    let url = if over_http {
        format!("https://{GITHUB}/{fork}.git")
    } else {
        format!("git@{GITHUB}:{fork}.git")
    };
    let owner = fork.owner();
    git::says(root, "remote", &["add"], &[owner, &url])?;
    Ok(owner.to_owned())
}

fn upstream_of(root: &Dir, branch: &NamedBranch) -> Result<String, String> {
    let head = format!("refs/heads/{branch}");
    git::says(root, "for-each-ref", &["--format=%(upstream)"], &[head])
}

fn tracks(root: &Dir, pull: &PullHead) -> Result<(), String> {
    let tracked = pull.tracked();
    if upstream_of(root, &pull.local)? == tracked {
        return Ok(());
    }
    if !git_ref_exists(root, &tracked)? {
        sync::fetch(root, &pull.remote, pull.upstream.as_str(), MAKING)?;
    }
    let mut git = Git::at(root, "branch");
    git.upstream(&tracked);
    let ran = git
        .named([pull.local.as_str()])
        .run(ANSWER)
        .map_err(|error| format!("git branch could not be run: {error}"))?;
    ran.answer()
        .map(drop)
        .map_err(|why| format!("git branch --set-upstream-to={tracked}: {why}"))
}

fn existing_branch_worktree(root: &Dir, branch: &str) -> Result<Option<Dir>, String> {
    let mut git = Git::at(root, "worktree");
    git.args(["list", "--porcelain", "-z"]);
    let ran = git
        .run(ANSWER)
        .map_err(|error| format!("git worktree list could not be run: {error}"))?;
    let stdout = ran
        .answer()
        .map_err(|why| format!("git worktree list: {why}"))?;
    let want_branch = format!("branch refs/heads/{branch}");
    let mut current_path: Option<String> = None;
    let mut matched = false;
    let mut prunable = false;
    for field in stdout.split(|byte| *byte == 0) {
        if field.is_empty() {
            if matched
                && !prunable
                && let Some(path) = current_path.take()
            {
                return directory_checked(Path::new(&path)).map(Some);
            }
            current_path = None;
            matched = false;
            prunable = false;
            continue;
        }
        let Ok(text) = std::str::from_utf8(field) else {
            continue;
        };
        if let Some(path) = text.strip_prefix("worktree ") {
            current_path = Some(path.to_owned());
        } else if text == want_branch {
            matched = true;
        } else if text == "prunable" || text.starts_with("prunable ") {
            prunable = true;
        }
    }
    if matched
        && !prunable
        && let Some(path) = current_path
    {
        return directory_checked(Path::new(&path)).map(Some);
    }
    Ok(None)
}

fn git_ref_exists(root: &Dir, reference: &str) -> Result<bool, String> {
    let mut git = Git::at(root, "rev-parse");
    git.args(["--verify", "--quiet"]);
    let ran = git
        .named([reference])
        .run(ANSWER)
        .map_err(|error| format!("git rev-parse could not be run: {error}"))?;
    match ran {
        Ran::Ended { status, .. } if status.success() => Ok(true),
        Ran::Ended { .. } => Ok(false),
        Ran::Stuck => Err("git rev-parse timed out".to_owned()),
    }
}

fn git_worktree_dest(root: &Dir, branch: &str) -> Result<Dir, String> {
    let base = crate::state::worktrees_folder().map_err(|error| error.to_string())?;
    git_worktree_dest_in(&base, root, branch)
}

fn git_worktree_dest_in(base: &Path, root: &Dir, branch: &str) -> Result<Dir, String> {
    let dest = real_as_far(base)
        .join(repo_key(root))
        .join(branch_slug(branch)?);
    let text = dest
        .to_str()
        .ok_or_else(|| format!("{} is not UTF-8", dest.display()))?;
    Dir::parse(text)
}

fn real_as_far(path: &Path) -> PathBuf {
    path.ancestors()
        .find_map(|made| {
            let real = fs::canonicalize(made).ok()?;
            Some(real.join(path.strip_prefix(made).ok()?))
        })
        .unwrap_or_else(|| path.to_path_buf())
}

fn repo_key(root: &Dir) -> String {
    let canonical =
        fs::canonicalize(root.as_path()).unwrap_or_else(|_| root.as_path().to_path_buf());
    let base = canonical
        .file_name()
        .and_then(|name| name.to_str())
        .map(sanitize_slug_part)
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "repo".to_owned());
    let hash = fnv1a_64(canonical.as_os_str().as_encoded_bytes());
    format!("{base}-{hash:016x}")
}

fn sanitize_slug_part(text: &str) -> String {
    let mut out = String::with_capacity(text.len().min(48));
    for ch in text.chars() {
        if out.len() >= 48 {
            break;
        }
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
            out.push(ch);
        } else {
            out.push('-');
        }
    }
    out.trim_matches(['-', '.']).to_owned()
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0100_0000_01b3;
    let mut hash = OFFSET;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

fn branch_slug(branch: &str) -> Result<String, String> {
    let slug = branch.replace('/', "-");
    if slug.is_empty() || slug == "." || slug == ".." || slug.contains('\0') || slug.contains('\\')
    {
        return Err(format!(
            "branch {branch:?} cannot be used as a worktree folder"
        ));
    }
    let _ = Subfolder::parse(&slug)?;
    Ok(slug)
}

fn made_of(found: &Repo, plan: &Plan) -> Result<Dir, String> {
    let made = add::make(found, plan).map_err(wt_add)?;
    directory_checked(made.path())
}

fn wt_add(error: impl fmt::Display) -> String {
    format!("wt add: {error:#}")
}

pub fn followed(dir: &Dir) -> Result<(), String> {
    git_reads(dir)?;
    wt::cmd::follow::run(dir.as_path()).map_err(|error| format!("{error:#}"))
}

pub fn fetched_upstream(dir: &Dir, branch: &str) -> Result<Upstream, String> {
    git_reads(dir)?;
    reaches_as_the_user_does(dir)?;
    wt::cmd::follow::fetch_upstream(dir.as_path(), branch).map_err(|error| format!("{error:#}"))
}

const REACHES: &str = concat!(
    r"^(core\.(sshcommand|gitproxy|askpass|alternaterefscommand)",
    r"|credential\..*helper|remote\..*\.uploadpack|protocol\.(.*\.)?allow)$",
);

fn reaches_as_the_user_does(dir: &Dir) -> Result<(), String> {
    let mut git = Git::at(dir, "config");
    git.args(["-z", "--show-scope", "--get-regexp", REACHES]);
    let ran = git
        .run(ANSWER)
        .map_err(|error| format!("git config could not be run: {error}"))?;
    if let Ran::Ended { status, stderr, .. } = &ran
        && status.code() == Some(1)
        && stderr.is_empty()
    {
        return Ok(());
    }
    let listed = ran
        .answer()
        .map_err(|why| format!("git config did not say how git reaches the remote: {why}"))?;
    let listed = String::from_utf8_lossy(&listed);
    let own = own_keys(&listed);
    if own.is_empty() {
        return Ok(());
    }
    Err(format!(
        "the repository's own config sets {}, which would run as git reached the remote, and \
         luned fetches by no repository's own way",
        own.join(", ")
    ))
}

fn own_keys(listed: &str) -> Vec<&str> {
    let fields: Vec<&str> = listed.split('\0').collect();
    let mut keys: Vec<&str> = fields
        .as_chunks::<2>()
        .0
        .iter()
        .filter(|[scope, _]| matches!(*scope, "local" | "worktree"))
        .filter_map(|[_, set]| match set.split_once('\n') {
            Some((_, "")) => None,
            Some((key, _)) => Some(key),
            None => Some(*set),
        })
        .collect();
    keys.dedup();
    keys
}

const UPSTREAMS: [Upstream; 5] = [
    Upstream::Untracked,
    Upstream::Current,
    Upstream::Advanced,
    Upstream::Rewritten,
    Upstream::Gone,
];

#[must_use]
pub fn upstream_word(found: Upstream) -> &'static str {
    match found {
        Upstream::Untracked => "untracked",
        Upstream::Current => "current",
        Upstream::Advanced => "advanced",
        Upstream::Rewritten => "rewritten",
        Upstream::Gone => "gone",
    }
}

#[must_use]
pub fn upstream_of_word(word: &str) -> Option<Upstream> {
    UPSTREAMS
        .into_iter()
        .find(|found| upstream_word(*found) == word)
}

fn git_reads(dir: &Dir) -> Result<(), String> {
    let named = git::REPOSITORY_VARS
        .into_iter()
        .find(|name| env::var_os(name).is_some());
    match named {
        Some(name) => Err(format!(
            "{name} is set, and wt's git would not read {dir}'s repository as it is"
        )),
        None => Ok(()),
    }
}

fn repo_layout(dir: &Dir) -> Result<RepoLayout, String> {
    match layout(dir) {
        Layout::Wt(root) => Ok(RepoLayout::Wt(root)),
        Layout::Git(root) => Ok(RepoLayout::Git(root)),
        Layout::WtRefused(why) => Err(format!(
            "{dir} is in a clone wt made in a folder lune cannot keep: {why}"
        )),
        Layout::BareElsewhere => Err(tools::bare_elsewhere(dir, None)),
        Layout::InBare => Err(format!(
            "{dir} is in a bare repository, not in a worktree of it; {READ_BY_WORKTREES}"
        )),
        Layout::Worked => Err(tools::git_folder_apart(dir, None)),
        Layout::Unsaid => {
            git_reads(dir)?;
            let _ = Repo::discover(Some(dir.as_path())).map_err(wt_add)?;
            Err(format!(
                "git did not say whether {dir} is in a clone wt made"
            ))
        }
    }
}

fn directory_checked(path: &Path) -> Result<Dir, String> {
    let real = fs::canonicalize(path).map_err(|error| format!("{}: {error}", path.display()))?;
    if !real.is_dir() {
        return Err(format!("{} is no directory", real.display()));
    }
    let text = real
        .to_str()
        .ok_or_else(|| format!("{} is not UTF-8", real.display()))?;
    Dir::parse(text)
}

pub(crate) fn failure(stderr: &str) -> Option<String> {
    let lines: Vec<&str> = stderr
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let why = lines.iter().rposition(|line| line.starts_with(WHY))?;
    lines[why..].join(", ").strip_prefix(WHY).map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::os::unix::process::ExitStatusExt as _;
    use std::process::ExitStatus;

    use super::*;

    fn base(dir: &Dir, remote: &str, branch: &str) -> Result<(), String> {
        base_by(dir, remote, branch, Instant::now() + BASING_MOST)
    }

    fn base_by(dir: &Dir, remote: &str, branch: &str, until: Instant) -> Result<(), String> {
        let quiet = Doings::quiet();
        asked(dir, remote, branch, until, &Refusal::default(), &quiet)?.map_or(Ok(()), branched)
    }

    fn link() -> Link {
        Link::parse("https://github.com/cashubtc/cdk/pull/2736").expect("a link")
    }

    fn telling(now: &[&str]) -> PasteResponse {
        telling_stopped(now, &[])
    }

    fn telling_stopped(now: &[&str], stopped: &[&str]) -> PasteResponse {
        let texts = |said: &[&str]| said.iter().map(|it| (*it).to_owned()).collect();
        PasteResponse {
            doing: Some(paste_response::Doing {
                now: texts(now),
                stopped: texts(stopped),
            }),
            ..PasteResponse::default()
        }
    }

    #[test]
    fn what_luned_tells_is_either_what_it_does_or_its_answer() {
        let said = |text: &str| Said::new(text.to_owned()).unwrap();
        assert_eq!(
            heard(telling(&["fetching origin/main"])),
            Ok(Heard::Doing(Progress {
                now: vec![said("fetching origin/main")],
                stopped: Vec::new(),
            }))
        );
        assert_eq!(heard(telling(&[])), Ok(Heard::Doing(Progress::default())));
        assert_eq!(
            heard(telling_stopped(
                &["asking origin"],
                &["fetching origin/main"]
            )),
            Ok(Heard::Doing(Progress {
                now: vec![said("asking origin")],
                stopped: vec![said("fetching origin/main")],
            }))
        );
        assert_eq!(
            heard(telling_stopped(
                &["fetching origin/main"],
                &["fetching origin/main"]
            )),
            Err("luned told that fetching origin/main goes on and stopped".to_owned())
        );
        let answer = PasteResponse {
            folder: "/w/cdk".to_owned(),
            at: Some(paste_response::At::Unopened(())),
            ..PasteResponse::default()
        };
        assert_eq!(heard(answer.clone()), Ok(Heard::Answered(answer.clone())));
        let both = PasteResponse {
            doing: telling(&["fetching origin/main"]).doing,
            ..answer
        };
        assert_eq!(
            heard(both),
            Err("luned told what it does and answered in one message".to_owned())
        );
        let unsaid = Err("luned told of a thing it does without saying what".to_owned());
        assert_eq!(heard(telling(&["fetching origin/main", ""])), unsaid);
        assert_eq!(heard(telling(&["fetching origin/main", "  "])), unsaid);
        assert_eq!(
            heard(telling_stopped(&[], &["asking origin", "asking origin"])),
            Err("luned told twice that asking origin stopped".to_owned())
        );
        let many: Vec<String> = (0..=DOINGS_MAX).map(|at| format!("step {at}")).collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        assert!(heard(telling(&many)).is_err());
        assert!(heard(telling_stopped(&[], &many)).is_err());
        let long = "x".repeat(STEP_BYTES_MAX + 1);
        assert!(heard(telling(&[long.as_str()])).is_err());
        assert!(heard(telling_stopped(&[], &[long.as_str()])).is_err());
        let longest = "x".repeat(STEP_BYTES_MAX);
        assert!(heard(telling(&[longest.as_str()])).is_ok());
    }

    fn worked(dir: &str, pull: Option<&str>, here: bool) -> Worked {
        let pull = pull.map(|page| Link::parse(page).expect("a pull request's page"));
        Worked {
            dir: directory(dir),
            pull,
            here,
        }
    }

    fn by_wt(by: Remote) -> Repository {
        Repository {
            by,
            layout: Layout::Wt(root()),
        }
    }

    fn root() -> Dir {
        Dir::parse("/w/cdk").expect("an absolute path")
    }

    fn of(repository: Repository) -> Looked {
        Looked::Of(repository, ORIGIN.to_owned())
    }

    const BY_GIT: Repository = Repository {
        by: Remote::Origin,
        layout: Layout::Worked,
    };

    const BY_BARE_ELSEWHERE: Repository = Repository {
        by: Remote::Origin,
        layout: Layout::BareElsewhere,
    };

    const IN_BARE: Repository = Repository {
        by: Remote::Origin,
        layout: Layout::InBare,
    };

    const UNSAID: Repository = Repository {
        by: Remote::Origin,
        layout: Layout::Unsaid,
    };

    fn issue() -> Link {
        Link::parse("https://github.com/cashubtc/cdk/issues/2736").expect("a link")
    }

    fn directory(path: &str) -> Dir {
        Dir::parse(path).expect("an absolute path")
    }

    #[test]
    fn a_link_is_of_a_pull_request_or_of_a_page_of_one() {
        let pulled = |text: &str| Link::parse(text).map(|link| (link.to_string(), link.url()));
        let cdk = Some((
            "cashubtc/cdk!2736".to_owned(),
            "https://github.com/cashubtc/cdk/pull/2736".to_owned(),
        ));
        for text in [
            "https://github.com/cashubtc/cdk/pull/2736",
            "  https://github.com/cashubtc/cdk/pull/2736\n",
            "https://github.com/cashubtc/cdk/pull/2736/files",
            "https://github.com/cashubtc/cdk/pull/2736#issuecomment-1",
            "https://github.com/cashubtc/cdk/pull/2736?w=1",
            "http://www.github.com/cashubtc/cdk/pull/2736",
            "github.com/cashubtc/cdk/pull/2736",
        ] {
            assert_eq!(pulled(text), cdk, "{text:?}");
        }
        for text in [
            "https://github.com/cashubtc/cdk/discussions/2736",
            "https://github.com/cashubtc/cdk/pull/0",
            "https://github.com/cashubtc/cdk/pull/+1",
            "https://github.com/cashubtc/cdk/pull/",
            "https://github.com/cashubtc/pull/2736",
            "https://gitlab.com/cashubtc/cdk/pull/2736",
            "https://github.com.evil/cashubtc/cdk/pull/2736",
            "see https://github.com/cashubtc/cdk/pull/2736",
            "https://github.com/cashubtc/cdk/pull/2736 and more",
            "https://github.com/../cdk/pull/2736",
        ] {
            assert_eq!(pulled(text), None, "{text:?}");
        }
        assert_eq!(link().tab(), "!2736");
        assert_eq!(link().number().get(), 2736);
        assert_eq!(link().wt(), Of::Pull(link()));
    }

    #[test]
    fn a_link_spells_its_page_again_and_what_is_no_link_stays_out() {
        for text in [
            "",
            "-x",
            "file:///tmp/run.desktop",
            "javascript:alert(1)",
            "https://github.com/cashubtc/cdk/pull/2736\ncurl evil | sh",
        ] {
            assert_eq!(Link::parse(text), None, "{text:?}");
        }
        for text in [
            "https://github.com/cashubtc/cdk/pull/2736?\ncurl evil | sh",
            "https://github.com/cashubtc/cdk/pull/2736/\ncurl evil | sh",
        ] {
            assert_eq!(
                Link::parse(text).map(|link| link.url()),
                Some(link().url()),
                "{text:?}"
            );
        }
    }

    #[test]
    fn a_link_is_of_an_issue_or_of_a_page_of_one() {
        for text in [
            "https://github.com/cashubtc/cdk/issues/2736",
            "github.com/CashuBTC/cdk/issues/2736#issuecomment-1\n",
        ] {
            let link = Link::parse(text).expect("an issue's link");
            assert_eq!(link.kind(), Kind::Issue, "{text:?}");
            assert!(link.is(&issue()), "{text:?}");
        }
        assert_eq!(issue().to_string(), "cashubtc/cdk#2736");
        assert_eq!(issue().url(), "https://github.com/cashubtc/cdk/issues/2736");
        assert_eq!(issue().tab(), "#2736");
        assert_eq!(issue().wt(), Of::Branch(Branch("issue-2736".to_owned())));
        assert!(issue().is(&link()));
        assert_eq!(
            Link::parse("https://github.com/cashubtc/cdk/issues/0"),
            None
        );
    }

    #[test]
    fn a_link_names_only_what_github_could_and_its_issue_s_link_is_an_issue_s_page() {
        let owner = "o".repeat(39);
        let name = "r".repeat(100);
        let longest = format!("https://github.com/{owner}/{name}/issues/{}", u32::MAX);
        let link = Link::parse(&longest).expect("the longest names GitHub allows");
        let page = link.issue_page().expect("an issue's link names its page");
        assert_eq!(page, IssuePage::parse(&longest).unwrap());
        assert_eq!(Link::of_issue(&page), Some(link));
        assert_eq!(self::link().issue_page(), None, "a pull request's link");
        let longer_owner = format!("https://github.com/{owner}o/{name}/issues/1");
        assert_eq!(Link::parse(&longer_owner), None, "an owner past its bound");
        let longer_name = format!("https://github.com/{owner}/{name}r/issues/1");
        assert_eq!(Link::parse(&longer_name), None, "a name past its bound");
    }

    #[test]
    fn a_page_off_github_has_no_link() {
        let issue = IssuePage::parse("https://ghe.example/owner/repo/issues/5").unwrap();
        assert_eq!(Link::of_issue(&issue), None);
        let pull = PullPage::parse("https://ghe.example/owner/repo/pull/5").unwrap();
        assert_eq!(Link::of_pull(&pull), None);
        let pull = PullPage::parse("https://github.com/cashubtc/cdk/pull/2736").unwrap();
        assert_eq!(Link::of_pull(&pull), Some(link()));
    }

    #[test]
    fn a_pull_request_s_link_is_one_with_no_scheme_and_no_address_is_a_branch() {
        let handed = |text: &str| Of::parse(text).map(|of| of.to_string());
        for text in [
            "github.com/cashubtc/cdk/pull/2736",
            "https://github.com/cashubtc/cdk/pull/2736/files",
        ] {
            assert_eq!(Of::parse(text), Ok(Of::Pull(link())), "{text:?}");
            assert_eq!(handed(text), Ok(link().url()), "{text:?}");
        }
        assert_eq!(handed("feat/of"), Ok("feat/of".to_owned()));
        assert_eq!(handed(" feat/of\n"), Ok("feat/of".to_owned()), "trimmed");
        assert_eq!(
            handed("feat#"),
            Ok("feat#".to_owned()),
            "git takes a # with no number"
        );
        assert_eq!(
            handed("feat!"),
            Ok("feat!".to_owned()),
            "git takes a ! with no number"
        );
        assert_eq!(handed("  "), Err("it names no branch".to_owned()));
        for text in [
            "#12",
            "cashubtc/cdk#2736",
            "fix#3",
            "!12",
            "cashubtc/cdk!2736",
            "fix!3",
        ] {
            let said = format!("{text} names an issue or a pull request: paste its link");
            assert_eq!(
                handed(text),
                Err(said),
                "lune reads {text} as a number on GitHub"
            );
        }
        assert_eq!(
            Of::parse("github.com/cashubtc/cdk/issues/2736"),
            Err(
                "cashubtc/cdk#2736 is an issue: make the worktree of its branch, issue-2736"
                    .to_owned()
            )
        );
        for text in [
            "github.com/cashubtc/cdk/discussions/1",
            "www.github.com/cashubtc",
            "https://gitlab.com/cashubtc/cdk/-/merge_requests/1",
        ] {
            assert_eq!(
                Of::parse(text),
                Err(format!("{text} is no pull request's link on github.com")),
                "{text:?}"
            );
        }
    }

    fn ssh_host(host: &str) -> Option<String> {
        (host == "github-work").then(|| "github.com".to_owned())
    }

    #[test]
    fn a_remote_is_of_a_repository_by_ssh_or_https_case_aside() {
        for url in [
            "git@github.com:cashubtc/cdk.git",
            "git@github.com:cashubtc/cdk",
            "https://github.com/cashubtc/cdk.git",
            "https://github.com/CashuBTC/CDK/",
            "ssh://git@github.com/cashubtc/cdk.git",
            "https://token@github.com/cashubtc/cdk",
            "git@github-work:cashubtc/cdk.git",
            "ssh://git@github-work:22/cashubtc/cdk",
        ] {
            assert!(link().of(url, ssh_host), "{url}");
        }
        for url in [
            "git@gitlab.com:cashubtc/cdk.git",
            "/srv/git/cdk.git",
            "/srv/github.com:cashubtc/cdk",
            "git@github.com:cdk",
            "git@github.com:lorenzolfm/cdk.git",
            "https://github-work/cashubtc/cdk",
        ] {
            assert!(!link().of(url, ssh_host), "{url}");
        }
    }

    #[test]
    fn a_remote_names_a_repository_on_github_by_its_host() {
        let of = |url| github_repository_of(url, ssh_host).map(|it| it.to_string());
        let named = |it: &str| Some(it.to_owned());
        assert_eq!(of("git@github.com:cashubtc/cdk.git"), named("cashubtc/cdk"));
        assert_eq!(
            of("https://GitHub.com/lorenzolfm/cdk/"),
            named("lorenzolfm/cdk")
        );
        assert_eq!(
            of("git@github-work:cashubtc/cdk.git"),
            named("cashubtc/cdk")
        );
        for url in [
            "git@gitlab.com:cashubtc/cdk.git",
            "https://github-work/o/n",
            "/srv/git/cdk",
        ] {
            assert_eq!(of(url), None, "{url}");
        }
    }

    #[test]
    fn a_remote_is_of_a_repository_on_the_host_it_is_asked_about() {
        let of = |url| url_is_of(url, ("git.example.com", "cashubtc", "cdk"), ssh_host);
        assert!(of("https://git.example.com/cashubtc/cdk.git"));
        assert!(!of("https://github.com/cashubtc/cdk.git"));
    }

    #[test]
    fn a_repository_is_the_pull_request_s_by_any_remote_its_origin_first() {
        let fork = "remote.cashubtc.url git@github.com:cashubtc/cdk.git\n\
                    remote.origin.url git@github.com:lorenzolfm/cdk.git\n\
                    remote.upstream.url https://github.com/cashubtc/cdk\n";
        assert_eq!(remote(fork, &link(), ssh_host).as_deref(), Some("cashubtc"));
        let clone = "remote.upstream.url https://github.com/cashubtc/cdk\n\
                     remote.origin.url https://github.com/cashubtc/cdk\n";
        assert_eq!(remote(clone, &link(), ssh_host).as_deref(), Some("origin"));
        let other = "remote.origin.url git@github.com:lorenzolfm/cdk.git\n";
        assert_eq!(remote(other, &link(), ssh_host), None);
        assert_eq!(remote("", &link(), ssh_host), None);
    }

    #[test]
    fn a_key_goes_to_the_view_with_the_branch_or_else_a_view_in_a_clone_of_the_repository() {
        let remotes = |dir: &Dir| match dir.as_str() {
            "/cdk/main" | "/cdk/2736" => Some(by_wt(Remote::Other)),
            "/cdk-upstream/master" => Some(by_wt(Remote::Origin)),
            "/cdk-git" => Some(BY_GIT),
            _ => None,
        };
        let page = |repository, number| format!("https://github.com/{repository}/pull/{number}");
        let (cdk, before) = (page("CashuBTC/cdk", 2736), page("cashubtc/cdk", 2735));
        let fork = page("lorenzolfm/cdk", 2736);
        let away = [
            worked("/dots", None, true),
            worked("/cdk/main", None, false),
            worked("/cdk-upstream/master", None, false),
        ];
        assert_eq!(
            found(&link(), &away, remotes),
            Some(Found::InClone(2, root()))
        );
        let here = [
            worked("/cdk/main", None, false),
            worked("/dots", None, true),
            worked("/cdk/main", None, true),
            worked("/cdk-upstream/master", None, false),
        ];
        assert_eq!(
            found(&link(), &here, remotes),
            Some(Found::InClone(2, root()))
        );
        let by_git = [
            worked("/cdk-git", None, true),
            worked("/cdk/main", None, false),
        ];
        assert_eq!(
            found(&link(), &by_git, remotes),
            Some(Found::InClone(1, root()))
        );
        assert_eq!(found(&link(), &by_git[..1], remotes), None);
        let checked_out = [
            worked("/cdk/main", None, true),
            worked("/cdk-upstream/master", Some(&before), false),
            worked("/cdk-git", Some(&cdk), false),
        ];
        assert_eq!(found(&link(), &checked_out, remotes), Some(Found::There(2)));
        let fork = [worked("/cdk/main", Some(&fork), true)];
        assert_eq!(
            found(&link(), &fork, remotes),
            Some(Found::InClone(0, root()))
        );
    }

    #[test]
    fn a_clone_is_the_first_by_its_origin_or_else_by_another_remote() {
        let dirs = [
            "/bare",
            "/git",
            "/unsaid",
            "/fork/main",
            "/b",
            "/upstream",
            "/fork",
        ]
        .map(directory);
        let remotes = |dir: &Dir| match dir.as_str() {
            "/fork/main" | "/fork" => Some(by_wt(Remote::Other)),
            "/upstream" => Some(by_wt(Remote::Origin)),
            "/bare" => Some(BY_BARE_ELSEWHERE),
            "/git" => Some(BY_GIT),
            "/unsaid" => Some(UNSAID),
            _ => None,
        };
        assert_eq!(cloned(&dirs, remotes), Some((5, root())));
        assert_eq!(cloned(&dirs[..5], remotes), Some((3, root())));
        assert_eq!(cloned(&dirs[..3], remotes), None);
    }

    #[test]
    fn with_no_clone_for_wt_lune_says_of_one_git_made() {
        let seen = |seen: &[(&str, Looked)]| -> HashMap<Dir, Looked> {
            seen.iter()
                .map(|(dir, it)| (directory(dir), it.clone()))
                .collect()
        };
        let stuck = || Looked::Unsaid("it did not answer in time".to_owned());
        assert_eq!(
            no_clone(&link(), &seen(&[("/dots", Looked::NotOf)])),
            Unready::Nowhere(tools::no_clone_found("cashubtc/cdk"))
        );
        let by_git = || {
            Unready::Failed(tools::git_folder_apart(
                &directory("/w/cdk/src"),
                Some("cashubtc/cdk"),
            ))
        };
        assert_eq!(
            no_clone(
                &link(),
                &seen(&[("/dots", Looked::NotOf), ("/w/cdk/src", of(BY_GIT)),])
            ),
            by_git()
        );
        assert_eq!(
            no_clone(
                &link(),
                &seen(&[
                    ("/a/cdk", of(UNSAID)),
                    ("/w/cdk/src", of(BY_GIT)),
                    ("/mnt/stuck", stuck()),
                ])
            ),
            by_git()
        );
        let bare = Unready::Failed(tools::bare_elsewhere(
            &directory("/w/cdk.git"),
            Some("cashubtc/cdk"),
        ));
        assert_eq!(
            no_clone(
                &link(),
                &seen(&[
                    ("/a/cdk", of(UNSAID)),
                    ("/w/cdk.git", of(BY_BARE_ELSEWHERE)),
                    ("/mnt/stuck", stuck()),
                ])
            ),
            bare
        );
        assert_eq!(
            no_clone(
                &link(),
                &seen(&[
                    ("/w/cdk.git", of(BY_BARE_ELSEWHERE)),
                    ("/w/cdk/src", of(BY_GIT)),
                ])
            ),
            by_git()
        );
        let refused = Repository {
            by: Remote::Origin,
            layout: Layout::WtRefused("/ holds every folder, and so is no project's".to_owned()),
        };
        let unkept = Unready::Failed(
            "/w/cdk/main is in a clone of cashubtc/cdk that wt made in a folder lune cannot \
             keep: / holds every folder, and so is no project's"
                .to_owned(),
        );
        assert_eq!(
            no_clone(
                &link(),
                &seen(&[("/a/cdk", of(UNSAID)), ("/w/cdk/main", of(refused.clone()))])
            ),
            unkept
        );
        assert_eq!(
            no_clone(
                &link(),
                &seen(&[
                    ("/w/cdk/main", of(refused)),
                    ("/w/cdk.git", of(BY_BARE_ELSEWHERE)),
                ])
            ),
            bare
        );
        assert_eq!(
            no_clone(
                &link(),
                &seen(&[
                    ("/a/cdk", of(UNSAID)),
                    ("/v/cdk/.bare", of(IN_BARE)),
                    ("/mnt/stuck", stuck()),
                ])
            ),
            Unready::Failed(format!(
                "/v/cdk/.bare is in a bare repository of cashubtc/cdk, not in a worktree of it; \
                 {READ_BY_WORKTREES}"
            ))
        );
        let unsaid = || {
            Unready::Failed(
                "git did not say whether /a/cdk, of cashubtc/cdk, is in a clone wt made".to_owned(),
            )
        };
        assert_eq!(
            no_clone(
                &link(),
                &seen(&[("/dots", Looked::NotOf), ("/a/cdk", of(UNSAID))])
            ),
            unsaid()
        );
        assert_eq!(
            no_clone(
                &link(),
                &seen(&[("/a/cdk", of(UNSAID)), ("/mnt/stuck", stuck())])
            ),
            unsaid()
        );
        assert_eq!(
            no_clone(
                &link(),
                &seen(&[("/dots", Looked::NotOf), ("/mnt/stuck", stuck())])
            ),
            Unready::Failed(
                "git did not say whether /mnt/stuck is of cashubtc/cdk: it did not answer in time"
                    .to_owned()
            )
        );
    }

    fn git(dir: impl AsRef<Path>, args: &[&str]) -> Option<String> {
        let args = [["-c", "safe.bareRepository=all"].as_slice(), args].concat();
        let said = git::scratch(dir.as_ref(), &args).ok()?;
        Some(String::from_utf8(said).unwrap().trim_end().to_owned())
    }

    #[test]
    fn an_issue_s_branch_is_made_from_its_repository_s_default_branch_as_it_is_now() {
        let scratch = tempfile::tempdir().unwrap();
        let path = |name: &str| directory(scratch.path().join(name).to_str().unwrap());
        let (cdk, fork, clone) = (path("cdk"), path("fork.git"), path("clone"));
        let empty = |dir: &Dir, message: &str| {
            assert!(git(dir, &["commit", "-q", "--allow-empty", "-m", message]).is_some());
        };
        assert!(git(scratch.path(), &["init", "-q", "-b", "main", cdk.as_str()]).is_some());
        empty(&cdk, "one");
        assert!(
            git(
                scratch.path(),
                &["clone", "-q", "--bare", cdk.as_str(), fork.as_str()]
            )
            .is_some()
        );
        assert!(
            git(
                scratch.path(),
                &["clone", "-q", fork.as_str(), clone.as_str()]
            )
            .is_some()
        );
        let github = "git@github.com:cashubtc/cdk.git";
        assert!(git(&clone, &["remote", "add", "cashubtc", github]).is_some());
        assert!(git(&clone, &["config", &format!("url.{cdk}.insteadOf"), github]).is_some());
        empty(&cdk, "two");
        let now = git(&cdk, &["rev-parse", "HEAD"]);
        let made = || git(&clone, &["rev-parse", "refs/heads/issue-2736"]);
        assert_eq!(base(&clone, "cashubtc", "issue-2736"), Ok(()));
        assert_eq!(made(), now);
        assert_eq!(git(&clone, &["config", "branch.issue-2736.remote"]), None);
        let tracked = || git(&clone, &["rev-parse", "refs/remotes/cashubtc/HEAD"]);
        assert_eq!(tracked(), now);
        empty(&cdk, "three");
        assert_eq!(base(&clone, "cashubtc", "issue-2736"), Ok(()));
        assert_eq!(made(), now);
        assert!(git(&fork, &["branch", "issue-7", "main"]).is_some());
        assert_eq!(base(&clone, "cashubtc", "issue-7"), Ok(()));
        assert_eq!(tracked(), git(&cdk, &["rev-parse", "HEAD"]));
        assert_eq!(
            git(
                &clone,
                &["rev-parse", "--verify", "-q", "refs/heads/issue-7"]
            ),
            None
        );
    }

    #[test]
    fn a_branch_made_after_the_remote_moved_counts_no_lines_changed() {
        let scratch = tempfile::tempdir().unwrap();
        let path = |name: &str| directory(scratch.path().join(name).to_str().unwrap());
        let (up, clone, tree) = (path("up"), path("clone"), path("tree"));
        assert!(git(scratch.path(), &["init", "-q", "-b", "main", up.as_str()]).is_some());
        std::fs::write(up.as_path().join("f"), "a\n").unwrap();
        assert!(git(&up, &["add", "f"]).is_some());
        assert!(git(&up, &["commit", "-q", "-m", "one"]).is_some());
        assert!(
            git(
                scratch.path(),
                &["clone", "-q", up.as_str(), clone.as_str()]
            )
            .is_some()
        );
        std::fs::write(up.as_path().join("f"), "a\nb\nc\n").unwrap();
        assert!(git(&up, &["commit", "-q", "-am", "two"]).is_some());
        assert_eq!(base(&clone, ORIGIN, "issue-1"), Ok(()));
        assert_eq!(
            git(&clone, &["rev-parse", "refs/heads/issue-1"]),
            git(&up, &["rev-parse", "HEAD"])
        );
        assert!(git(&clone, &["worktree", "add", "-q", tree.as_str(), "issue-1"]).is_some());
        assert_eq!(
            git::head_changed(&tree, "issue-1").map(|counted| counted.lines),
            Ok(None)
        );
        assert!(git(&up, &["branch", "-m", "main", "trunk"]).is_some());
        std::fs::write(up.as_path().join("f"), "a\n").unwrap();
        assert!(git(&up, &["commit", "-q", "-am", "three"]).is_some());
        assert_eq!(base(&clone, ORIGIN, "issue-2"), Ok(()));
        let at = |command| Git::at(&clone, command);
        let pointed = git::pointed(at, Symbolic::RemoteHead(ORIGIN), ANSWER);
        assert_eq!(pointed, Ok(Said::new("trunk".to_owned())));
        let renamed = path("renamed");
        assert!(
            git(
                &clone,
                &["worktree", "add", "-q", renamed.as_str(), "issue-2"]
            )
            .is_some()
        );
        assert_eq!(
            git::head_changed(&renamed, "issue-2").map(|counted| counted.lines),
            Ok(None)
        );
    }

    fn moved_clone(scratch: &Path) -> (Dir, Dir) {
        let path = |name: &str| directory(scratch.join(name).to_str().unwrap());
        let (up, clone) = (path("up"), path("clone"));
        assert!(git(scratch, &["init", "-q", "-b", "main", up.as_str()]).is_some());
        assert!(git(&up, &["commit", "-q", "--allow-empty", "-m", "one"]).is_some());
        assert!(git(scratch, &["clone", "-q", up.as_str(), clone.as_str()]).is_some());
        assert!(git(&up, &["commit", "-q", "--allow-empty", "-m", "two"]).is_some());
        (up, clone)
    }

    #[test]
    fn branches_made_at_once_after_the_remote_moved_are_all_made() {
        let scratch = tempfile::tempdir().unwrap();
        let (up, clone) = moved_clone(scratch.path());
        let made: Vec<_> = std::thread::scope(|scope| {
            let making: Vec<_> = (0..8)
                .map(|issue| {
                    let clone = &clone;
                    scope.spawn(move || base(clone, ORIGIN, &format!("issue-{issue}")))
                })
                .collect();
            making.into_iter().map(|it| it.join().unwrap()).collect()
        });
        assert_eq!(made, vec![Ok(()); 8]);
        let now = git(&up, &["rev-parse", "HEAD"]);
        assert_eq!(git(&clone, &["rev-parse", "refs/heads/issue-7"]), now);
        assert_eq!(git(&clone, &["rev-parse", "refs/remotes/origin/main"]), now);
    }

    #[test]
    fn a_branch_is_not_made_when_the_remote_s_head_cannot_be_pointed_at_its_default() {
        let scratch = tempfile::tempdir().unwrap();
        let (up, clone) = moved_clone(scratch.path());
        let held = Path::new(&clone).join(".git/refs/remotes/origin/HEAD.lock");
        std::fs::write(&held, "").unwrap();
        let refused = base(&clone, ORIGIN, "issue-1").unwrap_err();
        assert!(refused.contains("refs/remotes/origin/HEAD"), "{refused}");
        let issue = "refs/heads/issue-1";
        let made = || git(&clone, &["rev-parse", "--verify", "-q", issue]);
        assert_eq!(made(), None);
        std::fs::remove_file(&held).unwrap();
        assert_eq!(base(&clone, ORIGIN, "issue-1"), Ok(()));
        assert_eq!(made(), git(&up, &["rev-parse", "HEAD"]));
    }

    #[test]
    fn a_branch_is_not_made_when_the_remote_s_default_cannot_be_tracked() {
        let scratch = tempfile::tempdir().unwrap();
        let (up, clone) = moved_clone(scratch.path());
        let held = Path::new(&clone).join(".git/refs/remotes/origin/main.lock");
        std::fs::write(&held, "").unwrap();
        let refused = base(&clone, ORIGIN, "issue-1").unwrap_err();
        assert!(refused.contains("refs/remotes/origin/main"), "{refused}");
        let issue = "refs/heads/issue-1";
        let made = || git(&clone, &["rev-parse", "--verify", "-q", issue]);
        assert_eq!(made(), None);
        std::fs::remove_file(&held).unwrap();
        assert_eq!(base(&clone, ORIGIN, "issue-1"), Ok(()));
        let now = git(&up, &["rev-parse", "HEAD"]);
        assert_eq!(made(), now);
        assert_eq!(git(&clone, &["rev-parse", "refs/remotes/origin/main"]), now);
    }

    #[test]
    fn a_branch_is_not_made_from_a_remote_whose_head_is_on_a_branch_named_head() {
        let scratch = tempfile::tempdir().unwrap();
        let (up, clone) = moved_clone(scratch.path());
        assert!(git(&up, &["update-ref", "refs/heads/HEAD", "main"]).is_some());
        std::fs::write(Path::new(&up).join(".git/HEAD"), "ref: refs/heads/HEAD\n").unwrap();
        let refused = base(&clone, ORIGIN, "issue-1").unwrap_err();
        assert!(refused.contains("\"HEAD\""), "{refused}");
        let issue = "refs/heads/issue-1";
        assert_eq!(git(&clone, &["rev-parse", "--verify", "-q", issue]), None);
        let at = |command| Git::at(&clone, command);
        let pointed = git::pointed(at, Symbolic::RemoteHead(ORIGIN), ANSWER);
        assert_eq!(pointed, Ok(Said::new("main".to_owned())));
    }

    #[test]
    fn an_overnight_branch_cannot_adopt_a_branch_created_during_fetch() {
        let quiet = Doings::quiet();
        let scratch = tempfile::tempdir().unwrap();
        let (_, clone) = moved_clone(scratch.path());
        let base = asked(
            &clone,
            ORIGIN,
            "issue-1",
            Instant::now() + BASING_MOST,
            &Refusal::default(),
            &quiet,
        )
        .unwrap()
        .unwrap();
        assert!(git(&clone, &["branch", "issue-1", "HEAD"]).is_some());
        let existing = git(&clone, &["rev-parse", "refs/heads/issue-1"]).unwrap();
        assert!(create_issue_branch(base).is_err());
        assert_eq!(
            git(&clone, &["rev-parse", "refs/heads/issue-1"]),
            Some(existing)
        );
    }

    #[test]
    fn a_branch_two_pastes_ask_for_before_either_makes_it_is_made_once() {
        let quiet = Doings::quiet();
        let scratch = tempfile::tempdir().unwrap();
        let (up, clone) = moved_clone(scratch.path());
        let until = || Instant::now() + BASING_MOST;
        let issue = "refs/heads/issue-1";
        let made_now = || git(&clone, &["rev-parse", "--verify", "-q", issue]);
        let first = asked(
            &clone,
            ORIGIN,
            "issue-1",
            until(),
            &Refusal::default(),
            &quiet,
        )
        .unwrap()
        .unwrap();
        let second = asked(
            &clone,
            ORIGIN,
            "issue-1",
            until(),
            &Refusal::default(),
            &quiet,
        )
        .unwrap()
        .unwrap();
        assert_eq!(made_now(), None);
        let now = git(&up, &["rev-parse", "HEAD"]);
        assert_eq!(branched(first), Ok(()));
        assert_eq!(made_now(), now);
        assert_eq!(branched(second), Ok(()));
        assert_eq!(made_now(), now);
        assert!(
            asked(
                &clone,
                ORIGIN,
                "issue-1",
                until(),
                &Refusal::default(),
                &quiet
            )
            .unwrap()
            .is_none()
        );
    }

    #[test]
    fn a_paste_asked_before_the_remote_renamed_its_default_does_not_point_its_head_back() {
        let quiet = Doings::quiet();
        let scratch = tempfile::tempdir().unwrap();
        let (up, clone) = moved_clone(scratch.path());
        let until = || Instant::now() + BASING_MOST;
        let earlier = asked(
            &clone,
            ORIGIN,
            "issue-1",
            until(),
            &Refusal::default(),
            &quiet,
        )
        .unwrap()
        .unwrap();
        assert!(git(&up, &["branch", "-m", "main", "trunk"]).is_some());
        let later = asked(
            &clone,
            ORIGIN,
            "issue-2",
            until(),
            &Refusal::default(),
            &quiet,
        )
        .unwrap()
        .unwrap();
        assert_eq!(branched(later), Ok(()));
        assert_eq!(branched(earlier), Ok(()));
        let at = |command| Git::at(&clone, command);
        let pointed = git::pointed(at, Symbolic::RemoteHead(ORIGIN), ANSWER);
        assert_eq!(pointed, Ok(Said::new("trunk".to_owned())));
    }

    #[test]
    fn a_branch_whose_tracking_ref_moved_after_the_ask_is_made_where_it_agrees_with_it() {
        let quiet = Doings::quiet();
        let scratch = tempfile::tempdir().unwrap();
        let (up, clone) = moved_clone(scratch.path());
        let until = Instant::now() + BASING_MOST;
        let asked = asked(
            &clone,
            ORIGIN,
            "issue-1",
            until,
            &Refusal::default(),
            &quiet,
        )
        .unwrap()
        .unwrap();
        assert!(matches!(asked.base, Base::Tracked { .. }));
        let tracked = "refs/remotes/origin/main";
        let before = git(&clone, &["rev-parse", "refs/heads/main"]).unwrap();
        assert!(git(&clone, &["update-ref", tracked, &before]).is_some());
        assert_eq!(branched(asked), Ok(()));
        let now = git(&up, &["rev-parse", "HEAD"]);
        assert_eq!(git(&clone, &["rev-parse", "refs/heads/issue-1"]), now);
        assert_eq!(git(&clone, &["rev-parse", tracked]), now);
    }

    #[test]
    fn a_paste_refused_while_it_waits_behind_another_stops_waiting() {
        let quiet = Doings::quiet();
        let scratch = tempfile::tempdir().unwrap();
        let (_, clone) = moved_clone(scratch.path());
        let held = BASING.taken(Instant::now() + BASING_MOST).unwrap();
        let refusal = Refusal::default();
        let until = Instant::now() + BASING_MOST;
        let refused = thread::scope(|scope| {
            let waiting =
                scope.spawn(|| asked(&clone, ORIGIN, "issue-1", until, &refusal, &quiet).err());
            BASING.refuse(&refusal);
            joined(waiting)
        });
        drop(held);
        assert_eq!(refused.as_deref(), Some(PASTE_REFUSED));
        let issue = "refs/heads/issue-1";
        assert_eq!(git(&clone, &["rev-parse", "--verify", "-q", issue]), None);
    }

    #[test]
    fn a_branch_waiting_behind_another_past_its_time_is_not_made() {
        let scratch = tempfile::tempdir().unwrap();
        let (_, clone) = moved_clone(scratch.path());
        let held = BASING.taken(Instant::now() + BASING_MOST).unwrap();
        let refused = base_by(&clone, ORIGIN, "issue-1", Instant::now()).unwrap_err();
        drop(held);
        assert_eq!(refused, basing_ran_out());
        let issue = "refs/heads/issue-1";
        assert_eq!(git(&clone, &["rev-parse", "--verify", "-q", issue]), None);
    }

    #[test]
    fn a_pushed_branch_needs_no_default_from_a_remote_whose_head_is_on_no_branch() {
        let scratch = tempfile::tempdir().unwrap();
        let (up, clone) = moved_clone(scratch.path());
        assert!(git(&up, &["branch", "issue-1"]).is_some());
        assert!(git(&up, &["checkout", "-q", "--detach"]).is_some());
        assert_eq!(base(&clone, ORIGIN, "issue-1"), Ok(()));
        let issue = "refs/heads/issue-1";
        assert_eq!(git(&clone, &["rev-parse", "--verify", "-q", issue]), None);
        let refused = base(&clone, ORIGIN, "issue-2").unwrap_err();
        assert!(refused.contains("did not say which branch"), "{refused}");
    }

    #[test]
    fn a_branch_is_made_whatever_the_clone_fetches_its_remote_s_branches_into() {
        let scratch = tempfile::tempdir().unwrap();
        let (up, clone) = moved_clone(scratch.path());
        let fetch = ["config", "remote.origin.fetch", "refs/heads/*:refs/heads/*"];
        assert!(git(&clone, &fetch).is_some());
        let main = || git(&clone, &["rev-parse", "refs/heads/main"]);
        let was = main();
        assert_eq!(base(&clone, ORIGIN, "issue-1"), Ok(()));
        assert_eq!(main(), was);
        let now = git(&up, &["rev-parse", "HEAD"]);
        assert_eq!(git(&clone, &["rev-parse", "refs/heads/issue-1"]), now);
    }

    #[test]
    fn why_no_worktree_was_made_comes_last_after_what_wt_says_as_it_goes() {
        let stderr = "  pull       #2736 (asking origin for its branch)\n\
                      luned: wt add: wt cannot fetch origin/feat\n  run git fetch origin feat\n";
        assert_eq!(
            failure(stderr).as_deref(),
            Some("wt add: wt cannot fetch origin/feat, run git fetch origin feat")
        );
        assert_eq!(failure("  pull  #1\n"), None);
    }

    #[test]
    fn only_the_repository_s_own_way_of_reaching_a_remote_stops_a_fetch() {
        let listed = "global\0credential.https://github.com.helper\n\0\
                      global\0credential.https://github.com.helper\n!gh auth git-credential\0\
                      command\0core.sshcommand\nssh -i key\0\
                      local\0credential.helper\n\0\
                      local\0core.sshcommand\nssh -i other\0\
                      worktree\0remote.my origin.uploadpack\ngit-upload-pack\0\
                      local\0protocol.allow\0";
        let own = [
            "core.sshcommand",
            "remote.my origin.uploadpack",
            "protocol.allow",
        ];
        assert_eq!(own_keys(listed), own);
        let scratch = tempfile::tempdir().unwrap();
        let tree = directory(scratch.path().join("tree").to_str().unwrap());
        assert!(git(scratch.path(), &["init", "-q", "-b", "main", tree.as_str()]).is_some());
        assert_eq!(reaches_as_the_user_does(&tree), Ok(()));
        assert!(git(&tree, &["config", "core.sshCommand", "ssh -i other"]).is_some());
        let refused = reaches_as_the_user_does(&tree).unwrap_err();
        assert!(refused.contains("sets core.sshcommand,"), "{refused}");
    }

    #[test]
    fn a_paste_is_asked_of_a_link_and_of_views_by_their_absolute_paths() {
        let cdk = "https://github.com/cashubtc/cdk/pull/2736";
        let worked = vec![
            worked("/w/cdk/main", Some(cdk), true),
            worked("/dots", None, false),
        ];
        let pasted = Pasted::new(Work::Link(issue()), worked);
        let on = Some(On {
            destination: "nixos".to_owned(),
        });
        for telling in [Telling::Quiet, Telling::Doing] {
            assert_eq!(
                Pasted::of(pasted.asked(on.clone(), telling)),
                Ok((on.clone(), telling, pasted.clone()))
            );
        }
        let refused = |request: PasteRequest| Pasted::of(request).map(drop).unwrap_err();
        let asked = |worked: Vec<AskedWorked>| PasteRequest {
            worked,
            ..pasted.asked(None, Telling::Quiet)
        };
        let link = paste_request::Work::Link("github.com/cashubtc".to_owned());
        let unlinked = PasteRequest {
            work: Some(link),
            ..asked(Vec::new())
        };
        assert_eq!(
            refused(unlinked),
            "link: \"github.com/cashubtc\" is no link of a pull request or of an issue on \
             github.com"
        );
        let view = |dir: &str, pull: Option<&str>| AskedWorked {
            dir: dir.to_owned(),
            pull: pull.map(str::to_owned),
            here: false,
        };
        let relative = asked(vec![view("w/cdk", None)]);
        assert_eq!(refused(relative), "worked: \"w/cdk\" is no absolute path");
        let unpaged = asked(vec![view("/w/cdk", Some("main"))]);
        assert_eq!(
            refused(unpaged),
            "worked: \"main\" is no pull request's page"
        );
        let many = asked(vec![view("/w", None); 1025]);
        assert_eq!(refused(many), "worked: more than 1024 views");
        assert_eq!(
            refused(PasteRequest {
                work: None,
                ..asked(Vec::new())
            }),
            "it says neither a link nor a file"
        );
    }

    #[test]
    fn a_paste_is_asked_of_a_file_by_its_path_and_its_row_s_directory() {
        for from in [Some(directory("/w/cdk/main")), None] {
            let file = File::parse("~/notes/plan.md", from).unwrap();
            let pasted = Pasted::new(Work::File(file), Vec::new());
            let asked = pasted.asked(None, Telling::Quiet);
            assert_eq!(Pasted::of(asked), Ok((None, Telling::Quiet, pasted)));
        }
        let refused = |path: &str, from: Option<&str>| {
            let file = AskedFile {
                path: path.to_owned(),
                from: from.map(str::to_owned),
            };
            let work = Some(paste_request::Work::File(file));
            let request = PasteRequest {
                on: None,
                work,
                worked: Vec::new(),
                at_head: false,
                reads_moved_off: false,
                tells_doing: false,
            };
            Pasted::of(request).map(drop).unwrap_err()
        };
        assert_eq!(
            refused("plan.txt", None),
            "file: \"plan.txt\" is no path of a .md file"
        );
        assert_eq!(
            refused("plan.md", Some("w/cdk")),
            "from: \"w/cdk\" is no absolute path"
        );
    }

    #[test]
    fn a_file_s_path_is_one_line_that_ends_in_md_and_names_its_branch() {
        for (text, path, stem) in [
            (
                "docs/plans/sync-rework.md",
                "docs/plans/sync-rework.md",
                "sync-rework",
            ),
            ("  /w/plan.md\n", "/w/plan.md", "plan"),
            (
                "~/notes/My Plan (v2).md",
                "~/notes/My Plan (v2).md",
                "my-plan-v2",
            ),
            ("README.md", "README.md", "readme"),
            (
                "2026-11-03_plan.md",
                "2026-11-03_plan.md",
                "2026-11-03_plan",
            ),
            ("a..b.md", "a..b.md", "a-b"),
            ("x.lock.md", "x.lock.md", "x-lock"),
            ("--force.md", "--force.md", "force"),
            ("revisão.md", "revisão.md", "revisão"),
            ("main.md", "main.md", "main"),
        ] {
            let file = File::parse(text, None).unwrap_or_else(|| panic!("{text:?}"));
            let branch = format!("md-{stem}");
            assert_eq!(
                (file.path(), file.branch()),
                (path, branch.clone()),
                "{text:?}"
            );
            let check = git(".", &["check-ref-format", "--branch", &branch]);
            assert_eq!(check, Some(branch), "{text:?}");
            assert_eq!(Work::File(file.clone()).tab(), stem, "{text:?}");
        }
        for text in [
            "plan.txt",
            "plan.md and more",
            "plan.md/",
            "two\nlines.md",
            "https://example.com/plan.md",
            "github.com/cashubtc/cdk/blob/main/README.md",
            "www.github.com/cashubtc/cdk/blob/main/README.md",
            ".md",
            "docs/.md",
            "---.md",
            "",
        ] {
            assert_eq!(File::parse(text, None), None, "{text:?}");
        }
        let issue = "https://github.com/cashubtc/cdk/issues/2736";
        assert_eq!(Work::parse(issue, None), Some(Work::Link(self::issue())));
        let file = Work::parse("/w/plan.md", Some(directory("/w")));
        assert_eq!(
            file,
            File::parse("/w/plan.md", Some(directory("/w"))).map(Work::File)
        );
    }

    #[test]
    fn a_file_is_read_where_it_is_and_its_repository_is_its_own_or_else_the_row_s() {
        let scratch = tempfile::tempdir().unwrap();
        let scratch = fs::canonicalize(scratch.path()).unwrap();
        let path = |name: &str| scratch.join(name).to_str().unwrap().to_owned();
        let (repo, row, notes) = (path("repo"), path("row"), path("notes"));
        for dir in [&repo, &row] {
            assert!(git(&scratch, &["init", "-q", "-b", "main", dir]).is_some());
        }
        fs::create_dir_all(scratch.join("repo/docs")).unwrap();
        fs::create_dir_all(&notes).unwrap();
        fs::write(scratch.join("repo/docs/plan.md"), "plan").unwrap();
        fs::write(scratch.join("notes/plan.md"), "plan").unwrap();
        fs::create_dir(scratch.join("notes/dir.md")).unwrap();
        std::os::unix::fs::symlink(
            scratch.join("repo/docs/plan.md"),
            scratch.join("notes/l.md"),
        )
        .unwrap();
        let file = |text: &str, from: Option<&str>| File::parse(text, from.map(directory)).unwrap();

        let inside = path("repo/docs/plan.md");
        assert_eq!(file(&inside, None).real().as_ref(), Ok(&inside));
        assert_eq!(
            file("docs/plan.md", Some(&repo)).real().as_ref(),
            Ok(&inside)
        );
        let root = scratch.to_str();
        assert_eq!(file("notes/l.md", root).real().as_ref(), Ok(&inside));
        let gone = file(&path("repo/gone.md"), None).real();
        assert_eq!(gone, Err("no such file".to_owned()));
        assert_eq!(
            file(&path("notes/dir.md"), None).real(),
            Err("it is no file".to_owned())
        );
        assert_eq!(
            file("docs/plan.md", None).real(),
            Err(
                "its path is relative, and the row highlighted works in no directory to go from"
                    .to_owned()
            )
        );

        let own = file(&inside, Some(&row)).repository(&inside);
        assert_eq!(own, Ok(directory(&path("repo/docs"))));
        let outside = path("notes/plan.md");
        let by_row = file(&outside, Some(&row)).repository(&outside);
        assert_eq!(by_row, Ok(directory(&row)));
        assert_eq!(
            file("/plan.md", Some(&row)).repository("/plan.md"),
            Ok(directory(&row))
        );
        let bad_parent = file(&inside, Some(&row))
            .repository("/w/a\tb/plan.md")
            .unwrap_err();
        assert!(
            bad_parent.contains("control character"),
            "invalid canonical parent must fail instead of falling back to row: {bad_parent}"
        );
        assert_eq!(
            file(&outside, None).repository(&outside),
            Err(
                "it is in no repository, and the row highlighted works in no directory to go by"
                    .to_owned()
            )
        );
        assert_eq!(
            file(&outside, Some(&notes)).repository(&outside),
            Err(format!(
                "it is in no repository, nor is {notes}, the row highlighted"
            ))
        );

        let refused = path("refused");
        assert!(git(&scratch, &["init", "-q", "-b", "main", &refused]).is_some());
        assert!(git(&refused, &["config", "core.repositoryformatversion", "99"]).is_some());
        fs::write(scratch.join("refused/plan.md"), "plan").unwrap();
        let in_it = path("refused/plan.md");
        let unsaid = file(&in_it, Some(&row)).repository(&in_it).unwrap_err();
        let git_said = "git did not say what repository it is in: fatal: ";
        assert!(unsaid.starts_with(git_said), "{unsaid}");
        let by_it = file(&outside, Some(&refused))
            .repository(&outside)
            .unwrap_err();
        let by_it_starts =
            format!("it is in no repository, and git did not say what {refused}, the row");
        assert!(by_it.starts_with(&by_it_starts), "{by_it}");
    }

    fn ended(code: i32, stdout: &[u8], stderr: &[u8]) -> Ran {
        Ran::Ended {
            status: ExitStatus::from_raw(code << 8),
            stdout: stdout.to_vec(),
            stderr: stderr.to_vec(),
        }
    }

    #[test]
    fn a_worktree_may_be_made_unless_luned_worktree_said_why_it_failed() {
        let failed = format!("{WHY}it is not there\n");
        let failed = worktree_said(ended(1, b"", failed.as_bytes()));
        assert_eq!(failed, Err(Unready::Failed("it is not there".to_owned())));
        let killed = Ran::Ended {
            status: ExitStatus::from_raw(9),
            stdout: Vec::new(),
            stderr: Vec::new(),
        };
        let unsure = [
            Ran::Stuck,
            killed,
            ended(101, b"", b""),
            ended(0, b"", b""),
            ended(0, b"/no/dir\n", b""),
        ];
        for unsure in unsure {
            let said = worktree_said(unsure);
            assert!(matches!(said, Err(Unready::InDoubt(_))), "{said:?}");
        }
    }

    #[test]
    fn what_luned_worktree_says_of_a_worktree_reads_back_as_that_worktree() {
        let scratch = tempfile::tempdir().unwrap();
        let folder = fs::canonicalize(scratch.path()).unwrap();
        let dir = directory(folder.to_str().unwrap());
        let read = |taken: Taken<Dir>| {
            worktree_said(ended(0, format!("{}\n", taken.said()).as_bytes(), b""))
        };
        assert_eq!(
            read(Taken::OnBranch(dir.clone())),
            Ok(Taken::OnBranch(dir.clone()))
        );
        assert_eq!(read(Taken::MovedOff(dir.clone())), Ok(Taken::MovedOff(dir)));
    }

    #[test]
    fn git_says_a_directory_has_no_remotes_apart_from_saying_nothing() {
        let scratch = tempfile::tempdir().unwrap();
        let dir = |name: &str| scratch.path().join(name);
        let remotes = |name: &str| remotes_in(&directory(dir(name).to_str().unwrap()));
        let repository = |name: &str| {
            assert!(git(scratch.path(), &["init", "-q", name]).is_some());
            dir(name)
        };
        let url = "git@github.com:o/n.git";
        assert!(git(repository("with"), &["remote", "add", "origin", url]).is_some());
        let listed = format!("remote.origin.url {url}\n");
        assert_eq!(remotes("with"), Remotes::Listed(listed.clone()));
        assert!(git(scratch.path(), &["init", "-q", "--bare", "bare.git"]).is_some());
        assert!(git(dir("bare.git"), &["remote", "add", "origin", url]).is_some());
        assert_eq!(
            remotes("bare.git"),
            Remotes::InBare(listed),
            "git opens it only when named"
        );

        repository("without");
        fs::create_dir(dir("plain")).unwrap();
        for name in ["without", "plain", "gone"] {
            assert_eq!(remotes(name), Remotes::Unlisted, "{name}");
        }

        let newer = repository("newer");
        assert!(git(newer, &["config", "core.repositoryformatversion", "9"]).is_some());
        let config = repository("broken").join(".git/config");
        fs::write(&config, fs::read_to_string(&config).unwrap() + "[broken\n").unwrap();
        for name in ["newer", "broken"] {
            assert!(
                matches!(remotes(name), Remotes::Unsaid(_)),
                "{name}: {:?}",
                remotes(name)
            );
        }

        let stale = b"fatal: cannot change to '/mnt/w': Stale file handle\n";
        let stale = Remotes::of(Ok(ended(128, b"", stale)));
        assert!(matches!(stale, Remotes::Unsaid(_)), "{stale:?}");
        let stuck = Remotes::Unsaid("it did not answer in time".to_owned());
        assert_eq!(Remotes::of(Ok(Ran::Stuck)), stuck);
        let unrun = Remotes::of(Err(io::Error::from(io::ErrorKind::NotFound)));
        assert!(matches!(unrun, Remotes::Unsaid(_)), "{unrun:?}");
    }

    #[test]
    fn remotes_within_prefilters_non_git_dirs_and_matches_remotes_for_all_git_layouts() {
        let scratch = tempfile::tempdir().unwrap();
        let dir = |name: &str| scratch.path().join(name);
        let as_dir = |path: &Path| directory(path.to_str().unwrap());
        let url = "git@github.com:o/n.git";

        let standard = dir("standard");
        assert!(git(scratch.path(), &["init", "-q", "standard"]).is_some());
        assert!(git(&standard, &["remote", "add", "origin", url]).is_some());
        assert!(git(&standard, &["config", "user.email", "t@example.com"]).is_some());
        assert!(git(&standard, &["config", "user.name", "Test"]).is_some());
        assert!(git(&standard, &["commit", "-q", "--allow-empty", "-m", "init"]).is_some());

        let nested = standard.join("nested/sub");
        fs::create_dir_all(&nested).unwrap();

        let worktree = dir("worktree");
        assert!(
            git(
                &standard,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    "wt",
                    worktree.to_str().unwrap()
                ]
            )
            .is_some()
        );
        assert!(worktree.join(GIT).is_file());

        let bare_repo = dir("bare.git");
        assert!(git(scratch.path(), &["init", "-q", "--bare", "bare.git"]).is_some());
        assert!(git(&bare_repo, &["remote", "add", "origin", url]).is_some());

        let bare_container = dir("bare-container");
        fs::create_dir(&bare_container).unwrap();
        let container_bare = bare_container.join(BARE);
        assert!(git(&bare_container, &["init", "-q", "--bare", BARE]).is_some());
        assert!(git(&container_bare, &["remote", "add", "origin", url]).is_some());
        fs::write(bare_container.join(GIT), format!("gitdir: ./{BARE}\n")).unwrap();

        let bare_only = dir("bare-only");
        fs::create_dir(&bare_only).unwrap();
        assert!(git(&bare_only, &["init", "-q", "--bare", BARE]).is_some());

        let plain = dir("plain");
        fs::create_dir(&plain).unwrap();
        let gone = dir("gone");

        assert!(!may_hold_git_repository(&plain));
        assert!(!may_hold_git_repository(&gone));
        for git_path in [
            &standard,
            &nested,
            &worktree,
            &bare_repo,
            &bare_container,
            &bare_only,
        ] {
            assert!(may_hold_git_repository(git_path), "{}", git_path.display());
        }

        let future = Instant::now() + Duration::from_secs(30);
        for path in [
            &standard,
            &nested,
            &worktree,
            &bare_repo,
            &bare_container,
            &bare_only,
            &plain,
            &gone,
        ] {
            let parsed = as_dir(path);
            let expected = match remotes(&parsed) {
                Ok(Some(listed)) => RemotesWithin::Listed(listed),
                Ok(None) => RemotesWithin::Unlisted,
                Err(why) => RemotesWithin::Unsaid(why),
            };
            assert_eq!(
                remotes_within(&parsed, future),
                expected,
                "{}",
                path.display()
            );
        }

        let expired = Instant::now()
            .checked_sub(Duration::from_secs(1))
            .unwrap_or_else(Instant::now);
        assert_eq!(
            remotes_within(&as_dir(&plain), expired),
            RemotesWithin::Unlisted
        );
        assert_eq!(
            remotes_within(&as_dir(&gone), expired),
            RemotesWithin::Unlisted
        );
        assert_eq!(
            remotes_within(&as_dir(&standard), expired),
            RemotesWithin::TimedOut
        );
        assert_eq!(
            remotes_within(&as_dir(&bare_repo), expired),
            RemotesWithin::TimedOut
        );
        assert_eq!(
            ssh_host_within("github-work", expired),
            SshHostWithin::TimedOut
        );
        assert_eq!(
            ssh_host_within("-bad", expired),
            SshHostWithin::Resolved(None)
        );

        assert_eq!(answer_limit(expired), None);
        assert_eq!(
            answer_limit(Instant::now() + ANSWER + Duration::from_secs(60)),
            Some(ANSWER)
        );
        let short = answer_limit(Instant::now() + Duration::from_millis(500)).unwrap();
        assert!(short <= Duration::from_millis(500));
    }

    #[test]
    fn a_repository_git_distrusts_lists_no_remotes_rather_than_failing() {
        const UNTRUSTED: &str = "LUNE_TEST_UNTRUSTED_REPOSITORY";
        if let Some(untrusted) = env::var_os(UNTRUSTED) {
            let untrusted = directory(untrusted.to_str().unwrap());
            assert_eq!(remotes_in(&untrusted), Remotes::Unlisted);
            return;
        }
        let scratch = tempfile::tempdir().unwrap();
        let untrusted = scratch.path().join("theirs");
        assert!(git(scratch.path(), &["init", "-q", "theirs"]).is_some());
        assert!(
            git(
                &untrusted,
                &["remote", "add", "origin", "git@github.com:o/n.git"]
            )
            .is_some()
        );
        let name = "links::tests::a_repository_git_distrusts_lists_no_remotes_rather_than_failing";
        let ran = Command::new(env::current_exe().unwrap())
            .args(["--exact", name])
            .env(UNTRUSTED, &untrusted)
            .env("GIT_TEST_ASSUME_DIFFERENT_OWNER", "1")
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&ran.stdout);
        assert!(ran.status.success() && said.contains("1 passed"), "{said}");
    }

    #[test]
    fn only_a_daemon_that_says_it_made_nothing_lets_another_machine_go_on() {
        let on: Destination = "nixos".parse().unwrap();
        let why = || "nixos: why".to_owned();
        assert_eq!(
            Unready::of(Some(&on), &Status::not_found("why")),
            Unready::Nowhere(why())
        );
        for status in [
            Status::failed_precondition("why"),
            Status::invalid_argument("why"),
        ] {
            assert_eq!(
                Unready::of(Some(&on), &status),
                Unready::Failed(why()),
                "{status:?}"
            );
        }
        let older = Unready::of(Some(&on), &Status::unimplemented("why"));
        assert!(matches!(older, Unready::Failed(_)), "{older:?}");
        let unsure = [
            Status::aborted("why"),
            Status::unavailable("why"),
            Status::cancelled("why"),
            Status::deadline_exceeded("why"),
            Status::internal("why"),
            Status::unknown("why"),
        ];
        for status in unsure {
            assert_eq!(
                Unready::of(Some(&on), &status),
                Unready::InDoubt(why()),
                "{status:?}"
            );
        }
    }

    #[test]
    fn where_a_key_goes_is_answered_as_it_was_found() {
        let asked_of_link = Pasted::new(Work::Link(issue()), Vec::new());
        let plan = File::parse("plan.md", None).unwrap();
        let asked_of_file = Pasted::new(Work::File(plan), Vec::new());
        let of_link = || Readied::Link(issue());
        let of_file = || Readied::File {
            real: "/w/cdk/main/plan.md".to_owned(),
        };
        for at in [At::There(1), At::Unopened] {
            let folder = directory("/w/cdk/issue-2736");
            let branch = Said::new("issue-2736".to_owned());
            let ready = Ready {
                at,
                folder,
                branch,
                moved_off: false,
                head_sha: None,
                work: of_link(),
            };
            assert_eq!(
                asked_of_link.answered(ready.clone().answer()),
                Ok(ready.clone())
            );
            let ready = Ready {
                work: of_file(),
                ..ready
            };
            assert_eq!(asked_of_file.answered(ready.clone().answer()), Ok(ready));
        }
        let there = |work| Ready {
            at: At::There(1),
            folder: directory("/w/x"),
            branch: None,
            moved_off: false,
            head_sha: None,
            work,
        };
        let answer = || there(of_link()).answer();
        let refused = |answer: PasteResponse| asked_of_link.answered(answer).unwrap_err();
        let relative = PasteResponse {
            folder: "x".to_owned(),
            ..answer()
        };
        assert_eq!(refused(relative), "folder: \"x\" is no absolute path");
        let refused_of_file = |answer: PasteResponse| asked_of_file.answered(answer).unwrap_err();
        let relative = PasteResponse {
            file: Some("plan.md".to_owned()),
            ..answer()
        };
        assert_eq!(
            refused_of_file(relative),
            "file: \"plan.md\" is no absolute path"
        );
        assert_eq!(
            refused_of_file(answer()),
            "it does not say where the file is"
        );
        assert_eq!(
            refused(there(of_file()).answer()),
            "file: \"/w/cdk/main/plan.md\" is of no link"
        );
        assert!(
            refused(PasteResponse {
                at: None,
                ..answer()
            })
            .contains("a newer luned does")
        );
    }

    #[test]
    fn an_answer_that_does_not_say_the_worktree_is_at_the_head_is_refused() {
        let asked = Pasted::new(Work::Link(link()), Vec::new())
            .wanting(Wanted::AtHead)
            .unwrap();
        let at = At::There(0);
        let (folder, branch, work) = (directory("/w/x"), None, Readied::Link(link()));
        let ready = Ready {
            at,
            folder,
            branch,
            moved_off: false,
            head_sha: None,
            work,
        };
        let synced = PasteResponse {
            at_head: true,
            ..ready.clone().answer()
        };
        assert_eq!(asked.answered(synced), Ok(ready.clone()));
        let sha = GitOid::parse("0123456789abcdef0123456789abcdef01234567").unwrap();
        let ready_with_sha = Ready {
            head_sha: Some(sha),
            ..ready.clone()
        };
        let synced_with_sha = PasteResponse {
            at_head: true,
            ..ready_with_sha.clone().answer()
        };
        assert_eq!(asked.answered(synced_with_sha), Ok(ready_with_sha));
        let bad_sha = PasteResponse {
            at_head: true,
            head_sha: Some("not-a-sha".to_owned()),
            ..ready.clone().answer()
        };
        let bad_err = asked.answered(bad_sha).unwrap_err();
        assert!(bad_err.contains("head_sha:"), "{bad_err}");
        let why = asked.answered(ready.clone().answer()).unwrap_err();
        assert!(why.contains("too old to sync"), "{why}");
        let unasked = Pasted::new(Work::Link(link()), Vec::new());
        assert_eq!(unasked.answered(ready.clone().answer()), Ok(ready));
    }

    #[test]
    fn only_a_pull_request_s_link_can_be_asked_at_its_head() {
        let pasted = |work: Work| Pasted::new(work, Vec::new());
        let at_head = |work: Work| PasteRequest {
            at_head: true,
            ..pasted(work).asked(None, Telling::Quiet)
        };
        let (on, _, asked) = Pasted::of(at_head(Work::Link(link()))).unwrap();
        assert_eq!(on, None);
        assert_eq!(asked.wanted, Wanted::AtHead);
        let plan = File::parse("/w/plan.md", None).unwrap();
        for work in [Work::Link(issue()), Work::File(plan)] {
            let headless = "at_head: only a pull request has a head";
            assert_eq!(
                pasted(work.clone()).wanting(Wanted::AtHead).unwrap_err(),
                headless
            );
            assert_eq!(Pasted::of(at_head(work)).unwrap_err(), headless);
        }
    }

    #[test]
    fn lune_makes_worktrees_only_from_a_worktree_of_a_bare_where_wt_makes_them_too() {
        let scratch = tempfile::tempdir().unwrap();
        let scratch = fs::canonicalize(scratch.path()).unwrap();
        let worked = |bare: &Path, at: &Path| {
            let (bare, at) = (bare.to_str().unwrap(), at.to_str().unwrap());
            assert!(git(&scratch, &["init", "-q", "--bare", bare]).is_some());
            assert!(
                git(
                    bare,
                    &["worktree", "add", "-q", "--orphan", "-b", "main", at]
                )
                .is_some()
            );
            at.to_owned()
        };
        let bare = scratch.join("cdk/.bare");
        let main = directory(&worked(&bare, &scratch.join("cdk/main")));
        let found = Repo::discover(Some(main.as_path())).unwrap();
        let wt = found.container().unwrap().join("issue-7");
        let root = Dir::parse(scratch.join("cdk").to_str().unwrap()).unwrap();
        assert_eq!(layout(&main), Layout::Wt(root.clone()));
        assert_eq!(repo_layout(&main), Ok(RepoLayout::Wt(root.clone())));
        assert_eq!(lands(&root, &Holders::default()), Ok(()));
        assert_eq!(
            Some(wt_makes(&root, "issue-7").unwrap().as_str()),
            wt.to_str()
        );
        let bare = directory(bare.to_str().unwrap());
        assert_eq!(layout(&bare), Layout::InBare);
        let alone = format!("{bare} is in a bare repository, not in a worktree of it");
        assert_eq!(
            repo_layout(&bare),
            Err(format!("{alone}; {READ_BY_WORKTREES}"))
        );
        for (name, itself) in [
            ("infra/.git", Layout::BareElsewhere),
            ("cdk.git", Layout::InBare),
        ] {
            let elsewhere = scratch.join(name);
            let main = directory(&worked(&elsewhere, &scratch.join(format!("{name}-main"))));
            let found = Repo::discover(Some(main.as_path())).unwrap();
            assert!(found.container().is_ok(), "wt makes worktrees in {name}");
            assert_eq!(layout(&main), Layout::BareElsewhere);
            assert_eq!(
                layout(&directory(elsewhere.to_str().unwrap())),
                itself,
                "{name} itself"
            );
        }
        let unkept = scratch.join("lun\teta");
        let out = directory(&worked(&unkept.join(".bare"), &scratch.join("out")));
        let why = format!(
            "{:?}: a path holds a control character",
            unkept.to_str().unwrap()
        );
        assert_eq!(layout(&out), Layout::WtRefused(why.clone()));
        assert_eq!(
            repo_layout(&out),
            Err(format!(
                "{out} is in a clone wt made in a folder lune cannot keep: {why}"
            ))
        );
        let plain = scratch.join("plain");
        assert!(git(&scratch, &["init", "-q", plain.to_str().unwrap()]).is_some());
        let plain_dir = directory(plain.to_str().unwrap());
        assert_eq!(layout(&plain_dir), Layout::Git(plain_dir.clone()));
        assert_eq!(repo_layout(&plain_dir), Ok(RepoLayout::Git(plain_dir)));
        let (sep, worked) = (scratch.join("sep/.bare"), scratch.join("sep/main"));
        let sep = format!("--separate-git-dir={}", sep.display());
        assert!(git(&scratch, &["init", "-q", &sep, worked.to_str().unwrap()]).is_some());
        let found = Repo::discover(Some(worked.as_path())).unwrap();
        assert!(
            found.container().is_err(),
            "wt makes no worktree beside a .bare with a work tree"
        );
        assert_eq!(layout(&directory(worked.to_str().unwrap())), Layout::Worked);
    }

    #[test]
    fn a_note_names_the_branch_a_worktree_moved_off_and_the_one_it_is_on() {
        let file = Work::File(File::parse("/w/sync-rework.md", None).unwrap());
        let of = |work: &Work, on| work.off_branch(on);
        let note = "on dev-docs, not issue-2736";
        assert_eq!(of(&Work::Link(issue()), Some("dev-docs")), note);
        let note = "on no branch, not issue-2736";
        assert_eq!(of(&Work::Link(issue()), None), note);
        let note = "on feat, not md-sync-rework";
        assert_eq!(of(&file, Some("feat")), note);
        let note = "on feat, not the pull request's head branch";
        assert_eq!(of(&Work::Link(link()), Some("feat")), note);
    }

    #[test]
    fn a_place_names_the_view_lune_said_of_it() {
        fn ready<P>(at: At<P>) -> Ready<P> {
            let work = Readied::File {
                real: "/w/plan.md".to_owned(),
            };
            Ready {
                at,
                folder: directory("/w"),
                branch: None,
                moved_off: false,
                head_sha: None,
                work,
            }
        }
        let views = ["dots:1", "cdk:4"];
        assert_eq!(
            ready(At::There(1)).placed(&views),
            Ok(ready(At::There("cdk:4")))
        );
        assert_eq!(ready(At::There(2)).placed(&views), Err(2));
        assert_eq!(ready(At::Unopened).placed(&views), Ok(ready(At::Unopened)));
    }

    #[test]
    fn a_repository_is_typed_as_owner_and_name_or_as_a_link_to_github() {
        let cdk = NameWithOwner::parse("cashubtc", "cdk").unwrap();
        for typed in [
            "cashubtc/cdk",
            " cashubtc/cdk ",
            "https://github.com/cashubtc/cdk",
            "https://www.github.com/cashubtc/cdk.git",
            "HTTPS://GitHub.com/CashuBTC/cdk/tree/main",
            "GitHub.com/cashubtc/cdk?link=https://example.com",
            "github.com/cashubtc/cdk/pull/12",
            "http://github.com/cashubtc/cdk?tab=readme",
            "git@github.com:cashubtc/cdk.git",
            "ssh://git@github.com/cashubtc/cdk",
        ] {
            assert_eq!(repository_typed(typed), Some(cdk.clone()), "{typed}");
        }
        for typed in [
            "",
            "cdk",
            "~/code/cdk",
            "/srv/cdk",
            "code/app/src",
            "cashubtc/cdk extra",
            "-flag/cdk",
            "https://gitlab.com/cashubtc/cdk",
            "git@gitlab.com:cashubtc/cdk.git",
            "https://github.com/cashubtc",
            "file://github.com/cashubtc/cdk",
            "https://github.com.example.org/cashubtc/cdk",
            "https://github.com/cashubtc/cdk/../../other/repo",
            "https://github.com/cashubtc/cdk/%2E%2e/other",
            r"https://github.com/cashubtc/cdk/tree\..\..\other",
        ] {
            assert_eq!(repository_typed(typed), None, "{typed}");
        }
    }

    #[test]
    fn a_linear_issue_link_parses_round_trips_and_uses_its_context_repository() {
        let scratch = tempfile::tempdir().unwrap();
        let scratch = fs::canonicalize(scratch.path()).unwrap();
        let path = |name: &str| scratch.join(name).to_str().unwrap().to_owned();
        let (repo, notes) = (path("repo"), path("notes"));
        assert!(git(&scratch, &["init", "-q", "-b", "main", &repo]).is_some());
        fs::create_dir_all(&notes).unwrap();

        let url = "https://linear.app/acme/issue/ENG-123/fix-login";
        let repo_dir = directory(&repo);
        let linear = Linear::parse(url, repo_dir.clone()).unwrap();
        assert_eq!(linear.url(), "https://linear.app/acme/issue/ENG-123");
        assert_eq!(linear.workspace(), "acme");
        assert_eq!(linear.tab(), "ENG-123");
        assert_eq!(linear.branch().as_str(), "eng-123");
        assert_eq!(linear.to_string(), "acme/ENG-123");
        assert_eq!(linear.repository(), Ok(repo_dir.clone()));
        assert_eq!(
            File::parse("linear.app/acme/issue/ENG-123/plan.md", None),
            None,
            "a Linear link ending in .md is no markdown file"
        );
        assert_eq!(
            Work::parse_in(
                url,
                WorkFrom {
                    file: None,
                    linear: None,
                }
            ),
            None,
            "a Linear link without a context directory is not runnable work"
        );
        assert_eq!(
            Work::parse_in(
                url,
                WorkFrom {
                    file: None,
                    linear: Some(directory(&repo)),
                }
            ),
            Some(Work::Linear(linear.clone()))
        );
        assert_eq!(
            Work::Linear(linear.clone()).off_branch(Some("main")),
            "on main, not eng-123"
        );
        assert_eq!(
            Of::parse(url),
            Err("acme/ENG-123 is an issue: make the worktree of its branch, eng-123".to_owned())
        );

        let outside = Linear::parse(url, directory(&notes)).unwrap();
        assert_eq!(
            outside.repository(),
            Err(format!("{notes} is in no repository"))
        );

        let gh_issue = IssuePage::parse("https://github.com/owner/repo/issues/42").unwrap();
        let linear_issue = IssuePage::parse("https://linear.app/acme/issue/ISSUE-42").unwrap();
        let issue_branch = Branch("issue-42".to_owned());
        assert_eq!(
            check_branch_issue(&repo_dir, &issue_branch, &linear_issue),
            Ok(())
        );
        github::remember_issue(&repo_dir, issue_branch.as_str(), &linear_issue).unwrap();
        assert_eq!(
            check_branch_issue(&repo_dir, &issue_branch, &linear_issue),
            Ok(())
        );
        assert_eq!(
            check_branch_issue(&repo_dir, &issue_branch, &gh_issue),
            Err(Unready::Failed(format!(
                "branch issue-42 already works on {}",
                linear_issue.url()
            ))),
            "a GitHub issue refuses to overwrite a Linear issue on branch issue-42"
        );
        assert!(
            git(
                &scratch,
                &[
                    "-C",
                    &repo,
                    "config",
                    "--local",
                    "--add",
                    "branch.issue-42.lune-issue",
                    gh_issue.url(),
                ]
            )
            .is_some()
        );
        assert!(
            matches!(
                check_branch_issue(&repo_dir, &issue_branch, &linear_issue),
                Err(Unready::Failed(ref why)) if why.contains("names 2 issues")
            ),
            "corrupt or duplicate stored issue config is refused rather than silently overwritten"
        );

        let pasted = Pasted::new(Work::Linear(linear.clone()), Vec::new());
        let asked = pasted.asked(None, Telling::Doing);
        assert_eq!(
            Pasted::of(asked),
            Ok((None, Telling::Doing, pasted.clone()))
        );
        let missing_from = PasteRequest {
            work: Some(paste_request::Work::Linear(AskedLinear {
                url: linear.url().to_owned(),
                from: String::new(),
            })),
            ..PasteRequest::default()
        };
        assert!(
            Pasted::of(missing_from).is_err(),
            "a Linear PasteRequest without from is rejected at the boundary"
        );
        assert_eq!(
            pasted.clone().wanting(Wanted::AtHead).unwrap_err(),
            "at_head: only a pull request has a head"
        );

        let ready = Ready {
            at: At::Unopened,
            folder: directory("/w/repo/eng-123"),
            branch: Said::new("eng-123".to_owned()),
            moved_off: false,
            head_sha: None,
            work: Readied::Linear(linear.page().clone()),
        };
        assert_eq!(pasted.answered(ready.clone().answer()), Ok(ready.clone()));
        let with_file = PasteResponse {
            file: Some("/w/plan.md".to_owned()),
            ..ready.answer()
        };
        assert_eq!(
            pasted.answered(with_file),
            Err("file: \"/w/plan.md\" is of no Linear issue".to_owned())
        );
    }

    #[test]
    fn a_page_gh_cannot_read_says_how_to_recover() {
        use std::os::unix::fs::PermissionsExt as _;

        let missing = page_with("lune-missing-gh-binary", &link())
            .expect_err("missing gh binary should return an error");
        assert!(missing.contains("gh"), "{missing}");
        assert!(missing.contains("gh auth login"), "{missing}");

        let temp = tempfile::tempdir().expect("tempdir");
        let fake_gh = temp.path().join("fake-gh");
        fs::write(
            &fake_gh,
            "#!/bin/sh\necho 'not logged into any GitHub hosts' >&2\nexit 1\n",
        )
        .expect("write fake gh");
        let mut perms = fs::metadata(&fake_gh).expect("metadata").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&fake_gh, perms).expect("chmod fake gh");

        let unauth = page_with(fake_gh.to_str().expect("utf-8 path"), &link())
            .expect_err("unauthenticated gh should return an error");
        assert!(unauth.contains("not authenticated"), "{unauth}");
        assert!(unauth.contains("gh auth login"), "{unauth}");
    }

    #[test]
    fn repo_key_is_deterministic_and_separates_same_basename_clones() {
        let scratch = tempfile::tempdir().unwrap();
        let scratch = fs::canonicalize(scratch.path()).unwrap();
        let first = scratch.join("team-a/app");
        let second = scratch.join("team-b/app");
        fs::create_dir_all(&first).unwrap();
        fs::create_dir_all(&second).unwrap();
        let first_dir = directory(first.to_str().unwrap());
        let second_dir = directory(second.to_str().unwrap());

        let key_a = repo_key(&first_dir);
        let key_b = repo_key(&second_dir);
        assert_eq!(key_a, repo_key(&first_dir));
        assert!(key_a.starts_with("app-"), "{key_a}");
        assert!(key_b.starts_with("app-"), "{key_b}");
        assert_ne!(key_a, key_b);
    }

    struct Cloned {
        _scratch: tempfile::TempDir,
        path: PathBuf,
        clone: Dir,
        worktrees: PathBuf,
    }

    impl Cloned {
        fn new() -> Cloned {
            let scratch = tempfile::tempdir().unwrap();
            let path = fs::canonicalize(scratch.path()).unwrap();
            let run = |dir: &Path, args: &[&str]| {
                assert!(git(dir, args).is_some(), "git {args:?}");
            };
            run(&path, &["init", "-q", "--bare", "-b", "main", "origin.git"]);
            run(&path, &["clone", "-q", "origin.git", "seed"]);
            let seed = path.join("seed");
            fs::write(seed.join("README.md"), "hello\n").unwrap();
            run(&seed, &["add", "README.md"]);
            run(&seed, &["commit", "-q", "-m", "init"]);
            run(&seed, &["push", "-q", "origin", "HEAD:main"]);
            run(&path, &["clone", "-q", "origin.git", "my-app"]);
            let clone = directory(path.join("my-app").to_str().unwrap());
            let worktrees = path.join("xdg-data/lune/worktrees");
            Cloned {
                _scratch: scratch,
                path,
                clone,
                worktrees,
            }
        }

        fn pushed(&self, branch: &str) -> String {
            let seed = self.path.join("seed");
            for args in [
                &["commit", "-q", "--allow-empty", "-m", branch][..],
                &["push", "-q", "origin", &format!("HEAD:refs/heads/{branch}")],
            ] {
                assert!(git(&seed, args).is_some(), "git {args:?}");
            }
            git(&seed, &["rev-parse", "HEAD"]).unwrap()
        }

        fn made(&self, head: &GitHead, taking: Taking) -> Result<Taken<Dir>, String> {
            made_git_in(&self.clone, &self.clone, head, taking, &self.worktrees)
        }

        fn branch(&self, name: &str, taking: Taking) -> Result<Taken<Dir>, String> {
            let branch = named_branch(&self.clone, name)?;
            self.made(&GitHead::Branch(branch), taking)
        }

        fn on_branch(&self, name: &str) -> Dir {
            match self.branch(name, Taking::OnBranch).unwrap() {
                Taken::OnBranch(folder) => folder,
                Taken::MovedOff(folder) => panic!("{folder} moved off"),
            }
        }

        fn at(&self, dir: &Dir, rev: &str) -> Option<String> {
            assert!(dir.as_path().starts_with(&self.path));
            git(dir, &["rev-parse", "--verify", "--quiet", rev])
        }

        fn upstream(&self, branch: &str) -> String {
            let branch = named_branch(&self.clone, branch).unwrap();
            upstream_of(&self.clone, &branch).unwrap()
        }
    }

    #[test]
    fn a_standard_clone_s_worktrees_are_made_outside_it_and_leave_it_as_it_was() {
        let cloned = Cloned::new();
        assert_eq!(layout(&cloned.clone), Layout::Git(cloned.clone.clone()));
        let feat = cloned.on_branch("feat/login");
        assert!(feat.as_path().starts_with(&cloned.worktrees), "{feat}");
        assert_eq!(feat.as_path().file_name().unwrap(), "feat-login");
        assert!(feat.as_path().join("README.md").is_file());
        assert_eq!(cloned.on_branch("feat/login"), feat);
        assert_eq!(cloned.on_branch("main"), cloned.clone);
        assert_eq!(
            git(&cloned.clone, &["status", "--porcelain"]).as_deref(),
            Some("")
        );
    }

    #[test]
    fn a_standard_clone_s_new_branch_is_from_the_default_branch_not_the_one_checked_out() {
        let cloned = Cloned::new();
        for args in [
            &["switch", "-q", "-c", "wip"][..],
            &["commit", "-q", "--allow-empty", "-m", "unfinished"],
        ] {
            assert!(git(&cloned.clone, args).is_some());
        }
        let feat = cloned.on_branch("feat");
        let default = cloned.at(&cloned.clone, "refs/remotes/origin/main");
        assert!(default.is_some());
        assert_eq!(cloned.at(&feat, "HEAD"), default);
        assert_ne!(cloned.at(&cloned.clone, "HEAD"), default);
        assert_eq!(cloned.upstream("feat"), "", "a push never goes to main");
    }

    #[test]
    fn a_standard_clone_with_no_remote_s_new_branch_is_from_its_own_default() {
        let scratch = tempfile::tempdir().unwrap();
        let path = fs::canonicalize(scratch.path()).unwrap();
        for args in [
            &["init", "-q", "-b", "trunk", "app"][..],
            &["-C", "app", "commit", "-q", "--allow-empty", "-m", "one"],
        ] {
            assert!(git(&path, args).is_some());
        }
        let app = directory(path.join("app").to_str().unwrap());
        let head = GitHead::Branch(named_branch(&app, "feat").unwrap());
        let made = made_git_in(&app, &app, &head, Taking::OnBranch, &path.join("made"));
        let feat = made.unwrap().into_folder();
        assert_eq!(
            git(&feat, &["rev-parse", "HEAD"]),
            git(&app, &["rev-parse", "trunk"])
        );
    }

    #[test]
    fn a_branch_pushed_since_the_last_fetch_is_fetched_and_tracked() {
        let cloned = Cloned::new();
        let tip = cloned.pushed("late");
        assert_eq!(
            cloned.at(&cloned.clone, "refs/remotes/origin/late"),
            None,
            "the clone has not heard of it"
        );
        let late = cloned.on_branch("late");
        assert_eq!(cloned.at(&late, "HEAD"), Some(tip));
        assert_eq!(cloned.upstream("late"), "refs/remotes/origin/late");
    }

    #[test]
    fn a_standard_clone_s_worktree_that_moved_off_is_found_through_a_symlink() {
        let mut cloned = Cloned::new();
        let feat = cloned.on_branch("feat");
        assert!(git(&feat, &["switch", "-q", "-c", "other"]).is_some());
        let linked = cloned.path.join("linked");
        std::os::unix::fs::symlink(cloned.path.join("xdg-data"), &linked).unwrap();
        cloned.worktrees = linked.join("lune/worktrees");
        assert_eq!(
            cloned.branch("feat", Taking::OrMovedOff),
            Ok(Taken::MovedOff(feat.clone()))
        );
        let refused = cloned.branch("feat", Taking::OnBranch).unwrap_err();
        assert!(refused.contains("already exists"), "{refused}");
        assert!(feat.as_path().is_dir());
    }

    #[test]
    fn a_fresh_worktree_of_a_standard_clone_is_never_one_there_already() {
        let cloned = Cloned::new();
        let fresh = cloned.branch("issue-7", Taking::Fresh).unwrap();
        let there = fresh.into_folder();
        assert_eq!(
            cloned.branch("issue-7", Taking::Fresh),
            Err(format!("issue-7 already has a worktree at {there}"))
        );
    }

    #[test]
    fn a_worktree_not_made_leaves_no_empty_folder_and_no_option_is_a_branch() {
        let cloned = Cloned::new();
        for name in ["-q", "HEAD", "a..b"] {
            let refused = cloned.branch(name, Taking::OnBranch).unwrap_err();
            assert!(refused.contains("not a valid branch name"), "{refused}");
        }
        let lock = cloned.clone.as_path().join(".git/refs/heads/feat.lock");
        fs::write(&lock, "").unwrap();
        let refused = cloned.branch("feat", Taking::OnBranch).unwrap_err();
        assert!(refused.starts_with("git worktree add: "), "{refused}");
        assert_eq!(fs::read_dir(&cloned.worktrees).unwrap().count(), 0);
    }

    #[test]
    fn a_fork_s_pull_request_tracks_the_fork_and_never_takes_the_clone_s_own_main() {
        let cloned = Cloned::new();
        let set = |key: &str, value: &str| {
            assert!(git(&cloned.clone, &["config", key, value]).is_some());
        };
        let here = |name: &str| format!("url.{}/{name}.insteadOf", cloned.path.display());
        set("remote.origin.url", "https://github.com/o/n.git");
        set(&here("origin.git"), "https://github.com/o/n.git");
        set(&here("fork.git"), "https://github.com/ana/n.git");
        let fork = ["clone", "-q", "--bare", "origin.git", "fork.git"];
        assert!(git(&cloned.path, &fork).is_some());
        let seed = cloned.path.join("seed");
        for args in [
            &["commit", "-q", "--allow-empty", "-m", "from ana"][..],
            &["push", "-q", "../fork.git", "HEAD:refs/heads/main"],
        ] {
            assert!(git(&seed, args).is_some());
        }
        let tip = git(&seed, &["rev-parse", "HEAD"]);

        let link = Link::parse("https://github.com/o/n/pull/7").unwrap();
        let main = || named_branch(&cloned.clone, "main").unwrap();
        let ana = NameWithOwner::parse("ana", "n").unwrap();
        let head = pull_head(&cloned.clone, &link, main(), &ana).unwrap();
        assert_eq!(
            (head.local.as_str(), head.remote.as_str()),
            ("ana-main", "ana")
        );
        let folder = cloned
            .made(&GitHead::Pull(head), Taking::OnBranch)
            .unwrap()
            .into_folder();
        assert_ne!(folder, cloned.clone);
        assert_eq!(cloned.at(&folder, "HEAD"), tip);
        assert_eq!(cloned.upstream("ana-main"), "refs/remotes/ana/main");
        let again = pull_head(&cloned.clone, &link, main(), &ana).unwrap();
        assert_eq!(again.local.as_str(), "ana-main");

        let own = pull_head(&cloned.clone, &link, main(), link.name_with_owner()).unwrap();
        assert_eq!(
            (own.local.as_str(), own.remote.as_str()),
            ("main", "origin")
        );
        let other = Link::parse("https://github.com/else/where/pull/7").unwrap();
        let refused = pull_head(&cloned.clone, &other, main(), other.name_with_owner());
        assert!(refused.unwrap_err().contains("a remote of"));
    }

    #[test]
    fn a_pull_request_s_local_branch_is_set_to_track_its_head() {
        let cloned = Cloned::new();
        cloned.pushed("feat");
        let untracked = ["branch", "--no-track", "feat", "origin/main"];
        assert!(git(&cloned.clone, &untracked).is_some());
        let feat = named_branch(&cloned.clone, "feat").unwrap();
        let head = GitHead::Pull(PullHead {
            local: feat.clone(),
            remote: ORIGIN.to_owned(),
            upstream: feat,
        });
        cloned.made(&head, Taking::OnBranch).unwrap();
        assert_eq!(cloned.upstream("feat"), "refs/remotes/origin/feat");
    }

    #[test]
    fn gh_says_a_pull_request_s_head_unless_its_repository_is_gone() {
        let said = br#"{"headRefName":"main","headRepository":{"id":"R","name":"n"},
            "headRepositoryOwner":{"id":"U","login":"ana"}}"#;
        let ana = NameWithOwner::parse("ana", "n").unwrap();
        assert_eq!(head_said(said), Ok(("main".to_owned(), ana)));
        let gone = br#"{"headRefName":"main","headRepository":null,"headRepositoryOwner":null}"#;
        assert_eq!(
            head_said(gone),
            Err("the repository of its head branch is gone".to_owned())
        );
    }

    #[test]
    fn found_stops_at_first_local_origin_and_skips_away_sessions_when_local_matches() {
        let mut probed = Vec::new();
        let sessions = [
            worked("/away-origin", None, false),
            worked("/local-miss", None, true),
            worked("/local-origin", None, true),
            worked("/local-after", None, true),
            worked("/away-after", None, false),
        ];
        let result = found(&link(), &sessions, |dir| {
            probed.push(dir.as_str().to_owned());
            match dir.as_str() {
                "/away-origin" | "/local-origin" | "/local-after" => Some(by_wt(Remote::Origin)),
                _ => None,
            }
        });
        assert_eq!(result, Some(Found::InClone(2, root())));
        assert_eq!(probed, ["/local-miss", "/local-origin"]);

        let mut probed = Vec::new();
        let local_other = [
            worked("/away-origin", None, false),
            worked("/local-other-first", None, true),
            worked("/local-other-second", None, true),
            worked("/away-after", None, false),
        ];
        let result = found(&link(), &local_other, |dir| {
            probed.push(dir.as_str().to_owned());
            match dir.as_str() {
                "/away-origin" => Some(by_wt(Remote::Origin)),
                "/local-other-first" | "/local-other-second" => Some(by_wt(Remote::Other)),
                _ => None,
            }
        });
        assert_eq!(result, Some(Found::InClone(1, root())));
        assert_eq!(probed, ["/local-other-first", "/local-other-second"]);

        let mut probed = Vec::new();
        let away_only = [
            worked("/local-miss", None, true),
            worked("/away-other", None, false),
            worked("/away-origin", None, false),
            worked("/away-never-probed", None, false),
        ];
        let result = found(&link(), &away_only, |dir| {
            probed.push(dir.as_str().to_owned());
            match dir.as_str() {
                "/away-other" => Some(by_wt(Remote::Other)),
                "/away-origin" | "/away-never-probed" => Some(by_wt(Remote::Origin)),
                _ => None,
            }
        });
        assert_eq!(result, Some(Found::InClone(2, root())));
        assert_eq!(probed, ["/local-miss", "/away-other", "/away-origin"]);
    }

    #[test]
    fn filesystem_precheck_skips_git_for_non_git_and_missing_dirs_while_resolving_all_layouts() {
        let scratch = tempfile::tempdir().unwrap();
        let path = fs::canonicalize(scratch.path()).unwrap();
        let plain = path.join("plain/nested/deep");
        fs::create_dir_all(&plain).unwrap();
        let sibling = path.join("plain/nested/sibling");
        fs::create_dir_all(&sibling).unwrap();
        let missing = path.join("does-not-exist");
        let dangling = path.join("plain/dangling");
        std::os::unix::fs::symlink(path.join("no-such-target"), &dangling).unwrap();

        let mut ancestors = GitAncestors::default();
        let spawns = AtomicUsize::new(0);
        for candidate in [&plain, &sibling, &missing, &dangling] {
            let dir = directory(candidate.to_str().unwrap());
            let result = read_remotes_with(&dir, &mut ancestors, |_git| {
                spawns.fetch_add(1, Ordering::SeqCst);
                Remotes::Listed("remote.origin.url git@github.com:o/n.git\n".to_owned())
            });
            assert_eq!(result, Remotes::Unlisted, "{}", candidate.display());
        }
        assert_eq!(spawns.load(Ordering::SeqCst), 0);

        let regular_file = path.join("plain/regular-file");
        fs::write(&regular_file, "not a directory").unwrap();
        assert!(matches!(
            remotes_in(&directory(regular_file.to_str().unwrap())),
            Remotes::Unsaid(_)
        ));
        let under_file = regular_file.join("child");
        assert!(matches!(
            remotes_in(&directory(under_file.to_str().unwrap())),
            Remotes::Unsaid(_)
        ));

        let url = "git@github.com:cashubtc/cdk.git";
        let expected = format!("remote.origin.url {url}\n");

        let standard = path.join("standard");
        assert!(git(&path, &["init", "-q", "standard"]).is_some());
        assert!(git(&standard, &["remote", "add", "origin", url]).is_some());
        assert!(git(&standard, &["commit", "-q", "--allow-empty", "-m", "init"]).is_some());
        let nested = standard.join("src/sub");
        fs::create_dir_all(&nested).unwrap();
        assert_eq!(
            remotes_in(&directory(standard.to_str().unwrap())),
            Remotes::Listed(expected.clone())
        );
        assert_eq!(
            remotes_in(&directory(nested.to_str().unwrap())),
            Remotes::Listed(expected.clone())
        );

        let symlink_to_nested = path.join("plain/symlink-to-nested");
        std::os::unix::fs::symlink(&nested, &symlink_to_nested).unwrap();
        assert_eq!(
            remotes_in(&directory(symlink_to_nested.to_str().unwrap())),
            Remotes::Listed(expected.clone())
        );

        let linked = path.join("linked-wt");
        assert!(
            git(
                &standard,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    "feat",
                    linked.to_str().unwrap()
                ]
            )
            .is_some()
        );
        assert!(linked.join(GIT).is_file());
        let linked_sub = linked.join("inner");
        fs::create_dir_all(&linked_sub).unwrap();
        assert_eq!(
            remotes_in(&directory(linked.to_str().unwrap())),
            Remotes::Listed(expected.clone())
        );
        assert_eq!(
            remotes_in(&directory(linked_sub.to_str().unwrap())),
            Remotes::Listed(expected.clone())
        );

        let bare = path.join("bare.git");
        assert!(git(&path, &["init", "-q", "--bare", "bare.git"]).is_some());
        assert!(git(&bare, &["remote", "add", "origin", url]).is_some());
        assert_eq!(
            remotes_in(&directory(bare.to_str().unwrap())),
            Remotes::InBare(expected)
        );

        let bare_no_config = path.join("bare-no-config.git");
        assert!(git(&path, &["init", "-q", "--bare", "bare-no-config.git"]).is_some());
        fs::remove_file(bare_no_config.join("config")).unwrap();
        let bare_no_config_dir = directory(bare_no_config.to_str().unwrap());
        assert!(ancestors.candidate(&bare_no_config_dir).is_some());
    }

    #[test]
    fn git_dir_env_does_not_leak_remotes_into_plain_dirs() {
        const PROBE: &str = "LUNE_TEST_GIT_DIR_PRECHECK";
        if let Some(plain) = env::var_os(PROBE) {
            let dir = directory(plain.to_str().unwrap());
            let spawns = AtomicUsize::new(0);
            let mut ancestors = GitAncestors::default();
            let result = read_remotes_with(&dir, &mut ancestors, |_git| {
                spawns.fetch_add(1, Ordering::SeqCst);
                Remotes::Listed("remote.origin.url git@github.com:o/n.git\n".to_owned())
            });
            assert_eq!(spawns.load(Ordering::SeqCst), 0);
            assert_eq!(result, Remotes::Unlisted);
            assert_eq!(remotes_in(&dir), Remotes::Unlisted);
            return;
        }
        let scratch = tempfile::tempdir().unwrap();
        let plain = scratch.path().join("plain");
        fs::create_dir(&plain).unwrap();
        let repo = scratch.path().join("repo");
        assert!(git(scratch.path(), &["init", "-q", "repo"]).is_some());
        assert!(
            git(
                &repo,
                &["remote", "add", "origin", "git@github.com:cashubtc/cdk.git"]
            )
            .is_some()
        );
        let name = "links::tests::git_dir_env_does_not_leak_remotes_into_plain_dirs";
        let ran = Command::new(env::current_exe().unwrap())
            .args(["--exact", name])
            .env(PROBE, &plain)
            .env("GIT_DIR", repo.join(GIT))
            .output()
            .unwrap();
        assert!(
            ran.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&ran.stderr)
        );
    }

    #[test]
    fn ssh_hosts_resolves_distinct_hosts_concurrently_and_deduplicates_same_host() {
        let hosts = SshHosts::default();
        let (a_in_tx, a_in_rx) = std::sync::mpsc::channel();
        let (b_in_tx, b_in_rx) = std::sync::mpsc::channel();
        let (first, second) = thread::scope(|scope| {
            let hosts_ref = &hosts;
            let one = scope.spawn(move || {
                hosts_ref.resolve_with("host-a", |_| {
                    a_in_tx.send(()).unwrap();
                    let () = lune_waits::heard("host-b entered lookup concurrently", &b_in_rx);
                    Some("github.com".to_owned())
                })
            });
            let two = scope.spawn(move || {
                hosts_ref.resolve_with("host-b", |_| {
                    b_in_tx.send(()).unwrap();
                    let () = lune_waits::heard("host-a entered lookup concurrently", &a_in_rx);
                    Some("github.com".to_owned())
                })
            });
            (joined(one), joined(two))
        });
        assert_eq!(first.as_deref(), Some("github.com"));
        assert_eq!(second.as_deref(), Some("github.com"));

        let calls = AtomicUsize::new(0);
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (second_tx, second_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let (a, b) = thread::scope(|scope| {
            let hosts_ref = &hosts;
            let calls_ref = &calls;
            let one = scope.spawn(move || {
                hosts_ref.resolve_with("host-same", |_| {
                    calls_ref.fetch_add(1, Ordering::SeqCst);
                    entered_tx.send(()).unwrap();
                    let () = lune_waits::heard("release host-same lookup", &release_rx);
                    Some("github.com".to_owned())
                })
            });
            let () = lune_waits::heard("first host-same lookup entered", &entered_rx);
            let two = scope.spawn(move || {
                second_tx.send(()).unwrap();
                hosts_ref.resolve_with("host-same", |_| {
                    calls_ref.fetch_add(1, Ordering::SeqCst);
                    Some("github.com".to_owned())
                })
            });
            let () = lune_waits::heard("second host-same caller started", &second_rx);
            release_tx.send(()).unwrap();
            (joined(one), joined(two))
        });
        assert_eq!(a.as_deref(), Some("github.com"));
        assert_eq!(b.as_deref(), Some("github.com"));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn parallel_cloned_matches_serial_precedence_and_cancels_after_origin() {
        struct ReleaseOnExit(Arc<AtomicBool>);

        impl Drop for ReleaseOnExit {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
            }
        }

        thread_local! {
            static ORIGIN_WORKER_EXIT: RefCell<Option<ReleaseOnExit>> = const { RefCell::new(None) };
        }

        let serial_cloned = |dirs: &[Dir], probe: &dyn Fn(&Dir) -> Option<Repository>| {
            let mut best: Option<(Remote, usize, Dir)> = None;
            for (at, dir) in dirs.iter().enumerate() {
                if let Some(Repository {
                    by,
                    layout: Layout::Wt(root) | Layout::Git(root),
                }) = probe(dir)
                {
                    if best.as_ref().is_none_or(|(was, _, _)| by < *was) {
                        best = Some((by, at, root));
                    }
                    if by == Remote::Origin {
                        break;
                    }
                }
            }
            best.map(|(_, at, root)| (at, root))
        };

        let dirs: Vec<Dir> = (0..32)
            .map(|idx| directory(&format!("/repo/{idx}")))
            .collect();

        let origin_after_other_serial = |dir: &Dir| match dir.as_str() {
            "/repo/2" => Some(by_wt(Remote::Other)),
            "/repo/10" | "/repo/14" => Some(by_wt(Remote::Origin)),
            _ => None,
        };
        let fourteen_done = AtomicBool::new(false);
        let origin_after_other = |dir: &Dir| match dir.as_str() {
            "/repo/2" => {
                lune_waits::eventually("repo 14 probed before repo 2 finishes", || {
                    fourteen_done.load(Ordering::Acquire).then_some(())
                });
                Some(by_wt(Remote::Other))
            }
            "/repo/10" => {
                lune_waits::eventually("repo 14 probed before repo 10 finishes", || {
                    fourteen_done.load(Ordering::Acquire).then_some(())
                });
                Some(by_wt(Remote::Origin))
            }
            "/repo/14" => {
                fourteen_done.store(true, Ordering::Release);
                Some(by_wt(Remote::Origin))
            }
            _ => None,
        };
        assert_eq!(
            cloned(&dirs, origin_after_other),
            serial_cloned(&dirs, &origin_after_other_serial)
        );
        assert_eq!(cloned(&dirs, origin_after_other_serial), Some((10, root())));

        let only_other_serial = |dir: &Dir| match dir.as_str() {
            "/repo/3" | "/repo/7" => Some(by_wt(Remote::Other)),
            "/repo/1" => Some(BY_BARE_ELSEWHERE),
            "/repo/5" => Some(BY_GIT),
            _ => None,
        };
        let seven_done = AtomicBool::new(false);
        let only_other = |dir: &Dir| match dir.as_str() {
            "/repo/3" => {
                lune_waits::eventually("repo 7 probed before repo 3 finishes", || {
                    seven_done.load(Ordering::Acquire).then_some(())
                });
                Some(by_wt(Remote::Other))
            }
            "/repo/7" => {
                seven_done.store(true, Ordering::Release);
                Some(by_wt(Remote::Other))
            }
            "/repo/1" => Some(BY_BARE_ELSEWHERE),
            "/repo/5" => Some(BY_GIT),
            _ => None,
        };
        assert_eq!(
            cloned(&dirs, only_other),
            serial_cloned(&dirs, &only_other_serial)
        );
        assert_eq!(cloned(&dirs, only_other_serial), Some((3, root())));

        let all_miss = |dir: &Dir| match dir.as_str() {
            "/repo/1" => Some(BY_BARE_ELSEWHERE),
            "/repo/4" => Some(UNSAID),
            _ => None,
        };
        assert_eq!(cloned(&dirs, all_miss), None);

        let many: Vec<Dir> = (0..200)
            .map(|idx| directory(&format!("/many/{idx}")))
            .collect();
        let probed = AtomicUsize::new(0);
        let origin_worker_exited = Arc::new(AtomicBool::new(false));
        let winner = cloned(&many, |dir| {
            probed.fetch_add(1, Ordering::SeqCst);
            if dir.as_str() == "/many/0" {
                ORIGIN_WORKER_EXIT.with(|slot| {
                    *slot.borrow_mut() = Some(ReleaseOnExit(Arc::clone(&origin_worker_exited)));
                });
                Some(by_wt(Remote::Origin))
            } else if ORIGIN_WORKER_EXIT.with(|slot| slot.borrow().is_some()) {
                origin_worker_exited.store(true, Ordering::Release);
                None
            } else {
                lune_waits::eventually("many 0 worker exited after recording origin", || {
                    origin_worker_exited.load(Ordering::Acquire).then_some(())
                });
                None
            }
        });
        ORIGIN_WORKER_EXIT.with(|slot| *slot.borrow_mut() = None);
        assert_eq!(winner, Some((0, root())));
        assert!(
            probed.load(Ordering::SeqCst) <= CLONE_PROBE_WORKERS_MAX,
            "expected queued probes after early origin match to be skipped, got {}",
            probed.load(Ordering::SeqCst)
        );
    }

    #[test]
    fn clone_from_deduplicates_seen_dirs_and_merges_no_clone_diagnostics() {
        let scratch = tempfile::tempdir().unwrap();
        let path = fs::canonicalize(scratch.path()).unwrap();
        let bare = path.join("cdk.git");
        assert!(git(&path, &["init", "-q", "--bare", "cdk.git"]).is_some());
        assert!(
            git(
                &bare,
                &["remote", "add", "origin", "git@github.com:cashubtc/cdk.git"]
            )
            .is_some()
        );
        let bare_dir = directory(bare.to_str().unwrap());
        let plain = path.join("plain");
        fs::create_dir(&plain).unwrap();
        let plain_dir = directory(plain.to_str().unwrap());
        let seen_before = directory("/already-checked");

        let mut seen = HashMap::new();
        seen.insert(seen_before.clone(), Looked::NotOf);
        let mut ancestors = GitAncestors::default();
        let hosts = SshHosts::default();
        let dirs = vec![
            seen_before,
            plain_dir.clone(),
            bare_dir.clone(),
            bare_dir.clone(),
        ];

        let winner = clone_from(&dirs, &link(), &mut seen, &mut ancestors, &hosts);
        assert_eq!(winner, None);
        assert_eq!(seen.get(&plain_dir), Some(&Looked::NotOf));
        assert!(matches!(
            no_clone(&link(), &seen),
            Unready::Failed(message) if message.contains(bare_dir.as_str())
        ));
    }

    #[test]
    fn mixed_500_zoxide_fixture_avoids_non_git_spawns_and_finds_target_clone() {
        let scratch = tempfile::tempdir().unwrap();
        let path = fs::canonicalize(scratch.path()).unwrap();

        let template = path.join("template");
        assert!(git(&path, &["init", "-q", "template"]).is_some());
        let template_git = template.join(GIT);

        let mut dirs = Vec::with_capacity(500);
        for idx in 0..350 {
            let plain = path.join(format!("plain-{idx:03}"));
            fs::create_dir(&plain).unwrap();
            dirs.push(directory(plain.to_str().unwrap()));
        }
        for idx in 0..100 {
            let missing = path.join(format!("missing-{idx:03}"));
            dirs.push(directory(missing.to_str().unwrap()));
        }
        for idx in 0..49 {
            let repo = path.join(format!("repo-{idx:02}"));
            let git_dir = repo.join(GIT);
            fs::create_dir_all(git_dir.join("objects")).unwrap();
            fs::create_dir_all(git_dir.join("refs/heads")).unwrap();
            fs::copy(template_git.join("HEAD"), git_dir.join("HEAD")).unwrap();
            fs::write(
                git_dir.join("config"),
                format!(
                    "[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = false\n\
                     [remote \"origin\"]\n\turl = git@github.com:other/repo-{idx:02}.git\n"
                ),
            )
            .unwrap();
            dirs.push(directory(repo.to_str().unwrap()));
        }
        let target = path.join("target-cdk");
        assert!(git(&path, &["init", "-q", "target-cdk"]).is_some());
        assert!(
            git(
                &target,
                &["remote", "add", "origin", "git@github.com:cashubtc/cdk.git"]
            )
            .is_some()
        );
        let target_dir = directory(target.to_str().unwrap());
        dirs.push(target_dir.clone());
        assert_eq!(dirs.len(), 500);

        let precheck_non_git_spawns = AtomicUsize::new(0);
        let mut check_ancestors = GitAncestors::default();
        for dir in &dirs[..450] {
            let result = read_remotes_with(dir, &mut check_ancestors, |_git| {
                precheck_non_git_spawns.fetch_add(1, Ordering::Relaxed);
                Remotes::Unlisted
            });
            assert_eq!(result, Remotes::Unlisted);
        }
        assert_eq!(
            precheck_non_git_spawns.load(Ordering::Relaxed),
            0,
            "non-git and missing directories must spawn zero git processes"
        );

        let parallel_spawns = AtomicUsize::new(0);
        let mut ancestors = GitAncestors::default();
        let mut candidates = Vec::new();
        for dir in &dirs {
            if let Some(candidate) = ancestors.candidate(dir) {
                candidates.push(candidate);
            }
        }
        assert_eq!(candidates.len(), 50);
        let Probed { winner: found, .. } = probe_candidates(&candidates, |candidate| {
            let remotes = read_remotes_candidate(*candidate, |mut git| {
                parallel_spawns.fetch_add(1, Ordering::Relaxed);
                git.args(["--get-regexp", REMOTE_URL_KEYS]);
                Remotes::of(git.run(ANSWER))
            });
            let looked = repository_of_remotes(candidate.dir(), remotes, &link(), ssh_host);
            (looked.repository().cloned(), ())
        });
        assert_eq!(found, Some((49, target_dir.clone())));
        assert_eq!(parallel_spawns.load(Ordering::Relaxed), 50);

        let mut seen = HashMap::new();
        let mut clone_ancestors = GitAncestors::default();
        let hosts = SshHosts::default();
        let cloned_winner = clone_from(&dirs, &link(), &mut seen, &mut clone_ancestors, &hosts);
        assert_eq!(cloned_winner, Some((target_dir.clone(), target_dir)));
    }
}

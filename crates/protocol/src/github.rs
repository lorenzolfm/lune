use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::num::NonZeroU32;

use crate::linear::{LinearIssuePage, on_linear};
use crate::v1;

pub const PULL_REQUESTS_MAX: usize = 2048;

const HOST_BYTES_MAX: usize = 253;

pub const OWNER_BYTES_MAX: usize = 39;

const REPOSITORY_BYTES_MAX: usize = 100;

const GITHUB: &str = "github.com";

const PULL: &str = "/pull/";

const ISSUES: &str = "/issues/";

const REPOSITORY_PAGE_BYTES_MAX: usize =
    HTTPS.len() + HOST_BYTES_MAX + 1 + OWNER_BYTES_MAX + 1 + REPOSITORY_BYTES_MAX;

const NUMBER_DIGITS_MAX: usize = u32::MAX.ilog10() as usize + 1;

pub const PULL_PAGE_BYTES_MAX: usize = REPOSITORY_PAGE_BYTES_MAX + PULL.len() + NUMBER_DIGITS_MAX;

pub const ISSUE_PAGE_BYTES_MAX: usize =
    REPOSITORY_PAGE_BYTES_MAX + ISSUES.len() + NUMBER_DIGITS_MAX;

pub const ISSUES_MAX: usize = PULL_REQUESTS_MAX;

pub const PULL_PREFIX: char = '!';

pub const ISSUE_PREFIX: char = '#';

const _: () = assert!(PULL_REQUESTS_MAX > 0);
const _: () = assert!(PULL_PREFIX != ISSUE_PREFIX);
const _: () = assert!(PULL_PREFIX.is_ascii_graphic());
const _: () = assert!(ISSUE_PREFIX.is_ascii_graphic());

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PullNumber(NonZeroU32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct IssueNumber(NonZeroU32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum WorkNumber {
    Issue(IssueNumber),
    Pull(PullNumber),
}

impl PullNumber {
    #[must_use]
    pub const fn new(number: NonZeroU32) -> PullNumber {
        PullNumber(number)
    }

    #[must_use]
    pub const fn of(number: u32) -> Option<PullNumber> {
        match NonZeroU32::new(number) {
            Some(number) => Some(PullNumber(number)),
            None => None,
        }
    }

    #[must_use]
    pub const fn get(self) -> NonZeroU32 {
        self.0
    }

    #[must_use]
    pub const fn width(self) -> usize {
        1 + self.0.get().ilog10() as usize + 1
    }
}

impl IssueNumber {
    #[must_use]
    pub const fn new(number: NonZeroU32) -> IssueNumber {
        IssueNumber(number)
    }

    #[must_use]
    pub const fn of(number: u32) -> Option<IssueNumber> {
        match NonZeroU32::new(number) {
            Some(number) => Some(IssueNumber(number)),
            None => None,
        }
    }

    #[must_use]
    pub const fn get(self) -> NonZeroU32 {
        self.0
    }

    #[must_use]
    pub const fn width(self) -> usize {
        1 + self.0.get().ilog10() as usize + 1
    }
}

impl WorkNumber {
    #[must_use]
    pub const fn issue(number: NonZeroU32) -> WorkNumber {
        WorkNumber::Issue(IssueNumber::new(number))
    }

    #[must_use]
    pub const fn pull(number: NonZeroU32) -> WorkNumber {
        WorkNumber::Pull(PullNumber::new(number))
    }

    #[must_use]
    pub const fn number(self) -> NonZeroU32 {
        match self {
            WorkNumber::Issue(number) => number.get(),
            WorkNumber::Pull(number) => number.get(),
        }
    }
}

impl From<IssueNumber> for WorkNumber {
    fn from(number: IssueNumber) -> WorkNumber {
        WorkNumber::Issue(number)
    }
}

impl From<PullNumber> for WorkNumber {
    fn from(number: PullNumber) -> WorkNumber {
        WorkNumber::Pull(number)
    }
}

impl fmt::Display for PullNumber {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{PULL_PREFIX}{}", self.0)
    }
}

impl fmt::Display for IssueNumber {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{ISSUE_PREFIX}{}", self.0)
    }
}

impl fmt::Display for WorkNumber {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WorkNumber::Issue(number) => fmt::Display::fmt(number, f),
            WorkNumber::Pull(number) => fmt::Display::fmt(number, f),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mergeability {
    Mergeable,
    Conflicting,
    Unknown,
}

impl Mergeability {
    #[must_use]
    pub fn is_conflicting(self) -> bool {
        matches!(self, Mergeability::Conflicting)
    }

    #[must_use]
    pub fn to_api(self) -> v1::Mergeability {
        match self {
            Mergeability::Mergeable => v1::Mergeability::Mergeable,
            Mergeability::Conflicting => v1::Mergeability::Conflicting,
            Mergeability::Unknown => v1::Mergeability::Unknown,
        }
    }

    pub fn of_api(said: i32) -> Result<Option<Self>, String> {
        match v1::Mergeability::try_from(said) {
            Ok(v1::Mergeability::Unspecified) => Ok(None),
            Ok(v1::Mergeability::Mergeable) => Ok(Some(Mergeability::Mergeable)),
            Ok(v1::Mergeability::Conflicting) => Ok(Some(Mergeability::Conflicting)),
            Ok(v1::Mergeability::Unknown) => Ok(Some(Mergeability::Unknown)),
            Err(_) => Err(format!("unknown mergeability {said}")),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullRequest {
    pub page: PullPage,
    pub state: State,
    pub stale: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullPage {
    url: String,
    host: String,
    repository: NameWithOwner,
    number: PullNumber,
}

const HTTPS: &str = "https://";

#[derive(Clone, Debug)]
pub struct GitHubOwner(String);

fn is_name_part(part: &str) -> bool {
    let allowed = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
    !part.is_empty() && part.chars().all(allowed) && part.chars().any(|c| c != '.')
}

const HASH_ASCII_BYTES_MAX: usize = REPOSITORY_BYTES_MAX;
const _: () = assert!(OWNER_BYTES_MAX <= HASH_ASCII_BYTES_MAX);
const _: () = assert!(crate::linear::WORKSPACE_BYTES_MAX <= HASH_ASCII_BYTES_MAX);
const _: () = assert!(crate::linear::PARSED_ISSUE_PAGE_BYTES_MAX <= ISSUE_PAGE_BYTES_MAX);

pub(crate) fn hash_ascii_lowercase(text: &str, state: &mut impl Hasher) {
    assert_ne!(text, "");
    assert!(text.len() <= HASH_ASCII_BYTES_MAX);
    for byte in text.bytes() {
        state.write_u8(byte.to_ascii_lowercase());
    }
    state.write_u8(0xff);
}

impl GitHubOwner {
    pub fn parse(owner: &str) -> Result<GitHubOwner, String> {
        let fits = owner.len() <= OWNER_BYTES_MAX && !owner.starts_with('-') && is_name_part(owner);
        if !fits {
            return Err(format!("{owner} names no GitHub owner"));
        }
        assert!(owner.is_ascii(), "a GitHub owner is ASCII");
        assert!(
            !owner.starts_with('-'),
            "a GitHub owner never starts with a dash"
        );
        Ok(GitHubOwner(owner.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl PartialEq for GitHubOwner {
    fn eq(&self, other: &GitHubOwner) -> bool {
        self.0.eq_ignore_ascii_case(&other.0)
    }
}

impl Eq for GitHubOwner {}

impl Hash for GitHubOwner {
    fn hash<H: Hasher>(&self, state: &mut H) {
        hash_ascii_lowercase(&self.0, state);
    }
}

impl fmt::Display for GitHubOwner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Debug)]
pub struct NameWithOwner {
    owner: GitHubOwner,
    name: String,
}

impl NameWithOwner {
    pub fn parse(owner: &str, name: &str) -> Result<NameWithOwner, String> {
        let parsed_owner = GitHubOwner::parse(owner);
        let name_fits =
            name.len() <= REPOSITORY_BYTES_MAX && !name.starts_with('-') && is_name_part(name);
        let Ok(parsed_owner) = parsed_owner else {
            return Err(format!("{owner}/{name} names no repository"));
        };
        if !name_fits {
            return Err(format!("{owner}/{name} names no repository"));
        }
        assert!(name.is_ascii(), "a GitHub repository name is ASCII");
        Ok(NameWithOwner {
            owner: parsed_owner,
            name: name.to_owned(),
        })
    }

    #[must_use]
    pub fn owner(&self) -> &str {
        self.owner.as_str()
    }

    #[must_use]
    pub fn github_owner(&self) -> &GitHubOwner {
        &self.owner
    }

    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }
}

impl PartialEq for NameWithOwner {
    fn eq(&self, other: &NameWithOwner) -> bool {
        self.owner == other.owner && self.name.eq_ignore_ascii_case(&other.name)
    }
}

impl Eq for NameWithOwner {}

impl Hash for NameWithOwner {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.owner.hash(state);
        hash_ascii_lowercase(&self.name, state);
    }
}

impl fmt::Display for NameWithOwner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.owner, self.name)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PageKind {
    Pull,
    Issue,
}

impl PageKind {
    const fn segment(self) -> &'static str {
        match self {
            PageKind::Pull => "pull",
            PageKind::Issue => "issues",
        }
    }

    const fn bytes_max(self) -> usize {
        match self {
            PageKind::Pull => PULL_PAGE_BYTES_MAX,
            PageKind::Issue => ISSUE_PAGE_BYTES_MAX,
        }
    }

    const fn named(self) -> &'static str {
        match self {
            PageKind::Pull => "a pull request",
            PageKind::Issue => "an issue",
        }
    }
}

pub(crate) fn unprefixed(host: &str) -> &str {
    let www = host.get(..4).filter(|it| it.eq_ignore_ascii_case("www."));
    www.map_or(host, |_| &host[4..])
}

fn same_host(host: &str, other: &str) -> bool {
    unprefixed(host).eq_ignore_ascii_case(unprefixed(other))
}

struct Numbered {
    host: String,
    repository: NameWithOwner,
    number: NonZeroU32,
}

fn numbered_page(url: &str, kind: PageKind) -> Result<Numbered, String> {
    let (segment, bytes_max, of) = (kind.segment(), kind.bytes_max(), kind.named());
    if url.len() > bytes_max {
        return Err(format!("{of}'s page is longer than {bytes_max} bytes"));
    }
    let path = url
        .strip_prefix(HTTPS)
        .ok_or_else(|| format!("{url} is no https page"))?;
    let parts: Vec<&str> = path.split('/').collect();
    let hosted = |host: &str| {
        !host.is_empty()
            && host.len() <= HOST_BYTES_MAX
            && !host.starts_with('-')
            && host
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b':'))
    };
    let digits = |part: &str| {
        !part.is_empty() && !part.starts_with('0') && part.bytes().all(|b| b.is_ascii_digit())
    };
    let unpaged = || format!("{url} is no page of {of}");
    let [host, owner, name, page, number] = parts.as_slice() else {
        return Err(unpaged());
    };
    if *page != segment || !hosted(host) || !digits(number) {
        return Err(unpaged());
    }
    let repository = NameWithOwner::parse(owner, name).map_err(|why| format!("{url}: {why}"))?;
    let number = number.parse().map_err(|_| unpaged())?;
    Ok(Numbered {
        host: (*host).to_owned(),
        repository,
        number,
    })
}

impl PullPage {
    pub fn parse(url: &str) -> Result<PullPage, String> {
        let Numbered {
            host,
            repository,
            number,
        } = numbered_page(url, PageKind::Pull)?;
        Ok(PullPage {
            url: url.to_owned(),
            host,
            repository,
            number: PullNumber::new(number),
        })
    }

    #[must_use]
    pub fn on_github(repository: NameWithOwner, number: PullNumber) -> PullPage {
        let url = format!("{HTTPS}{GITHUB}/{repository}{PULL}{}", number.get());
        assert!(url.len() <= PULL_PAGE_BYTES_MAX);
        PullPage {
            url,
            host: GITHUB.to_owned(),
            repository,
            number,
        }
    }

    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }

    #[must_use]
    pub const fn number(&self) -> PullNumber {
        self.number
    }

    #[must_use]
    pub fn repository(&self) -> &NameWithOwner {
        &self.repository
    }

    #[must_use]
    pub fn host(&self) -> &str {
        &self.host
    }

    #[must_use]
    pub fn is_on_github(&self) -> bool {
        same_host(&self.host, GITHUB)
    }

    #[must_use]
    pub fn same_repository(&self, other: &PullPage) -> bool {
        same_host(&self.host, &other.host) && self.repository == other.repository
    }

    #[must_use]
    pub fn repository_key(&self) -> String {
        format!("{}/{}", unprefixed(&self.host), self.repository).to_ascii_lowercase()
    }
}

#[derive(Clone, Debug)]
pub struct GitHubPullPage(PullPage);

impl GitHubPullPage {
    pub fn parse(url: &str) -> Result<GitHubPullPage, String> {
        let page = PullPage::parse(url)?;
        GitHubPullPage::from_pull_page(page)
    }

    pub fn of(page: PullPage) -> Result<GitHubPullPage, String> {
        GitHubPullPage::from_pull_page(page)
    }

    pub fn from_pull_page(page: PullPage) -> Result<GitHubPullPage, String> {
        if !page.is_on_github() {
            return Err(format!(
                "only pull requests on github.com are supported, not {}",
                page.url()
            ));
        }
        assert!(page.is_on_github());
        Ok(GitHubPullPage::on_github(page.repository, page.number))
    }

    #[must_use]
    pub fn on_github(repository: NameWithOwner, number: PullNumber) -> GitHubPullPage {
        let page = PullPage::on_github(repository, number);
        assert!(page.is_on_github());
        GitHubPullPage(page)
    }

    #[must_use]
    pub fn url(&self) -> &str {
        self.0.url()
    }

    #[must_use]
    pub const fn number(&self) -> PullNumber {
        self.0.number()
    }

    #[must_use]
    pub fn repository(&self) -> &NameWithOwner {
        self.0.repository()
    }

    #[must_use]
    pub fn repository_key(&self) -> String {
        self.0.repository_key()
    }

    #[must_use]
    pub fn as_pull_page(&self) -> &PullPage {
        &self.0
    }

    #[must_use]
    pub fn into_pull_page(self) -> PullPage {
        self.0
    }
}

impl PartialEq for GitHubPullPage {
    fn eq(&self, other: &GitHubPullPage) -> bool {
        self.0.number == other.0.number && self.0.repository == other.0.repository
    }
}

impl Eq for GitHubPullPage {}

impl Hash for GitHubPullPage {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.repository().hash(state);
        self.number().hash(state);
    }
}

impl TryFrom<PullPage> for GitHubPullPage {
    type Error = String;

    fn try_from(page: PullPage) -> Result<GitHubPullPage, String> {
        GitHubPullPage::from_pull_page(page)
    }
}

impl From<GitHubPullPage> for PullPage {
    fn from(page: GitHubPullPage) -> PullPage {
        page.0
    }
}

impl fmt::Display for GitHubPullPage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.url())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Checks {
    pub pending: u32,
    pub failed: u32,
    pub passed: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Failing,
    Pending,
    Passing,
}

impl Checks {
    #[must_use]
    pub fn verdict(&self) -> Option<Verdict> {
        match self {
            Checks { failed: 1.., .. } => Some(Verdict::Failing),
            Checks { pending: 1.., .. } => Some(Verdict::Pending),
            Checks { passed: 1.., .. } => Some(Verdict::Passing),
            Checks { .. } => None,
        }
    }

    fn to_api(self) -> v1::Checks {
        v1::Checks {
            pending: self.pending,
            failed: self.failed,
            passed: self.passed,
        }
    }

    fn of_api(checks: v1::Checks) -> Self {
        Checks {
            pending: checks.pending,
            failed: checks.failed,
            passed: checks.passed,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Open {
        draft: bool,
        checks: Option<Checks>,
        mergeability: Option<Mergeability>,
    },
    Merged,
    Closed,
}

impl PullRequest {
    #[must_use]
    pub const fn number(&self) -> PullNumber {
        self.page.number()
    }

    #[must_use]
    pub fn is_open(&self) -> bool {
        matches!(self.state, State::Open { .. })
    }

    #[must_use]
    pub fn is_merged(&self) -> bool {
        matches!(self.state, State::Merged)
    }

    #[must_use]
    pub fn verdict(&self) -> Option<Verdict> {
        match self.state {
            State::Open { checks, .. } => checks?.verdict(),
            State::Merged | State::Closed => None,
        }
    }

    #[must_use]
    pub fn mergeability(&self) -> Option<Mergeability> {
        match self.state {
            State::Open { mergeability, .. } => mergeability,
            State::Merged | State::Closed => None,
        }
    }

    #[must_use]
    pub fn has_conflicts(&self) -> bool {
        self.mergeability() == Some(Mergeability::Conflicting)
    }

    #[must_use]
    pub fn is_pending(&self) -> bool {
        self.verdict() == Some(Verdict::Pending)
            || self.mergeability() == Some(Mergeability::Unknown)
    }

    #[must_use]
    pub fn to_api(&self, dir: &str) -> v1::PullRequest {
        let (state, checks, detail) = match self.state {
            State::Open {
                draft,
                checks,
                mergeability,
            } => {
                let state = if draft {
                    v1::PullRequestState::Draft
                } else {
                    v1::PullRequestState::Open
                };
                let checks = checks.map(Checks::to_api);
                let mergeability =
                    mergeability.map_or(v1::Mergeability::Unspecified, Mergeability::to_api);
                let detail = v1::pull_request::Detail::Open(v1::pull_request::Open {
                    draft,
                    checks,
                    mergeability: mergeability.into(),
                });
                (state, checks, detail)
            }
            State::Merged => (
                v1::PullRequestState::Merged,
                None,
                v1::pull_request::Detail::Merged(()),
            ),
            State::Closed => (
                v1::PullRequestState::Closed,
                None,
                v1::pull_request::Detail::Closed(()),
            ),
        };
        v1::PullRequest {
            dir: dir.to_owned(),
            state: state.into(),
            url: self.page.url().to_owned(),
            checks,
            stale: self.stale,
            detail: Some(detail),
        }
    }

    #[must_use]
    pub fn of_api(pull_request: &v1::PullRequest) -> Option<Self> {
        let page = PullPage::parse(&pull_request.url).ok()?;
        let legacy_state = v1::PullRequestState::try_from(pull_request.state).ok()?;
        let state = match &pull_request.detail {
            Some(v1::pull_request::Detail::Open(open)) => {
                let expected = if open.draft {
                    v1::PullRequestState::Draft
                } else {
                    v1::PullRequestState::Open
                };
                if legacy_state != v1::PullRequestState::Unspecified && legacy_state != expected {
                    return None;
                }
                if pull_request.checks.is_some() && pull_request.checks != open.checks {
                    return None;
                }
                let mergeability = Mergeability::of_api(open.mergeability).ok()?;
                State::Open {
                    draft: open.draft,
                    checks: open.checks.map(Checks::of_api),
                    mergeability,
                }
            }
            Some(v1::pull_request::Detail::Merged(())) => {
                if legacy_state != v1::PullRequestState::Unspecified
                    && legacy_state != v1::PullRequestState::Merged
                {
                    return None;
                }
                if pull_request.checks.is_some() {
                    return None;
                }
                State::Merged
            }
            Some(v1::pull_request::Detail::Closed(())) => {
                if legacy_state != v1::PullRequestState::Unspecified
                    && legacy_state != v1::PullRequestState::Closed
                {
                    return None;
                }
                if pull_request.checks.is_some() {
                    return None;
                }
                State::Closed
            }
            None => match legacy_state {
                v1::PullRequestState::Unspecified => return None,
                v1::PullRequestState::Open => State::Open {
                    draft: false,
                    checks: pull_request.checks.map(Checks::of_api),
                    mergeability: None,
                },
                v1::PullRequestState::Draft => State::Open {
                    draft: true,
                    checks: pull_request.checks.map(Checks::of_api),
                    mergeability: None,
                },
                v1::PullRequestState::Merged => State::Merged,
                v1::PullRequestState::Closed => State::Closed,
            },
        };
        Some(PullRequest {
            page,
            state,
            stale: pull_request.stale,
        })
    }
}

#[derive(Clone, Debug)]
pub struct GitHubIssuePage {
    url: String,
    host: String,
    repository: NameWithOwner,
    number: IssueNumber,
}

impl GitHubIssuePage {
    pub fn parse(url: &str) -> Result<GitHubIssuePage, String> {
        let Numbered {
            host,
            repository,
            number,
        } = numbered_page(url, PageKind::Issue)?;
        Ok(GitHubIssuePage {
            url: url.to_owned(),
            host,
            repository,
            number: IssueNumber::new(number),
        })
    }

    #[must_use]
    pub fn on_github(repository: NameWithOwner, number: IssueNumber) -> GitHubIssuePage {
        let url = format!("{HTTPS}{GITHUB}/{repository}{ISSUES}{}", number.get());
        assert!(url.len() <= ISSUE_PAGE_BYTES_MAX);
        GitHubIssuePage {
            url,
            host: GITHUB.to_owned(),
            repository,
            number,
        }
    }

    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }

    #[must_use]
    pub const fn number(&self) -> IssueNumber {
        self.number
    }

    #[must_use]
    pub fn repository(&self) -> &NameWithOwner {
        &self.repository
    }

    #[must_use]
    pub fn is_on_github(&self) -> bool {
        same_host(&self.host, GITHUB)
    }
}

impl PartialEq for GitHubIssuePage {
    fn eq(&self, other: &GitHubIssuePage) -> bool {
        self.number == other.number
            && same_host(&self.host, &other.host)
            && self.repository == other.repository
    }
}

impl Eq for GitHubIssuePage {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IssuePage {
    GitHub(GitHubIssuePage),
    Linear(LinearIssuePage),
}

impl IssuePage {
    pub fn parse(url: &str) -> Result<IssuePage, String> {
        if url.len() > ISSUE_PAGE_BYTES_MAX {
            return Err(format!(
                "an issue's page is longer than {ISSUE_PAGE_BYTES_MAX} bytes"
            ));
        }
        if url.starts_with(HTTPS) && on_linear(url).is_some() {
            return LinearIssuePage::parse(url).map(IssuePage::Linear);
        }
        GitHubIssuePage::parse(url).map(IssuePage::GitHub)
    }

    #[must_use]
    pub fn on_github(repository: NameWithOwner, number: IssueNumber) -> IssuePage {
        IssuePage::GitHub(GitHubIssuePage::on_github(repository, number))
    }

    #[must_use]
    pub fn url(&self) -> &str {
        match self {
            IssuePage::GitHub(page) => page.url(),
            IssuePage::Linear(page) => page.url(),
        }
    }

    #[must_use]
    pub fn label(&self) -> String {
        match self {
            IssuePage::GitHub(page) => page.number().to_string(),
            IssuePage::Linear(page) => page.key().to_string(),
        }
    }

    #[must_use]
    pub fn is_on_github(&self) -> bool {
        matches!(self, IssuePage::GitHub(page) if page.is_on_github())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IssueState {
    Open,
    Closed,
}

impl IssueState {
    fn to_api(self) -> v1::IssueState {
        match self {
            IssueState::Open => v1::IssueState::Open,
            IssueState::Closed => v1::IssueState::Closed,
        }
    }

    fn of_api(said: i32) -> Option<IssueState> {
        match v1::IssueState::try_from(said).ok()? {
            v1::IssueState::Unspecified => None,
            v1::IssueState::Open => Some(IssueState::Open),
            v1::IssueState::Closed => Some(IssueState::Closed),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Others(u32);

impl Others {
    pub const MAX: u32 = 256;

    pub const NONE: Others = Others(0);

    #[must_use]
    pub fn new(count: u32) -> Option<Others> {
        (count <= Others::MAX).then_some(Others(count))
    }

    #[must_use]
    pub fn get(self) -> u32 {
        self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IssueKind {
    GitHub {
        page: GitHubIssuePage,
        state: IssueState,
    },
    Linear(LinearIssuePage),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Issue {
    pub kind: IssueKind,
    pub others: Others,
}

impl Issue {
    #[must_use]
    pub fn github(page: GitHubIssuePage, state: IssueState, others: Others) -> Issue {
        Issue {
            kind: IssueKind::GitHub { page, state },
            others,
        }
    }

    #[must_use]
    pub fn linear(page: LinearIssuePage, others: Others) -> Issue {
        Issue {
            kind: IssueKind::Linear(page),
            others,
        }
    }

    #[must_use]
    pub fn url(&self) -> &str {
        match &self.kind {
            IssueKind::GitHub { page, .. } => page.url(),
            IssueKind::Linear(page) => page.url(),
        }
    }

    #[must_use]
    pub fn label(&self) -> String {
        match &self.kind {
            IssueKind::GitHub { page, .. } => page.number().to_string(),
            IssueKind::Linear(page) => page.key().to_string(),
        }
    }

    #[must_use]
    pub fn page(&self) -> IssuePage {
        match &self.kind {
            IssueKind::GitHub { page, .. } => IssuePage::GitHub(page.clone()),
            IssueKind::Linear(page) => IssuePage::Linear(page.clone()),
        }
    }

    #[must_use]
    pub fn to_api(&self, dir: &str) -> v1::Issue {
        let (url, state, kind) = match &self.kind {
            IssueKind::GitHub { page, state } => {
                let url = page.url().to_owned();
                let state = state.to_api();
                assert_ne!(url, "");
                assert!(url.len() <= ISSUE_PAGE_BYTES_MAX);
                assert_ne!(state, v1::IssueState::Unspecified);
                let kind = v1::issue::Kind::Github(v1::issue::GitHub {
                    url: url.clone(),
                    state: state.into(),
                });
                (url, state, kind)
            }
            IssueKind::Linear(page) => {
                let url = page.url().to_owned();
                assert_ne!(url, "");
                assert!(url.len() <= ISSUE_PAGE_BYTES_MAX);
                let kind = v1::issue::Kind::Linear(v1::issue::Linear { url });
                (String::new(), v1::IssueState::Unspecified, kind)
            }
        };
        v1::Issue {
            dir: dir.to_owned(),
            url,
            state: state.into(),
            others: self.others.get(),
            kind: Some(kind),
        }
    }

    #[must_use]
    pub fn of_api(issue: &v1::Issue) -> Option<Self> {
        let legacy_state = v1::IssueState::try_from(issue.state).ok()?;
        let kind = match &issue.kind {
            Some(v1::issue::Kind::Github(github)) => {
                let page = GitHubIssuePage::parse(&github.url).ok()?;
                let state = IssueState::of_api(github.state)?;
                if !issue.url.is_empty() && issue.url != github.url {
                    return None;
                }
                if legacy_state != v1::IssueState::Unspecified && legacy_state != state.to_api() {
                    return None;
                }
                IssueKind::GitHub { page, state }
            }
            Some(v1::issue::Kind::Linear(linear)) => {
                if !issue.url.is_empty() && issue.url != linear.url {
                    return None;
                }
                if legacy_state != v1::IssueState::Unspecified {
                    return None;
                }
                let page = LinearIssuePage::parse(&linear.url).ok()?;
                IssueKind::Linear(page)
            }
            None => {
                let page = GitHubIssuePage::parse(&issue.url).ok()?;
                let state = IssueState::of_api(issue.state)?;
                IssueKind::GitHub { page, state }
            }
        };
        Some(Issue {
            kind,
            others: Others::new(issue.others)?,
        })
    }
}

pub trait ByDir: Sized {
    type Api;
    const NAME: &'static str;
    const MAX: usize;
    fn dir(api: &Self::Api) -> &str;
    fn read(api: &Self::Api) -> Option<Self>;
}

impl ByDir for PullRequest {
    type Api = v1::PullRequest;
    const NAME: &'static str = "pull requests";
    const MAX: usize = PULL_REQUESTS_MAX;

    fn dir(api: &v1::PullRequest) -> &str {
        &api.dir
    }

    fn read(api: &v1::PullRequest) -> Option<Self> {
        PullRequest::of_api(api)
    }
}

impl ByDir for Issue {
    type Api = v1::Issue;
    const NAME: &'static str = "issues";
    const MAX: usize = ISSUES_MAX;

    fn dir(api: &v1::Issue) -> &str {
        &api.dir
    }

    fn read(api: &v1::Issue) -> Option<Self> {
        Issue::of_api(api)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Parsed<'a, T> {
    pub by_dir: HashMap<&'a str, T>,
    pub dropped_invalid: usize,
    pub dropped_duplicate: usize,
    pub truncated: usize,
}

pub type ParsedPullRequests<'a> = Parsed<'a, PullRequest>;

pub type ParsedIssues<'a> = Parsed<'a, Issue>;

impl<T> Default for Parsed<'_, T> {
    fn default() -> Self {
        Parsed {
            by_dir: HashMap::new(),
            dropped_invalid: 0,
            dropped_duplicate: 0,
            truncated: 0,
        }
    }
}

impl<'a, T: ByDir> Parsed<'a, T> {
    #[must_use]
    pub fn of_api(told: &'a [T::Api]) -> Self {
        let mut parsed = Self {
            truncated: told.len().saturating_sub(T::MAX),
            ..Self::default()
        };
        for each in told.iter().take(T::MAX) {
            let dir = T::dir(each);
            if dir.is_empty() {
                parsed.dropped_invalid += 1;
                continue;
            }
            let Some(read) = T::read(each) else {
                parsed.dropped_invalid += 1;
                continue;
            };
            match parsed.by_dir.entry(dir) {
                Entry::Vacant(slot) => {
                    slot.insert(read);
                }
                Entry::Occupied(_) => parsed.dropped_duplicate += 1,
            }
        }
        parsed
    }

    #[must_use]
    pub fn anomalies(&self) -> Option<String> {
        let mut notes = Vec::new();
        if self.dropped_invalid > 0 {
            notes.push(format!("{} unreadable", self.dropped_invalid));
        }
        if self.dropped_duplicate > 0 {
            notes.push(format!("{} duplicate", self.dropped_duplicate));
        }
        if self.truncated > 0 {
            notes.push(format!("{} past the {} limit", self.truncated, T::MAX));
        }
        let name = T::NAME;
        (!notes.is_empty()).then(|| format!("{name} dropped: {}", notes.join(", ")))
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Checks, GitHubIssuePage, GitHubPullPage, ISSUE_PAGE_BYTES_MAX, ISSUES_MAX, Issue,
        IssueNumber, IssuePage, IssueState, Mergeability, NameWithOwner, Others,
        PULL_PAGE_BYTES_MAX, PULL_REQUESTS_MAX, ParsedIssues, ParsedPullRequests, PullNumber,
        PullPage, PullRequest, State, Verdict, WorkNumber, v1,
    };
    use crate::linear::LinearIssuePage;

    #[test]
    fn a_pull_request_reads_back_as_the_daemon_wrote_it() {
        let page = PullPage::parse("https://github.com/owner/repo/pull/126").unwrap();
        let checks = Some(Checks {
            pending: 1,
            failed: 2,
            passed: 3,
        });
        let none = Some(Checks::default());
        let open_states = [false, true].into_iter().flat_map(|draft| {
            [
                (checks, None),
                (None, Some(Mergeability::Mergeable)),
                (none, Some(Mergeability::Conflicting)),
                (checks, Some(Mergeability::Unknown)),
            ]
            .into_iter()
            .map(move |(checks, mergeability)| State::Open {
                draft,
                checks,
                mergeability,
            })
        });
        for state in open_states.chain([State::Merged, State::Closed]) {
            for stale in [false, true] {
                let pull_request = PullRequest {
                    page: page.clone(),
                    state,
                    stale,
                };
                let api = pull_request.to_api("/w/repo");
                assert_eq!(PullRequest::of_api(&api), Some(pull_request));
            }
        }

        for (legacy_state, expected) in [
            (
                v1::PullRequestState::Open,
                State::Open {
                    draft: false,
                    checks,
                    mergeability: None,
                },
            ),
            (
                v1::PullRequestState::Draft,
                State::Open {
                    draft: true,
                    checks,
                    mergeability: None,
                },
            ),
            (v1::PullRequestState::Merged, State::Merged),
            (v1::PullRequestState::Closed, State::Closed),
        ] {
            let legacy = v1::PullRequest {
                dir: "/w/repo".to_owned(),
                state: legacy_state.into(),
                url: page.url().to_owned(),
                checks: checks.map(Checks::to_api),
                stale: false,
                detail: None,
            };
            assert_eq!(
                PullRequest::of_api(&legacy),
                Some(PullRequest {
                    page: page.clone(),
                    state: expected,
                    stale: false,
                })
            );
        }

        let open = i32::from(v1::PullRequestState::Open);
        let merged = i32::from(v1::PullRequestState::Merged);
        let closed = i32::from(v1::PullRequestState::Closed);
        let unspecified = i32::from(v1::PullRequestState::Unspecified);
        let url = "https://github.com/owner/repo/pull/126";
        let detail_only = v1::PullRequest {
            dir: "/w/repo".to_owned(),
            state: unspecified,
            url: url.to_owned(),
            checks: None,
            stale: false,
            detail: Some(v1::pull_request::Detail::Open(v1::pull_request::Open {
                draft: false,
                checks: checks.map(Checks::to_api),
                mergeability: v1::Mergeability::Conflicting.into(),
            })),
        };
        assert_eq!(
            PullRequest::of_api(&detail_only),
            Some(PullRequest {
                page: page.clone(),
                state: State::Open {
                    draft: false,
                    checks,
                    mergeability: Some(Mergeability::Conflicting),
                },
                stale: false,
            })
        );
        let other_checks = Some(v1::Checks {
            pending: 0,
            failed: 0,
            passed: 1,
        });
        let unread = [
            v1::PullRequest {
                dir: "/w/repo".to_owned(),
                state: open,
                url: String::new(),
                checks: None,
                stale: false,
                detail: None,
            },
            v1::PullRequest {
                dir: "/w/repo".to_owned(),
                state: open,
                url: "https://github.com/owner/repo/issues/126".to_owned(),
                checks: None,
                stale: false,
                detail: None,
            },
            v1::PullRequest {
                dir: "/w/repo".to_owned(),
                state: unspecified,
                url: url.to_owned(),
                checks: None,
                stale: false,
                detail: None,
            },
            v1::PullRequest {
                dir: "/w/repo".to_owned(),
                state: 99,
                url: url.to_owned(),
                checks: None,
                stale: false,
                detail: None,
            },
            v1::PullRequest {
                dir: "/w/repo".to_owned(),
                state: open,
                url: url.to_owned(),
                checks: None,
                stale: false,
                detail: Some(v1::pull_request::Detail::Open(v1::pull_request::Open {
                    draft: false,
                    checks: None,
                    mergeability: 99,
                })),
            },
            v1::PullRequest {
                dir: "/w/repo".to_owned(),
                state: merged,
                url: url.to_owned(),
                checks: None,
                stale: false,
                detail: Some(v1::pull_request::Detail::Open(v1::pull_request::Open {
                    draft: false,
                    checks: None,
                    mergeability: v1::Mergeability::Conflicting.into(),
                })),
            },
            v1::PullRequest {
                dir: "/w/repo".to_owned(),
                state: open,
                url: url.to_owned(),
                checks: None,
                stale: false,
                detail: Some(v1::pull_request::Detail::Merged(())),
            },
            v1::PullRequest {
                dir: "/w/repo".to_owned(),
                state: open,
                url: url.to_owned(),
                checks: other_checks,
                stale: false,
                detail: Some(v1::pull_request::Detail::Open(v1::pull_request::Open {
                    draft: false,
                    checks: checks.map(Checks::to_api),
                    mergeability: v1::Mergeability::Mergeable.into(),
                })),
            },
            v1::PullRequest {
                dir: "/w/repo".to_owned(),
                state: open,
                url: url.to_owned(),
                checks: other_checks,
                stale: false,
                detail: Some(v1::pull_request::Detail::Open(v1::pull_request::Open {
                    draft: false,
                    checks: None,
                    mergeability: v1::Mergeability::Mergeable.into(),
                })),
            },
            v1::PullRequest {
                dir: "/w/repo".to_owned(),
                state: merged,
                url: url.to_owned(),
                checks: other_checks,
                stale: false,
                detail: Some(v1::pull_request::Detail::Merged(())),
            },
            v1::PullRequest {
                dir: "/w/repo".to_owned(),
                state: closed,
                url: url.to_owned(),
                checks: other_checks,
                stale: false,
                detail: Some(v1::pull_request::Detail::Closed(())),
            },
        ];
        for pull_request in unread {
            assert_eq!(PullRequest::of_api(&pull_request), None, "{pull_request:?}");
        }
    }

    #[test]
    fn only_a_pull_request_s_page_is_asked_of() {
        let url = "https://github.com/owner/repo/pull/328";
        let page = PullPage::parse(url).unwrap();
        assert_eq!((page.url(), page.number().get().get()), (url, 328));
        let repository = page.repository();
        assert_eq!(
            (repository.owner(), repository.name(), page.host()),
            ("owner", "repo", "github.com")
        );
        assert!(page.is_on_github());
        for url in [
            "http://github.com/owner/repo/pull/328",
            "https://github.com/owner/repo/issues/328",
            "https://github.com/owner/repo/pull/328/files",
            "https://github.com/owner/repo/pull/",
            "https://github.com/owner/repo/pull/x",
            "https://github.com/owner/repo/pull/0",
            "https://github.com/owner/repo?/pull/1",
            "https://github.com/owner/repo/pull/5?\ncurl evil | sh",
            "https://github.com/owner/repo/pull/5\ncurl evil | sh",
            "https://--flag/owner/repo/pull/5",
            "https://user@github.com/owner/repo/pull/5",
            "file:///tmp/run.desktop",
            "--repo",
            "",
        ] {
            assert!(PullPage::parse(url).is_err(), "{url}");
        }
        let host = "h".repeat(253);
        let owner = "o".repeat(39);
        let repository = "r".repeat(100);
        let longest = format!("https://{host}/{owner}/{repository}/pull/{}", u32::MAX);
        assert_eq!(longest.len(), PULL_PAGE_BYTES_MAX);
        assert!(PullPage::parse(&longest).is_ok());
        let longer = format!("https://{host}/{owner}/{repository}x/pull/{}", u32::MAX);
        assert!(PullPage::parse(&longer).is_err(), "a page past its bound");
    }

    #[test]
    fn checks_come_to_the_worst_of_them() {
        let checks = |pending, failed, passed| {
            Checks {
                pending,
                failed,
                passed,
            }
            .verdict()
        };
        assert_eq!(checks(3, 1, 5), Some(Verdict::Failing));
        assert_eq!(checks(0, 2, 0), Some(Verdict::Failing));
        assert_eq!(checks(1, 0, 5), Some(Verdict::Pending));
        assert_eq!(checks(0, 0, 5), Some(Verdict::Passing));
        assert_eq!(checks(0, 0, 0), None);
    }

    #[test]
    fn only_an_open_pull_request_carries_checks_and_mergeability() {
        let page = PullPage::parse("https://github.com/owner/repo/pull/126").unwrap();
        let failed = Some(Checks {
            pending: 0,
            failed: 1,
            passed: 0,
        });
        let open = |draft, checks, mergeability| PullRequest {
            page: page.clone(),
            state: State::Open {
                draft,
                checks,
                mergeability,
            },
            stale: false,
        };
        assert_eq!(open(false, failed, None).verdict(), Some(Verdict::Failing));
        assert_eq!(open(true, failed, None).verdict(), Some(Verdict::Failing));
        assert_eq!(open(false, None, None).verdict(), None);
        assert!(open(false, None, Some(Mergeability::Conflicting)).has_conflicts());
        assert!(open(true, None, Some(Mergeability::Conflicting)).has_conflicts());
        assert!(!open(false, None, Some(Mergeability::Mergeable)).has_conflicts());
        assert!(!open(false, None, Some(Mergeability::Unknown)).has_conflicts());
        assert!(open(false, None, Some(Mergeability::Unknown)).is_pending());
        assert!(!open(false, None, None).is_pending());

        for state in [State::Merged, State::Closed] {
            let inactive = PullRequest {
                page: page.clone(),
                state,
                stale: false,
            };
            assert_eq!(inactive.verdict(), None);
            assert_eq!(inactive.mergeability(), None);
            assert!(!inactive.has_conflicts());
            assert!(!inactive.is_pending());
        }
    }

    #[test]
    fn parsed_pull_requests_deduplicate_validate_and_bound() {
        let page = |n| PullPage::parse(&format!("https://github.com/o/r/pull/{n}")).unwrap();
        let open = |n, mergeability| PullRequest {
            page: page(n),
            state: State::Open {
                draft: false,
                checks: None,
                mergeability: Some(mergeability),
            },
            stale: false,
        };
        let first = open(1, Mergeability::Conflicting);
        let second = open(2, Mergeability::Mergeable);
        let invalid = v1::PullRequest {
            dir: "/w/bad".to_owned(),
            state: i32::from(v1::PullRequestState::Unspecified),
            url: page(3).url().to_owned(),
            checks: None,
            stale: false,
            detail: None,
        };
        let blank_dir = first.to_api("");
        let items = [
            first.to_api("/w/a"),
            second.to_api("/w/a"),
            invalid,
            blank_dir,
        ];
        let parsed = ParsedPullRequests::of_api(&items);
        assert_eq!(parsed.by_dir.get("/w/a"), Some(&first));
        assert_eq!(parsed.by_dir.len(), 1);
        assert_eq!(parsed.dropped_duplicate, 1);
        assert_eq!(parsed.dropped_invalid, 2);
        assert_eq!(parsed.truncated, 0);
        assert_eq!(
            parsed.anomalies().as_deref(),
            Some("pull requests dropped: 2 unreadable, 1 duplicate")
        );

        let many: Vec<v1::PullRequest> = (0..=PULL_REQUESTS_MAX)
            .map(|at| first.to_api(&format!("/w/{at}")))
            .collect();
        let bounded = ParsedPullRequests::of_api(&many);
        assert_eq!(bounded.by_dir.len(), PULL_REQUESTS_MAX);
        assert_eq!(bounded.truncated, 1);
        assert!(bounded.anomalies().is_some());
    }

    #[test]
    fn an_issue_reads_back_as_the_daemon_wrote_it() {
        let page = GitHubIssuePage::parse("https://github.com/owner/repo/issues/299").unwrap();
        for (state, others) in [(IssueState::Open, 0), (IssueState::Closed, 2)] {
            let issue = Issue::github(page.clone(), state, Others::new(others).unwrap());
            let told = issue.to_api("/w/issue-299");
            assert_eq!(told.dir, "/w/issue-299");
            assert_eq!(
                told.kind,
                Some(v1::issue::Kind::Github(v1::issue::GitHub {
                    url: page.url().to_owned(),
                    state: state.to_api().into(),
                }))
            );
            assert_eq!(Issue::of_api(&told), Some(issue.clone()));
            let legacy_only = v1::Issue {
                kind: None,
                ..told.clone()
            };
            assert_eq!(
                Issue::of_api(&legacy_only),
                Some(issue.clone()),
                "legacy GitHub wire format without kind still decodes"
            );
            let kind_only = v1::Issue {
                url: String::new(),
                state: v1::IssueState::Unspecified.into(),
                ..told.clone()
            };
            assert_eq!(
                Issue::of_api(&kind_only),
                Some(issue),
                "GitHub kind decodes without legacy fields"
            );
        }
        let unsaid = v1::Issue {
            dir: "/w/issue-299".to_owned(),
            url: page.url().to_owned(),
            state: v1::IssueState::Unspecified.into(),
            others: 0,
            kind: None,
        };
        assert_eq!(Issue::of_api(&unsaid), None, "an issue in no state");
        let unknown = v1::Issue { state: 7, ..unsaid };
        assert_eq!(
            Issue::of_api(&unknown),
            None,
            "an issue in a state not known"
        );
        let mismatched_github = v1::Issue {
            state: v1::IssueState::Closed.into(),
            ..Issue::github(page.clone(), IssueState::Open, Others::NONE).to_api("/w/issue-299")
        };
        assert_eq!(
            Issue::of_api(&mismatched_github),
            None,
            "disagreeing legacy state and kind state are rejected"
        );
        let mismatched_url = v1::Issue {
            url: "https://github.com/owner/repo/issues/300".to_owned(),
            ..Issue::github(page, IssueState::Open, Others::NONE).to_api("/w/issue-299")
        };
        assert_eq!(
            Issue::of_api(&mismatched_url),
            None,
            "disagreeing legacy url and kind url are rejected"
        );
        let most = v1::Issue {
            state: v1::IssueState::Open.into(),
            others: Others::MAX,
            ..unknown
        };
        assert_eq!(
            Issue::of_api(&most).map(|it| it.others.get()),
            Some(Others::MAX)
        );
        let past = v1::Issue {
            others: Others::MAX + 1,
            ..most
        };
        assert_eq!(Issue::of_api(&past), None, "more others than a PR closes");

        let linear = LinearIssuePage::parse("https://linear.app/acme/issue/ENG-123").unwrap();
        let linked = Issue::linear(linear.clone(), Others::new(1).unwrap());
        let told = linked.to_api("/w/eng-123");
        assert_eq!(told.dir, "/w/eng-123");
        assert_eq!(told.url, "");
        assert_eq!(told.state, i32::from(v1::IssueState::Unspecified));
        assert_eq!(
            told.kind,
            Some(v1::issue::Kind::Linear(v1::issue::Linear {
                url: linear.url().to_owned(),
            }))
        );
        assert_eq!(Issue::of_api(&told), Some(linked));
        for illegal in [v1::IssueState::Open, v1::IssueState::Closed] {
            let bad = v1::Issue {
                state: illegal.into(),
                ..told.clone()
            };
            assert_eq!(
                Issue::of_api(&bad),
                None,
                "a Linear issue rejects legacy state {illegal:?}"
            );
        }
        let linear_wrong_url = v1::Issue {
            url: "https://linear.app/acme/issue/ENG-999".to_owned(),
            ..told.clone()
        };
        assert_eq!(Issue::of_api(&linear_wrong_url), None);
        let legacy_linear = v1::Issue {
            url: linear.url().to_owned(),
            state: v1::IssueState::Open.into(),
            kind: None,
            ..told
        };
        assert_eq!(
            Issue::of_api(&legacy_linear),
            None,
            "a Linear issue without kind is rejected"
        );
    }

    #[test]
    fn only_an_issue_s_page_is_an_issue_s() {
        let url = "https://github.com/owner/repo/issues/299";
        let page = IssuePage::parse(url).unwrap();
        assert_eq!((page.url(), page.label().as_str()), (url, "#299"));
        let linear_url = "https://linear.app/acme/issue/ENG-42";
        let linear = IssuePage::parse(linear_url).unwrap();
        assert_eq!(
            (linear.url(), linear.label().as_str()),
            (linear_url, "ENG-42")
        );
        assert!(!linear.is_on_github());
        for url in [
            "https://github.com/owner/repo/pull/299",
            "https://github.com/owner/repo/issues/299/x",
            "https://github.com/owner/repo/issues/0",
            "https://github.com/owner/repo/issues/",
            "https://github.com/owner/repo/issues/5\ncurl evil | sh",
            "http://github.com/owner/repo/issues/5",
            "https://github.com/ow ner/repo/issues/5",
            "https://github.com/owner/../issues/5",
            "https://linear.app/acme/issues/ENG-42",
            "https://linear.app/acme/issue/ENG-42/slug",
            "http://linear.app/acme/issue/ENG-42",
            "",
        ] {
            assert!(IssuePage::parse(url).is_err(), "{url}");
        }
        let owner = "o".repeat(45);
        let unowned = format!("https://github.com/{owner}/r/issues/1");
        assert!(
            IssuePage::parse(&unowned).is_err(),
            "an owner past its bound"
        );
        let host = "h".repeat(253);
        let owner = "o".repeat(39);
        let repository = "r".repeat(100);
        let longest = format!("https://{host}/{owner}/{repository}/issues/{}", u32::MAX);
        assert_eq!(longest.len(), ISSUE_PAGE_BYTES_MAX);
        assert!(IssuePage::parse(&longest).is_ok());
        let longer = format!("https://{host}/{owner}/{repository}x/issues/{}", u32::MAX);
        assert!(IssuePage::parse(&longer).is_err(), "a page past its bound");
    }

    #[test]
    fn an_issue_is_the_same_whatever_case_its_owner_is_spelled_in() {
        let page = |url| IssuePage::parse(url).unwrap();
        let canonical = page("https://github.com/lorenzolfm/lune/issues/299");
        assert_eq!(
            canonical,
            page("https://GitHub.com/LorenzoLFM/lune/issues/299")
        );
        assert_ne!(
            canonical,
            page("https://github.com/lorenzolfm/lune/issues/298")
        );
        assert_ne!(
            canonical,
            page("https://github.com/lorenzolfm/moon/issues/299")
        );
        assert_ne!(
            canonical,
            page("https://ghe.example/lorenzolfm/lune/issues/299")
        );
    }

    #[test]
    fn an_issue_on_github_is_the_page_its_link_names() {
        use std::collections::HashSet;

        let repository = NameWithOwner::parse("lorenzolfm", "lune").unwrap();
        let owner = super::GitHubOwner::parse("lorenzolfm").unwrap();
        let upper_owner = super::GitHubOwner::parse("LorenzoLFM").unwrap();
        assert_eq!(owner, upper_owner);
        assert_eq!(HashSet::from([owner, upper_owner]).len(), 1);
        assert!(super::GitHubOwner::parse("-flag").is_err());
        assert!(NameWithOwner::parse("-flag", "lune").is_err());
        let upper_repo = NameWithOwner::parse("LorenzoLFM", "LUNE").unwrap();
        assert_eq!(repository, upper_repo);
        assert_eq!(HashSet::from([repository.clone(), upper_repo]).len(), 1);
        let number = IssueNumber::of(299).unwrap();
        let made = IssuePage::on_github(repository, number);
        let url = "https://github.com/lorenzolfm/lune/issues/299";
        assert_eq!((made.url(), made.is_on_github()), (url, true));
        assert_eq!(IssuePage::parse(url), Ok(made));
        let longest = NameWithOwner::parse(&"o".repeat(39), &"r".repeat(100)).unwrap();
        let longest = IssuePage::on_github(longest, IssueNumber::new(std::num::NonZeroU32::MAX));
        assert_eq!(IssuePage::parse(longest.url()), Ok(longest));
        let elsewhere = page_of("https://ghe.example/lorenzolfm/lune/issues/299");
        assert!(!elsewhere.is_on_github());
        let www = page_of("https://WWW.github.com/lorenzolfm/lune/issues/299");
        assert!(www.is_on_github());
        assert_eq!(www, page_of(url));
    }

    #[test]
    fn pull_pages_compare_repositories_without_case_or_www_drift() {
        let pull = |url| PullPage::parse(url).unwrap();
        let canonical = pull("https://github.com/lorenzolfm/lune/pull/1");
        let same_cases = [
            pull("https://GitHub.com/LorenzoLFM/LUNE/pull/99"),
            pull("https://WWW.github.com/lorenzolfm/lune/pull/2"),
        ];
        for other in &same_cases {
            assert!(canonical.same_repository(other));
            assert_eq!(canonical.repository_key(), other.repository_key());
        }
        let different = [
            pull("https://github.com/lorenzolfm/other/pull/1"),
            pull("https://ghe.example/lorenzolfm/lune/pull/1"),
        ];
        for other in &different {
            assert!(!canonical.same_repository(other));
            assert_ne!(canonical.repository_key(), other.repository_key());
        }
    }

    fn page_of(url: &str) -> IssuePage {
        IssuePage::parse(url).unwrap()
    }

    #[test]
    fn parsed_issues_deduplicate_validate_and_bound() {
        let issue = |n| {
            Issue::github(
                GitHubIssuePage::parse(&format!("https://github.com/o/r/issues/{n}")).unwrap(),
                IssueState::Open,
                Others::NONE,
            )
        };
        let items = [
            issue(1).to_api("/w/a"),
            issue(2).to_api("/w/a"),
            issue(3).to_api(""),
        ];
        let parsed = ParsedIssues::of_api(&items);
        assert_eq!(parsed.by_dir.get("/w/a"), Some(&issue(1)));
        assert_eq!(parsed.by_dir.len(), 1);
        assert_eq!(
            parsed.anomalies().as_deref(),
            Some("issues dropped: 1 unreadable, 1 duplicate")
        );
        let many: Vec<v1::Issue> = (0..=ISSUES_MAX)
            .map(|at| issue(1).to_api(&format!("/w/{at}")))
            .collect();
        let bounded = ParsedIssues::of_api(&many);
        assert_eq!(bounded.by_dir.len(), ISSUES_MAX);
        assert_eq!(bounded.truncated, 1);
    }

    #[test]
    fn a_pull_request_number_and_an_issue_number_look_different() {
        let pull_id = PullNumber::of(123).unwrap();
        let issue_id = IssueNumber::of(123).unwrap();
        assert_eq!(pull_id.to_string(), "!123");
        assert_eq!(issue_id.to_string(), "#123");
        assert_ne!(pull_id.to_string(), issue_id.to_string());
        assert_eq!(pull_id.width(), pull_id.to_string().len());
        assert_eq!(issue_id.width(), issue_id.to_string().len());
        assert_eq!(PullNumber::of(1).unwrap().width(), 2);
        let max_pull = PullNumber::of(u32::MAX).unwrap();
        assert_eq!(max_pull.width(), max_pull.to_string().len());
        assert_eq!(WorkNumber::Pull(pull_id).to_string(), "!123");
        assert_eq!(WorkNumber::Issue(issue_id).to_string(), "#123");
        let pull = PullPage::parse("https://github.com/o/r/pull/123").unwrap();
        let issue = GitHubIssuePage::parse("https://github.com/o/r/issues/123").unwrap();
        assert_eq!(pull.number(), pull_id);
        assert_eq!(issue.number(), issue_id);
        assert_eq!(pull.number().to_string(), "!123");
        assert_eq!(issue.number().to_string(), "#123");
        assert_ne!(pull.number().to_string(), issue.number().to_string());
        assert_eq!(PullNumber::of(0), None);
        assert_eq!(IssueNumber::of(0), None);
    }

    #[test]
    fn github_pull_page_accepts_github_and_refuses_other_hosts() {
        let parsed = GitHubPullPage::parse("https://github.com/Acme/Widget/pull/42").unwrap();
        assert_eq!(parsed.url(), "https://github.com/Acme/Widget/pull/42");
        assert_eq!(parsed.number(), PullNumber::of(42).unwrap());
        assert_eq!(parsed.repository().to_string(), "Acme/Widget");

        let constructed =
            GitHubPullPage::on_github(parsed.repository().clone(), PullNumber::of(42).unwrap());
        assert_eq!(constructed, parsed);

        let ghe = PullPage::parse("https://ghe.example/acme/widget/pull/42").unwrap();
        assert!(GitHubPullPage::from_pull_page(ghe).is_err());
        assert!(GitHubPullPage::parse("https://ghe.example/acme/widget/pull/42").is_err());
        assert!(GitHubPullPage::parse("https://github.com/acme/widget/issues/42").is_err());
    }
}

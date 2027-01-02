use std::env;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::Duration;

use clap::ValueEnum;
use lune_domain::agent::{Effort, FlowHarness, Harness, LaunchOptions, PermissionMode};
use lune_domain::flows::{FlowMode, TACKLE};
use lune_domain::projects::{Argv, Cwd, Dir, Opens, WorktreeId};
use lune_protocol::linear::{LinearIssuePage, on_linear};
use luned::journal::{self, Kind, Noted};
use luned::links::{self, Branch, Link, Of, Pasted, Unready, Wanted, Worked};
use luned::mux::own::terminal_here;
use luned::program;
use luned::tools::{self, Tool};

use crate::agents;
use crate::daemon;
use crate::flow;
use crate::machines::Machine;
use crate::reach::Luned;
use crate::state;
use crate::step::StepHarness;
use crate::worktrees::{self, Landed, Landing, Opening, Went};

const HARNESS_UNAPPLIED: &str = "--harness applies only with --ship or to an issue, unless --model, --effort or --permission-mode comes with it";

const LAUNCH_UNAPPLIED: &str = "--model, --effort and --permission-mode open an agent on an issue, a folder or a branch, not on a pull request";

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum StartHarness {
    Claude,
    Pi,
    Agy,
    Codex,
}

impl StartHarness {
    #[must_use]
    const fn from_harness(harness: Harness) -> StartHarness {
        match harness {
            Harness::ClaudeCode => StartHarness::Claude,
            Harness::Pi => StartHarness::Pi,
            Harness::Antigravity => StartHarness::Agy,
            Harness::Codex => StartHarness::Codex,
        }
    }

    #[must_use]
    pub const fn into_harness(self) -> Harness {
        match self {
            StartHarness::Claude => Harness::ClaudeCode,
            StartHarness::Pi => Harness::Pi,
            StartHarness::Agy => Harness::Antigravity,
            StartHarness::Codex => Harness::Codex,
        }
    }
}

const _: () = {
    assert!(Harness::ALL.len() == 4);
    let mut index = 0;
    while index < Harness::ALL.len() {
        let harness = Harness::ALL[index];
        assert!(
            StartHarness::from_harness(harness)
                .into_harness()
                .is(harness)
        );
        index += 1;
    }
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum StartPermissionMode {
    Supervised,
    AutoAcceptEdits,
    Auto,
    FullAccess,
}

impl StartPermissionMode {
    #[must_use]
    pub const fn into_mode(self) -> PermissionMode {
        match self {
            StartPermissionMode::Supervised => PermissionMode::Supervised,
            StartPermissionMode::AutoAcceptEdits => PermissionMode::AutoAcceptEdits,
            StartPermissionMode::Auto => PermissionMode::Auto,
            StartPermissionMode::FullAccess => PermissionMode::FullAccess,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Mode {
    Open {
        harness: Option<Harness>,
        launch: LaunchOptions,
    },
    Ship(ShipOptions),
}

impl Mode {
    #[cfg(test)]
    #[must_use]
    pub fn open(harness: Option<StartHarness>) -> Mode {
        Self::open_with(harness, LaunchOptions::default())
    }

    #[must_use]
    pub fn open_with(harness: Option<StartHarness>, launch: LaunchOptions) -> Mode {
        Mode::Open {
            harness: harness.map(StartHarness::into_harness),
            launch,
        }
    }

    #[cfg(test)]
    pub fn ship(
        flow: Option<String>,
        mode: FlowMode,
        harness: Option<StartHarness>,
        skills: Option<&str>,
        effort: Option<Effort>,
        terms: flow::TermFlags<'_>,
    ) -> Result<Mode, String> {
        Self::ship_with_fallback(flow, mode, harness, false, skills, effort, terms)
    }

    pub fn ship_with_fallback(
        flow: Option<String>,
        mode: FlowMode,
        harness: Option<StartHarness>,
        fallback: bool,
        skills: Option<&str>,
        effort: Option<Effort>,
        terms: flow::TermFlags<'_>,
    ) -> Result<Mode, String> {
        let (harness, harness_selection) = match (harness, fallback) {
            (Some(named), true) => (
                FlowHarness::of(named.into_harness())?,
                luned::api::HarnessSelection::Fallback,
            ),
            (Some(named), false) => (
                FlowHarness::of(named.into_harness())?,
                luned::api::HarnessSelection::Pinned,
            ),
            (None, false) => (flow::picked()?, luned::api::HarnessSelection::Auto),
            (None, true) => {
                return Err("--fallback requires --harness".to_owned());
            }
        };
        if harness_selection != luned::api::HarnessSelection::Auto
            && let Some(level) = effort
        {
            level.validate(harness)?;
        }
        let skills = match skills {
            Some(raw) => flow::parse_cli_ship_skills(raw)?,
            None => lune_domain::flows::ShipReviewSkills::Default,
        };
        let terms = flow::parse_cli_terms(terms)?;
        Ok(Mode::Ship(ShipOptions {
            flow,
            mode,
            harness,
            harness_selection,
            skills,
            effort,
            terms: Box::new(terms),
        }))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct ShipOptions {
    flow: Option<String>,
    mode: FlowMode,
    harness: FlowHarness,
    harness_selection: luned::api::HarnessSelection,
    skills: lune_domain::flows::ShipReviewSkills,
    effort: Option<Effort>,
    terms: Box<flow::CliTerms>,
}

mod typed_link {
    use lune_domain::projects::Cwd;
    use lune_protocol::linear::LinearIssuePage;
    use luned::links::{Kind, Linear, Link, Work};

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(super) enum IssueLink {
        GitHub(Link),
        Linear(LinearIssuePage),
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(super) struct PullLink(Link);

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(super) enum TypedLink {
        Issue(IssueLink),
        Pull(PullLink),
    }

    impl TypedLink {
        pub(super) fn of(link: Link) -> TypedLink {
            match link.kind() {
                Kind::Issue => TypedLink::Issue(IssueLink::GitHub(link)),
                Kind::Pull => TypedLink::Pull(PullLink(link)),
            }
        }

        pub(super) fn linear(page: LinearIssuePage) -> TypedLink {
            TypedLink::Issue(IssueLink::Linear(page))
        }

        pub(super) fn is_issue(&self) -> bool {
            matches!(self, TypedLink::Issue(_))
        }

        pub(super) fn url(&self) -> String {
            match self {
                TypedLink::Issue(issue) => issue.url(),
                TypedLink::Pull(pull) => pull.0.url(),
            }
        }

        pub(super) fn tab(&self) -> String {
            match self {
                TypedLink::Issue(issue) => issue.tab(),
                TypedLink::Pull(pull) => pull.tab(),
            }
        }

        pub(super) fn work(&self, from: Cwd) -> Result<Work, String> {
            match self {
                TypedLink::Issue(issue) => issue.work(from),
                TypedLink::Pull(pull) => Ok(pull.work()),
            }
        }
    }

    impl IssueLink {
        pub(super) fn url(&self) -> String {
            match self {
                IssueLink::GitHub(link) => link.url(),
                IssueLink::Linear(page) => page.url().to_owned(),
            }
        }

        pub(super) fn tab(&self) -> String {
            match self {
                IssueLink::GitHub(link) => link.tab(),
                IssueLink::Linear(page) => page.key().to_string(),
            }
        }

        pub(super) fn work(&self, from: Cwd) -> Result<Work, String> {
            match self {
                IssueLink::GitHub(link) => Ok(Work::Link(link.clone())),
                IssueLink::Linear(page) => match from {
                    Cwd::Folder(dir) => Ok(Work::Linear(Linear::new(page.clone(), dir))),
                    Cwd::Root => Err("/ is in no repository".to_owned()),
                },
            }
        }
    }

    impl PullLink {
        pub(super) fn tab(&self) -> String {
            self.0.tab()
        }

        pub(super) fn work(&self) -> Work {
            Work::Link(self.0.clone())
        }

        pub(super) fn pull_page(&self) -> lune_protocol::github::GitHubPullPage {
            self.0
                .pull_page()
                .expect("a PullLink always has a GitHubPullPage")
        }
    }
}

use typed_link::{IssueLink, PullLink, TypedLink};

#[derive(Debug, PartialEq, Eq)]
enum LinkedPlan<'a> {
    OpenIssue {
        link: IssueLink,
        harness: Option<Harness>,
        launch: LaunchOptions,
    },
    OpenPull(PullLink),
    Ship {
        link: TypedLink,
        options: &'a ShipOptions,
    },
    Review {
        link: PullLink,
        harness: FlowHarness,
        skills: Option<lune_domain::flows::ReviewSkills>,
    },
}

impl<'a> LinkedPlan<'a> {
    fn resolve(link: TypedLink, how: &'a Mode) -> Result<LinkedPlan<'a>, String> {
        match how {
            Mode::Ship(options) => Ok(LinkedPlan::Ship { link, options }),
            Mode::Open { harness, launch } => match link {
                TypedLink::Issue(link) => Ok(LinkedPlan::OpenIssue {
                    link,
                    harness: *harness,
                    launch: launch.clone(),
                }),
                TypedLink::Pull(_) if !launch.is_empty() => Err(LAUNCH_UNAPPLIED.to_owned()),
                TypedLink::Pull(link) => match harness {
                    None => Ok(LinkedPlan::OpenPull(link)),
                    Some(_) => Err(HARNESS_UNAPPLIED.to_owned()),
                },
            },
        }
    }
}

enum ResolvedLink<'a> {
    OpenIssue {
        link: IssueLink,
        harness: Harness,
        launch: LaunchOptions,
    },
    OpenPull(PullLink),
    Ship {
        link: TypedLink,
        options: &'a ShipOptions,
    },
    Review {
        link: PullLink,
        harness: FlowHarness,
        skills: Option<lune_domain::flows::ReviewSkills>,
    },
}

impl<'a> ResolvedLink<'a> {
    fn resolve(plan: LinkedPlan<'a>) -> Result<ResolvedLink<'a>, String> {
        match plan {
            LinkedPlan::OpenIssue {
                link,
                harness,
                launch,
            } => {
                let (harness, launch) = resolved_launch(harness, &launch)?;
                Ok(ResolvedLink::OpenIssue {
                    link,
                    harness,
                    launch,
                })
            }
            LinkedPlan::OpenPull(link) => Ok(ResolvedLink::OpenPull(link)),
            LinkedPlan::Ship { link, options } => Ok(ResolvedLink::Ship { link, options }),
            LinkedPlan::Review {
                link,
                harness,
                skills,
            } => Ok(ResolvedLink::Review {
                link,
                harness,
                skills,
            }),
        }
    }

    fn work(&self, from: Cwd) -> Result<luned::links::Work, String> {
        match self {
            ResolvedLink::OpenIssue { link, .. } => link.work(from),
            ResolvedLink::OpenPull(link) | ResolvedLink::Review { link, .. } => Ok(link.work()),
            ResolvedLink::Ship { link, .. } => link.work(from),
        }
    }

    fn tab(&self) -> String {
        match self {
            ResolvedLink::OpenIssue { link, .. } => link.tab(),
            ResolvedLink::OpenPull(link) | ResolvedLink::Review { link, .. } => link.tab(),
            ResolvedLink::Ship { link, .. } => link.tab(),
        }
    }

    fn wanted(&self) -> Wanted {
        match self {
            ResolvedLink::Review { .. } => Wanted::AtHead,
            ResolvedLink::OpenIssue { .. }
            | ResolvedLink::OpenPull(_)
            | ResolvedLink::Ship { .. } => Wanted::AsItIs,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Starts<'a> {
    Shell,
    Agent {
        harness: Option<Harness>,
        launch: &'a LaunchOptions,
    },
    Ship(&'a ShipOptions),
}

impl<'a> Starts<'a> {
    fn of(how: &'a Mode) -> Result<Starts<'a>, String> {
        match how {
            Mode::Ship(options) => Ok(Starts::Ship(options)),
            Mode::Open { harness, launch } if !launch.is_empty() => Ok(Starts::Agent {
                harness: *harness,
                launch,
            }),
            Mode::Open { harness: None, .. } => Ok(Starts::Shell),
            Mode::Open {
                harness: Some(_), ..
            } => Err(HARNESS_UNAPPLIED.to_owned()),
        }
    }

    fn opens(&self) -> Result<Opens, String> {
        match self {
            Starts::Shell | Starts::Ship(_) => Ok(Opens::Shell),
            Starts::Agent { harness, launch } => {
                let (harness, launch) = resolved_launch(*harness, launch)?;
                Argv::launch(harness, &launch, None).map(Opens::Command)
            }
        }
    }
}

fn resolved_launch(
    harness: Option<Harness>,
    launch: &LaunchOptions,
) -> Result<(Harness, LaunchOptions), String> {
    let harness = match harness {
        Some(harness) => harness,
        None => agents::read_kept(&state::Folder::of_user())?,
    };
    launch.validate(harness)?;
    let defaults = luned::agent_defaults::load();
    for warning in &defaults.warnings {
        eprintln!("lune: config.toml: {warning}");
    }
    let launch = launch.with_defaults(defaults.presets.get(harness));
    if let Some(notice) = launch.permission_notice(harness) {
        eprintln!("lune: {notice}");
    }
    Ok((harness, launch))
}

#[derive(Debug, PartialEq, Eq)]
enum StartPlan<'a> {
    Folder { dir: PathBuf, starts: Starts<'a> },
    Branch { branch: Branch, starts: Starts<'a> },
    Numbered { number: NonZeroU32, how: &'a Mode },
    Linked(LinkedPlan<'a>),
}

impl<'a> StartPlan<'a> {
    fn resolve(target: What, how: &'a Mode) -> Result<StartPlan<'a>, String> {
        match (target, how) {
            (What::Folder(dir), how) => {
                Starts::of(how).map(|starts| StartPlan::Folder { dir, starts })
            }
            (What::Branch(branch), how) => {
                Starts::of(how).map(|starts| StartPlan::Branch { branch, starts })
            }
            (What::Issue(number), how) => Ok(StartPlan::Numbered { number, how }),
            (What::Link(link), how) => {
                LinkedPlan::resolve(TypedLink::of(link), how).map(StartPlan::Linked)
            }
            (What::Linear(page), how) => {
                LinkedPlan::resolve(TypedLink::linear(page), how).map(StartPlan::Linked)
            }
        }
    }
}

pub const UNFINISHED: u8 = 4;

pub const ELSEWHERE: &str = "no lune is on this terminal";

const ASKING: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum What {
    Folder(PathBuf),
    Branch(Branch),
    Issue(NonZeroU32),
    Link(Link),
    Linear(LinearIssuePage),
}

impl What {
    pub fn read(
        text: &str,
        cwd: &Path,
        home: Option<&Path>,
        is_dir: impl Fn(&Path) -> bool,
    ) -> Result<What, String> {
        let relative = cwd.display();
        assert!(
            cwd.is_absolute(),
            "a folder is read against an absolute cwd, not {relative}"
        );
        let text = text.trim();
        if text.is_empty() {
            return Err(
                "nothing to start: name a folder, a branch, an issue or a pull request".to_owned(),
            );
        }
        if let Some(link) = Link::parse(text) {
            return Ok(What::Link(link));
        }
        if let Some(linear) = LinearIssuePage::parse_link(text) {
            return Ok(What::Linear(linear));
        }
        let github = ["github.com/", "www.github.com/"]
            .iter()
            .any(|at| text.starts_with(at));
        if text.contains("://") || github || on_linear(text).is_some() {
            return Err(format!(
                "{text} is no link of an issue or a pull request on github.com or linear.app"
            ));
        }
        if let Some(number) = text.strip_prefix('#') {
            let digits = !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit());
            let number = number.parse().ok().filter(|_| digits);
            return number
                .map(What::Issue)
                .ok_or_else(|| format!("{text} is no issue's number"));
        }
        let below_home = Dir::below_home(text);
        let dir = match (below_home, home) {
            (Some(""), Some(home)) => home.to_path_buf(),
            (Some(below), Some(home)) => home.join(below.trim_start_matches('/')),
            _ => cwd.join(text),
        };
        if is_dir(&dir) {
            return Ok(What::Folder(dir));
        }
        let pathlike = ["/", "./", "../", "~"]
            .iter()
            .any(|start| text.starts_with(start));
        if pathlike || text == "." || text == ".." {
            return Err(format!("{} is no folder", dir.display()));
        }
        Branch::parse(text).map(What::Branch)
    }
}

enum Started {
    Project {
        folder: PathBuf,
    },
    Worktree {
        worktree: WorktreeId,
        folder: PathBuf,
        left: Left,
    },
}

enum Left {
    Done,
    Noted(String),
    Unfinished(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AfterStart {
    TakeFocus,
    Stay,
}

impl AfterStart {
    const fn of(how: &Mode) -> AfterStart {
        match how {
            Mode::Open { .. } => AfterStart::TakeFocus,
            Mode::Ship(_) => AfterStart::Stay,
        }
    }
}

pub fn run(what: &str, how: &Mode, path: &Path) -> ExitCode {
    let started = started(what, how, path);
    let started = match (how, started) {
        (Mode::Ship(_), Err(why)) => {
            let why = format!("no flow started on {what}: {}", limit_hint(why));
            note_not_started(None, &why);
            Err(why)
        }
        (_, started) => started,
    };
    finish_started(started, path, AfterStart::of(how))
}

fn limit_hint(why: String) -> String {
    if !lune_domain::flows::is_github_rate_limit(&why) {
        return why;
    }
    let Ok(quotas) = luned::github_quota::read_within(luned::github_quota::READ_SOON) else {
        return format!("{why}; GitHub's rate limit stops it, so start it again once that resets");
    };
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("the clock reads after 1970")
        .as_secs();
    let resets_at_secs = luned::github_quota::resets_at(&why, Some(quotas), now_secs);
    let resets = lune_domain::flows::utc_clock(resets_at_secs);
    format!("{why}; GitHub's rate limit stops it until {resets} UTC, so start it again then")
}

fn note_not_started(folder: Option<&Path>, why: &str) {
    let mut noted = Noted::of(Kind::FlowNotStarted).reason(why);
    if let Some(folder) = folder {
        noted = noted.worktree(&folder.display().to_string());
    }
    if let Err(unkept) = journal::note_by_lune(noted) {
        eprintln!("lune: the journal keeps no word that no flow started: {unkept}");
    }
}

fn no_flow(folder: &Path, why: String) -> Left {
    note_not_started(Some(folder), &why);
    Left::Unfinished(why)
}

pub fn review(
    link: &str,
    harness: Option<StepHarness>,
    skills: Option<&str>,
    path: &Path,
) -> ExitCode {
    finish_started(
        started_review(link, harness, skills, path),
        path,
        AfterStart::TakeFocus,
    )
}

fn finish_started(result: Result<Started, String>, path: &Path, after: AfterStart) -> ExitCode {
    let started = match result {
        Ok(started) => started,
        Err(why) => {
            eprintln!("lune: {why}");
            return ExitCode::FAILURE;
        }
    };
    let (folder, finished) = match &started {
        Started::Project { folder } => {
            let at = folder.display();
            eprintln!("lune: {at} is a clone with no worktree: start a branch in it");
            (folder, true)
        }
        Started::Worktree {
            worktree,
            folder,
            left,
        } => {
            let done = match left {
                Left::Done => true,
                Left::Noted(note) => {
                    eprintln!("lune: {note}");
                    true
                }
                Left::Unfinished(why) => {
                    eprintln!("lune: {why}");
                    false
                }
            };
            let went = match after {
                AfterStart::TakeFocus => went(path, *worktree),
                AfterStart::Stay => true,
            };
            (folder, done && went)
        }
    };
    println!("{}", folder.display());
    if finished {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(UNFINISHED)
    }
}

fn started_review(
    link: &str,
    harness: Option<StepHarness>,
    skills: Option<&str>,
    path: &Path,
) -> Result<Started, String> {
    let trimmed = link.trim();
    if trimmed.is_empty() {
        return Err("give a GitHub pull request link".to_owned());
    }
    let parsed =
        Link::parse(trimmed).ok_or_else(|| format!("{trimmed} is no GitHub pull request link"))?;
    let TypedLink::Pull(pull) = TypedLink::of(parsed) else {
        return Err(format!(
            "{trimmed} is an issue link; give a GitHub pull request link"
        ));
    };
    let harness = match harness {
        Some(named) => named.flow(),
        None => flow::picked()?,
    };
    let skills = skills.map(flow::parse_cli_review_skills).transpose()?;
    let cwd = env::current_dir().map_err(|error| format!("no directory to start from: {error}"))?;
    let cwd = worktrees::real(&cwd)?;
    assert!(
        cwd.is_absolute(),
        "resolved cwd must be absolute: {}",
        cwd.display()
    );
    linked(
        path,
        &cwd,
        LinkedPlan::Review {
            link: pull,
            harness,
            skills,
        },
    )
}

pub fn went(path: &Path, worktree: WorktreeId) -> bool {
    let from = match terminal_here() {
        Ok(Some(from)) => from,
        Ok(None) => return true,
        Err(why) => {
            eprintln!("lune: started, and went nowhere: {why}");
            return false;
        }
    };
    match worktrees::bring(path, worktree, from) {
        Ok(Went::Taken) => true,
        Ok(Went::Elsewhere) => {
            eprintln!("lune: {ELSEWHERE}, so none went there");
            true
        }
        Err(unchanged) => {
            let said = unchanged.said("went nowhere", "lune may have gone to the worktree");
            eprintln!("lune: started, and {said}");
            false
        }
    }
}

fn started(what: &str, how: &Mode, path: &Path) -> Result<Started, String> {
    let cwd = env::current_dir().map_err(|error| format!("no directory to start from: {error}"))?;
    let cwd = worktrees::real(&cwd)?;
    let home = env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute());
    let target = What::read(what, &cwd, home.as_deref(), Path::is_dir)?;
    match StartPlan::resolve(target, how)? {
        StartPlan::Folder { dir, starts } => {
            let opens = starts.opens()?;
            let folder = worktrees::real(&dir)?;
            let at = Dir::parse(utf8(&folder)?)?;
            let landing = match starts {
                Starts::Ship(_) => worktrees::ship_at(path, &at)?,
                Starts::Shell | Starts::Agent { .. } => {
                    worktrees::made_at(path, &Machine::Local, &(&at).into())?
                }
            };
            Ok(match landing {
                Landing::Worktree(landed) => {
                    let worktree = landed.worktree();
                    let there = worktrees::folder_of(path, worktree);
                    let there = there.unwrap_or_else(|_| folder.clone());
                    let folder = if folder.starts_with(&there) {
                        folder
                    } else {
                        there
                    };
                    let left = match starts {
                        Starts::Shell => Left::Done,
                        Starts::Agent { .. } => open_agent_tab(path, worktree, opens, &folder),
                        Starts::Ship(options) => {
                            start_ship_flow(path, worktree, options, None, &folder)
                        }
                    };
                    Started::Worktree {
                        worktree,
                        folder,
                        left,
                    }
                }
                Landing::Unopened(_) if starts != Starts::Shell => {
                    return Err(format!(
                        "{} is a clone with no worktree: start a branch in it",
                        folder.display()
                    ));
                }
                Landing::Unopened(_) => Started::Project { folder },
            })
        }
        StartPlan::Branch { branch, starts } => {
            let opens = starts.opens()?;
            let repo = Dir::parse(utf8(&cwd)?)?;
            let holders = worktrees::holders(path)?;
            let at = links::made_landing(&repo, &Of::Branch(branch.clone()), &holders)?;
            let folder = PathBuf::from(at.as_str());
            let agent_baseline =
                matches!(starts, Starts::Agent { .. }).then(|| baseline_launch_warning(path));
            let landed = match starts {
                Starts::Ship(_) => worktrees::join_ship(path, &at, branch.as_str())?,
                Starts::Shell | Starts::Agent { .. } => {
                    worktrees::joined_as(path, &at, branch.as_str(), &opens)?
                }
            };
            let worktree = landed.worktree();
            let left = match (starts, landed) {
                (Starts::Shell, _) => Left::Done,
                (Starts::Agent { .. }, Landed::Made(_)) => {
                    if let Some(baseline) = &agent_baseline {
                        report_new_launch_warnings(path, baseline);
                    }
                    Left::Done
                }
                (Starts::Agent { .. }, Landed::Found(_)) => open_agent_tab_with_baseline(
                    path,
                    worktree,
                    opens,
                    &folder,
                    agent_baseline
                        .as_ref()
                        .unwrap_or(&flow::LaunchWarningBaseline::Unavailable),
                ),
                (Starts::Ship(options), _) => {
                    start_ship_flow(path, worktree, options, None, &folder)
                }
            };
            Ok(Started::Worktree {
                worktree,
                folder,
                left,
            })
        }
        StartPlan::Numbered { number, how } => {
            let plan = LinkedPlan::resolve(TypedLink::of(numbered(number, &cwd)?), how)?;
            linked(path, &cwd, plan)
        }
        StartPlan::Linked(plan) => linked(path, &cwd, plan),
    }
}

enum LaunchWarningProbe {
    NotRunning,
    Unavailable,
    Warnings(Vec<luned::api::LaunchWarning>),
}

fn probe_launch_warnings(path: &Path) -> LaunchWarningProbe {
    luned::tasks::shared().block_on(async {
        let daemon =
            match tokio::time::timeout(flow::LAUNCH_WARNING_ANSWER.waits(), daemon::running(path))
                .await
            {
                Ok(Ok(daemon)) => daemon,
                Ok(Err(daemon::Unreached::NoneRuns(_))) => return LaunchWarningProbe::NotRunning,
                Ok(Err(daemon::Unreached::Failed(_))) | Err(_) => {
                    return LaunchWarningProbe::Unavailable;
                }
            };
        match daemon
            .snapshot(flow::LAUNCH_WARNING_ANSWER, luned::LocalWatch::Client)
            .await
        {
            Ok(host) => LaunchWarningProbe::Warnings(host.into_host().launch_warnings),
            Err(_) => LaunchWarningProbe::Unavailable,
        }
    })
}

fn baseline_launch_warning(path: &Path) -> flow::LaunchWarningBaseline {
    match probe_launch_warnings(path) {
        LaunchWarningProbe::NotRunning => flow::LaunchWarningBaseline::empty(),
        LaunchWarningProbe::Unavailable => flow::LaunchWarningBaseline::Unavailable,
        LaunchWarningProbe::Warnings(warnings) => {
            flow::LaunchWarningBaseline::from_snapshot(&warnings)
        }
    }
}

fn report_new_launch_warnings(path: &Path, baseline: &flow::LaunchWarningBaseline) {
    if !baseline.is_observed() {
        return;
    }
    if let LaunchWarningProbe::Warnings(warnings) = probe_launch_warnings(path) {
        let fresh = baseline.fresh(&warnings);
        flow::print_launch_warnings(&fresh);
    }
}

fn open_agent_tab(path: &Path, worktree: WorktreeId, opens: Opens, folder: &Path) -> Left {
    let baseline = baseline_launch_warning(path);
    open_agent_tab_with_baseline(path, worktree, opens, folder, &baseline)
}

fn open_agent_tab_with_baseline(
    path: &Path,
    worktree: WorktreeId,
    opens: Opens,
    folder: &Path,
    baseline: &flow::LaunchWarningBaseline,
) -> Left {
    match worktrees::opened(path, worktree, opens, Opening::Tab) {
        Ok(()) => {
            report_new_launch_warnings(path, baseline);
            Left::Done
        }
        Err(why) => Left::Unfinished(format!("no agent started on {}: {why}", folder.display())),
    }
}

fn start_ship_flow(
    path: &Path,
    worktree: WorktreeId,
    options: &ShipOptions,
    prompt: Option<String>,
    folder: &Path,
) -> Left {
    let label = folder.display();
    let baseline = baseline_launch_warning(path);
    match flow::start_on(
        path,
        worktree,
        options.mode,
        options.harness,
        options.harness_selection,
        options.flow.clone(),
        prompt,
        &options.skills,
        options.effort,
        &options.terms,
    ) {
        Ok(Some(_)) => {
            report_new_launch_warnings(path, &baseline);
            Left::Done
        }
        Ok(None) => no_flow(
            folder,
            format!("no flow started on {label}: luned started none and said so"),
        ),
        Err(why) => no_flow(
            folder,
            format!("no flow started on {label}: {}", limit_hint(why)),
        ),
    }
}

fn open_issue_argv(
    harness: Harness,
    link: &IssueLink,
    options: &LaunchOptions,
) -> Result<Argv, String> {
    Argv::launch(harness, options, Some(format!("{TACKLE} {}", link.url())))
}

fn linked(path: &Path, cwd: &Path, plan: LinkedPlan<'_>) -> Result<Started, String> {
    let resolved = ResolvedLink::resolve(plan)?;
    let cwd = Cwd::parse(utf8(cwd)?)?;
    let work = resolved.work(cwd.clone())?;
    let tab = resolved.tab();
    let here = cwd.into_folder();
    let dirs = worktrees::dirs(path)?
        .into_iter()
        .filter(|other| here.as_ref() != Some(other));
    let others = dirs
        .map(|dir| Worked {
            dir,
            pull: None,
            here: false,
        })
        .collect::<Vec<_>>();
    let here = here.into_iter().map(|dir| Worked {
        dir,
        pull: None,
        here: true,
    });
    let worked = here.chain(others).collect();
    let pasted = Pasted::new(work.clone(), worked)
        .wanting(resolved.wanted())
        .expect("only a pull request link requests Wanted::AtHead");
    let ready = Luned::at(path, &Machine::Local, daemon::ASKING)?
        .paste(&pasted, drop)
        .map_err(said)?;
    let folder = PathBuf::from(ready.folder.as_str());
    let off = ready
        .moved_off
        .then(|| work.off_branch(ready.branch.as_deref()));
    let agent = match (&resolved, &off) {
        (
            ResolvedLink::OpenIssue {
                link,
                harness,
                launch,
            },
            None,
        ) => {
            let agent = open_issue_argv(*harness, link, launch);
            let unstarted = |why| format!("no agent starts on {}: {why}", link.tab());
            Opens::Command(agent.map_err(unstarted)?)
        }
        (
            ResolvedLink::Ship { .. } | ResolvedLink::Review { .. } | ResolvedLink::OpenPull(_),
            _,
        )
        | (ResolvedLink::OpenIssue { .. }, Some(_)) => Opens::Shell,
    };
    let issue_baseline = (matches!(resolved, ResolvedLink::OpenIssue { .. }) && off.is_none())
        .then(|| baseline_launch_warning(path));
    let landed = if matches!(resolved, ResolvedLink::Ship { .. }) && off.is_none() {
        worktrees::join_ship(path, &ready.folder, &tab)?
    } else {
        worktrees::joined_as(path, &ready.folder, &tab, &agent)?
    };
    let worktree = landed.worktree();
    let left = match &resolved {
        ResolvedLink::Ship { link, options } => {
            if let Some(off) = off {
                no_flow(
                    &folder,
                    format!("{} is {off}, so no flow starts there", folder.display()),
                )
            } else {
                let prompt = link.is_issue().then(|| format!("{TACKLE} {}", link.url()));
                start_ship_flow(path, worktree, options, prompt, &folder)
            }
        }
        ResolvedLink::Review {
            link,
            harness,
            skills,
        } => {
            if let Some(off) = off {
                Left::Unfinished(format!(
                    "{} is {off}, so no review starts there",
                    folder.display()
                ))
            } else {
                let pr = link.pull_page();
                let baseline = baseline_launch_warning(path);
                match flow::start_review_on(
                    path,
                    worktree,
                    *harness,
                    &pr,
                    ready.head_sha.as_ref(),
                    skills.as_ref(),
                ) {
                    Ok(_) => {
                        report_new_launch_warnings(path, &baseline);
                        Left::Done
                    }
                    Err(why) => Left::Unfinished(format!("no review started on {tab}: {why}")),
                }
            }
        }
        ResolvedLink::OpenPull(_) => match (landed, off) {
            (_, None) | (Landed::Found(_), Some(_)) => Left::Done,
            (Landed::Made(_), Some(off)) => Left::Noted(format!("{} is {off}", folder.display())),
        },
        ResolvedLink::OpenIssue { link, .. } => match (landed, off) {
            (Landed::Found(_), Some(_)) => Left::Done,
            (Landed::Made(_), None) => {
                if let Some(baseline) = &issue_baseline {
                    report_new_launch_warnings(path, baseline);
                }
                Left::Done
            }
            (Landed::Made(_), Some(off)) => Left::Noted(format!(
                "{} is {off}, so no agent starts there",
                folder.display()
            )),
            (Landed::Found(_), None) => {
                match worktrees::opened(path, worktree, agent, Opening::IfEmpty) {
                    Ok(()) => {
                        if let Some(baseline) = &issue_baseline {
                            report_new_launch_warnings(path, baseline);
                        }
                        Left::Done
                    }
                    Err(why) => {
                        Left::Unfinished(format!("no agent started on {}: {why}", link.tab()))
                    }
                }
            }
        },
    };
    Ok(Started::Worktree {
        worktree,
        folder,
        left,
    })
}

fn numbered(number: NonZeroU32, cwd: &Path) -> Result<Link, String> {
    numbered_with("gh", number, cwd)
}

fn numbered_with(binary: &str, number: NonZeroU32, cwd: &Path) -> Result<Link, String> {
    let mut gh = Command::new(binary);
    let number = number.to_string();
    gh.current_dir(cwd)
        .args(["issue", "view", &number, "--json", "url", "--jq", ".url"]);
    let ran = program::run(&mut gh, ASKING)
        .map_err(|error| tools::unrun(Tool::Gh, "gh issue view", &error))?;
    let said = ran
        .answer()
        .map_err(|why| tools::gh_failed("gh issue view", &why))?;
    let said = String::from_utf8_lossy(&said);
    let said = said.trim();
    Link::parse(said).ok_or_else(|| format!("gh issue view said {said}, which is no link"))
}

fn utf8(path: &Path) -> Result<&str, String> {
    path.to_str()
        .ok_or_else(|| format!("{} is not UTF-8", path.display()))
}

fn said(unready: Unready) -> String {
    match unready {
        Unready::Nowhere(why) | Unready::Failed(why) | Unready::InDoubt(why) => why,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> Result<What, String> {
        What::read(text, Path::new("/w/lune"), Some(Path::new("/w")), |dir| {
            [
                Path::new("/w/lune/main"),
                Path::new("/w/lune"),
                Path::new("/w"),
            ]
            .contains(&dir)
        })
    }

    #[test]
    fn a_folder_that_is_there_is_started_before_a_branch_of_its_name() {
        assert_eq!(
            read("main"),
            Ok(What::Folder(PathBuf::from("/w/lune/main")))
        );
        assert_eq!(read("/w"), Ok(What::Folder(PathBuf::from("/w"))));
        assert_eq!(read(" . "), Ok(What::Folder(PathBuf::from("/w/lune/."))));
        let branch = |text: &str| Ok(What::Branch(Branch::parse(text).unwrap()));
        assert_eq!(read("feat/sidebar"), branch("feat/sidebar"));
        assert_eq!(read("issue-448"), branch("issue-448"));
        assert_eq!(
            read("~"),
            Ok(What::Folder(PathBuf::from("/w"))),
            "~ is home"
        );
        assert_eq!(read("~/lune"), Ok(What::Folder(PathBuf::from("/w/lune"))));
    }

    #[test]
    fn a_path_to_no_folder_is_no_branch() {
        for path in ["./gone", "../gone", "/gone", "~/gone"] {
            let said = read(path).unwrap_err();
            assert!(said.ends_with("is no folder"), "{path}: {said}");
        }
    }

    #[test]
    fn an_issue_is_a_number_or_a_link_and_a_pull_request_a_link() {
        assert_eq!(read("#448"), Ok(What::Issue(NonZeroU32::new(448).unwrap())));
        for wrong in ["#", "#0", "#4a", "#-1"] {
            assert_eq!(read(wrong), Err(format!("{wrong} is no issue's number")));
        }
        let pull = "github.com/lorenzolfm/lune/pull/441";
        assert_eq!(read(pull), Ok(What::Link(Link::parse(pull).unwrap())));
        let issue = "https://github.com/lorenzolfm/lune/issues/448";
        assert_eq!(read(issue), Ok(What::Link(Link::parse(issue).unwrap())));
        let linear = "https://linear.app/acme/issue/ENG-123/fix-login";
        assert_eq!(
            read(linear),
            Ok(What::Linear(LinearIssuePage::parse_link(linear).unwrap()))
        );
        let bare_linear = "linear.app/acme/issue/eng-123";
        assert_eq!(
            read(bare_linear),
            Ok(What::Linear(
                LinearIssuePage::parse_link(bare_linear).unwrap()
            ))
        );
        let wrong = "https://github.com/lorenzolfm/lune/commits";
        let said =
            format!("{wrong} is no link of an issue or a pull request on github.com or linear.app");
        assert_eq!(read(wrong), Err(said));
        let wrong_linear = "linear.app/acme/project/roadmap";
        let said = format!(
            "{wrong_linear} is no link of an issue or a pull request on github.com or linear.app"
        );
        assert_eq!(read(wrong_linear), Err(said));
        for named in ["lorenzolfm/lune#448", "lorenzolfm/lune!448", "!448"] {
            let said = format!("{named} names an issue or a pull request: paste its link");
            assert_eq!(
                read(named),
                Err(said),
                "the name lune gives a link is no branch"
            );
        }
        assert!(read("  ").unwrap_err().starts_with("nothing to start"));
    }

    #[test]
    fn start_harness_matches_every_domain_harness() {
        for harness in Harness::ALL {
            let parsed = StartHarness::from_str(harness.program(), false);
            assert_eq!(
                parsed.map(StartHarness::into_harness),
                Ok(harness),
                "--harness {}",
                harness.program()
            );
        }
    }

    #[test]
    fn mode_and_target_validate_harness_rules() {
        assert_eq!(
            Mode::ship(
                None,
                FlowMode::Unattended,
                Some(StartHarness::Agy),
                None,
                None,
                flow::TermFlags::default(),
            ),
            Ok(Mode::Ship(ShipOptions {
                flow: None,
                mode: FlowMode::Unattended,
                harness: FlowHarness::Antigravity,
                harness_selection: luned::api::HarnessSelection::Pinned,
                effort: None,
                skills: lune_domain::flows::ShipReviewSkills::Default,
                terms: Box::default(),
            }))
        );
        assert_eq!(
            Mode::ship(
                None,
                FlowMode::Unattended,
                Some(StartHarness::Codex),
                None,
                None,
                flow::TermFlags::default(),
            ),
            Ok(Mode::Ship(ShipOptions {
                flow: None,
                mode: FlowMode::Unattended,
                harness: FlowHarness::Codex,
                harness_selection: luned::api::HarnessSelection::Pinned,
                effort: None,
                skills: lune_domain::flows::ShipReviewSkills::Default,
                terms: Box::default(),
            }))
        );

        let open_codex = Mode::open(Some(StartHarness::Codex));
        assert_eq!(
            open_codex,
            Mode::Open {
                harness: Some(Harness::Codex),
                launch: LaunchOptions::default(),
            }
        );

        let folder = What::Folder(PathBuf::from("/w/lune/main"));
        let branch = What::Branch(Branch::parse("feat").unwrap());
        let pull_link = Link::parse("https://github.com/lorenzolfm/lune/pull/441").unwrap();
        let issue_link = Link::parse("https://github.com/lorenzolfm/lune/issues/448").unwrap();
        let linear_page = LinearIssuePage::parse("https://linear.app/acme/issue/ENG-123").unwrap();
        let issue_number = What::Issue(NonZeroU32::new(448).unwrap());

        for non_issue in [
            folder.clone(),
            branch.clone(),
            What::Link(pull_link.clone()),
        ] {
            assert_eq!(
                StartPlan::resolve(non_issue, &open_codex),
                Err(HARNESS_UNAPPLIED.to_owned())
            );
        }
        assert_eq!(
            StartPlan::resolve(issue_number.clone(), &open_codex),
            Ok(StartPlan::Numbered {
                number: NonZeroU32::new(448).unwrap(),
                how: &open_codex,
            })
        );
        let TypedLink::Issue(typed_issue) = TypedLink::of(issue_link.clone()) else {
            panic!("expected issue link");
        };
        let TypedLink::Pull(typed_pull) = TypedLink::of(pull_link.clone()) else {
            panic!("expected pull link");
        };
        let TypedLink::Issue(typed_linear) = TypedLink::linear(linear_page.clone()) else {
            panic!("expected linear issue");
        };
        assert_eq!(
            StartPlan::resolve(What::Link(issue_link.clone()), &open_codex),
            Ok(StartPlan::Linked(LinkedPlan::OpenIssue {
                link: typed_issue.clone(),
                harness: Some(Harness::Codex),
                launch: LaunchOptions::default(),
            }))
        );
        assert_eq!(
            StartPlan::resolve(What::Linear(linear_page.clone()), &open_codex),
            Ok(StartPlan::Linked(LinkedPlan::OpenIssue {
                link: typed_linear,
                harness: Some(Harness::Codex),
                launch: LaunchOptions::default(),
            }))
        );
        assert_eq!(
            LinkedPlan::resolve(TypedLink::of(pull_link.clone()), &open_codex),
            Err(HARNESS_UNAPPLIED.to_owned()),
            "#number resolving to a pull request still refuses --harness without --ship"
        );
        assert_eq!(
            LinkedPlan::resolve(TypedLink::of(issue_link.clone()), &open_codex),
            Ok(LinkedPlan::OpenIssue {
                link: typed_issue,
                harness: Some(Harness::Codex),
                launch: LaunchOptions::default(),
            })
        );

        let open_default = Mode::open(None);
        assert_eq!(
            LinkedPlan::resolve(TypedLink::of(pull_link.clone()), &open_default),
            Ok(LinkedPlan::OpenPull(typed_pull))
        );

        let custom_launch = LaunchOptions {
            model: Some("gpt-5.4".parse().unwrap()),
            effort: Some("high".parse().unwrap()),
            permission_mode: Some(PermissionMode::AutoAcceptEdits),
        };
        let open_with_launch = Mode::open_with(Some(StartHarness::Codex), custom_launch.clone());
        assert_eq!(
            StartPlan::resolve(branch.clone(), &open_with_launch),
            Ok(StartPlan::Branch {
                branch: Branch::parse("feat").unwrap(),
                starts: Starts::Agent {
                    harness: Some(Harness::Codex),
                    launch: &custom_launch,
                },
            })
        );
        assert_eq!(
            StartPlan::resolve(folder.clone(), &open_with_launch),
            Ok(StartPlan::Folder {
                dir: PathBuf::from("/w/lune/main"),
                starts: Starts::Agent {
                    harness: Some(Harness::Codex),
                    launch: &custom_launch,
                },
            })
        );

        let ship = Mode::ship(
            None,
            FlowMode::Unattended,
            Some(StartHarness::Pi),
            None,
            None,
            flow::TermFlags::default(),
        )
        .unwrap();
        let Mode::Ship(ref ship_options) = ship else {
            panic!("expected Mode::Ship");
        };
        assert_eq!(
            StartPlan::resolve(folder, &ship),
            Ok(StartPlan::Folder {
                dir: PathBuf::from("/w/lune/main"),
                starts: Starts::Ship(ship_options),
            })
        );
        assert_eq!(
            StartPlan::resolve(branch, &ship),
            Ok(StartPlan::Branch {
                branch: Branch::parse("feat").unwrap(),
                starts: Starts::Ship(ship_options),
            })
        );
        assert_eq!(
            StartPlan::resolve(issue_number, &ship),
            Ok(StartPlan::Numbered {
                number: NonZeroU32::new(448).unwrap(),
                how: &ship,
            })
        );
        assert_eq!(
            StartPlan::resolve(What::Link(pull_link.clone()), &ship),
            Ok(StartPlan::Linked(LinkedPlan::Ship {
                link: TypedLink::of(pull_link),
                options: ship_options,
            }))
        );
        assert_eq!(
            StartPlan::resolve(What::Link(issue_link.clone()), &ship),
            Ok(StartPlan::Linked(LinkedPlan::Ship {
                link: TypedLink::of(issue_link),
                options: ship_options,
            }))
        );
        assert_eq!(
            StartPlan::resolve(What::Linear(linear_page.clone()), &ship),
            Ok(StartPlan::Linked(LinkedPlan::Ship {
                link: TypedLink::linear(linear_page),
                options: ship_options,
            }))
        );
    }

    #[test]
    fn open_issue_argv_maps_every_permission_mode_effort_and_model() {
        let issue = Link::parse("https://github.com/lorenzolfm/lune/issues/1141").unwrap();
        let TypedLink::Issue(link) = TypedLink::of(issue) else {
            panic!("expected issue link");
        };
        let prompt = "Tackle https://github.com/lorenzolfm/lune/issues/1141";
        let model: lune_domain::agent::ModelName = "model-2026".parse().unwrap();
        for harness in Harness::ALL {
            let defaults = LaunchOptions::default();
            let expected_default = match harness {
                Harness::ClaudeCode | Harness::Pi | Harness::Codex => {
                    vec![harness.program(), "--", prompt]
                }
                Harness::Antigravity => vec![harness.program(), "-i", prompt],
            };
            assert_eq!(
                open_issue_argv(harness, &link, &defaults).unwrap().words(),
                expected_default,
                "default issue launch does not bypass permissions on {harness:?}"
            );
            for &level in Effort::levels_for_harness(harness) {
                let effort: Effort = level.parse().unwrap();
                for mode in PermissionMode::ALL {
                    let options = LaunchOptions {
                        model: Some(model.clone()),
                        effort: Some(effort),
                        permission_mode: Some(mode),
                    };
                    let expected_issue =
                        Argv::launch(harness, &options, Some(prompt.to_owned())).unwrap();
                    assert_eq!(
                        open_issue_argv(harness, &link, &options).unwrap(),
                        expected_issue,
                        "{harness:?} {level} {mode:?} issue"
                    );
                }
            }
        }
    }

    #[test]
    fn numbered_reports_missing_and_unauthenticated_gh_with_recovery_commands() {
        use std::os::unix::fs::PermissionsExt as _;

        let temp = tempfile::tempdir().expect("tempdir");
        let number = NonZeroU32::new(42).expect("non-zero");
        let missing = numbered_with("lune-missing-gh-binary", number, temp.path())
            .expect_err("missing gh should fail");
        assert!(missing.contains("gh"), "{missing}");
        assert!(missing.contains("gh auth login"), "{missing}");

        let fake_gh = temp.path().join("fake-gh");
        std::fs::write(
            &fake_gh,
            "#!/bin/sh\necho 'To get started with GitHub CLI, please run:  gh auth login' >&2\nexit 1\n",
        )
        .expect("write fake gh");
        let mut perms = std::fs::metadata(&fake_gh).expect("metadata").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&fake_gh, perms).expect("chmod fake gh");

        let unauth = numbered_with(fake_gh.to_str().expect("utf-8 path"), number, temp.path())
            .expect_err("unauthenticated gh should fail");
        assert!(unauth.contains("not authenticated"), "{unauth}");
        assert!(unauth.contains("gh auth login"), "{unauth}");
    }

    #[test]
    fn after_start_stays_for_ship_and_takes_focus_for_open() {
        assert_eq!(AfterStart::of(&Mode::open(None)), AfterStart::TakeFocus);
        assert_eq!(
            AfterStart::of(&Mode::open(Some(StartHarness::Claude))),
            AfterStart::TakeFocus
        );
        for mode in [FlowMode::Unattended, FlowMode::Interactive] {
            let ship = Mode::ship(
                None,
                mode,
                Some(StartHarness::Claude),
                None,
                None,
                flow::TermFlags::default(),
            )
            .unwrap();
            assert_eq!(AfterStart::of(&ship), AfterStart::Stay, "{mode:?}");
        }
    }

    #[test]
    fn launch_warning_snapshot_is_best_effort_when_daemon_is_absent() {
        let missing = tempfile::tempdir().expect("tempdir");
        let absent = missing.path().join("absent");
        let empty = baseline_launch_warning(&absent);
        assert_eq!(empty, flow::LaunchWarningBaseline::empty());
        report_new_launch_warnings(&absent, &empty);

        let not_a_dir = missing.path().join("not-a-dir");
        std::fs::write(&not_a_dir, b"").expect("file");
        let unavailable = baseline_launch_warning(&not_a_dir);
        assert_eq!(unavailable, flow::LaunchWarningBaseline::Unavailable);
        report_new_launch_warnings(&not_a_dir, &unavailable);
    }

    #[test]
    fn launch_warning_diff_skips_baseline_invalid_and_duplicate_entries() {
        let warning = |pid, number, text: &str| luned::api::LaunchWarning {
            pid,
            number,
            text: text.to_owned(),
        };
        let baseline = flow::LaunchWarningBaseline::from_snapshot(&[warning(12, 4, "earlier")]);
        assert!(baseline.is_observed());
        let fresh: Vec<String> = baseline
            .fresh(&[
                warning(12, 4, "earlier"),
                warning(0, 5, "zero pid"),
                warning(12, 0, "zero number"),
                warning(12, 5, "   "),
                warning(12, 6, "mcp setup failed"),
                warning(12, 6, "mcp setup failed again"),
            ])
            .into_iter()
            .map(lune_protocol::launch_warnings::ValidLaunchWarning::into_text)
            .collect();
        assert_eq!(fresh, vec!["mcp setup failed"]);
    }
}

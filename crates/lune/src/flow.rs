use std::collections::BTreeMap;
use std::env;
use std::num::{NonZeroU32, NonZeroU64};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use clap::ValueEnum;
use lune_domain::agent::{FlowHarness, Harness};
use lune_domain::flows::{self, GitOid};
use lune_domain::projects::{Dir, WorktreeId};
use lune_domain::rows::{FlowRow, Project};
use lune_protocol::github::GitHubPullPage;
use lune_protocol::launch_warnings::{self, ValidLaunchWarning};
use luned::api::{
    ControlFlowRequest, FlowControl, FlowSummary, GitHubBudget, GitHubQuota, HarnessSelection,
    LaunchWarning, ListFlowsRequest, ListFlowsResponse, ReportFlowStepRequest,
    SetFlowLimitsRequest,
};

use crate::agents;
use crate::daemon;
use crate::machines::Machine;
use crate::reach::Luned;
use crate::state;
use crate::step::StepHarness;
use crate::worktrees;

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum Action {
    Status,
    List,
    Start,
    Advance,
    Auto,
    Pause,
    Resume,
    Retry,
    Skip,
    Takeover,
    Dismiss,
    Hold,
    Move,
    Limit,
    Report,
    Abort,
}

pub struct Args {
    pub action: Option<Action>,
    pub positional: Vec<String>,
    pub dir: Option<PathBuf>,
    pub prompt: Option<String>,
    pub flow: Option<String>,
    pub interactive: bool,
    pub harness: Option<StepHarness>,
    pub fallback: bool,
    pub effort: Option<flows::Effort>,
    pub skills: Option<String>,
    pub hold: Option<String>,
    pub land_after: Option<String>,
    pub start_after: Option<String>,
    pub order: OrderArgs,
    pub clear: bool,
    pub timeout_secs: Option<u64>,
    pub idle_secs: Option<u64>,
    pub project: Option<String>,
    pub from: Option<StepHarness>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OrderArgs {
    pub first: bool,
    pub last: bool,
    pub before: Option<String>,
}

impl OrderArgs {
    fn is_said(&self) -> bool {
        self.first || self.last || self.before.is_some()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CliTarget {
    Typed(flows::AskedDependency),
    Dir(PathBuf),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CliLandHold {
    Manual(Option<flows::HoldReason>),
    After(CliTarget),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CliTerms {
    pub land_hold: Option<CliLandHold>,
    pub start_after: Option<CliTarget>,
    pub first: bool,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct TermFlags<'a> {
    pub hold: Option<&'a str>,
    pub land_after: Option<&'a str>,
    pub start_after: Option<&'a str>,
    pub first: bool,
}

impl TermFlags<'_> {
    #[must_use]
    pub const fn is_said(&self) -> bool {
        self.hold.is_some() || self.land_after.is_some() || self.start_after.is_some() || self.first
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum HoldChange {
    Land(CliLandHold),
    Start(CliTarget),
    Clear,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum CliMove {
    First,
    Last,
    Before(PathBuf),
}

struct StartArgs<'a> {
    dir: Option<&'a Path>,
    mode: flows::FlowMode,
    harness: Option<StepHarness>,
    harness_selection: HarnessSelection,
    effort: Option<flows::Effort>,
    flow_name: Option<&'a str>,
    prompt: Option<&'a str>,
    skills: flows::ShipReviewSkills,
    terms: Box<CliTerms>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Picked<'a> {
    One(Option<&'a Path>),
    Many {
        project: Option<&'a str>,
        from: Option<FlowHarness>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SwitchArgs<'a> {
    to: FlowHarness,
    then: FlowControl,
    picked: Picked<'a>,
}

enum ResolvedAction<'a> {
    List,
    Switch(SwitchArgs<'a>),
    Status {
        dir: Option<&'a Path>,
    },
    Start(StartArgs<'a>),
    Control {
        dir: Option<&'a Path>,
        control: FlowControl,
    },
    Hold {
        dir: Option<&'a Path>,
        change: HoldChange,
    },
    Move {
        dir: Option<&'a Path>,
        to: CliMove,
    },
    Limit {
        dir: Option<PathBuf>,
        update: flows::StepLimitsUpdate,
    },
    Report {
        dir: Option<&'a Path>,
        reason: flows::StepSaid,
    },
}

pub fn run(args: &Args, folder: &Path) -> ExitCode {
    let resolved = match resolve_action(args) {
        Ok(resolved) => resolved,
        Err(why) => {
            eprintln!("lune: {why}");
            return ExitCode::FAILURE;
        }
    };
    let tasks = luned::tasks::shared();
    let daemon = match tasks.block_on(daemon::running(folder)) {
        Ok(daemon) => daemon,
        Err(unreached) => {
            eprintln!("lune: {unreached}");
            return unreached.exit_code();
        }
    };
    let result = match resolved {
        ResolvedAction::List => list(&tasks, &daemon, folder),
        ResolvedAction::Status { dir } => status(&tasks, &daemon, folder, dir),
        ResolvedAction::Start(start_args) => start(&tasks, &daemon, folder, &start_args),
        ResolvedAction::Switch(switch_args) => switch(&tasks, &daemon, folder, &switch_args),
        ResolvedAction::Control { dir, control: kind } => {
            control(&tasks, &daemon, folder, dir, kind)
        }
        ResolvedAction::Hold { dir, change } => set_hold(&tasks, &daemon, folder, dir, &change),
        ResolvedAction::Move { dir, to } => move_flow(&tasks, &daemon, folder, dir, &to),
        ResolvedAction::Limit { dir, update } => {
            set_limits(&tasks, &daemon, folder, dir.as_deref(), update)
        }
        ResolvedAction::Report { dir, reason } => {
            report_step(&tasks, &daemon, folder, dir, &reason)
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("lune: {why}");
            ExitCode::FAILURE
        }
    }
}

fn resolve_action(args: &Args) -> Result<ResolvedAction<'_>, String> {
    let action = args.action.unwrap_or(Action::Status);
    let switches = matches!(action, Action::Resume | Action::Retry) && args.harness.is_some();
    if !matches!(action, Action::Start)
        && (args.prompt.is_some()
            || args.flow.is_some()
            || args.interactive
            || args.fallback
            || args.effort.is_some()
            || args.skills.is_some())
    {
        return Err(
            "--prompt, --flow, --interactive, --fallback, --effort and --skills apply to `lune \
             flow start`"
                .to_owned(),
        );
    }
    if !matches!(action, Action::Start | Action::Hold)
        && (args.hold.is_some() || args.land_after.is_some() || args.start_after.is_some())
    {
        return Err(
            "--hold, --land-after and --start-after apply to `lune flow start` and `lune flow \
             hold`"
                .to_owned(),
        );
    }
    let placed = match action {
        Action::Move => false,
        Action::Start => args.order.last || args.order.before.is_some(),
        _ => args.order.is_said(),
    };
    if placed {
        return Err(
            "--first applies to `lune flow start` and `lune flow move`, --last and --before to \
             `lune flow move`"
                .to_owned(),
        );
    }
    if !matches!(action, Action::Hold) && args.clear {
        return Err("--clear applies to `lune flow hold`".to_owned());
    }
    if !matches!(action, Action::Start) && args.harness.is_some() && !switches {
        return Err(
            "--harness applies to `lune flow start`, `lune flow resume` and `lune flow retry`"
                .to_owned(),
        );
    }
    if (args.project.is_some() || args.from.is_some()) && !switches {
        return Err(
            "--project and --from pick the flows that `lune flow retry --harness` or \
             `lune flow resume --harness` switches"
                .to_owned(),
        );
    }
    if let (true, Some(harness)) = (switches, args.harness) {
        return resolve_switch(args, action, harness.flow()).map(ResolvedAction::Switch);
    }
    match action {
        Action::Limit => {}
        _ => {
            if args.timeout_secs.is_some() || args.idle_secs.is_some() {
                return Err("--timeout-secs and --idle-secs apply to `lune flow limit`".to_owned());
            }
        }
    }
    match action {
        Action::Limit | Action::Report | Action::Hold => {}
        _ => {
            if !args.positional.is_empty() {
                return Err(
                    "positional arguments apply only to `lune flow hold`, `lune flow limit` and \
                     `lune flow report`"
                        .to_owned(),
                );
            }
        }
    }
    let dir = args.dir.as_deref();
    let resolved = match action {
        Action::List => {
            if args.dir.is_some() {
                return Err("--dir does not apply to `lune flow list`".to_owned());
            }
            ResolvedAction::List
        }
        Action::Status => ResolvedAction::Status { dir },
        Action::Start => {
            if let (Some(harness), Some(level)) = (args.harness, args.effort) {
                level.validate(harness.flow())?;
            }
            let skills = match args.skills.as_deref() {
                Some(raw) => parse_cli_ship_skills(raw)?,
                None => flows::ShipReviewSkills::Default,
            };
            let terms = parse_cli_terms(TermFlags {
                hold: args.hold.as_deref(),
                land_after: args.land_after.as_deref(),
                start_after: args.start_after.as_deref(),
                first: args.order.first,
            })?;
            let harness_selection = match (args.harness, args.fallback) {
                (None, false) => HarnessSelection::Auto,
                (None, true) => {
                    return Err("--fallback requires --harness".to_owned());
                }
                (Some(_), true) => HarnessSelection::Fallback,
                (Some(_), false) => HarnessSelection::Pinned,
            };
            ResolvedAction::Start(StartArgs {
                dir,
                mode: if args.interactive {
                    flows::FlowMode::Interactive
                } else {
                    flows::FlowMode::Unattended
                },
                harness: args.harness,
                harness_selection,
                effort: args.effort,
                flow_name: args.flow.as_deref(),
                prompt: args.prompt.as_deref(),
                skills,
                terms: Box::new(terms),
            })
        }
        Action::Advance => ResolvedAction::Control {
            dir,
            control: FlowControl::Advance,
        },
        Action::Auto => ResolvedAction::Control {
            dir,
            control: FlowControl::AutoRest,
        },
        Action::Pause => ResolvedAction::Control {
            dir,
            control: FlowControl::Pause,
        },
        Action::Resume => ResolvedAction::Control {
            dir,
            control: FlowControl::Resume,
        },
        Action::Retry => ResolvedAction::Control {
            dir,
            control: FlowControl::RetryStep,
        },
        Action::Skip => ResolvedAction::Control {
            dir,
            control: FlowControl::SkipStep,
        },
        Action::Takeover => ResolvedAction::Control {
            dir,
            control: FlowControl::TakeOver,
        },
        Action::Dismiss => ResolvedAction::Control {
            dir,
            control: FlowControl::DismissNotice,
        },
        Action::Hold => ResolvedAction::Hold {
            dir,
            change: resolve_hold(args)?,
        },
        Action::Move => ResolvedAction::Move {
            dir,
            to: resolve_move(&args.order)?,
        },
        Action::Limit => {
            let (dir, update) = parse_limit_args(args)?;
            ResolvedAction::Limit { dir, update }
        }
        Action::Report => {
            if args.positional.is_empty() {
                return Err(
                    "`lune flow report` needs a reason, e.g. `lune flow report \"<why>\"`"
                        .to_owned(),
                );
            }
            let joined = args.positional.join(" ");
            let reason = flows::StepSaid::parse(&joined)
                .map_err(|_| "`lune flow report` needs a non-empty reason".to_owned())?;
            ResolvedAction::Report { dir, reason }
        }
        Action::Abort => ResolvedAction::Control {
            dir,
            control: FlowControl::Abort,
        },
    };
    Ok(resolved)
}

fn resolve_hold(args: &Args) -> Result<HoldChange, String> {
    let targets = [&args.hold, &args.land_after, &args.start_after];
    let flags = targets.into_iter().flatten().count();
    if args.clear {
        if !args.positional.is_empty() || flags > 0 {
            return Err(
                "`lune flow hold --clear` cannot be combined with a hold reason, --land-after or \
                 --start-after"
                    .to_owned(),
            );
        }
        return Ok(HoldChange::Clear);
    }
    if flags + usize::from(!args.positional.is_empty()) > 1 {
        return Err(
            "pass one of a positional reason, --hold, --land-after or --start-after to `lune \
             flow hold`"
                .to_owned(),
        );
    }
    let joined = args.positional.join(" ");
    let hold = if args.positional.is_empty() {
        args.hold.as_deref()
    } else {
        Some(joined.as_str())
    };
    let terms = parse_cli_terms(TermFlags {
        hold,
        land_after: args.land_after.as_deref(),
        start_after: args.start_after.as_deref(),
        first: false,
    })?;
    Ok(match (terms.start_after, terms.land_hold) {
        (Some(after), _) => HoldChange::Start(after),
        (None, Some(hold)) => HoldChange::Land(hold),
        (None, None) => HoldChange::Land(CliLandHold::Manual(None)),
    })
}

fn resolve_move(order: &OrderArgs) -> Result<CliMove, String> {
    match (order.first, order.last, order.before.as_deref()) {
        (true, false, None) => Ok(CliMove::First),
        (false, true, None) => Ok(CliMove::Last),
        (false, false, Some(dir)) => cli_dir(dir)
            .map(CliMove::Before)
            .ok_or_else(|| format!("{dir:?} is not a worktree directory")),
        _ => Err("`lune flow move` takes one of --first, --last or --before <DIR>".to_owned()),
    }
}

fn resolve_switch(args: &Args, action: Action, to: FlowHarness) -> Result<SwitchArgs<'_>, String> {
    let then = match action {
        Action::Resume => FlowControl::Resume,
        Action::Retry => FlowControl::RetryStep,
        _ => unreachable!("only resume and retry switch a flow's harness"),
    };
    if !args.positional.is_empty() {
        return Err(
            "positional arguments apply only to `lune flow limit` and `lune flow report`"
                .to_owned(),
        );
    }
    if args.timeout_secs.is_some() || args.idle_secs.is_some() {
        return Err("--timeout-secs and --idle-secs apply to `lune flow limit`".to_owned());
    }
    let many = args.project.is_some() || args.from.is_some();
    let picked = match (many, args.dir.as_deref()) {
        (true, Some(_)) => {
            return Err(
                "give --dir for one flow, or --project and --from for many, not both".to_owned(),
            );
        }
        (true, None) => Picked::Many {
            project: args.project.as_deref(),
            from: args.from.map(StepHarness::flow),
        },
        (false, dir) => Picked::One(dir),
    };
    Ok(SwitchArgs { to, then, picked })
}

fn parse_limit_args(args: &Args) -> Result<(Option<PathBuf>, flows::StepLimitsUpdate), String> {
    let parse_secs = |raw: &str| {
        raw.parse::<u64>()
            .map_err(|_| format!("{raw:?} is not a number of seconds"))
    };
    let has_flag_limit = args.timeout_secs.is_some() || args.idle_secs.is_some();
    let (dir, positional_timeout) = match args.positional.as_slice() {
        [] => (args.dir.clone(), None),
        [one] => match one.parse::<u64>() {
            Ok(secs) => (args.dir.clone(), Some(secs)),
            Err(_) if has_flag_limit => {
                if args.dir.is_some() {
                    return Err("give either <DIR> or --dir, not both".to_owned());
                }
                (Some(PathBuf::from(one)), None)
            }
            Err(_) => return Err(format!("{one:?} is not a number of seconds")),
        },
        [dir, secs] => {
            if args.dir.is_some() {
                return Err("give either <DIR> or --dir, not both".to_owned());
            }
            (Some(PathBuf::from(dir)), Some(parse_secs(secs)?))
        }
        _ => return Err("`lune flow limit` takes at most `<DIR> <SECS>`".to_owned()),
    };
    if positional_timeout.is_some() && args.timeout_secs.is_some() {
        return Err("give either <SECS> or --timeout-secs, not both".to_owned());
    }
    let timeout_secs = positional_timeout.or(args.timeout_secs);
    let update = flows::StepLimitsUpdate::of(timeout_secs, args.idle_secs)?;
    Ok((dir, update))
}

fn parse_cli_skill_list(raw: &str) -> Result<Vec<flows::SkillName>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let mut parsed = Vec::new();
    for part in trimmed.split(',') {
        let piece = part.trim();
        let normalized = piece.strip_prefix('/').unwrap_or(piece);
        if parsed.len() >= flows::STAGE_SKILLS_MAX {
            return Err(format!(
                "--skills lists more than {} skills",
                flows::STAGE_SKILLS_MAX
            ));
        }
        let skill = flows::SkillName::parse(normalized)?;
        if parsed.contains(&skill) {
            return Err(format!("duplicate skill {:?} in --skills", skill.as_str()));
        }
        parsed.push(skill);
    }
    assert!(parsed.len() <= flows::STAGE_SKILLS_MAX);
    Ok(parsed)
}

pub fn parse_cli_ship_skills(raw: &str) -> Result<flows::ShipReviewSkills, String> {
    flows::ShipReviewSkills::from_list(parse_cli_skill_list(raw)?)
}

pub fn parse_cli_review_skills(raw: &str) -> Result<flows::ReviewSkills, String> {
    let parsed = parse_cli_skill_list(raw)?;
    if parsed.is_empty() {
        return Err("review flow requires at least one skill".to_owned());
    }
    flows::ReviewSkills::from_list(parsed)
}

struct Where {
    cwd: PathBuf,
    home: Option<PathBuf>,
}

impl Where {
    fn here() -> Result<Where, String> {
        Ok(Where {
            cwd: env::current_dir().map_err(|error| format!("no working directory: {error}"))?,
            home: env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|home| home.is_absolute()),
        })
    }

    fn folder(&self, said: &str) -> PathBuf {
        match (Dir::below_home(said), &self.home) {
            (Some(""), Some(home)) => home.clone(),
            (Some(below), Some(home)) => home.join(below.trim_start_matches('/')),
            _ => self.cwd.join(said),
        }
    }
}

fn cli_dir(said: &str) -> Option<PathBuf> {
    let dir = Where::here().ok()?.folder(said.trim());
    dir.is_dir().then_some(dir)
}

pub fn parse_cli_terms(flags: TermFlags<'_>) -> Result<CliTerms, String> {
    if !flags.is_said() {
        return Ok(CliTerms::default());
    }
    parse_cli_terms_in(flags, &Where::here()?, Path::is_dir)
}

fn parse_cli_terms_in(
    flags: TermFlags<'_>,
    at: &Where,
    is_dir: impl Fn(&Path) -> bool,
) -> Result<CliTerms, String> {
    let land_hold = match (flags.hold, flags.land_after) {
        (Some(_), Some(_)) => {
            return Err("--hold and --land-after cannot be used together".to_owned());
        }
        (None, None) => None,
        (Some(raw), None) if raw.trim().is_empty() => Some(CliLandHold::Manual(None)),
        (Some(raw), None) => Some(CliLandHold::Manual(Some(flows::HoldReason::parse(raw)?))),
        (None, Some(raw)) => Some(CliLandHold::After(parse_cli_target(
            "--land-after",
            raw,
            at,
            &is_dir,
        )?)),
    };
    let start_after = flags
        .start_after
        .map(|raw| parse_cli_target("--start-after", raw, at, &is_dir))
        .transpose()?;
    Ok(CliTerms {
        land_hold,
        start_after,
        first: flags.first,
    })
}

fn parse_cli_target(
    flag: &str,
    raw: &str,
    at: &Where,
    is_dir: impl Fn(&Path) -> bool,
) -> Result<CliTarget, String> {
    let said = raw.trim();
    if said.is_empty() {
        return Err(format!(
            "{flag} needs a pull request URL, #N, or worktree directory"
        ));
    }
    if let Some(typed) = flows::AskedDependency::typed(said) {
        return typed.map(CliTarget::Typed);
    }
    let dir = at.folder(said);
    if is_dir(&dir) {
        return Ok(CliTarget::Dir(dir));
    }
    Err(format!(
        "{said:?} is not a pull request URL, #N, or existing worktree directory"
    ))
}

fn resolve_target(
    projects: &[Project],
    target: &CliTarget,
) -> Result<flows::AskedDependency, String> {
    Ok(match target {
        CliTarget::Typed(asked) => asked.clone(),
        CliTarget::Dir(dir) => {
            flows::AskedDependency::Worktree(resolve_worktree(projects, Some(dir))?)
        }
    })
}

fn resolve_land_hold(
    projects: &[Project],
    hold: &CliLandHold,
) -> Result<flows::StartLandHold, String> {
    Ok(match hold {
        CliLandHold::Manual(reason) => flows::StartLandHold::Manual(reason.clone()),
        CliLandHold::After(target) => {
            flows::StartLandHold::After(resolve_target(projects, target)?)
        }
    })
}

impl CliTerms {
    fn names_a_dir(&self) -> bool {
        matches!(self.land_hold, Some(CliLandHold::After(CliTarget::Dir(_))))
            || matches!(self.start_after, Some(CliTarget::Dir(_)))
    }

    fn resolve(&self, folder: &Path) -> Result<flows::AskedTerms, String> {
        if self.names_a_dir() {
            self.resolve_in(&worktrees::kept(folder)?)
        } else {
            self.resolve_in(&[])
        }
    }

    fn resolve_in(&self, projects: &[Project]) -> Result<flows::AskedTerms, String> {
        Ok(flows::AskedTerms {
            land_hold: self
                .land_hold
                .as_ref()
                .map(|hold| resolve_land_hold(projects, hold))
                .transpose()?,
            start_after: self
                .start_after
                .as_ref()
                .map(|target| resolve_target(projects, target))
                .transpose()?,
            first: self.first,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FlowStart {
    Ship {
        mode: flows::FlowMode,
        prompt: Option<String>,
        skills: flows::ShipReviewSkills,
        terms: Box<flows::AskedTerms>,
    },
    Review {
        pr: Box<GitHubPullPage>,
        expected_head: Option<GitOid>,
        skills: Option<flows::ReviewSkills>,
    },
}

impl FlowStart {
    pub fn send(
        &self,
        client: &mut Luned,
        worktree: WorktreeId,
        harness: FlowHarness,
    ) -> Result<Option<FlowSummary>, String> {
        match self {
            FlowStart::Ship {
                mode,
                prompt,
                skills,
                terms,
            } => {
                let request = flows::start_request(
                    worktree,
                    *mode,
                    harness,
                    None,
                    prompt.clone(),
                    skills,
                    None,
                    terms,
                );
                client.start_flow(request)
            }
            FlowStart::Review {
                pr,
                expected_head,
                skills,
            } => {
                let request = flows::start_review_request(
                    worktree,
                    harness,
                    pr.as_ref(),
                    expected_head.as_ref(),
                    skills.as_ref(),
                );
                client.start_review_flow(request)
            }
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "forwards CLI ship start flags to luned"
)]
pub fn start_on(
    folder: &Path,
    worktree: WorktreeId,
    mode: flows::FlowMode,
    harness: FlowHarness,
    harness_selection: HarnessSelection,
    flow_name: Option<String>,
    prompt: Option<String>,
    skills: &flows::ShipReviewSkills,
    effort: Option<flows::Effort>,
    terms: &CliTerms,
) -> Result<Option<FlowSummary>, String> {
    let terms = terms.resolve(folder)?;
    let request = flows::start_request_with_selection(
        worktree,
        mode,
        harness,
        Some(harness_selection),
        flow_name,
        prompt,
        skills,
        effort,
        &terms,
    );
    Luned::at(folder, &Machine::Local, daemon::ASKING)?.start_flow(request)
}

pub fn start_review_on(
    folder: &Path,
    worktree: WorktreeId,
    harness: FlowHarness,
    pr: &GitHubPullPage,
    expected_head: Option<&GitOid>,
    skills: Option<&flows::ReviewSkills>,
) -> Result<Option<FlowSummary>, String> {
    let request = flows::start_review_request(worktree, harness, pr, expected_head, skills);
    Luned::at(folder, &Machine::Local, daemon::ASKING)?.start_review_flow(request)
}

pub fn picked() -> Result<FlowHarness, String> {
    FlowHarness::of(agents::read_kept(&state::Folder::of_user())?)
}

fn list(
    tasks: &tokio::runtime::Handle,
    daemon: &luned::Shared,
    folder: &Path,
) -> Result<(), String> {
    let response = fetch_list(tasks, daemon)?;
    print_warnings(&response.config_warnings);
    if !response.defined_flows.is_empty() {
        println!("flows: {}", response.defined_flows.join(", "));
    }
    if let Some(line) = lune_domain::harnesses::format_api_harness_statuses(&response.harnesses) {
        println!("harnesses: {line}");
    }
    if let Some(budget) = response.github_budget.as_ref()
        && let Some(line) = format_github_budget(budget, SystemTime::now())
    {
        println!("github: {line}");
    }
    let listed = in_order(ListedFlow::all(&response.flows)?);
    if listed.is_empty() {
        println!("no active flows");
        return Ok(());
    }
    let folders = Folders::kept(folder);
    for flow in &listed {
        print_summary_line(flow, &folders);
    }
    Ok(())
}

fn in_order(mut flows: Vec<ListedFlow>) -> Vec<ListedFlow> {
    flows.sort_by_key(|flow| {
        let waits = flow.row.status == flows::FlowStatus::Queued;
        (waits, flow.row.up_next.is_none(), flow.row.up_next)
    });
    flows
}

struct ListedFlow {
    effort: Option<flows::Effort>,
    worktree: WorktreeId,
    row: FlowRow,
    past_steps: Vec<flows::PastStep>,
}

impl ListedFlow {
    fn of(said: &FlowSummary) -> Result<ListedFlow, String> {
        let worktree = WorktreeId::of(said.worktree)
            .ok_or_else(|| "luned told of a flow whose worktree id is 0".to_owned())?;
        let row = FlowRow::of_api(said)?;
        let past_steps = flows::PastStep::list_of_api(&said.past_steps)?;
        Ok(ListedFlow {
            effort: said.effort.as_deref().map(str::parse).transpose()?,
            worktree,
            row,
            past_steps,
        })
    }

    fn runs_on(&self) -> Option<FlowHarness> {
        self.row
            .harness
            .and_then(|harness| FlowHarness::of(harness).ok())
    }

    fn finished(&self) -> bool {
        self.row.is_finished()
    }

    fn all(said: &[FlowSummary]) -> Result<Vec<ListedFlow>, String> {
        said.iter().map(ListedFlow::of).collect()
    }
}

struct Folder {
    name: String,
    dir: String,
}

struct Folders(BTreeMap<WorktreeId, Folder>);

impl Folders {
    fn kept(folder: &Path) -> Folders {
        match worktrees::kept(folder) {
            Ok(projects) => Folders::of(&projects),
            Err(why) => {
                eprintln!("lune: worktrees are named by their ids, as {why}");
                Folders(BTreeMap::new())
            }
        }
    }

    fn of(projects: &[Project]) -> Folders {
        let folders = projects
            .iter()
            .flat_map(Project::worktrees)
            .map(|worktree| {
                let folder = Folder {
                    name: worktree.name().as_str().to_owned(),
                    dir: worktree.folder().as_str().to_owned(),
                };
                (worktree.id(), folder)
            })
            .collect();
        Folders(folders)
    }

    fn named(&self, worktree: WorktreeId) -> String {
        match self.0.get(&worktree) {
            Some(folder) => folder.dir.clone(),
            None => format!("worktree {worktree}"),
        }
    }

    fn titled(&self, flow: &ListedFlow) -> String {
        match self.0.get(&flow.worktree) {
            Some(folder) => flow.row.title_or(&folder.name).to_owned(),
            None => flow.row.title_or(&self.named(flow.worktree)).to_owned(),
        }
    }
}

fn status(
    tasks: &tokio::runtime::Handle,
    daemon: &luned::Shared,
    folder: &Path,
    dir: Option<&Path>,
) -> Result<(), String> {
    let response = fetch_list(tasks, daemon)?;
    print_warnings(&response.config_warnings);
    let listed = ListedFlow::all(&response.flows)?;
    let projects = worktrees::kept(folder)?;
    let folders = Folders::of(&projects);
    let (target, found) = worktree_of(&projects, dir)?;
    match (found, dir) {
        (Some(worktree), _) => {
            let found = listed.iter().find(|flow| flow.worktree == worktree);
            match found {
                Some(flow) => print_summary_detail(flow, &folders),
                None => println!("no active flow on {}", folders.named(worktree)),
            }
        }
        (None, None) => {
            if listed.is_empty() {
                println!("no active flows");
            }
            for flow in &listed {
                print_summary_line(flow, &folders);
            }
        }
        (None, Some(_)) => return Err(unkept(&target)),
    }
    Ok(())
}

fn start(
    tasks: &tokio::runtime::Handle,
    daemon: &luned::Shared,
    folder: &Path,
    start_args: &StartArgs<'_>,
) -> Result<(), String> {
    let projects = worktrees::kept(folder)?;
    let worktree = resolve_worktree(&projects, start_args.dir)?;
    let folders = Folders::of(&projects);
    let harness = match start_args.harness {
        Some(named) => named.flow(),
        None => picked()?,
    };
    let terms = start_args.terms.resolve_in(&projects)?;
    let request = flows::start_request_with_selection(
        worktree,
        start_args.mode,
        harness,
        Some(start_args.harness_selection),
        start_args.flow_name.map(str::to_owned),
        start_args.prompt.map(str::to_owned),
        &start_args.skills,
        start_args.effort,
        &terms,
    );
    let baseline = snapshot_launch_warning_baseline(tasks, daemon);
    let response = tasks
        .block_on(daemon.start_flow(daemon::ASKING, request))
        .map_err(|unasked| unasked.said(None))?;
    match response.flow.as_ref().map(ListedFlow::of).transpose()? {
        Some(flow) => print_summary_detail(&flow, &folders),
        None => println!("flow started on {}", folders.named(worktree)),
    }
    report_new_launch_warnings(tasks, daemon, &baseline);
    Ok(())
}

fn projects_of(projects: &[Project]) -> BTreeMap<WorktreeId, String> {
    projects
        .iter()
        .flat_map(|project| {
            project
                .worktrees()
                .iter()
                .map(|worktree| (worktree.id(), project.name().to_string()))
        })
        .collect()
}

struct PickedFlows {
    switched: Vec<WorktreeId>,
    taken_over: Vec<WorktreeId>,
}

fn picked_flows(
    listed: &[ListedFlow],
    projects: &BTreeMap<WorktreeId, String>,
    to: FlowHarness,
    project: Option<&str>,
    from: Option<FlowHarness>,
) -> PickedFlows {
    let (taken_over, switched): (Vec<&ListedFlow>, Vec<&ListedFlow>) = listed
        .iter()
        .filter(|flow| !flow.finished())
        .filter(|flow| flow.runs_on() != Some(to) || flow.row.harness_next.is_some())
        .filter(|flow| from.is_none_or(|from| flow.runs_on() == Some(from)))
        .filter(|flow| {
            project.is_none_or(|project| {
                projects
                    .get(&flow.worktree)
                    .is_some_and(|named| named == project)
            })
        })
        .partition(|flow| flow.row.status.is_taken_over());
    PickedFlows {
        switched: switched.iter().map(|flow| flow.worktree).collect(),
        taken_over: taken_over.iter().map(|flow| flow.worktree).collect(),
    }
}

fn switch(
    tasks: &tokio::runtime::Handle,
    daemon: &luned::Shared,
    folder: &Path,
    switch_args: &SwitchArgs<'_>,
) -> Result<(), String> {
    let projects = worktrees::kept(folder)?;
    let folders = Folders::of(&projects);
    let SwitchArgs { to, then, picked } = switch_args;
    let (project, from) = match picked {
        Picked::One(dir) => {
            let worktree = resolve_worktree(&projects, *dir)?;
            let flow = switch_one(tasks, daemon, worktree, *to, *then)?;
            match flow {
                Some(flow) => print_summary_detail(&flow, &folders),
                None => println!("flow cleared on {}", folders.named(worktree)),
            }
            return Ok(());
        }
        Picked::Many { project, from } => (*project, *from),
    };
    let response = fetch_list(tasks, daemon)?;
    print_warnings(&response.config_warnings);
    let listed = ListedFlow::all(&response.flows)?;
    let PickedFlows {
        switched: picked,
        taken_over,
    } = picked_flows(&listed, &projects_of(&projects), *to, project, from);
    for worktree in &taken_over {
        println!(
            "{}  taken over, left as it is; switch it with --dir once you are done",
            folders.named(*worktree)
        );
    }
    if picked.is_empty() {
        println!("no active flow to switch to {}", to.program());
        return Ok(());
    }
    let mut refused = 0_usize;
    for worktree in &picked {
        match switch_one(tasks, daemon, *worktree, *to, *then) {
            Ok(Some(flow)) => print_summary_line(&flow, &folders),
            Ok(None) => println!("{}  flow cleared", folders.named(*worktree)),
            Err(why) => {
                refused += 1;
                eprintln!("lune: {}: {why}", folders.named(*worktree));
            }
        }
    }
    assert!(refused <= picked.len());
    if refused > 0 {
        return Err(format!(
            "{refused} of {} flows stayed as they were",
            picked.len()
        ));
    }
    Ok(())
}

fn switch_one(
    tasks: &tokio::runtime::Handle,
    daemon: &luned::Shared,
    worktree: WorktreeId,
    to: FlowHarness,
    then: FlowControl,
) -> Result<Option<ListedFlow>, String> {
    let request = ControlFlowRequest {
        on: None,
        worktree: worktree.get(),
        control: then.into(),
        harness: Some(to.harness().to_api().into()),
    };
    let response = tasks
        .block_on(daemon.control_flow(daemon::ASKING, request))
        .map_err(|unasked| unasked.said(None))?;
    let flow = response.flow.as_ref().map(ListedFlow::of).transpose()?;
    if let Some(flow) = &flow {
        flow.row.took_switch(to)?;
    }
    Ok(flow)
}

fn control(
    tasks: &tokio::runtime::Handle,
    daemon: &luned::Shared,
    folder: &Path,
    dir: Option<&Path>,
    control: FlowControl,
) -> Result<(), String> {
    let projects = worktrees::kept(folder)?;
    let worktree = resolve_worktree(&projects, dir)?;
    let folders = Folders::of(&projects);
    let request = ControlFlowRequest {
        on: None,
        worktree: worktree.get(),
        control: control.into(),
        harness: None,
    };
    let response = tasks
        .block_on(daemon.control_flow(daemon::ASKING, request))
        .map_err(|unasked| unasked.said(None))?;
    match response.flow.as_ref().map(ListedFlow::of).transpose()? {
        Some(flow) => print_summary_detail(&flow, &folders),
        None => println!("flow cleared on {}", folders.named(worktree)),
    }
    Ok(())
}

fn set_hold(
    tasks: &tokio::runtime::Handle,
    daemon: &luned::Shared,
    folder: &Path,
    dir: Option<&Path>,
    change: &HoldChange,
) -> Result<(), String> {
    let projects = worktrees::kept(folder)?;
    let worktree = resolve_worktree(&projects, dir)?;
    let requests = match change {
        HoldChange::Land(hold) => {
            let hold = resolve_land_hold(&projects, hold)?;
            vec![flows::set_hold_request(worktree, Some(&hold))]
        }
        HoldChange::Start(after) => {
            let after = resolve_target(&projects, after)?;
            vec![flows::set_start_after_request(worktree, Some(&after))]
        }
        HoldChange::Clear => {
            let response = fetch_list(tasks, daemon)?;
            let flow = ListedFlow::all(&response.flows)?
                .into_iter()
                .find(|flow| flow.worktree == worktree);
            clear_requests(worktree, flow.as_ref().map(|flow| &flow.row))
        }
    };
    let mut changed = None;
    for request in requests {
        let response = tasks
            .block_on(daemon.set_flow_hold(daemon::ASKING, request))
            .map_err(|unasked| unasked.said(None))?;
        changed = response.flow;
    }
    let summary = changed
        .as_ref()
        .ok_or_else(|| "luned changed what the flow waits for without returning it".to_owned())?;
    print_summary_detail(&ListedFlow::of(summary)?, &Folders::of(&projects));
    Ok(())
}

fn clear_requests(
    worktree: WorktreeId,
    row: Option<&FlowRow>,
) -> Vec<luned::api::SetFlowHoldRequest> {
    let starts_after = row.is_some_and(|row| row.start_after.is_some());
    let mut requests = Vec::with_capacity(2);
    if starts_after {
        requests.push(flows::set_start_after_request(worktree, None));
    }
    if !starts_after || row.is_some_and(FlowRow::has_land_hold) {
        requests.push(flows::set_hold_request(worktree, None));
    }
    requests
}

fn move_flow(
    tasks: &tokio::runtime::Handle,
    daemon: &luned::Shared,
    folder: &Path,
    dir: Option<&Path>,
    to: &CliMove,
) -> Result<(), String> {
    let projects = worktrees::kept(folder)?;
    let worktree = resolve_worktree(&projects, dir)?;
    let to = match to {
        CliMove::First => flows::MoveTo::First,
        CliMove::Last => flows::MoveTo::Last,
        CliMove::Before(dir) => flows::MoveTo::Before(resolve_worktree(&projects, Some(dir))?),
    };
    let request = flows::move_request(worktree, to);
    let response = tasks
        .block_on(daemon.move_flow(daemon::ASKING, request))
        .map_err(|unasked| unasked.said(None))?;
    let summary = response
        .flow
        .as_ref()
        .ok_or_else(|| "luned moved the flow without returning it".to_owned())?;
    print_summary_line(&ListedFlow::of(summary)?, &Folders::of(&projects));
    Ok(())
}

fn set_limits(
    tasks: &tokio::runtime::Handle,
    daemon: &luned::Shared,
    folder: &Path,
    dir: Option<&Path>,
    update: flows::StepLimitsUpdate,
) -> Result<(), String> {
    let projects = worktrees::kept(folder)?;
    let worktree = resolve_worktree(&projects, dir)?;
    let folders = Folders::of(&projects);
    let request = SetFlowLimitsRequest {
        on: None,
        worktree: worktree.get(),
        step_timeout_secs: update.step_timeout().map(flows::StepTimeout::secs),
        step_idle_secs: update.step_idle().map(flows::StepIdle::secs),
    };
    assert!(
        request.step_timeout_secs.is_some() || request.step_idle_secs.is_some(),
        "a limit update sets at least one limit"
    );
    let response = tasks
        .block_on(daemon.set_flow_limits(daemon::ASKING, request))
        .map_err(|unasked| unasked.said(None))?;
    let summary = response
        .flow
        .as_ref()
        .ok_or_else(|| "luned updated step limits without returning the flow".to_owned())?;
    let flow = ListedFlow::of(summary)?;
    let limits = flow
        .row
        .step_limits
        .ok_or_else(|| "luned updated step limits without reporting them".to_owned())?;
    if update
        .step_timeout()
        .is_some_and(|want| limits.timeout != want)
        || update.step_idle().is_some_and(|want| limits.idle != want)
    {
        return Err(
            "luned reported step limits that disagree with the requested update".to_owned(),
        );
    }
    print_summary_detail(&flow, &folders);
    Ok(())
}

fn parse_step_stamp_env(raw: Result<String, env::VarError>) -> Result<flows::StepStamp, String> {
    let raw = match raw {
        Ok(raw) => raw,
        Err(env::VarError::NotPresent) => {
            return Err(format!(
                "`lune flow report` only runs inside an unattended flow step ({} is not set)",
                flows::STEP_STAMP_ENV
            ));
        }
        Err(env::VarError::NotUnicode(_)) => {
            return Err(format!("{} is not valid UTF-8", flows::STEP_STAMP_ENV));
        }
    };
    flows::StepStamp::parse(&raw).map_err(|why| format!("invalid {}: {why}", flows::STEP_STAMP_ENV))
}

fn report_step(
    tasks: &tokio::runtime::Handle,
    daemon: &luned::Shared,
    folder: &Path,
    dir: Option<&Path>,
    reason: &flows::StepSaid,
) -> Result<(), String> {
    let step_stamp = parse_step_stamp_env(env::var(flows::STEP_STAMP_ENV))?;
    let projects = worktrees::kept(folder)?;
    let worktree = resolve_worktree(&projects, dir)?;
    let folders = Folders::of(&projects);
    let request = ReportFlowStepRequest {
        on: None,
        worktree: worktree.get(),
        reason: reason.as_str().to_owned(),
        step_stamp: step_stamp.as_str().to_owned(),
    };
    let response = tasks
        .block_on(daemon.report_flow_step(daemon::ASKING, request))
        .map_err(|unasked| unasked.said(None))?;
    let summary = response
        .flow
        .as_ref()
        .ok_or_else(|| "luned recorded the step report without returning the flow".to_owned())?;
    let flow = ListedFlow::of(summary)?;
    if flow.worktree != worktree {
        return Err(format!(
            "luned recorded the step report for worktree {}, not {worktree}",
            flow.worktree
        ));
    }
    if response.step_name.trim().is_empty() {
        return Err("luned recorded the step report without naming the step".to_owned());
    }
    if response.reason != reason.as_str() {
        return Err(format!(
            "luned recorded {:?}, not {:?}",
            response.reason,
            reason.as_str()
        ));
    }
    println!(
        "reported on {} ({}): {}",
        folders.named(worktree),
        response.step_name,
        response.reason
    );
    Ok(())
}

fn fetch_list(
    tasks: &tokio::runtime::Handle,
    daemon: &luned::Shared,
) -> Result<ListFlowsResponse, String> {
    tasks
        .block_on(daemon.list_flows(daemon::ASKING, ListFlowsRequest { on: None }))
        .map_err(|unasked| unasked.said(None))
}

fn resolve_worktree(projects: &[Project], dir: Option<&Path>) -> Result<WorktreeId, String> {
    let (target, found) = worktree_of(projects, dir)?;
    found.ok_or_else(|| unkept(&target))
}

fn unkept(target: &Path) -> String {
    format!(
        "{} is in no worktree luned keeps; start it with `lune start` first",
        target.display()
    )
}

fn worktree_of(
    projects: &[Project],
    dir: Option<&Path>,
) -> Result<(PathBuf, Option<WorktreeId>), String> {
    let target = match dir {
        Some(dir) => dir.to_path_buf(),
        None => env::current_dir().map_err(|error| format!("no working directory: {error}"))?,
    };
    let real = worktrees::real(&target)?;
    let mut best: Option<(usize, WorktreeId)> = None;
    for project in projects {
        for worktree in project.worktrees() {
            let held = Path::new(worktree.folder().as_str());
            if real.starts_with(held) {
                let depth = worktree.folder().as_str().len();
                if best.is_none_or(|(deepest, _)| depth > deepest) {
                    best = Some((depth, worktree.id()));
                }
            }
        }
    }
    Ok((real, best.map(|(_, id)| id)))
}

pub(crate) const LAUNCH_WARNING_ANSWER: luned::Answer = luned::Answer::of(Duration::from_secs(2));

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LaunchWarningBaseline {
    Unavailable,
    Observed(BTreeMap<NonZeroU32, NonZeroU64>),
}

impl LaunchWarningBaseline {
    #[must_use]
    pub(crate) fn empty() -> Self {
        Self::Observed(BTreeMap::new())
    }

    #[must_use]
    pub(crate) fn from_snapshot(warnings: &[LaunchWarning]) -> Self {
        let mut seen: BTreeMap<NonZeroU32, NonZeroU64> = BTreeMap::new();
        for warning in launch_warnings::parse_all(warnings) {
            let key = warning.key();
            seen.entry(key.pid())
                .and_modify(|max| *max = (*max).max(key.number()))
                .or_insert(key.number());
        }
        Self::Observed(seen)
    }

    #[must_use]
    pub(crate) fn is_observed(&self) -> bool {
        matches!(self, Self::Observed(_))
    }

    #[must_use]
    pub(crate) fn fresh(&self, warnings: &[LaunchWarning]) -> Vec<ValidLaunchWarning> {
        let Self::Observed(seen) = self else {
            return Vec::new();
        };
        launch_warnings::parse_all(warnings)
            .into_iter()
            .filter(|warning| {
                let key = warning.key();
                seen.get(&key.pid()).is_none_or(|&base| key.number() > base)
            })
            .collect()
    }
}

pub(crate) fn print_launch_warnings(warnings: &[ValidLaunchWarning]) {
    for warning in warnings {
        eprintln!("warning: {}", warning.text());
    }
}

fn snapshot_launch_warnings(
    tasks: &tokio::runtime::Handle,
    daemon: &luned::Shared,
) -> Option<Vec<LaunchWarning>> {
    tasks
        .block_on(daemon.snapshot(LAUNCH_WARNING_ANSWER, luned::LocalWatch::Client))
        .ok()
        .map(|host| host.into_host().launch_warnings)
}

fn snapshot_launch_warning_baseline(
    tasks: &tokio::runtime::Handle,
    daemon: &luned::Shared,
) -> LaunchWarningBaseline {
    snapshot_launch_warnings(tasks, daemon).map_or(LaunchWarningBaseline::Unavailable, |warnings| {
        LaunchWarningBaseline::from_snapshot(&warnings)
    })
}

fn report_new_launch_warnings(
    tasks: &tokio::runtime::Handle,
    daemon: &luned::Shared,
    baseline: &LaunchWarningBaseline,
) {
    if !baseline.is_observed() {
        return;
    }
    if let Some(warnings) = snapshot_launch_warnings(tasks, daemon) {
        let fresh = baseline.fresh(&warnings);
        print_launch_warnings(&fresh);
    }
}

fn print_warnings(warnings: &[String]) {
    for warning in warnings {
        eprintln!("lune: flow config warning: {warning}");
    }
}

fn format_quota(label: &str, quota: &GitHubQuota, now_secs: u64) -> Option<String> {
    if quota.limit == 0 {
        return None;
    }
    let remaining = quota.remaining.min(quota.limit);
    Some(if quota.reset_secs > now_secs {
        format!(
            "{label} {remaining}/{} (resets in {})",
            quota.limit,
            format_duration_compact(quota.reset_secs - now_secs)
        )
    } else {
        format!("{label} {remaining}/{}", quota.limit)
    })
}

fn format_duration_compact(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        let mins = secs / 60;
        let rem = secs % 60;
        if rem == 0 {
            format!("{mins}m")
        } else {
            format!("{mins}m {rem}s")
        }
    } else {
        let hours = secs / 3600;
        let mins = (secs % 3600) / 60;
        if mins == 0 {
            format!("{hours}h")
        } else {
            format!("{hours}h {mins}m")
        }
    }
}

fn format_github_budget(budget: &GitHubBudget, wall: SystemTime) -> Option<String> {
    let now_secs = wall.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let mut parts = Vec::new();
    if let Some(until) = budget.backoff_until_secs
        && until > now_secs
    {
        parts.push(format!(
            "waiting for GitHub (retry in {})",
            format_duration_compact(until - now_secs)
        ));
    }
    if let Some(graphql) = budget.graphql.as_ref()
        && let Some(formatted) = format_quota("GraphQL", graphql, now_secs)
    {
        parts.push(formatted);
    }
    if let Some(rest) = budget.rest.as_ref()
        && let Some(formatted) = format_quota("REST", rest, now_secs)
    {
        parts.push(formatted);
    }
    if budget.rate_limit_hits > 0 {
        let word = if budget.rate_limit_hits == 1 {
            "hit"
        } else {
            "hits"
        };
        parts.push(format!("{} limit {word}", budget.rate_limit_hits));
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join(" · "))
}

fn summary_headlines(listed: &ListedFlow, folders: &Folders) -> [String; 2] {
    let flow = &listed.row;
    let effort = listed
        .effort
        .map_or_else(String::new, |level| format!("  effort {}", level.as_str()));
    let title = folders.titled(listed);
    let title = match flow.up_next {
        Some(number) => format!("{number}. {title}"),
        None => title.clone(),
    };
    let state = format!(
        "  {}  {} ({})  {}  {}{effort}",
        folders.named(listed.worktree),
        flow.flow_name,
        mode_label(flow.mode),
        flow.harness_said(),
        flow.badge,
    );
    [title, state]
}

fn print_summary_line(listed: &ListedFlow, folders: &Folders) {
    let flow = &listed.row;
    for line in summary_headlines(listed, folders) {
        println!("{line}");
    }
    if let Some(detail) = &flow.detail {
        println!("  {detail}");
    }
    if let Some(hold) = land_hold_said(flow) {
        println!("  {hold}");
    }
    if let Some(waiting) = waiting_said(flow) {
        println!("  {waiting}");
    }
}

fn land_hold_said(flow: &FlowRow) -> Option<String> {
    let hold = flow.pending_land_hold.as_deref()?;
    Some(match flow.land_after {
        Some(_) => hold.to_owned(),
        None => format!("land hold: {hold}"),
    })
}

fn waiting_said(flow: &FlowRow) -> Option<String> {
    let why = flow.awaiting_idle.as_deref()?;
    assert!(flow.is_paused(), "only a paused flow awaits idle");
    Some(format!("waiting: {why}"))
}

fn print_summary_detail(listed: &ListedFlow, folders: &Folders) {
    let flow = &listed.row;
    println!("title: {}", folders.titled(listed));
    println!("worktree: {}", folders.named(listed.worktree));
    println!("flow: {} ({})", flow.flow_name, mode_label(flow.mode));
    println!("harness: {}", listed.row.harness_said());
    println!("stage: {} {}", flow.step, flow.stage_label);
    println!(
        "effort: {}",
        listed
            .effort
            .map_or("harness default", flows::Effort::as_str)
    );
    if let Some(skills) = flow.stage_skills.as_ref() {
        if skills.is_single() {
            println!("skill: {}", skills.primary());
        } else {
            println!("skills: {}", skills.comma_separated());
        }
    }
    println!("status: {}", flow.badge);
    if let Some(reason) = flow.status.pause_reason() {
        println!("pause: {}", reason.label());
    }
    if flow.status.is_notice_dismissed() {
        println!("notice: dismissed");
    }
    if let Some(detail) = &flow.detail {
        println!("detail: {detail}");
    }
    if let Some(hold) = land_hold_said(flow) {
        println!("{hold}");
    }
    if let Some(waiting) = waiting_said(flow) {
        println!("{waiting}");
    }
    if let Some(view) = flow.active_view {
        println!("view: {view}");
    }
    if let Some(session) = &flow.resume_session {
        println!("session: {}", session.as_str());
    }
    if let Some(limits) = flow.step_limits {
        println!(
            "limits: idle {}, timeout {}",
            limits.idle.spoken(),
            limits.timeout.spoken()
        );
    }
    let controls: Vec<&str> = flow
        .controls
        .iter()
        .map(|&control| control_name(control))
        .collect();
    print_past_steps(&listed.past_steps, flow.harness);
    if let Some(first) = next_control(flow) {
        println!("next: {}", next_hint(flow, first));
    }
    if !controls.is_empty() {
        println!("controls: {}", controls.join(", "));
    }
}

fn next_hint(flow: &FlowRow, first: flows::FlowControl) -> String {
    if matches!(flow.status, flows::FlowStatus::Held { .. }) && first == flows::FlowControl::Advance
    {
        "lune flow advance (release hold and land)".to_owned()
    } else {
        format!("lune flow {}", control_name(first))
    }
}

fn next_control(flow: &FlowRow) -> Option<flows::FlowControl> {
    match flow.status {
        flows::FlowStatus::Paused { .. } | flows::FlowStatus::Held { .. } => flow
            .controls
            .first()
            .copied()
            .filter(|control| control.awaits_idle()),
        _ => None,
    }
}

fn print_past_steps(past_steps: &[flows::PastStep], harness: Option<Harness>) {
    if past_steps.is_empty() {
        return;
    }
    println!("past steps, resumed from the worktree's folder:");
    for step in past_steps {
        let ran_on = step.harness.map(FlowHarness::harness).or(harness);
        match ran_on {
            Some(harness) => println!(
                "  {}: {} {} {}",
                step.name,
                harness.program(),
                harness.resumes(),
                step.session_id.as_str()
            ),
            None => println!("  {}: session {}", step.name, step.session_id.as_str()),
        }
    }
}

fn mode_label(mode: flows::FlowMode) -> &'static str {
    match mode {
        flows::FlowMode::Interactive => "interactive",
        flows::FlowMode::Unattended => "unattended",
    }
}

fn control_name(control: flows::FlowControl) -> &'static str {
    match control {
        flows::FlowControl::Advance => "advance",
        flows::FlowControl::AutoRest => "auto",
        flows::FlowControl::Pause => "pause",
        flows::FlowControl::Resume => "resume",
        flows::FlowControl::RetryStep => "retry",
        flows::FlowControl::SkipStep => "skip",
        flows::FlowControl::TakeOver => "takeover",
        flows::FlowControl::DismissNotice => "dismiss",
        flows::FlowControl::Abort => "abort",
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;

    use lune_domain::flows::HoldReason;
    use lune_protocol::github::PullPage;
    use luned::api;

    use super::*;

    fn limit_args(
        limit: &[&str],
        dir: Option<&str>,
        timeout_secs: Option<u64>,
        idle_secs: Option<u64>,
    ) -> Args {
        Args {
            action: Some(Action::Limit),
            positional: limit.iter().map(|s| (*s).to_owned()).collect(),
            dir: dir.map(PathBuf::from),
            prompt: None,
            flow: None,
            interactive: false,
            harness: None,
            fallback: false,
            effort: None,
            skills: None,
            hold: None,
            land_after: None,
            start_after: None,
            order: OrderArgs::default(),
            clear: false,
            timeout_secs,
            idle_secs,
            project: None,
            from: None,
        }
    }

    #[test]
    fn parse_limit_args_accepts_positional_and_flag_forms_and_refuses_conflicts() {
        let (dir, update) = parse_limit_args(&limit_args(&["120"], None, None, None)).unwrap();
        assert_eq!(dir, None);
        assert_eq!(
            update.step_timeout().map(flows::StepTimeout::secs),
            Some(120)
        );
        assert_eq!(update.step_idle(), None);

        let (dir, update) =
            parse_limit_args(&limit_args(&["/wt", "300"], None, None, Some(180))).unwrap();
        assert_eq!(dir, Some(PathBuf::from("/wt")));
        assert_eq!(
            update.step_timeout().map(flows::StepTimeout::secs),
            Some(300)
        );
        assert_eq!(update.step_idle().map(flows::StepIdle::secs), Some(180));

        let (dir, update) =
            parse_limit_args(&limit_args(&[], Some("/wt"), None, Some(240))).unwrap();
        assert_eq!(dir, Some(PathBuf::from("/wt")));
        assert_eq!(update.step_timeout(), None);
        assert_eq!(update.step_idle().map(flows::StepIdle::secs), Some(240));

        let (dir, update) = parse_limit_args(&limit_args(&["/wt"], None, None, Some(240))).unwrap();
        assert_eq!(dir, Some(PathBuf::from("/wt")));
        assert_eq!(update.step_timeout(), None);
        assert_eq!(update.step_idle().map(flows::StepIdle::secs), Some(240));

        let (dir, update) = parse_limit_args(&limit_args(&["/wt"], None, Some(300), None)).unwrap();
        assert_eq!(dir, Some(PathBuf::from("/wt")));
        assert_eq!(
            update.step_timeout().map(flows::StepTimeout::secs),
            Some(300)
        );
        assert_eq!(update.step_idle(), None);

        assert!(parse_limit_args(&limit_args(&[], None, None, None)).is_err());
        assert!(parse_limit_args(&limit_args(&["120"], None, Some(120), None)).is_err());
        assert!(parse_limit_args(&limit_args(&["/a", "120"], Some("/b"), None, None)).is_err());
        assert!(parse_limit_args(&limit_args(&["/a"], Some("/b"), None, Some(240))).is_err());
        assert!(parse_limit_args(&limit_args(&["/a", "120", "extra"], None, None, None)).is_err());
        assert!(parse_limit_args(&limit_args(&["nope"], None, None, None)).is_err());
        assert!(parse_limit_args(&limit_args(&["5"], None, None, None)).is_err());
    }

    #[test]
    fn resolve_action_refuses_dir_for_list_and_carries_start_fields() {
        let list_with_dir = Args {
            action: Some(Action::List),
            positional: Vec::new(),
            dir: Some(PathBuf::from("/wt")),
            prompt: None,
            flow: None,
            interactive: false,
            harness: None,
            fallback: false,
            effort: None,
            skills: None,
            hold: None,
            land_after: None,
            start_after: None,
            order: OrderArgs::default(),
            clear: false,
            timeout_secs: None,
            idle_secs: None,
            project: None,
            from: None,
        };
        assert!(resolve_action(&list_with_dir).is_err());

        let start_args = Args {
            action: Some(Action::Start),
            positional: Vec::new(),
            dir: Some(PathBuf::from("/wt")),
            prompt: Some("fix bug".to_owned()),
            flow: Some("quick".to_owned()),
            interactive: true,
            harness: Some(StepHarness::Pi),
            fallback: false,
            effort: Some("high".parse().unwrap()),
            skills: Some("tigerstyle, thermo-nuclear-review".to_owned()),
            hold: None,
            land_after: None,
            start_after: None,
            order: OrderArgs::default(),
            clear: false,
            timeout_secs: None,
            idle_secs: None,
            project: None,
            from: None,
        };
        let ResolvedAction::Start(resolved) = resolve_action(&start_args).unwrap() else {
            panic!("expected ResolvedAction::Start");
        };
        assert_eq!(resolved.dir, Some(Path::new("/wt")));
        assert_eq!(resolved.mode, flows::FlowMode::Interactive);
        assert_eq!(resolved.harness, Some(StepHarness::Pi));
        assert_eq!(resolved.effort.unwrap().as_str(), "high");
        assert_eq!(resolved.flow_name, Some("quick"));
        assert_eq!(resolved.prompt, Some("fix bug"));
        assert_eq!(
            resolved.skills,
            flows::ShipReviewSkills::Selected(
                flows::ReviewSkills::parse(
                    flows::SkillName::parse("tigerstyle").unwrap(),
                    vec![flows::SkillName::parse("thermo-nuclear-review").unwrap()],
                )
                .unwrap()
            )
        );

        assert_eq!(
            parse_cli_ship_skills("").unwrap(),
            flows::ShipReviewSkills::Skip,
            "empty --skills skips review on ship"
        );
        assert_eq!(
            parse_cli_ship_skills("  ").unwrap(),
            flows::ShipReviewSkills::Skip,
            "whitespace-only --skills skips review on ship"
        );
        assert!(parse_cli_review_skills("").is_err());
        assert!(parse_cli_ship_skills("tigerstyle,tigerstyle").is_err());
        assert!(parse_cli_ship_skills("bad skill").is_err());
    }

    #[test]
    fn resolve_action_parses_report_and_refuses_blank_or_stray_args() {
        let report = |positional: &[&str], dir: Option<&str>| Args {
            action: Some(Action::Report),
            positional: positional.iter().map(|s| (*s).to_owned()).collect(),
            dir: dir.map(PathBuf::from),
            prompt: None,
            flow: None,
            interactive: false,
            harness: None,
            fallback: false,
            effort: None,
            skills: None,
            hold: None,
            land_after: None,
            start_after: None,
            order: OrderArgs::default(),
            clear: false,
            timeout_secs: None,
            idle_secs: None,
            project: None,
            from: None,
        };

        let with_dir = report(&["gh login expired"], Some("/wt"));
        let ResolvedAction::Report { dir, reason } = resolve_action(&with_dir).unwrap() else {
            panic!("expected ResolvedAction::Report");
        };
        assert_eq!(dir, Some(Path::new("/wt")));
        assert_eq!(reason.as_str(), "gh login expired");

        let multi_word = report(&["missing", "tool:", "protoc"], None);
        let ResolvedAction::Report { dir, reason } = resolve_action(&multi_word).unwrap() else {
            panic!("expected ResolvedAction::Report");
        };
        assert_eq!(dir, None);
        assert_eq!(reason.as_str(), "missing tool: protoc");

        assert!(resolve_action(&report(&[], None)).is_err());
        assert!(resolve_action(&report(&["   \n\t "], None)).is_err());

        let mut report_with_limit_flag = report(&["blocked"], None);
        report_with_limit_flag.timeout_secs = Some(60);
        assert!(resolve_action(&report_with_limit_flag).is_err());

        let status_with_extra = Args {
            action: Some(Action::Status),
            positional: vec!["unexpected".to_owned()],
            dir: None,
            prompt: None,
            flow: None,
            interactive: false,
            harness: None,
            fallback: false,
            effort: None,
            skills: None,
            hold: None,
            land_after: None,
            start_after: None,
            order: OrderArgs::default(),
            clear: false,
            timeout_secs: None,
            idle_secs: None,
            project: None,
            from: None,
        };
        assert!(resolve_action(&status_with_extra).is_err());

        assert!(parse_step_stamp_env(Err(env::VarError::NotPresent)).is_err());
        assert!(
            parse_step_stamp_env(Err(env::VarError::NotUnicode(std::ffi::OsString::from(
                "bad"
            ))))
            .is_err()
        );
        assert!(parse_step_stamp_env(Ok(String::new())).is_err());
        assert!(parse_step_stamp_env(Ok("not-a-stamp".to_owned())).is_err());
        let valid = parse_step_stamp_env(Ok("42-7-3".to_owned())).unwrap();
        assert_eq!(valid.as_str(), "42-7-3");
    }

    #[test]
    fn format_github_budget_shows_quotas_reset_and_backoff() {
        let now = UNIX_EPOCH + std::time::Duration::from_secs(10_000);
        let empty = GitHubBudget {
            rest: None,
            graphql: None,
            in_flight: 0,
            concurrent_max: 4,
            backoff_until_secs: None,
            rate_limit_hits: 0,
            requests_total: 0,
            cache_hits: 0,
            etag_304s: 0,
        };
        assert_eq!(format_github_budget(&empty, now), None);

        let active = GitHubBudget {
            rest: Some(GitHubQuota {
                limit: 5000,
                remaining: 4960,
                reset_secs: 13_300,
            }),
            graphql: Some(GitHubQuota {
                limit: 5000,
                remaining: 4250,
                reset_secs: 12_520,
            }),
            in_flight: 1,
            concurrent_max: 4,
            backoff_until_secs: Some(10_080),
            rate_limit_hits: 2,
            requests_total: 10,
            cache_hits: 40,
            etag_304s: 5,
        };
        let formatted = format_github_budget(&active, now).unwrap();
        assert!(
            formatted.contains("waiting for GitHub (retry in 1m 20s)"),
            "{formatted}"
        );
        assert!(
            formatted.contains("GraphQL 4250/5000 (resets in 42m)"),
            "{formatted}"
        );
        assert!(
            formatted.contains("REST 4960/5000 (resets in 55m)"),
            "{formatted}"
        );
        assert!(formatted.contains("2 limit hits"), "{formatted}");
    }

    fn switch_args(action: Action, harness: StepHarness) -> Args {
        Args {
            action: Some(action),
            positional: Vec::new(),
            dir: None,
            prompt: None,
            flow: None,
            interactive: false,
            harness: Some(harness),
            fallback: false,
            effort: None,
            skills: None,
            hold: None,
            land_after: None,
            start_after: None,
            order: OrderArgs::default(),
            clear: false,
            timeout_secs: None,
            idle_secs: None,
            project: None,
            from: None,
        }
    }

    #[test]
    fn retry_and_resume_take_a_harness_to_switch_the_flow_to() {
        let mut retry = switch_args(Action::Retry, StepHarness::Claude);
        retry.dir = Some(PathBuf::from("/wt"));
        let Ok(ResolvedAction::Switch(switch)) = resolve_action(&retry) else {
            panic!("expected ResolvedAction::Switch");
        };
        assert_eq!(
            switch,
            SwitchArgs {
                to: FlowHarness::ClaudeCode,
                then: FlowControl::RetryStep,
                picked: Picked::One(Some(Path::new("/wt"))),
            }
        );

        let mut resume = switch_args(Action::Resume, StepHarness::Codex);
        resume.project = Some("garimpo".to_owned());
        resume.from = Some(StepHarness::Agy);
        let Ok(ResolvedAction::Switch(switch)) = resolve_action(&resume) else {
            panic!("expected ResolvedAction::Switch");
        };
        assert_eq!(
            switch,
            SwitchArgs {
                to: FlowHarness::Codex,
                then: FlowControl::Resume,
                picked: Picked::Many {
                    project: Some("garimpo"),
                    from: Some(FlowHarness::Antigravity),
                },
            }
        );
    }

    #[test]
    fn a_harness_switch_refuses_what_it_cannot_honour() {
        for action in [Action::Pause, Action::Skip, Action::Abort, Action::Status] {
            assert!(
                resolve_action(&switch_args(action, StepHarness::Claude)).is_err(),
                "{action:?} takes no --harness"
            );
        }
        let mut both = switch_args(Action::Retry, StepHarness::Claude);
        both.dir = Some(PathBuf::from("/wt"));
        both.project = Some("garimpo".to_owned());
        assert!(resolve_action(&both).is_err(), "--dir and --project");

        let mut no_harness = switch_args(Action::Retry, StepHarness::Claude);
        no_harness.harness = None;
        no_harness.from = Some(StepHarness::Agy);
        assert!(
            resolve_action(&no_harness).is_err(),
            "--from needs --harness"
        );

        let mut with_effort = switch_args(Action::Retry, StepHarness::Claude);
        with_effort.effort = Some("high".parse().unwrap());
        assert!(resolve_action(&with_effort).is_err());

        let mut with_limit = switch_args(Action::Resume, StepHarness::Claude);
        with_limit.timeout_secs = Some(60);
        assert!(resolve_action(&with_limit).is_err());

        let mut with_positional = switch_args(Action::Resume, StepHarness::Claude);
        with_positional.positional = vec!["/wt".to_owned()];
        assert!(resolve_action(&with_positional).is_err());
    }

    fn listed(
        worktree: u64,
        harness: Harness,
        next: Option<FlowHarness>,
        badge: &str,
    ) -> ListedFlow {
        let status = match badge {
            "merged" => api::flow_summary::Status::Merged(()),
            "pr open" => api::flow_summary::Status::PrOpen(()),
            "paused" | "taken over" => api::flow_summary::Status::Paused(api::FlowPausedStatus {
                reason: api::FlowPauseReason::StepFailed.into(),
                taken_over: badge == "taken over",
                notice_dismissed: false,
                limit_resets_at_secs: None,
                awaiting_idle: None,
            }),
            _ => api::flow_summary::Status::Running(()),
        };
        let said = FlowSummary {
            worktree,
            flow_name: "default".to_owned(),
            mode: api::FlowMode::Unattended.into(),
            harness: harness.to_api().into(),
            harness_next: next.map(|next| next.harness().to_api().into()),
            step_number: 1,
            step_total: 3,
            stage_label: "implement".to_owned(),
            badge: badge.to_owned(),
            status: Some(status),
            ..FlowSummary::default()
        };
        ListedFlow::of(&said).unwrap()
    }

    #[test]
    fn a_listed_flow_leads_with_its_title_and_still_says_its_folder() {
        let folder = Folder {
            name: "issue-1602".to_owned(),
            dir: "/w/lune/issue-1602".to_owned(),
        };
        let folders = Folders(BTreeMap::from([(WorktreeId::of(1).unwrap(), folder)]));
        let mut flow = listed(1, Harness::ClaudeCode, None, "running");
        let state = "  /w/lune/issue-1602  default (unattended)  claude  running";
        assert_eq!(
            summary_headlines(&flow, &folders),
            ["issue-1602", state],
            "a flow with no title goes by its worktree"
        );
        flow.row.title = flows::FlowTitle::folded("Show what each ship flow is doing");
        assert_eq!(
            summary_headlines(&flow, &folders),
            ["Show what each ship flow is doing", state]
        );
        let unlisted = listed(2, Harness::ClaudeCode, None, "running");
        assert_eq!(
            summary_headlines(&unlisted, &folders)[0],
            format!("worktree {}", unlisted.worktree)
        );
    }

    #[test]
    fn a_settling_flow_says_what_it_waits_for() {
        let mut settling = listed(1, Harness::ClaudeCode, None, "paused").row;
        assert_eq!(waiting_said(&settling), None);
        settling.awaiting_idle = Some("current step is still ending".to_owned());
        assert_eq!(
            waiting_said(&settling).as_deref(),
            Some("waiting: current step is still ending")
        );
    }

    #[test]
    fn many_flows_switch_by_project_and_harness_and_skip_the_settled() {
        let wt = |id| WorktreeId::of(id).unwrap();
        let flows = [
            listed(1, Harness::Antigravity, None, "paused"),
            listed(2, Harness::Antigravity, None, "running"),
            listed(3, Harness::Codex, None, "paused"),
            listed(4, Harness::Antigravity, None, "merged"),
            listed(5, Harness::ClaudeCode, None, "paused"),
            listed(
                6,
                Harness::ClaudeCode,
                Some(FlowHarness::Antigravity),
                "running",
            ),
            listed(7, Harness::Antigravity, None, "paused"),
            listed(8, Harness::Antigravity, None, "taken over"),
            listed(9, Harness::Antigravity, None, "pr open"),
        ];
        let projects: BTreeMap<WorktreeId, String> = [1, 2, 3, 4, 5, 6, 8, 9]
            .into_iter()
            .map(|id| (wt(id), "garimpo".to_owned()))
            .chain([(wt(7), "lune".to_owned())])
            .collect();
        let to = FlowHarness::ClaudeCode;
        let garimpo = picked_flows(&flows, &projects, to, Some("garimpo"), None);
        assert_eq!(
            garimpo.switched,
            [wt(1), wt(2), wt(3), wt(6)],
            "a finished flow and one already on the harness stay out"
        );
        assert_eq!(
            garimpo.taken_over,
            [wt(8)],
            "a flow the user took over is not retried under them"
        );
        assert_eq!(
            picked_flows(&flows, &projects, to, None, Some(FlowHarness::Antigravity)).switched,
            [wt(1), wt(2), wt(7)]
        );
        assert_eq!(
            picked_flows(
                &flows,
                &projects,
                to,
                Some("garimpo"),
                Some(FlowHarness::Antigravity)
            )
            .switched,
            [wt(1), wt(2)]
        );
        let nothing = picked_flows(&flows, &projects, to, Some("nothing"), None);
        assert!(nothing.switched.is_empty() && nothing.taken_over.is_empty());
    }

    #[test]
    fn a_flow_names_the_harness_it_switches_to() {
        let pending = listed(
            1,
            Harness::Antigravity,
            Some(FlowHarness::ClaudeCode),
            "running",
        );
        assert_eq!(pending.row.harness_said(), "agy → claude at its next step");
        assert_eq!(pending.runs_on(), Some(FlowHarness::Antigravity));
        let settled = listed(1, Harness::ClaudeCode, None, "paused");
        assert_eq!(settled.row.harness_said(), "claude");
    }

    #[test]
    fn paused_status_only_suggests_idle_awaiting_controls_as_next() {
        let mut ending = listed(1, Harness::ClaudeCode, None, "paused");
        ending.row.controls = vec![flows::FlowControl::DismissNotice, flows::FlowControl::Abort];
        assert_eq!(next_control(&ending.row), None);

        let mut ready = listed(1, Harness::ClaudeCode, None, "paused");
        ready.row.controls = vec![
            flows::FlowControl::Resume,
            flows::FlowControl::RetryStep,
            flows::FlowControl::Abort,
        ];
        assert_eq!(next_control(&ready.row), Some(flows::FlowControl::Resume));

        let mut held = listed(1, Harness::ClaudeCode, None, "held");
        held.row.status = flows::FlowStatus::Held {
            notice_dismissed: false,
        };
        held.row.controls = vec![
            flows::FlowControl::Advance,
            flows::FlowControl::DismissNotice,
            flows::FlowControl::Abort,
        ];
        assert_eq!(next_control(&held.row), Some(flows::FlowControl::Advance));
        assert_eq!(
            next_hint(&held.row, flows::FlowControl::Advance),
            "lune flow advance (release hold and land)"
        );

        let mut waiting = listed(1, Harness::ClaudeCode, None, "waiting");
        waiting.row.status = flows::FlowStatus::WaitingInteractive;
        waiting.row.controls = vec![flows::FlowControl::Advance, flows::FlowControl::Abort];
        assert_eq!(
            next_hint(&waiting.row, flows::FlowControl::Advance),
            "lune flow advance"
        );

        let mut confirm = listed(1, Harness::ClaudeCode, None, "merge?");
        confirm.row.status = flows::FlowStatus::ConfirmMerge;
        confirm.row.controls = vec![flows::FlowControl::Advance, flows::FlowControl::Abort];
        assert_eq!(
            next_hint(&confirm.row, flows::FlowControl::Advance),
            "lune flow advance"
        );
    }

    fn action_args(action: Action) -> Args {
        Args {
            action: Some(action),
            dir: Some(PathBuf::from("/wt")),
            ..limit_args(&[], None, None, None)
        }
    }

    fn number(number: u32) -> flows::AskedDependency {
        flows::AskedDependency::PrNumber(NonZeroU32::new(number).unwrap())
    }

    #[test]
    fn resolve_action_parses_flow_hold_variants_and_rejects_conflicts() {
        let hold_args = |positional: &[&str], hold: Option<&str>, land_after: Option<&str>| Args {
            positional: positional.iter().map(|s| (*s).to_owned()).collect(),
            hold: hold.map(str::to_owned),
            land_after: land_after.map(str::to_owned),
            ..action_args(Action::Hold)
        };
        let change = |args: &Args| {
            let ResolvedAction::Hold { dir, change } = resolve_action(args)? else {
                panic!("expected ResolvedAction::Hold");
            };
            assert_eq!(dir, Some(Path::new("/wt")));
            Ok::<_, String>(change)
        };
        let reason =
            |said| HoldChange::Land(CliLandHold::Manual(Some(HoldReason::parse(said).unwrap())));

        assert_eq!(
            change(&hold_args(&[], None, None)),
            Ok(HoldChange::Land(CliLandHold::Manual(None)))
        );
        assert_eq!(
            change(&hold_args(&["wait", "for", "QA"], None, None)),
            Ok(reason("wait for QA"))
        );
        assert_eq!(
            change(&hold_args(&[], None, Some("#42"))),
            Ok(HoldChange::Land(CliLandHold::After(CliTarget::Typed(
                number(42)
            ))))
        );
        let start_after = || Args {
            start_after: Some("#42".to_owned()),
            ..action_args(Action::Hold)
        };
        assert_eq!(
            change(&start_after()),
            Ok(HoldChange::Start(CliTarget::Typed(number(42))))
        );

        let cleared = |args: Args| {
            change(&Args {
                clear: true,
                ..args
            })
        };
        assert_eq!(cleared(hold_args(&[], None, None)), Ok(HoldChange::Clear));
        assert!(cleared(hold_args(&["reason"], None, None)).is_err());
        assert!(cleared(hold_args(&[], Some("reason"), None)).is_err());
        assert!(cleared(hold_args(&[], None, Some("#42"))).is_err());
        assert!(cleared(start_after()).is_err());
        assert!(change(&hold_args(&["reason"], Some("other"), None)).is_err());
        assert!(change(&hold_args(&[], Some("reason"), Some("#42"))).is_err());
        let both = Args {
            land_after: Some("#42".to_owned()),
            ..start_after()
        };
        assert!(change(&both).is_err());
    }

    #[test]
    fn a_move_takes_one_place_and_only_a_start_or_a_move_takes_first() {
        let here = tempfile::tempdir().unwrap();
        let order = |first, last, before: Option<&Path>| OrderArgs {
            first,
            last,
            before: before.map(|dir| dir.display().to_string()),
        };
        let asked = |action, order| {
            resolve_action(&Args {
                order,
                ..action_args(action)
            })
            .map(|resolved| match resolved {
                ResolvedAction::Move { to, .. } => to,
                _ => panic!("expected ResolvedAction::Move"),
            })
        };
        assert_eq!(
            asked(Action::Move, order(true, false, None)),
            Ok(CliMove::First)
        );
        assert_eq!(
            asked(Action::Move, order(false, true, None)),
            Ok(CliMove::Last)
        );
        assert_eq!(
            asked(Action::Move, order(false, false, Some(here.path()))),
            Ok(CliMove::Before(here.path().to_owned()))
        );
        let nowhere = here.path().join("gone");
        for refused in [
            order(false, false, None),
            order(true, true, None),
            order(true, false, Some(here.path())),
            order(false, false, Some(&nowhere)),
        ] {
            let why = asked(Action::Move, refused.clone());
            assert!(why.is_err(), "{refused:?}");
        }
        for action in [Action::Hold, Action::Pause, Action::List] {
            let why = asked(action, order(true, false, None)).unwrap_err();
            assert!(why.contains("--first applies to"), "{why}");
        }
        let why = asked(Action::Start, order(false, true, None)).unwrap_err();
        assert!(why.contains("--last and --before"), "{why}");
    }

    #[test]
    fn a_start_says_what_it_waits_for_and_that_it_goes_first() {
        let args = Args {
            harness: Some(StepHarness::Claude),
            start_after: Some("#1602".to_owned()),
            land_after: Some("#7".to_owned()),
            order: OrderArgs {
                first: true,
                ..OrderArgs::default()
            },
            ..action_args(Action::Start)
        };
        let ResolvedAction::Start(start) = resolve_action(&args).unwrap() else {
            panic!("expected ResolvedAction::Start");
        };
        assert_eq!(
            start.terms.resolve_in(&[]),
            Ok(flows::AskedTerms {
                land_hold: Some(flows::StartLandHold::After(number(7))),
                start_after: Some(number(1602)),
                first: true,
            })
        );
    }

    #[test]
    fn clearing_a_hold_clears_each_dependency_the_flow_has() {
        use luned::api::set_flow_hold_request::Hold;
        let cleared = |row: Option<&FlowRow>| -> Vec<bool> {
            clear_requests(WorktreeId::of(1).unwrap(), row)
                .into_iter()
                .map(|request| match request.hold {
                    Some(Hold::ClearStartAfter(())) => true,
                    Some(Hold::Clear(())) => false,
                    other => panic!("{other:?} clears nothing"),
                })
                .collect()
        };
        let after = || flows::DependencySummary {
            target: "#7".to_owned(),
            worktree: None,
            pull: None,
        };
        let mut row = listed(1, Harness::ClaudeCode, None, "queued").row;
        assert_eq!(cleared(None), [false]);
        assert_eq!(cleared(Some(&row)), [false]);
        row.start_after = Some(after());
        assert_eq!(cleared(Some(&row)), [true]);
        row.land_after = Some(after());
        row.pending_land_hold = Some("lands after #7".to_owned());
        assert_eq!(cleared(Some(&row)), [true, false]);
    }

    #[test]
    fn waiting_flows_list_last_in_the_order_they_start() {
        let queued = |worktree, up_next| {
            let mut flow = listed(worktree, Harness::ClaudeCode, None, "queued");
            flow.row.status = flows::FlowStatus::Queued;
            flow.row.up_next = NonZeroU32::new(up_next);
            flow
        };
        let mut running = listed(9, Harness::ClaudeCode, None, "running");
        running.row.status = flows::FlowStatus::Running;
        let shown = in_order(vec![queued(1, 2), queued(2, 0), queued(3, 1), running]);
        let shown: Vec<u64> = shown.iter().map(|flow| flow.worktree.get()).collect();
        assert_eq!(shown, [9, 3, 1, 2]);
    }

    #[test]
    fn terms_take_a_reason_a_pull_request_a_number_or_a_folder_and_refuse_conflicts() {
        let at = Where {
            cwd: PathBuf::from("/repo"),
            home: Some(PathBuf::from("/home/user")),
        };
        let is_dir =
            |path: &Path| path == Path::new("/repo/wt-1") || path == Path::new("/home/user/wt-2");
        let terms = |flags: TermFlags<'_>| parse_cli_terms_in(flags, &at, is_dir);
        let held = |hold| TermFlags {
            hold: Some(hold),
            ..TermFlags::default()
        };
        let land_after = |target| TermFlags {
            land_after: Some(target),
            ..TermFlags::default()
        };
        let start_after = |target| TermFlags {
            start_after: Some(target),
            ..TermFlags::default()
        };

        assert_eq!(terms(TermFlags::default()), Ok(CliTerms::default()));
        assert_eq!(
            terms(held("")).unwrap().land_hold,
            Some(CliLandHold::Manual(None))
        );
        assert_eq!(
            terms(held("  wait for deploy  ")).unwrap().land_hold,
            Some(CliLandHold::Manual(Some(
                HoldReason::parse("wait for deploy").unwrap()
            )))
        );
        let url = "https://github.com/acme/repo/pull/42";
        let targets = [
            (
                url,
                CliTarget::Typed(flows::AskedDependency::Pr(PullPage::parse(url).unwrap())),
            ),
            ("#42", CliTarget::Typed(number(42))),
            ("wt-1", CliTarget::Dir(PathBuf::from("/repo/wt-1"))),
            ("~/wt-2", CliTarget::Dir(PathBuf::from("/home/user/wt-2"))),
        ];
        for (said, target) in targets {
            assert_eq!(
                terms(land_after(said)).unwrap().land_hold,
                Some(CliLandHold::After(target.clone())),
                "{said}"
            );
            assert_eq!(terms(start_after(said)).unwrap().start_after, Some(target));
        }
        assert!(
            terms(TermFlags {
                land_after: Some("#42"),
                ..held("")
            })
            .is_err()
        );
        for refused in ["#0", "#", "#4x", "", "not-a-dir"] {
            assert!(terms(land_after(refused)).is_err(), "{refused:?}");
            let why = terms(start_after(refused)).unwrap_err();
            assert!(refused.starts_with('#') || !why.is_empty(), "{refused:?}");
        }
        let why = terms(start_after("")).unwrap_err();
        assert!(why.starts_with("--start-after"), "{why}");
    }

    #[test]
    fn launch_warnings_filter_invalid_deduplicate_escape_and_track_per_pid_baselines() {
        let warning = |pid, number, text: &str| LaunchWarning {
            pid,
            number,
            text: text.to_owned(),
        };
        let texts = |warnings: Vec<ValidLaunchWarning>| -> Vec<String> {
            warnings
                .into_iter()
                .map(ValidLaunchWarning::into_text)
                .collect()
        };
        let before = vec![
            warning(0, 99, "ignored zero pid"),
            warning(10, 0, "ignored zero number"),
            warning(10, 5, "   "),
            warning(10, 2, "old warning"),
            warning(10, 3, "latest baseline"),
            warning(20, 1, "other pid baseline"),
        ];
        let baseline = LaunchWarningBaseline::from_snapshot(&before);
        assert!(baseline.is_observed());

        let after = vec![
            warning(10, 2, "old warning"),
            warning(10, 3, "latest baseline"),
            warning(20, 1, "other pid baseline"),
            warning(0, 4, "zero pid"),
            warning(10, 0, "zero number"),
            warning(10, 4, "   "),
            warning(10, 5, "  mcp server failed\x1b[31m  "),
            warning(10, 5, "duplicate number"),
            warning(7, 1, "restarted daemon warning"),
        ];
        assert_eq!(
            texts(baseline.fresh(&after)),
            vec!["mcp server failed\\x1b[31m", "restarted daemon warning"]
        );
        assert_eq!(
            texts(LaunchWarningBaseline::empty().fresh(&[warning(10, 1, "first warning")])),
            vec!["first warning"]
        );
        assert_eq!(
            texts(LaunchWarningBaseline::Unavailable.fresh(&[warning(
                10,
                1,
                "pre-existing warning"
            )])),
            Vec::<String>::new()
        );
    }

    #[test]
    fn resolve_action_handles_fallback_flag_and_harness_selection() {
        let base = |action: Action, harness: Option<StepHarness>, fallback: bool| Args {
            action: Some(action),
            positional: Vec::new(),
            dir: None,
            prompt: None,
            flow: None,
            interactive: false,
            harness,
            fallback,
            effort: None,
            skills: None,
            hold: None,
            land_after: None,
            start_after: None,
            order: OrderArgs::default(),
            clear: false,
            timeout_secs: None,
            idle_secs: None,
            project: None,
            from: None,
        };

        let auto_args = base(Action::Start, None, false);
        let ResolvedAction::Start(auto) = resolve_action(&auto_args).unwrap() else {
            panic!("expected Start");
        };
        assert_eq!(auto.harness_selection, HarnessSelection::Auto);

        let pinned_args = base(Action::Start, Some(StepHarness::Claude), false);
        let ResolvedAction::Start(pinned) = resolve_action(&pinned_args).unwrap() else {
            panic!("expected Start");
        };
        assert_eq!(pinned.harness_selection, HarnessSelection::Pinned);

        let fallback_args = base(Action::Start, Some(StepHarness::Claude), true);
        let ResolvedAction::Start(fallback) = resolve_action(&fallback_args).unwrap() else {
            panic!("expected Start");
        };
        assert_eq!(fallback.harness_selection, HarnessSelection::Fallback);

        assert!(resolve_action(&base(Action::Start, None, true)).is_err());
        assert!(resolve_action(&base(Action::Status, None, true)).is_err());
        assert!(resolve_action(&base(Action::Resume, Some(StepHarness::Claude), true)).is_err());
    }
}

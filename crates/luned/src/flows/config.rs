use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use lune_domain::agent::{FlowHarness, Harness};
use lune_domain::flows::{
    CI_SETTLE_SECS_DEFAULT, Effort, FIX_CHECKS_ATTEMPTS_MAX_DEFAULT, FLOW_NAME_DEFAULT, FLOWS_MAX,
    FlowPolicy, FlowSlots, FlowSpec, InteractiveLandPolicy, MergeMethod,
    REBASE_ATTEMPTS_MAX_DEFAULT, ReviewSkills, STAGE_SKILLS_MAX, STAGES_MAX,
    STEP_IDLE_SECS_DEFAULT, STEP_TIMEOUT_SECS_DEFAULT, SharedRepository, SkillName, StageKind,
    StageSpec, StepIdle, StepTimeout, default_review_skills, default_skill_label,
};
use lune_domain::harnesses::{HarnessConfig, LeaveAtPercent};
use serde::Deserialize;
use toml::Value;

pub use crate::config_file::ConfigStamp;
use crate::config_file::{OwnerPolicy, read_config_file_with_stamp};
use crate::prune_config::{self, LoadedPrune};

const FLOWS_DEFINED_MAX: usize = 64;

const FLOWS_TABLE_ENTRIES_MAX: usize = 256;

const CONFIG_WARNINGS_MAX: usize = 64;

const SHARED_TURNS_REPOS_MAX: usize = 256;

const RUNNING_FLOWS_KEYS: [&str; 2] = ["machine_max", "project_max"];

const REVIEW_KEYS: [&str; 2] = ["skills", "voice_skill"];

const LANDING_KEYS: [&str; 1] = ["shared_turns"];

const HARNESSES_KEYS: [&str; 2] = ["order", "leave_at_percent"];

const HARNESSES_LEAVE_ENTRIES_MAX: usize = 32;

const _: () = assert!(HARNESSES_LEAVE_ENTRIES_MAX >= FlowHarness::ALL.len());

const _: () = assert!(FLOWS_DEFINED_MAX > 0);
const _: () = assert!(FLOWS_TABLE_ENTRIES_MAX >= FLOWS_DEFINED_MAX);
const _: () = assert!(CONFIG_WARNINGS_MAX > 0);
const _: () = assert!(SHARED_TURNS_REPOS_MAX > 0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoadedSlots {
    Resolved(FlowSlots),
    Fallback,
}

impl LoadedSlots {
    #[must_use]
    pub const fn effective(self) -> FlowSlots {
        match self {
            LoadedSlots::Resolved(slots) => slots,
            LoadedSlots::Fallback => FlowSlots::UNLIMITED,
        }
    }

    #[must_use]
    pub const fn or_keep(self, previous: FlowSlots) -> FlowSlots {
        match self {
            LoadedSlots::Resolved(slots) => slots,
            LoadedSlots::Fallback => previous,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewConfig {
    pub skills: ReviewSkills,
    pub voice_skill: Option<SkillName>,
}

impl Default for ReviewConfig {
    fn default() -> Self {
        Self {
            skills: default_review_skills(),
            voice_skill: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoadedSharedTurns {
    Resolved(BTreeSet<SharedRepository>),
    Fallback,
}

impl LoadedSharedTurns {
    #[must_use]
    pub fn effective(&self) -> BTreeSet<SharedRepository> {
        match self {
            LoadedSharedTurns::Resolved(repos) => repos.clone(),
            LoadedSharedTurns::Fallback => BTreeSet::new(),
        }
    }

    #[must_use]
    pub fn or_keep(&self, previous: &BTreeSet<SharedRepository>) -> BTreeSet<SharedRepository> {
        match self {
            LoadedSharedTurns::Resolved(repos) => repos.clone(),
            LoadedSharedTurns::Fallback => previous.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoadedHarnesses {
    Resolved(HarnessConfig),
    Fallback,
}

impl LoadedHarnesses {
    #[must_use]
    pub fn effective(&self) -> HarnessConfig {
        match self {
            LoadedHarnesses::Resolved(config) => config.clone(),
            LoadedHarnesses::Fallback => HarnessConfig::default(),
        }
    }

    #[must_use]
    pub fn or_keep(&self, previous: &HarnessConfig) -> HarnessConfig {
        match self {
            LoadedHarnesses::Resolved(config) => config.clone(),
            LoadedHarnesses::Fallback => previous.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadedFlows {
    pub(super) specs: BTreeMap<String, Result<FlowSpec, String>>,
    pub slots: LoadedSlots,
    pub shared_turns: LoadedSharedTurns,
    pub harnesses: LoadedHarnesses,
    pub review: ReviewConfig,
    pub prune: LoadedPrune,
    pub warnings: Vec<String>,
}

impl Default for LoadedFlows {
    fn default() -> Self {
        let mut specs = BTreeMap::new();
        specs.insert(FLOW_NAME_DEFAULT.to_owned(), Ok(FlowSpec::default_spec()));
        LoadedFlows {
            specs,
            slots: LoadedSlots::Resolved(FlowSlots::UNLIMITED),
            shared_turns: LoadedSharedTurns::Resolved(BTreeSet::new()),
            harnesses: LoadedHarnesses::Resolved(HarnessConfig::default()),
            review: ReviewConfig::default(),
            prune: LoadedPrune::Resolved(prune_config::PruneConfig::default()),
            warnings: Vec::new(),
        }
    }
}

impl LoadedFlows {
    fn define(&mut self, name: &str, value: &Value) {
        let spec = parse_flow_spec(name, value);
        if let Err(why) = &spec {
            push_warning(&mut self.warnings, format!("flow {name:?}: {why}"));
        }
        self.specs.insert(name.to_owned(), spec);
    }

    #[must_use]
    pub fn get(&self, name: &str) -> Option<&FlowSpec> {
        self.specs.get(name)?.as_ref().ok()
    }

    pub fn for_start(&self, name: &str) -> Result<&FlowSpec, String> {
        match self.specs.get(name) {
            Some(Ok(spec)) => Ok(spec),
            Some(Err(why)) => Err(format!("flow {name:?}: {why}")),
            None => Err(format!("unknown flow {name:?}")),
        }
    }

    #[must_use]
    pub fn names(&self) -> Vec<String> {
        self.specs
            .iter()
            .filter(|(_, spec)| spec.is_ok())
            .map(|(name, _)| name.clone())
            .collect()
    }
}

#[must_use]
pub fn config_path() -> Option<PathBuf> {
    crate::config_file::config_path()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StampedConfig {
    pub loaded: LoadedFlows,
    pub stamp: Option<ConfigStamp>,
}

#[must_use]
pub fn stamp_of(path: &Path) -> Option<ConfigStamp> {
    crate::config_file::stamp_of(path)
}

#[must_use]
pub fn load() -> LoadedFlows {
    load_with_stamp().loaded
}

#[must_use]
pub fn load_with_stamp() -> StampedConfig {
    let Some(path) = config_path() else {
        return StampedConfig {
            loaded: LoadedFlows::default(),
            stamp: None,
        };
    };
    load_from_with_stamp(&path)
}

#[must_use]
pub fn load_from(path: &Path) -> LoadedFlows {
    load_from_with_stamp(path).loaded
}

#[must_use]
pub fn load_from_with_stamp(path: &Path) -> StampedConfig {
    match read_config_file_with_stamp(path, OwnerPolicy::CurrentUserOnly) {
        Ok(Some(read)) => StampedConfig {
            loaded: parse_flows_toml(&read.content),
            stamp: Some(read.stamp),
        },
        Ok(None) => StampedConfig {
            loaded: LoadedFlows::default(),
            stamp: None,
        },
        Err(failed) => StampedConfig {
            loaded: LoadedFlows {
                slots: LoadedSlots::Fallback,
                shared_turns: LoadedSharedTurns::Fallback,
                harnesses: LoadedHarnesses::Fallback,
                prune: LoadedPrune::Fallback,
                warnings: vec![format!(
                    "{}: {}",
                    path.display(),
                    failed.error.format_reason()
                )],
                ..LoadedFlows::default()
            },
            stamp: failed.stamp,
        },
    }
}

#[must_use]
pub fn parse_flows_toml(content: &str) -> LoadedFlows {
    let mut loaded = LoadedFlows::default();
    let table: Value = match toml::from_str(content) {
        Ok(value) => value,
        Err(error) => {
            loaded.slots = LoadedSlots::Fallback;
            loaded.shared_turns = LoadedSharedTurns::Fallback;
            loaded.harnesses = LoadedHarnesses::Fallback;
            loaded.prune = LoadedPrune::Fallback;
            loaded
                .warnings
                .push(format!("config.toml did not parse: {error}"));
            return loaded;
        }
    };
    if let Some(running) = table.get("running_flows") {
        match parse_slots(running) {
            Ok(slots) => loaded.slots = LoadedSlots::Resolved(slots),
            Err(why) => {
                loaded.slots = LoadedSlots::Fallback;
                push_warning(&mut loaded.warnings, format!("[running_flows] {why}"));
            }
        }
    }
    if let Some(landing) = table.get("landing") {
        match parse_landing_shared_turns(landing) {
            Ok(repos) => loaded.shared_turns = LoadedSharedTurns::Resolved(repos),
            Err(why) => {
                loaded.shared_turns = LoadedSharedTurns::Fallback;
                push_warning(&mut loaded.warnings, format!("[landing] {why}"));
            }
        }
    }
    if let Some(harnesses) = table.get("harnesses") {
        match parse_harnesses_config(harnesses) {
            Ok(config) => loaded.harnesses = LoadedHarnesses::Resolved(config),
            Err(why) => {
                loaded.harnesses = LoadedHarnesses::Fallback;
                push_warning(&mut loaded.warnings, format!("[harnesses] {why}"));
            }
        }
    }
    if let Some(review) = table.get("review") {
        match parse_review_config(review) {
            Ok(config) => loaded.review = config,
            Err(why) => push_warning(&mut loaded.warnings, format!("[review] {why}")),
        }
    }
    let parsed_prune = prune_config::parse_from_table(&table);
    loaded.prune = parsed_prune.prune;
    for warning in parsed_prune.warnings {
        push_warning(&mut loaded.warnings, warning);
    }
    let Some(flows) = table.get("flows") else {
        return loaded;
    };
    let Some(flows_table) = flows.as_table() else {
        loaded
            .warnings
            .push("[flows] must be a table of named flows".to_owned());
        return loaded;
    };
    if let Some(default) = flows_table.get(FLOW_NAME_DEFAULT) {
        loaded.define(FLOW_NAME_DEFAULT, default);
    }
    let mut defined = usize::from(loaded.get(FLOW_NAME_DEFAULT).is_some());
    for (seen, (name, value)) in flows_table.iter().enumerate() {
        if seen >= FLOWS_TABLE_ENTRIES_MAX {
            push_warning(
                &mut loaded.warnings,
                format!(
                    "[flows] has more than {FLOWS_TABLE_ENTRIES_MAX} entries; remaining entries skipped"
                ),
            );
            break;
        }
        if name == FLOW_NAME_DEFAULT {
            continue;
        }
        if defined >= FLOWS_DEFINED_MAX {
            push_warning(
                &mut loaded.warnings,
                format!("flow {name:?} skipped: exceeds limit of {FLOWS_DEFINED_MAX} flows"),
            );
            break;
        }
        loaded.define(name, value);
        defined += usize::from(loaded.get(name).is_some());
    }
    assert!(defined <= FLOWS_DEFINED_MAX);
    assert!(loaded.specs.len() <= FLOWS_TABLE_ENTRIES_MAX + 1);
    assert!(loaded.warnings.len() <= CONFIG_WARNINGS_MAX);
    loaded
}

fn push_warning(warnings: &mut Vec<String>, message: String) {
    if warnings.len() < CONFIG_WARNINGS_MAX {
        warnings.push(message);
    }
}

fn parse_slots(value: &Value) -> Result<FlowSlots, String> {
    let table = value
        .as_table()
        .ok_or_else(|| "must be a table".to_owned())?;
    if let Some(unknown) = table
        .keys()
        .find(|key| !RUNNING_FLOWS_KEYS.contains(&key.as_str()))
    {
        return Err(format!(
            "has {unknown:?}, which is neither machine_max nor project_max"
        ));
    }
    let read = |key: &str| {
        let unset = u64::try_from(FLOWS_MAX).expect("usize fits u64");
        let max = read_u64(table, key, unset)?;
        usize::try_from(max).map_err(|_| format!("{key} {max} must be in 1..={FLOWS_MAX}"))
    };
    let machine = read("machine_max")?;
    let project = read("project_max")?;
    FlowSlots::of(machine, project)
}

fn parse_landing_shared_turns(value: &Value) -> Result<BTreeSet<SharedRepository>, String> {
    let table = value
        .as_table()
        .ok_or_else(|| "must be a table".to_owned())?;
    if let Some(unknown) = table
        .keys()
        .find(|key| !LANDING_KEYS.contains(&key.as_str()))
    {
        return Err(format!("has {unknown:?}, which is not shared_turns"));
    }
    let Some(raw) = table.get("shared_turns") else {
        return Ok(BTreeSet::new());
    };
    let items = raw
        .as_array()
        .ok_or_else(|| "shared_turns must be an array of repository names".to_owned())?;
    if items.len() > SHARED_TURNS_REPOS_MAX {
        return Err(format!(
            "shared_turns lists {} repositories, exceeding limit of {SHARED_TURNS_REPOS_MAX}",
            items.len()
        ));
    }
    let mut repositories = BTreeSet::new();
    for item in items {
        let entry = item
            .as_str()
            .ok_or_else(|| "shared_turns entries must be strings".to_owned())?;
        repositories.insert(SharedRepository::parse(entry)?);
    }
    assert!(repositories.len() <= SHARED_TURNS_REPOS_MAX);
    Ok(repositories)
}

fn parse_harnesses_config(value: &Value) -> Result<HarnessConfig, String> {
    let table = value
        .as_table()
        .ok_or_else(|| "must be a table".to_owned())?;
    if let Some(unknown) = table
        .keys()
        .find(|key| !HARNESSES_KEYS.contains(&key.as_str()))
    {
        return Err(format!(
            "has {unknown:?}, which is neither order nor leave_at_percent"
        ));
    }
    let order = match table.get("order") {
        None => Vec::new(),
        Some(raw) => {
            let items = raw
                .as_array()
                .ok_or_else(|| "order must be an array of harness names".to_owned())?;
            if items.is_empty() {
                return Err("order must list at least one harness".to_owned());
            }
            if items.len() > FlowHarness::ALL.len() {
                return Err(format!(
                    "order lists {} harnesses, exceeding {}",
                    items.len(),
                    FlowHarness::ALL.len()
                ));
            }
            let mut parsed = Vec::with_capacity(items.len());
            for item in items {
                let name = item
                    .as_str()
                    .ok_or_else(|| "order entries must be harness strings".to_owned())?;
                let harness = Harness::from_config_key(name).ok_or_else(|| {
                    format!(
                        "order has unknown harness {name:?}; expected claude, pi, agy, or codex"
                    )
                })?;
                let flow_harness = FlowHarness::of(harness)?;
                if parsed.contains(&flow_harness) {
                    return Err(format!("order lists {:?} twice", flow_harness.program()));
                }
                parsed.push(flow_harness);
            }
            parsed
        }
    };
    let mut leave = [LeaveAtPercent::DEFAULT; FlowHarness::ALL.len()];
    if let Some(raw) = table.get("leave_at_percent") {
        let leave_table = raw
            .as_table()
            .ok_or_else(|| "leave_at_percent must be a table keyed by harness".to_owned())?;
        if leave_table.len() > HARNESSES_LEAVE_ENTRIES_MAX {
            return Err(format!(
                "leave_at_percent has more than {HARNESSES_LEAVE_ENTRIES_MAX} entries"
            ));
        }
        let mut seen = [None::<&str>; FlowHarness::ALL.len()];
        for (key, entry) in leave_table {
            let harness = Harness::from_config_key(key).ok_or_else(|| {
                format!(
                    "leave_at_percent has unknown harness {key:?}; expected claude, pi, agy, or codex"
                )
            })?;
            let flow_harness = FlowHarness::of(harness)?;
            let idx = FlowHarness::ALL
                .iter()
                .position(|&h| h == flow_harness)
                .expect("every FlowHarness is in FlowHarness::ALL");
            if let Some(first) = seen[idx].replace(key) {
                return Err(format!(
                    "leave_at_percent.{key}: {first:?} already names this harness"
                ));
            }
            let raw_int = entry
                .as_integer()
                .ok_or_else(|| format!("leave_at_percent.{key} must be an integer in 1..=100"))?;
            let raw_u64 = u64::try_from(raw_int)
                .map_err(|_| format!("leave_at_percent.{key} {raw_int} must be in 1..=100"))?;
            leave[idx] = LeaveAtPercent::parse(raw_u64)
                .map_err(|why| format!("leave_at_percent.{key}: {why}"))?;
        }
    }
    HarnessConfig::new(order, leave)
}

fn parse_review_config(value: &Value) -> Result<ReviewConfig, String> {
    let table = value
        .as_table()
        .ok_or_else(|| "must be a table".to_owned())?;
    if let Some(unknown) = table
        .keys()
        .find(|key| !REVIEW_KEYS.contains(&key.as_str()))
    {
        return Err(format!(
            "has {unknown:?}, which is neither skills nor voice_skill"
        ));
    }
    let skills = match table.get("skills") {
        None => default_review_skills(),
        Some(raw) => {
            let items = raw
                .as_array()
                .ok_or_else(|| "skills must be an array of strings".to_owned())?;
            parse_stage_skills(items.iter().map(Value::as_str))?
        }
    };
    let voice_skill = match table.get("voice_skill") {
        None => None,
        Some(raw) => {
            let text = raw
                .as_str()
                .ok_or_else(|| "voice_skill must be a string".to_owned())?;
            Some(parse_config_skill(text)?)
        }
    };
    Ok(ReviewConfig {
        skills,
        voice_skill,
    })
}

fn parse_flow_spec(name: &str, value: &Value) -> Result<FlowSpec, String> {
    let table = value
        .as_table()
        .ok_or_else(|| "must be a table".to_owned())?;
    let default = FlowSpec::default_spec();
    let stages = match table.get("stages") {
        Some(raw) => parse_stages(raw)?,
        None => default.stages,
    };
    let rebase_attempts_max = read_u32(table, "rebase_attempts_max", REBASE_ATTEMPTS_MAX_DEFAULT)?;
    let fix_checks_attempts_max = read_u32(
        table,
        "fix_checks_attempts_max",
        FIX_CHECKS_ATTEMPTS_MAX_DEFAULT,
    )?;
    let wait_for_all_checks = read_bool(table, "wait_for_all_checks", true)?;
    let step_timeout = StepTimeout::of(read_u64(
        table,
        "step_timeout_secs",
        STEP_TIMEOUT_SECS_DEFAULT,
    )?)?;
    let step_idle = StepIdle::of(read_u64(table, "step_idle_secs", STEP_IDLE_SECS_DEFAULT)?)?;
    let ci_settle_secs = read_u64(table, "ci_settle_secs", CI_SETTLE_SECS_DEFAULT)?;
    let interactive_land = match table.get("interactive_land") {
        None => InteractiveLandPolicy::CheckThenConfirmMerge,
        Some(raw) => match raw.as_str() {
            Some("confirm" | "check") => InteractiveLandPolicy::CheckThenConfirmMerge,
            Some("stop" | "ready") => InteractiveLandPolicy::StopWithPrOpen,
            _ => {
                return Err("interactive_land must be \"confirm\" or \"stop\"".to_owned());
            }
        },
    };
    let merge_method = match table.get("merge_method") {
        None => MergeMethod::Squash,
        Some(raw) => match raw.as_str() {
            Some("squash") => MergeMethod::Squash,
            Some("merge") => MergeMethod::Merge,
            Some("rebase") => MergeMethod::Rebase,
            _ => {
                return Err("merge_method must be \"squash\", \"merge\", or \"rebase\"".to_owned());
            }
        },
    };
    let spec = FlowSpec {
        effort_override: None,
        name: name.to_owned(),
        stages,
        policy: FlowPolicy {
            rebase_attempts_max,
            fix_checks_attempts_max,
            wait_for_all_checks,
            step_timeout,
            step_idle,
            ci_settle_secs,
            interactive_land,
            merge_method,
        },
    };
    spec.validate()?;
    Ok(spec)
}

fn parse_stages(value: &Value) -> Result<Vec<StageSpec>, String> {
    let items = value
        .as_array()
        .ok_or_else(|| "stages must be an array".to_owned())?;
    if items.len() > STAGES_MAX {
        return Err(format!(
            "stages defines {} entries, exceeding limit of {STAGES_MAX}",
            items.len()
        ));
    }
    let mut stages = Vec::with_capacity(items.len());
    for item in items {
        stages.push(parse_stage(item)?);
    }
    assert!(stages.len() <= STAGES_MAX);
    Ok(stages)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StageTableOnDisk {
    effort: Option<Effort>,
    kind: Option<StageKindName>,
    label: Option<String>,
    skill: Option<String>,
    skills: Option<Vec<String>>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum StageKindName {
    Implement,
    Land,
    Review,
    Skill,
}

fn parse_stage(value: &Value) -> Result<StageSpec, String> {
    if let Some(shorthand) = value.as_str() {
        return stage_from_shorthand(shorthand);
    }
    if !value.is_table() {
        return Err("each stage must be a string or table".to_owned());
    }
    let stage: StageTableOnDisk = value
        .clone()
        .try_into()
        .map_err(|error| format!("invalid stage table: {error}"))?;
    let label = stage.label.as_deref().map(str::trim);
    match (stage.kind, stage.skill, stage.skills) {
        (Some(StageKindName::Implement), None, None) => Ok(StageSpec {
            effort: stage.effort,
            label: label.unwrap_or("implement").to_owned(),
            kind: StageKind::Implement,
        }),
        (Some(StageKindName::Land), None, None) => Ok(StageSpec {
            effort: stage.effort,
            label: label.unwrap_or("land").to_owned(),
            kind: StageKind::Land,
        }),
        (None | Some(StageKindName::Review | StageKindName::Skill), Some(skill_raw), None) => {
            let skill = parse_config_skill(&skill_raw)?;
            let fallback = default_skill_label(skill.as_str());
            Ok(StageSpec {
                effort: stage.effort,
                label: label.unwrap_or(fallback).to_owned(),
                kind: StageKind::ReviewSkill(ReviewSkills::single(skill)),
            })
        }
        (None | Some(StageKindName::Review | StageKindName::Skill), None, Some(skills_raw)) => {
            let skills = parse_stage_skills(skills_raw.iter().map(|name| Some(name.as_str())))?;
            let fallback = if skills.is_single() {
                default_skill_label(skills.primary().as_str())
            } else {
                "review"
            };
            Ok(StageSpec {
                effort: stage.effort,
                label: label.unwrap_or(fallback).to_owned(),
                kind: StageKind::ReviewSkill(skills),
            })
        }
        (None | Some(StageKindName::Review | StageKindName::Skill), Some(_), Some(_)) => {
            Err("stage table cannot specify both skill and skills".to_owned())
        }
        _ => Err(
            "stage table must specify kind = \"implement\" | \"land\", skill = \"...\", or skills = [...]"
                .to_owned(),
        ),
    }
}

fn parse_config_skill(raw: &str) -> Result<SkillName, String> {
    let trimmed = raw.trim().trim_start_matches('/');
    SkillName::parse(trimmed)
}

fn parse_stage_skills<'a>(
    items: impl ExactSizeIterator<Item = Option<&'a str>>,
) -> Result<ReviewSkills, String> {
    if items.len() > STAGE_SKILLS_MAX {
        return Err(format!(
            "stage skills lists {} entries, exceeding limit of {STAGE_SKILLS_MAX}",
            items.len()
        ));
    }
    let mut parsed = Vec::with_capacity(items.len());
    for item in items {
        let name = item.ok_or_else(|| "skills must be an array of strings".to_owned())?;
        parsed.push(parse_config_skill(name)?);
    }
    ReviewSkills::from_list(parsed)
}

fn stage_from_shorthand(raw: &str) -> Result<StageSpec, String> {
    let trimmed = raw.trim().trim_start_matches('/');
    match trimmed {
        "implement" => Ok(StageSpec {
            effort: None,
            label: "implement".to_owned(),
            kind: StageKind::Implement,
        }),
        "land" => Ok(StageSpec {
            effort: None,
            label: "land".to_owned(),
            kind: StageKind::Land,
        }),
        skill => {
            let skill = SkillName::parse(skill)?;
            Ok(StageSpec {
                effort: None,
                label: default_skill_label(skill.as_str()).to_owned(),
                kind: StageKind::ReviewSkill(ReviewSkills::single(skill)),
            })
        }
    }
}

fn read_u32(table: &toml::map::Map<String, Value>, key: &str, default: u32) -> Result<u32, String> {
    let Some(value) = table.get(key) else {
        return Ok(default);
    };
    let raw = value
        .as_integer()
        .ok_or_else(|| format!("{key} must be an integer"))?;
    u32::try_from(raw).map_err(|_| format!("{key} must be a non-negative integer"))
}

fn read_u64(table: &toml::map::Map<String, Value>, key: &str, default: u64) -> Result<u64, String> {
    let Some(value) = table.get(key) else {
        return Ok(default);
    };
    let raw = value
        .as_integer()
        .ok_or_else(|| format!("{key} must be an integer"))?;
    u64::try_from(raw).map_err(|_| format!("{key} must be a non-negative integer"))
}

fn read_bool(
    table: &toml::map::Map<String, Value>,
    key: &str,
    default: bool,
) -> Result<bool, String> {
    let Some(value) = table.get(key) else {
        return Ok(default);
    };
    value
        .as_bool()
        .ok_or_else(|| format!("{key} must be a boolean"))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn parses_custom_flows_alongside_resume_without_breaking_defaults() {
        let toml = r#"
[resume]
allow_root = false

[flows.fast]
stages = ["implement", "/tigerstyle", "land"]
rebase_attempts_max = 2
fix_checks_attempts_max = 1
wait_for_all_checks = false
step_timeout_secs = 600
step_idle_secs = 300
ci_settle_secs = 15
interactive_land = "stop"
"#;
        let loaded = parse_flows_toml(toml);
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert!(loaded.get("default").is_some());
        let fast = loaded.get("fast").unwrap();
        assert_eq!(fast.stages.len(), 3);
        assert_eq!(fast.stages[1].label, "tigerstyle");
        assert_eq!(fast.policy.rebase_attempts_max, 2);
        assert_eq!(fast.policy.fix_checks_attempts_max, 1);
        assert!(!fast.policy.wait_for_all_checks);
        assert_eq!(fast.policy.step_timeout.secs(), 600);
        assert_eq!(fast.policy.step_idle.secs(), 300);
        assert_eq!(fast.policy.ci_settle_secs, 15);
        assert_eq!(
            fast.policy.interactive_land,
            InteractiveLandPolicy::StopWithPrOpen
        );
    }

    #[test]
    fn running_flows_limit_the_machine_and_each_project_or_warn_and_keep_defaults() {
        let loaded = parse_flows_toml("[running_flows]\nmachine_max = 6\nproject_max = 2\n");
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert_eq!(
            loaded.slots,
            LoadedSlots::Resolved(FlowSlots::of(6, 2).unwrap())
        );

        let machine_only = parse_flows_toml("[running_flows]\nmachine_max = 1\n");
        assert_eq!(
            machine_only.slots,
            LoadedSlots::Resolved(FlowSlots::of(1, FLOWS_MAX).unwrap())
        );
        assert_eq!(
            parse_flows_toml("").slots,
            LoadedSlots::Resolved(FlowSlots::UNLIMITED)
        );

        for broken in [
            "[running_flows]\nmachine_max = 0\n",
            "[running_flows]\nproject_max = -1\n",
            "[running_flows]\nmachines = 4\n",
            "running_flows = 4\n",
        ] {
            let loaded = parse_flows_toml(broken);
            assert_eq!(loaded.warnings.len(), 1, "{broken}: {:?}", loaded.warnings);
            assert!(loaded.warnings[0].starts_with("[running_flows] "));
            assert_eq!(loaded.slots, LoadedSlots::Fallback, "{broken}");
            assert_eq!(loaded.slots.effective(), FlowSlots::UNLIMITED, "{broken}");
        }
    }

    #[test]
    fn invalid_default_effort_is_neither_listed_nor_replaced_by_the_builtin_flow() {
        let loaded = parse_flows_toml(
            r#"
[flows.default]
stages = [{ kind = "implement", effort = "bogus" }]
[flows.other]
stages = ["land"]
"#,
        );
        assert_eq!(loaded.names(), ["other"]);
        assert!(loaded.get(FLOW_NAME_DEFAULT).is_none());
        let why = loaded.for_start(FLOW_NAME_DEFAULT).unwrap_err();
        assert!(why.contains("bogus"), "{why}");
        assert_eq!(loaded.warnings, [why]);
        assert!(loaded.for_start("other").is_ok());
    }

    #[test]
    fn configured_default_is_read_even_when_earlier_names_fill_the_flow_limit() {
        use std::fmt::Write as _;
        let mut config = String::new();
        for index in 0..FLOWS_DEFINED_MAX {
            writeln!(config, "[flows.a{index}]").unwrap();
        }
        config.push_str("[flows.default]\nstages = [{ kind = 'land', effort = 'high' }]\n");
        let loaded = parse_flows_toml(&config);
        assert_eq!(loaded.names().len(), FLOWS_DEFINED_MAX);
        let default = loaded.for_start(FLOW_NAME_DEFAULT).unwrap();
        assert_eq!(default.stages.len(), 1);
        assert_eq!(default.stages[0].effort.unwrap().as_str(), "high");
    }

    #[test]
    fn invalid_custom_flow_warns_and_preserves_default() {
        let toml = r#"
[flows.broken]
stages = ["land", "tigerstyle"]
"#;
        let loaded = parse_flows_toml(toml);
        assert_eq!(loaded.warnings.len(), 1);
        assert!(loaded.get("broken").is_none());
        assert!(loaded.get("default").is_some());
    }

    #[test]
    fn parses_merge_method_and_rejects_excessive_stages_and_invalid_method() {
        let toml = r#"
[flows.rebase_merge]
stages = ["tigerstyle", "land"]
merge_method = "rebase"

[flows.bad_method]
stages = ["tigerstyle", "land"]
merge_method = "fast-forward"
"#;
        let loaded = parse_flows_toml(toml);
        assert_eq!(
            loaded.get("rebase_merge").unwrap().policy.merge_method,
            MergeMethod::Rebase
        );
        assert!(loaded.get("bad_method").is_none());
        assert_eq!(loaded.warnings.len(), 1);

        let too_many = (0..=STAGES_MAX)
            .map(|idx| format!("\"s{idx}\""))
            .collect::<Vec<_>>()
            .join(", ");
        let overflow_toml = format!("[flows.big]\nstages = [{too_many}]\n");
        let loaded = parse_flows_toml(&overflow_toml);
        assert!(loaded.get("big").is_none());
        assert_eq!(loaded.warnings.len(), 1);
    }

    #[test]
    fn a_stage_label_is_kept_trimmed() {
        let toml = r#"
[flows.padded]
stages = [{ skill = "tigerstyle", label = "  style pass                                                    " }, "land"]
"#;
        let loaded = parse_flows_toml(toml);
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert_eq!(loaded.get("padded").unwrap().stages[0].label, "style pass");
    }

    #[test]
    fn parses_multi_skill_review_stages_and_rejects_invalid_skill_lists() {
        let toml = r#"
[flows.combined]
stages = [
  "implement",
  { skills = ["/thermo-nuclear-review", "/tigerstyle", "make-illegal-states-unrepresentable"] },
  "land",
]

[flows.single_in_list]
stages = [{ skills = ["make-illegal-states-unrepresentable"] }, "land"]

[flows.named]
stages = [{ label = "audit", skills = ["tigerstyle", "thermo-nuclear-review"] }, "land"]

[flows.empty_list]
stages = [{ skills = [] }, "land"]

[flows.both_forms]
stages = [{ skill = "tigerstyle", skills = ["thermo-nuclear-review"] }, "land"]

[flows.duplicate_skills]
stages = [{ skills = ["tigerstyle", "/tigerstyle"] }, "land"]

[flows.non_string]
stages = [{ skills = ["tigerstyle", 42] }, "land"]

[flows.unknown_extra_skills_key]
stages = [{ skill = "thermo-nuclear-review", extra_skills = ["tigerstyle"] }, "land"]

[flows.non_string_kind]
stages = [{ kind = 123, skills = ["tigerstyle"] }, "land"]

[flows.non_string_label]
stages = [{ label = 42, skills = ["tigerstyle"] }, "land"]

[flows.space_in_skill]
stages = [{ skills = ["foo bar"] }, "land"]

[flows.backtick_in_skill]
stages = [{ skills = ["thermo-nuclear-review", "bad`skill"] }, "land"]
"#;
        let skill = |raw: &str| SkillName::parse(raw).unwrap();
        let loaded = parse_flows_toml(toml);
        let combined = loaded.get("combined").unwrap();
        assert_eq!(combined.stages[1].label, "review");
        assert_eq!(
            combined.stages[1].kind,
            StageKind::ReviewSkill(
                ReviewSkills::parse(
                    skill("thermo-nuclear-review"),
                    vec![
                        skill("tigerstyle"),
                        skill("make-illegal-states-unrepresentable"),
                    ],
                )
                .unwrap()
            )
        );

        let single = loaded.get("single_in_list").unwrap();
        assert_eq!(single.stages[0].label, "illegal-states");
        assert_eq!(
            single.stages[0].kind,
            StageKind::ReviewSkill(ReviewSkills::single(skill(
                "make-illegal-states-unrepresentable",
            )))
        );

        let named = loaded.get("named").unwrap();
        assert_eq!(named.stages[0].label, "audit");

        for rejected in [
            "empty_list",
            "both_forms",
            "duplicate_skills",
            "non_string",
            "unknown_extra_skills_key",
            "non_string_kind",
            "non_string_label",
            "space_in_skill",
            "backtick_in_skill",
        ] {
            assert!(
                loaded.get(rejected).is_none(),
                "{rejected} should have been rejected"
            );
        }
        assert_eq!(loaded.warnings.len(), 9, "{:?}", loaded.warnings);
    }

    #[test]
    fn review_table_overrides_skills_and_voice_skill_or_warns_and_keeps_defaults() {
        let skill = |raw: &str| SkillName::parse(raw).unwrap();
        let loaded = parse_flows_toml(
            r#"
[review]
skills = ["/custom-audit", "security-check"]
voice_skill = "/my-voice"
"#,
        );
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert_eq!(
            loaded.review.skills,
            ReviewSkills::parse(skill("custom-audit"), vec![skill("security-check")]).unwrap()
        );
        assert_eq!(loaded.review.voice_skill, Some(skill("my-voice")));

        let voice_only = parse_flows_toml("[review]\nvoice_skill = \"team-voice\"\n");
        assert!(voice_only.warnings.is_empty(), "{:?}", voice_only.warnings);
        assert_eq!(voice_only.review.skills, default_review_skills());
        assert_eq!(voice_only.review.voice_skill, Some(skill("team-voice")));

        let empty = parse_flows_toml("");
        assert_eq!(empty.review, ReviewConfig::default());

        for broken in [
            "review = 4\n",
            "[review]\nunknown = true\n",
            "[review]\nskills = []\n",
            "[review]\nskills = ['a','b','c','d','e','f','g','h','i']\n",
            "[review]\nskills = \"custom\"\n",
            "[review]\nskills = [\"a\", 2]\n",
            "[review]\nskills = [\"dup\", \"/dup\"]\n",
            "[review]\nvoice_skill = 42\n",
            "[review]\nvoice_skill = \"\"\n",
            "[review]\nvoice_skill = \"bad voice\"\n",
        ] {
            let loaded = parse_flows_toml(broken);
            assert_eq!(loaded.warnings.len(), 1, "{broken}: {:?}", loaded.warnings);
            assert!(
                loaded.warnings[0].starts_with("[review] "),
                "{broken}: {:?}",
                loaded.warnings
            );
            assert_eq!(loaded.review, ReviewConfig::default(), "{broken}");
        }
    }

    #[test]
    fn stamp_detects_permission_change_and_same_length_atomic_replace() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, "[running_flows]\nmachine_max = 1\nproject_max = 1\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let initial = load_from_with_stamp(&path);
        assert_eq!(
            initial.loaded.slots,
            LoadedSlots::Resolved(FlowSlots::of(1, 1).unwrap())
        );
        let initial_stamp = initial.stamp.unwrap();

        fs::set_permissions(&path, fs::Permissions::from_mode(0o666)).unwrap();
        let permissive_stamp = stamp_of(&path).unwrap();
        assert_ne!(permissive_stamp, initial_stamp);
        let rejected = load_from_with_stamp(&path);
        assert_eq!(rejected.loaded.slots, LoadedSlots::Fallback);
        assert_eq!(rejected.stamp, Some(permissive_stamp));

        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let restored_stamp = stamp_of(&path).unwrap();
        assert_ne!(restored_stamp, permissive_stamp);

        let replacement = dir.path().join("config.toml.new");
        fs::write(
            &replacement,
            "[running_flows]\nmachine_max = 4\nproject_max = 4\n",
        )
        .unwrap();
        fs::set_permissions(&replacement, fs::Permissions::from_mode(0o600)).unwrap();
        fs::rename(&replacement, &path).unwrap();
        let replaced = load_from_with_stamp(&path);
        assert_ne!(replaced.stamp, Some(restored_stamp));
        assert_eq!(
            replaced.loaded.slots,
            LoadedSlots::Resolved(FlowSlots::of(4, 4).unwrap())
        );
    }

    #[test]
    fn landing_shared_turns_parses_repositories_or_warns_and_falls_back() {
        let empty = parse_flows_toml("");
        assert_eq!(
            empty.shared_turns,
            LoadedSharedTurns::Resolved(BTreeSet::new())
        );

        let loaded = parse_flows_toml(
            r#"
[landing]
shared_turns = [
  "Lorenzolfm/Lune",
  "github.com/acme/widget.git",
  "https://git.example.com/Team/App/",
]
"#,
        );
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert_eq!(
            loaded.shared_turns,
            LoadedSharedTurns::Resolved(BTreeSet::from([
                SharedRepository::parse("github.com/lorenzolfm/lune").unwrap(),
                SharedRepository::parse("github.com/acme/widget").unwrap(),
                SharedRepository::parse("git.example.com/team/app").unwrap(),
            ]))
        );

        for broken in [
            "landing = true\n",
            "[landing]\nunknown = []\n",
            "[landing]\nshared_turns = \"acme/widget\"\n",
            "[landing]\nshared_turns = [42]\n",
            "[landing]\nshared_turns = [\"\"]\n",
            "[landing]\nshared_turns = [\"just-one-segment\"]\n",
            "[landing]\nshared_turns = [\"https://acme/widget\"]\n",
            "[landing]\nshared_turns = [\"http://github.com/acme/widget\"]\n",
            "[landing]\nshared_turns = [\"a/b/c/d\"]\n",
        ] {
            let loaded = parse_flows_toml(broken);
            assert_eq!(loaded.warnings.len(), 1, "{broken}: {:?}", loaded.warnings);
            assert!(
                loaded.warnings[0].starts_with("[landing] "),
                "{broken}: {:?}",
                loaded.warnings
            );
            assert_eq!(loaded.shared_turns, LoadedSharedTurns::Fallback, "{broken}");
            assert!(loaded.shared_turns.effective().is_empty(), "{broken}");
        }
    }

    #[test]
    fn harnesses_config_parses_order_and_leave_thresholds_or_warns_and_keeps_defaults() {
        let empty = parse_flows_toml("");
        assert!(empty.warnings.is_empty(), "{:?}", empty.warnings);
        assert_eq!(
            empty.harnesses,
            LoadedHarnesses::Resolved(HarnessConfig::default())
        );
        assert!(!empty.harnesses.effective().is_ordered());
        for harness in FlowHarness::ALL {
            assert_eq!(empty.harnesses.effective().leave_at(harness).get(), 100);
        }

        let loaded = parse_flows_toml(
            r#"
[harnesses]
order = ["agy", "codex", "claude"]

[harnesses.leave_at_percent]
claude = 99
codex = 97
"#,
        );
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        let cfg = loaded.harnesses.effective();
        assert_eq!(
            cfg.order(),
            &[
                FlowHarness::Antigravity,
                FlowHarness::Codex,
                FlowHarness::ClaudeCode,
            ]
        );
        assert_eq!(cfg.leave_at(FlowHarness::ClaudeCode).get(), 99);
        assert_eq!(cfg.leave_at(FlowHarness::Codex).get(), 97);
        assert_eq!(cfg.leave_at(FlowHarness::Antigravity).get(), 100);
        assert_eq!(cfg.leave_at(FlowHarness::Pi).get(), 100);

        for broken in [
            "harnesses = true\n",
            "[harnesses]\nunknown = 1\n",
            "[harnesses]\norder = \"claude\"\n",
            "[harnesses]\norder = []\n",
            "[harnesses]\norder = [42]\n",
            "[harnesses]\norder = [\"bogus\"]\n",
            "[harnesses]\norder = [\"claude\", \"claude-code\"]\n",
            "[harnesses]\nleave_at_percent = 99\n",
            "[harnesses.leave_at_percent]\nbogus = 99\n",
            "[harnesses.leave_at_percent]\nclaude = 0\n",
            "[harnesses.leave_at_percent]\nclaude = 101\n",
            "[harnesses.leave_at_percent]\nclaude = -5\n",
            "[harnesses.leave_at_percent]\nclaude = \"99\"\n",
            "[harnesses.leave_at_percent]\nclaude = 99.5\n",
            "[harnesses.leave_at_percent]\nclaude = 99\nclaude-code = 98\n",
        ] {
            let loaded = parse_flows_toml(broken);
            assert_eq!(loaded.warnings.len(), 1, "{broken}: {:?}", loaded.warnings);
            assert!(
                loaded.warnings[0].starts_with("[harnesses] "),
                "{broken}: {:?}",
                loaded.warnings
            );
            assert_eq!(loaded.harnesses, LoadedHarnesses::Fallback, "{broken}");
            assert_eq!(loaded.harnesses.effective(), HarnessConfig::default());
        }
    }
}

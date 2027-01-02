use std::time::{SystemTime, UNIX_EPOCH};

use lune_protocol::telemetry::{AgentUsage, UsageWindow, freshest_windows};
use lune_protocol::v1 as api;
use serde::{Deserialize, Serialize};

use crate::agent::{FlowHarness, Harness};
use crate::flows::utc_day_clock;

pub const LEAVE_AT_PERCENT_MIN: u8 = 1;

pub const LEAVE_AT_PERCENT_MAX: u8 = 100;

pub const LEAVE_AT_PERCENT_DEFAULT: u8 = 100;

pub const STEP_HARNESS_MOVES_MAX: u32 = 3;

pub const AGENT_QUOTA_RESET_SPARE_SECS: u64 = 15;

pub const AGENT_QUOTA_FALLBACK_WAIT_SECS: u64 = 15 * 60;

pub const AGENT_QUOTA_WAIT_SECS_MAX: u64 = 7 * 24 * 60 * 60 + AGENT_QUOTA_RESET_SPARE_SECS;

pub const AGENT_QUOTA_GUESS_WAIT_SECS_MAX: u64 = 5 * 60 * 60;

pub const AGENT_QUOTA_SPENT_PERMILLE: u16 = 1000;

pub const AGENT_QUOTA_NEARLY_SPENT_PERMILLE: u16 = 950;

const HARNESS_COUNT: usize = FlowHarness::ALL.len();

const _: () = assert!(HARNESS_COUNT == 4);
const _: () = assert!(LEAVE_AT_PERCENT_MIN >= 1);
const _: () = assert!(LEAVE_AT_PERCENT_DEFAULT == LEAVE_AT_PERCENT_MAX);
const _: () = assert!(STEP_HARNESS_MOVES_MAX >= 3);
const _: () = assert!(AGENT_QUOTA_RESET_SPARE_SECS > 0);
const _: () = assert!(AGENT_QUOTA_FALLBACK_WAIT_SECS <= AGENT_QUOTA_GUESS_WAIT_SECS_MAX);
const _: () = assert!(AGENT_QUOTA_GUESS_WAIT_SECS_MAX <= AGENT_QUOTA_WAIT_SECS_MAX);
const _: () = assert!(AGENT_QUOTA_NEARLY_SPENT_PERMILLE < AGENT_QUOTA_SPENT_PERMILLE);

#[must_use]
pub const fn harness_index(harness: FlowHarness) -> usize {
    match harness {
        FlowHarness::ClaudeCode => 0,
        FlowHarness::Pi => 1,
        FlowHarness::Antigravity => 2,
        FlowHarness::Codex => 3,
    }
}

const _: () = {
    let mut index = 0;
    while index < HARNESS_COUNT {
        assert!(harness_index(FlowHarness::ALL[index]) == index);
        index += 1;
    }
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LeaveAtPercent(u8);

impl LeaveAtPercent {
    pub const DEFAULT: Self = Self(LEAVE_AT_PERCENT_DEFAULT);

    pub fn parse(value: u64) -> Result<Self, String> {
        if !(u64::from(LEAVE_AT_PERCENT_MIN)..=u64::from(LEAVE_AT_PERCENT_MAX)).contains(&value) {
            return Err(format!(
                "leave_at_percent {value} must be in {LEAVE_AT_PERCENT_MIN}..={LEAVE_AT_PERCENT_MAX}"
            ));
        }
        let parsed = u8::try_from(value).expect("1..=100 fits u8");
        Ok(Self(parsed))
    }

    #[must_use]
    pub const fn get(self) -> u8 {
        self.0
    }

    #[must_use]
    pub const fn permille(self) -> u16 {
        let permille = (self.0 as u16) * 10;
        assert!(permille >= 10);
        assert!(permille <= 1000);
        permille
    }
}

impl Default for LeaveAtPercent {
    fn default() -> Self {
        Self::DEFAULT
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HarnessConfig {
    order: Vec<FlowHarness>,
    leave_at_percent: [LeaveAtPercent; HARNESS_COUNT],
}

impl Default for HarnessConfig {
    fn default() -> Self {
        Self {
            order: Vec::new(),
            leave_at_percent: [LeaveAtPercent::DEFAULT; HARNESS_COUNT],
        }
    }
}

impl HarnessConfig {
    pub fn new(
        order: Vec<FlowHarness>,
        leave_at_percent: [LeaveAtPercent; HARNESS_COUNT],
    ) -> Result<Self, String> {
        if order.len() > HARNESS_COUNT {
            return Err(format!(
                "order lists {} harnesses, exceeding {HARNESS_COUNT}",
                order.len()
            ));
        }
        for (idx, &harness) in order.iter().enumerate() {
            if order[..idx].contains(&harness) {
                return Err(format!("order lists {:?} twice", harness.program()));
            }
        }
        Ok(Self {
            order,
            leave_at_percent,
        })
    }

    #[must_use]
    pub fn is_ordered(&self) -> bool {
        !self.order.is_empty()
    }

    #[must_use]
    pub fn order(&self) -> &[FlowHarness] {
        &self.order
    }

    #[must_use]
    pub const fn leave_at(&self, harness: FlowHarness) -> LeaveAtPercent {
        self.leave_at_percent[harness_index(harness)]
    }

    #[must_use]
    pub fn display_order(&self) -> Vec<FlowHarness> {
        if self.order.is_empty() {
            FlowHarness::ALL.to_vec()
        } else {
            self.order.clone()
        }
    }

    #[must_use]
    pub fn effective_order(&self, policy: HarnessPolicy) -> Vec<FlowHarness> {
        match policy {
            HarnessPolicy::Pinned => Vec::new(),
            HarnessPolicy::Auto => self.order.clone(),
            HarnessPolicy::Fallback { preferred } => {
                if self.order.is_empty() {
                    return Vec::new();
                }
                let mut list = Vec::with_capacity(HARNESS_COUNT);
                list.push(preferred);
                for &harness in &self.order {
                    if harness != preferred {
                        list.push(harness);
                    }
                }
                assert_eq!(list[0], preferred);
                assert!(list.len() <= HARNESS_COUNT);
                list
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HarnessPolicy {
    #[default]
    Pinned,
    Auto,
    Fallback {
        #[serde(with = "policy_harness_serde")]
        preferred: FlowHarness,
    },
}

mod policy_harness_serde {
    use serde::{Deserialize, Deserializer, Serializer};

    use crate::agent::{FlowHarness, Harness};

    #[expect(
        clippy::trivially_copy_pass_by_ref,
        reason = "serde serialize_with passes a reference"
    )]
    pub fn serialize<S: Serializer>(harness: &FlowHarness, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(harness.program())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<FlowHarness, D::Error> {
        let word = String::deserialize(d)?;
        let harness = Harness::from_program(&word)
            .ok_or_else(|| serde::de::Error::custom(format!("unknown flow harness {word:?}")))?;
        FlowHarness::of(harness).map_err(serde::de::Error::custom)
    }
}

impl HarnessPolicy {
    #[must_use]
    pub const fn is_pinned(self) -> bool {
        matches!(self, HarnessPolicy::Pinned)
    }

    #[must_use]
    pub const fn allows_move(self) -> bool {
        !self.is_pinned()
    }

    pub fn from_api(selection: Option<i32>, harness: FlowHarness) -> Result<Self, String> {
        match selection.map(api::HarnessSelection::try_from) {
            None | Some(Ok(api::HarnessSelection::Unspecified | api::HarnessSelection::Pinned)) => {
                Ok(HarnessPolicy::Pinned)
            }
            Some(Ok(api::HarnessSelection::Auto)) => Ok(HarnessPolicy::Auto),
            Some(Ok(api::HarnessSelection::Fallback)) => {
                Ok(HarnessPolicy::Fallback { preferred: harness })
            }
            Some(Err(_)) => Err("a harness selection this luned does not know".to_owned()),
        }
    }

    #[must_use]
    pub const fn to_api(self) -> api::HarnessSelection {
        match self {
            HarnessPolicy::Pinned => api::HarnessSelection::Pinned,
            HarnessPolicy::Auto => api::HarnessSelection::Auto,
            HarnessPolicy::Fallback { .. } => api::HarnessSelection::Fallback,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HarnessQuotaState {
    Available,
    Out { resets_at_secs: Option<u64> },
    Unknown,
}

impl HarnessQuotaState {
    #[must_use]
    pub const fn has_quota(self) -> bool {
        matches!(
            self,
            HarnessQuotaState::Available | HarnessQuotaState::Unknown
        )
    }

    #[must_use]
    pub const fn is_out(self) -> bool {
        matches!(self, HarnessQuotaState::Out { .. })
    }

    #[must_use]
    pub const fn resets_at_secs(self) -> Option<u64> {
        match self {
            HarnessQuotaState::Out { resets_at_secs } => resets_at_secs,
            HarnessQuotaState::Available | HarnessQuotaState::Unknown => None,
        }
    }

    #[must_use]
    pub fn describe(self) -> String {
        match self {
            HarnessQuotaState::Available => "available".to_owned(),
            HarnessQuotaState::Out {
                resets_at_secs: Some(at),
            } => format!("out until {} UTC", utc_day_clock(at)),
            HarnessQuotaState::Out {
                resets_at_secs: None,
            } => "out".to_owned(),
            HarnessQuotaState::Unknown => "unknown".to_owned(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HarnessAvailability {
    Available,
    Out { resets_at_secs: Option<u64> },
    Unknown,
    NotInstalled,
}

impl HarnessAvailability {
    #[must_use]
    pub const fn of(installed: bool, quota: HarnessQuotaState) -> Self {
        if !installed {
            return HarnessAvailability::NotInstalled;
        }
        match quota {
            HarnessQuotaState::Available => HarnessAvailability::Available,
            HarnessQuotaState::Out { resets_at_secs } => {
                HarnessAvailability::Out { resets_at_secs }
            }
            HarnessQuotaState::Unknown => HarnessAvailability::Unknown,
        }
    }

    #[must_use]
    pub const fn is_installed(self) -> bool {
        !matches!(self, HarnessAvailability::NotInstalled)
    }

    #[must_use]
    pub const fn has_quota(self) -> bool {
        matches!(
            self,
            HarnessAvailability::Available | HarnessAvailability::Unknown
        )
    }

    #[must_use]
    pub const fn resets_at_secs(self) -> Option<u64> {
        match self {
            HarnessAvailability::Out { resets_at_secs } => resets_at_secs,
            HarnessAvailability::Available
            | HarnessAvailability::Unknown
            | HarnessAvailability::NotInstalled => None,
        }
    }

    #[must_use]
    pub fn describe(self) -> String {
        match self {
            HarnessAvailability::Available => HarnessQuotaState::Available.describe(),
            HarnessAvailability::Out { resets_at_secs } => {
                HarnessQuotaState::Out { resets_at_secs }.describe()
            }
            HarnessAvailability::Unknown => HarnessQuotaState::Unknown.describe(),
            HarnessAvailability::NotInstalled => "not installed".to_owned(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HarnessStatus {
    pub harness: FlowHarness,
    pub availability: HarnessAvailability,
    pub leave_at_percent: LeaveAtPercent,
}

impl HarnessStatus {
    #[must_use]
    pub const fn available_for_ship(self) -> bool {
        self.availability.has_quota()
    }

    #[must_use]
    pub fn describe(self) -> String {
        self.availability.describe()
    }

    #[must_use]
    pub fn skip_reason(self) -> String {
        format!("{} {}", self.harness.program(), self.describe())
    }

    #[must_use]
    pub fn to_api(self) -> api::HarnessQuotaStatus {
        let (availability, resets_at_secs) = match self.availability {
            HarnessAvailability::Available => (api::HarnessAvailability::Available, None),
            HarnessAvailability::Out { resets_at_secs } => {
                (api::HarnessAvailability::Out, resets_at_secs)
            }
            HarnessAvailability::Unknown => (api::HarnessAvailability::Unknown, None),
            HarnessAvailability::NotInstalled => (api::HarnessAvailability::NotInstalled, None),
        };
        api::HarnessQuotaStatus {
            harness: self.harness.harness().to_api().into(),
            availability: availability.into(),
            resets_at_secs,
            leave_at_percent: Some(u32::from(self.leave_at_percent.get())),
        }
    }

    pub fn of_api(wire: &api::HarnessQuotaStatus) -> Result<Self, String> {
        let harness = FlowHarness::of(Harness::said(Some(wire.harness))?)?;
        let leave_at_percent = match wire.leave_at_percent {
            Some(value) => LeaveAtPercent::parse(u64::from(value))?,
            None => LeaveAtPercent::DEFAULT,
        };
        let wire_availability = api::HarnessAvailability::try_from(wire.availability)
            .map_err(|_| "an unknown harness availability".to_owned())?;
        let availability = match wire_availability {
            api::HarnessAvailability::Unspecified => {
                return Err("harness availability is unspecified".to_owned());
            }
            api::HarnessAvailability::Available => {
                if wire.resets_at_secs.is_some() {
                    return Err("available harness must not carry resets_at_secs".to_owned());
                }
                HarnessAvailability::Available
            }
            api::HarnessAvailability::Out => HarnessAvailability::Out {
                resets_at_secs: wire.resets_at_secs,
            },
            api::HarnessAvailability::Unknown => {
                if wire.resets_at_secs.is_some() {
                    return Err(
                        "unknown harness availability must not carry resets_at_secs".to_owned()
                    );
                }
                HarnessAvailability::Unknown
            }
            api::HarnessAvailability::NotInstalled => {
                if wire.resets_at_secs.is_some() {
                    return Err("not-installed harness must not carry resets_at_secs".to_owned());
                }
                HarnessAvailability::NotInstalled
            }
        };
        Ok(Self {
            harness,
            availability,
            leave_at_percent,
        })
    }
}

#[must_use]
pub fn format_harness_statuses(statuses: &[HarnessStatus]) -> Option<String> {
    if statuses.is_empty() {
        return None;
    }
    let parts: Vec<String> = statuses
        .iter()
        .map(|status| format!("{} ({})", status.harness.program(), status.describe()))
        .collect();
    Some(parts.join(", "))
}

#[must_use]
pub fn format_api_harness_statuses(wire: &[api::HarnessQuotaStatus]) -> Option<String> {
    let statuses: Vec<HarnessStatus> = wire
        .iter()
        .filter_map(|entry| HarnessStatus::of_api(entry).ok())
        .collect();
    format_harness_statuses(&statuses)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsageReading {
    pub model: Option<String>,
    pub usage: AgentUsage,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AgyFamily {
    GeminiPro,
    GeminiFlash,
    ThirdParty,
}

fn agy_family_of(model: Option<&str>) -> AgyFamily {
    let Some(model) = model else {
        return AgyFamily::GeminiPro;
    };
    let lower = model.to_ascii_lowercase();
    if lower.contains("claude")
        || lower.contains("opus")
        || lower.contains("sonnet")
        || lower.contains("haiku")
        || lower.contains("3p")
    {
        AgyFamily::ThirdParty
    } else if lower.contains("flash") {
        AgyFamily::GeminiFlash
    } else {
        AgyFamily::GeminiPro
    }
}

fn agy_window_matches(label: &str, agent_model: Option<&str>, ship_family: AgyFamily) -> bool {
    let lower = label.to_ascii_lowercase();
    if lower == "claude" || lower.starts_with("claude") || lower.starts_with("3p") {
        return ship_family == AgyFamily::ThirdParty;
    }
    if lower == "flash" || lower.contains("flash") {
        return ship_family == AgyFamily::GeminiFlash;
    }
    if lower == "pro" || lower.contains("pro") {
        return ship_family == AgyFamily::GeminiPro;
    }
    if lower.starts_with("gemini") {
        return matches!(ship_family, AgyFamily::GeminiPro | AgyFamily::GeminiFlash);
    }
    let reading_family = agy_family_of(agent_model);
    match reading_family {
        AgyFamily::ThirdParty => ship_family == AgyFamily::ThirdParty,
        AgyFamily::GeminiPro | AgyFamily::GeminiFlash => {
            matches!(ship_family, AgyFamily::GeminiPro | AgyFamily::GeminiFlash)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CodexFamily {
    Standard,
    Spark,
}

fn codex_family_of(model: Option<&str>) -> CodexFamily {
    match model {
        Some(model) if model.to_ascii_lowercase().contains("spark") => CodexFamily::Spark,
        _ => CodexFamily::Standard,
    }
}

fn codex_window_matches(label: &str, agent_model: Option<&str>, ship_family: CodexFamily) -> bool {
    let lower = label.to_ascii_lowercase();
    if lower.contains("spark") {
        return ship_family == CodexFamily::Spark;
    }
    codex_family_of(agent_model) == ship_family
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClaudeFamily {
    Default,
    Opus,
    Sonnet,
    Haiku,
}

fn claude_family_of(model: Option<&str>) -> ClaudeFamily {
    let Some(model) = model else {
        return ClaudeFamily::Default;
    };
    let lower = model.to_ascii_lowercase();
    if lower.contains("opus") {
        ClaudeFamily::Opus
    } else if lower.contains("sonnet") {
        ClaudeFamily::Sonnet
    } else if lower.contains("haiku") {
        ClaudeFamily::Haiku
    } else {
        ClaudeFamily::Default
    }
}

fn claude_window_matches(label: &str, ship_family: ClaudeFamily) -> bool {
    let lower = label.to_ascii_lowercase();
    if lower.contains("opus") {
        return matches!(ship_family, ClaudeFamily::Opus | ClaudeFamily::Default);
    }
    if lower.contains("sonnet") {
        return matches!(ship_family, ClaudeFamily::Sonnet | ClaudeFamily::Default);
    }
    if lower.contains("haiku") {
        return matches!(ship_family, ClaudeFamily::Haiku | ClaudeFamily::Default);
    }
    true
}

#[must_use]
pub fn matching_windows(
    harness: FlowHarness,
    ship_model: Option<&str>,
    readings: &[UsageReading],
) -> Vec<UsageWindow> {
    if harness == FlowHarness::Pi {
        return Vec::new();
    }
    let filtered: Vec<AgentUsage> = readings
        .iter()
        .filter_map(|reading| {
            let windows: Vec<UsageWindow> = reading
                .usage
                .windows()
                .iter()
                .filter(|window| match harness {
                    FlowHarness::Antigravity => agy_window_matches(
                        window.label.as_str(),
                        reading.model.as_deref(),
                        agy_family_of(ship_model),
                    ),
                    FlowHarness::Codex => codex_window_matches(
                        window.label.as_str(),
                        reading.model.as_deref(),
                        codex_family_of(ship_model),
                    ),
                    FlowHarness::ClaudeCode => {
                        claude_window_matches(window.label.as_str(), claude_family_of(ship_model))
                    }
                    FlowHarness::Pi => false,
                })
                .cloned()
                .collect();
            AgentUsage::new(windows, None)
        })
        .collect();
    freshest_windows(&filtered)
}

fn window_reset_secs(window: &UsageWindow) -> Option<u64> {
    window
        .resets_at?
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|duration| duration.as_secs())
}

#[must_use]
pub fn evaluate_harness_quota(
    harness: FlowHarness,
    ship_model: Option<&str>,
    readings: &[UsageReading],
    refusal_until_secs: Option<u64>,
    leave_at_percent: LeaveAtPercent,
    now_secs: u64,
) -> HarnessQuotaState {
    let windows = matching_windows(harness, ship_model, readings);
    let threshold = leave_at_percent.permille();
    let mut saw_active_window = false;
    let mut window_out = false;
    let mut window_out_reset: Option<u64> = None;

    for window in &windows {
        let reset = window_reset_secs(window);
        if let Some(secs) = reset
            && secs <= now_secs
        {
            continue;
        }
        saw_active_window = true;
        if window.used_permille.get() >= threshold {
            window_out = true;
            if let Some(secs) = reset {
                window_out_reset = Some(window_out_reset.map_or(secs, |prev| prev.max(secs)));
            }
        }
    }

    let active_refusal = refusal_until_secs.filter(|&until| until > now_secs);
    if let Some(refused_until) = active_refusal {
        let resets_at_secs = Some(window_out_reset.map_or(refused_until, |w| w.max(refused_until)));
        return HarnessQuotaState::Out { resets_at_secs };
    }
    if window_out {
        return HarnessQuotaState::Out {
            resets_at_secs: window_out_reset,
        };
    }
    if saw_active_window {
        HarnessQuotaState::Available
    } else {
        HarnessQuotaState::Unknown
    }
}

#[must_use]
pub fn estimate_refusal_reset_secs(
    harness: FlowHarness,
    ship_model: Option<&str>,
    readings: &[UsageReading],
    now_secs: u64,
) -> u64 {
    let windows = matching_windows(harness, ship_model, readings);
    let future: Vec<(u16, u64)> = windows
        .iter()
        .filter_map(|window| {
            let secs = window_reset_secs(window)?;
            (secs > now_secs).then_some((window.used_permille.get(), secs))
        })
        .collect();
    let spent = future
        .iter()
        .filter(|(used, _)| *used >= AGENT_QUOTA_SPENT_PERMILLE)
        .map(|(_, secs)| *secs)
        .max();
    let nearly_spent = future
        .iter()
        .filter(|(used, _)| *used >= AGENT_QUOTA_NEARLY_SPENT_PERMILLE)
        .map(|(_, secs)| *secs)
        .min();
    let guess_until = now_secs.saturating_add(AGENT_QUOTA_GUESS_WAIT_SECS_MAX);
    let guessed = future
        .iter()
        .map(|(_, secs)| *secs)
        .filter(|secs| *secs <= guess_until)
        .min();
    let raw_reset = spent.or(nearly_spent).or(guessed);
    let at = match raw_reset {
        Some(secs) => secs.saturating_add(AGENT_QUOTA_RESET_SPARE_SECS),
        None => now_secs.saturating_add(AGENT_QUOTA_FALLBACK_WAIT_SECS),
    };
    let at = at.clamp(
        now_secs.saturating_add(1),
        now_secs.saturating_add(AGENT_QUOTA_WAIT_SECS_MAX),
    );
    assert!(at > now_secs, "an agent quota wait ends after it starts");
    at
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HarnessQuotaSnapshot {
    statuses: [HarnessStatus; HARNESS_COUNT],
}

impl HarnessQuotaSnapshot {
    #[must_use]
    pub fn from_statuses(statuses: [HarnessStatus; HARNESS_COUNT]) -> Self {
        for harness in FlowHarness::ALL {
            assert_eq!(statuses[harness_index(harness)].harness, harness);
        }
        Self { statuses }
    }

    #[must_use]
    pub fn uniform(availability: HarnessAvailability, config: &HarnessConfig) -> Self {
        let statuses = FlowHarness::ALL.map(|harness| HarnessStatus {
            harness,
            availability,
            leave_at_percent: config.leave_at(harness),
        });
        Self::from_statuses(statuses)
    }

    #[must_use]
    pub const fn status(&self, harness: FlowHarness) -> HarnessStatus {
        self.statuses[harness_index(harness)]
    }

    pub fn set(&mut self, harness: FlowHarness, availability: HarnessAvailability) {
        let slot = &mut self.statuses[harness_index(harness)];
        assert_eq!(slot.harness, harness);
        slot.availability = availability;
    }

    pub fn mark_refused(&mut self, harness: FlowHarness, resets_at_secs: u64) {
        let slot = &mut self.statuses[harness_index(harness)];
        assert_eq!(slot.harness, harness);
        if !slot.availability.is_installed() {
            return;
        }
        let merged_reset = match slot.availability.resets_at_secs() {
            Some(existing) => Some(existing.max(resets_at_secs)),
            None => Some(resets_at_secs),
        };
        slot.availability = HarnessAvailability::Out {
            resets_at_secs: merged_reset,
        };
    }

    #[must_use]
    pub fn ordered_statuses(&self, config: &HarnessConfig) -> Vec<HarnessStatus> {
        config
            .display_order()
            .into_iter()
            .map(|harness| self.status(harness))
            .collect()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HarnessChoice {
    Use {
        harness: FlowHarness,
        why: Option<String>,
    },
    AllOut {
        earliest: FlowHarness,
        resets_at_secs: Option<u64>,
        why: String,
    },
    NoneCompatible {
        why: String,
    },
    NoneInstalled,
}

#[must_use]
pub fn choose_for_start(
    config: &HarnessConfig,
    snapshot: &HarnessQuotaSnapshot,
    mut compatible: impl FnMut(FlowHarness) -> bool,
) -> HarnessChoice {
    assert!(
        config.is_ordered(),
        "choose_for_start requires a configured harness order"
    );
    let mut skipped = Vec::new();
    let mut installed_out: Vec<(FlowHarness, Option<u64>)> = Vec::new();
    let mut any_installed = false;

    for (position, &harness) in config.order().iter().enumerate() {
        let status = snapshot.status(harness);
        if !status.availability.is_installed() {
            skipped.push(status.skip_reason());
            continue;
        }
        any_installed = true;
        if !compatible(harness) {
            skipped.push(format!("{} incompatible effort", harness.program()));
            continue;
        }
        if status.availability.has_quota() {
            let why = if position == 0 {
                None
            } else {
                Some(skipped.join(", "))
            };
            return HarnessChoice::Use { harness, why };
        }
        installed_out.push((harness, status.availability.resets_at_secs()));
        skipped.push(status.skip_reason());
    }

    if installed_out.is_empty() {
        if any_installed {
            return HarnessChoice::NoneCompatible {
                why: skipped.join(", "),
            };
        }
        return HarnessChoice::NoneInstalled;
    }
    let (earliest, resets_at_secs) = earliest_reset(&installed_out);
    HarnessChoice::AllOut {
        earliest,
        resets_at_secs,
        why: skipped.join(", "),
    }
}

fn earliest_reset(candidates: &[(FlowHarness, Option<u64>)]) -> (FlowHarness, Option<u64>) {
    assert_ne!(candidates, []);
    let mut best = candidates[0];
    for &(harness, reset) in &candidates[1..] {
        match (best.1, reset) {
            (None, Some(_)) => best = (harness, reset),
            (Some(best_secs), Some(cand_secs)) if cand_secs < best_secs => {
                best = (harness, Some(cand_secs));
            }
            _ => {}
        }
    }
    best
}

#[must_use]
pub fn wait_until_for(resets_at_secs: Option<u64>, fallback_secs: u64, now_secs: u64) -> u64 {
    let raw = match resets_at_secs {
        Some(secs) if secs > now_secs => secs.saturating_add(AGENT_QUOTA_RESET_SPARE_SECS),
        _ => fallback_secs,
    };
    let bounded = raw.clamp(
        now_secs.saturating_add(1),
        now_secs.saturating_add(AGENT_QUOTA_WAIT_SECS_MAX),
    );
    assert!(bounded > now_secs);
    assert!(bounded <= now_secs.saturating_add(AGENT_QUOTA_WAIT_SECS_MAX));
    bounded
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QuotaMoveDecision {
    Switch {
        to: FlowHarness,
        switch_reason: String,
        harness_reason: Option<String>,
    },
    Wait {
        resets_at_secs: u64,
        earliest_harness: FlowHarness,
    },
    StayAndWait {
        resets_at_secs: u64,
    },
}

#[expect(
    clippy::too_many_arguments,
    reason = "pure domain decision takes policy, current run state, config, snapshot, compatibility check, and clock"
)]
#[must_use]
pub fn choose_for_quota_move(
    policy: HarnessPolicy,
    current: FlowHarness,
    step_moves: u32,
    overnight: bool,
    config: &HarnessConfig,
    snapshot: &HarnessQuotaSnapshot,
    mut compatible: impl FnMut(FlowHarness) -> bool,
    current_reset_secs: u64,
    now_secs: u64,
) -> QuotaMoveDecision {
    if policy.is_pinned() || !config.is_ordered() || step_moves >= STEP_HARNESS_MOVES_MAX {
        return QuotaMoveDecision::StayAndWait {
            resets_at_secs: current_reset_secs,
        };
    }
    let order = config.effective_order(policy);
    if order.is_empty() {
        return QuotaMoveDecision::StayAndWait {
            resets_at_secs: current_reset_secs,
        };
    }
    let can_use = |harness: FlowHarness, compat: &mut dyn FnMut(FlowHarness) -> bool| {
        (!overnight || harness.allowed_for_overnight()) && compat(harness)
    };

    let current_pos = order.iter().position(|&h| h == current);
    let search_order: Vec<FlowHarness> = match current_pos {
        Some(pos) => order[pos + 1..]
            .iter()
            .chain(order[..pos].iter())
            .copied()
            .collect(),
        None => order.clone(),
    };

    for candidate in &search_order {
        let status = snapshot.status(*candidate);
        if !status.availability.is_installed() || !can_use(*candidate, &mut compatible) {
            continue;
        }
        if status.availability.has_quota() {
            assert_ne!(*candidate, current);
            let from_status = snapshot.status(current);
            let switch_reason = format!(
                "{} {}",
                current.program(),
                match from_status.availability.resets_at_secs() {
                    Some(at) => format!("out of quota until {} UTC", utc_day_clock(at)),
                    None => format!(
                        "out of quota until {} UTC",
                        utc_day_clock(current_reset_secs)
                    ),
                }
            );
            let harness_reason = reason_for_position(
                &order,
                *candidate,
                overnight,
                snapshot,
                &mut compatible,
                Some((current, current_reset_secs)),
            );
            return QuotaMoveDecision::Switch {
                to: *candidate,
                switch_reason,
                harness_reason,
            };
        }
    }

    let mut installed_out: Vec<(FlowHarness, Option<u64>)> = Vec::new();
    for &harness in &order {
        let status = snapshot.status(harness);
        if !status.availability.is_installed() || !can_use(harness, &mut compatible) {
            continue;
        }
        let reset = if harness == current {
            Some(current_reset_secs)
        } else {
            status.availability.resets_at_secs()
        };
        installed_out.push((harness, reset));
    }
    if installed_out.is_empty() {
        return QuotaMoveDecision::StayAndWait {
            resets_at_secs: current_reset_secs,
        };
    }
    let (earliest_harness, earliest_secs) = earliest_reset(&installed_out);
    let resets_at_secs = if earliest_harness == current {
        current_reset_secs
    } else {
        wait_until_for(earliest_secs, current_reset_secs, now_secs)
    };
    QuotaMoveDecision::Wait {
        resets_at_secs,
        earliest_harness,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NextStepHarness {
    pub to: FlowHarness,
    pub switch_reason: String,
    pub harness_reason: Option<String>,
}

#[must_use]
pub fn choose_for_next_step(
    policy: HarnessPolicy,
    current: FlowHarness,
    overnight: bool,
    config: &HarnessConfig,
    snapshot: &HarnessQuotaSnapshot,
    mut compatible: impl FnMut(FlowHarness) -> bool,
) -> Option<NextStepHarness> {
    if policy.is_pinned() || !config.is_ordered() {
        return None;
    }
    let order = config.effective_order(policy);
    for &candidate in &order {
        if candidate == current {
            return None;
        }
        if overnight && !candidate.allowed_for_overnight() {
            continue;
        }
        let status = snapshot.status(candidate);
        if !status.availability.is_installed() || !compatible(candidate) {
            continue;
        }
        if status.availability.has_quota() {
            let switch_reason =
                format!("{} has quota again for the next step", candidate.program());
            let harness_reason = reason_for_position(
                &order,
                candidate,
                overnight,
                snapshot,
                &mut compatible,
                None,
            );
            return Some(NextStepHarness {
                to: candidate,
                switch_reason,
                harness_reason,
            });
        }
    }
    None
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QuotaWakeDecision {
    ResumeCurrent {
        harness_reason: Option<String>,
    },
    SwitchAndResume {
        to: FlowHarness,
        switch_reason: String,
        harness_reason: Option<String>,
    },
    KeepWaiting {
        resets_at_secs: u64,
    },
}

#[expect(
    clippy::too_many_arguments,
    reason = "pure wake decision inspects policy, current harness, moves, config, snapshot, compatibility, and clock"
)]
#[must_use]
pub fn choose_after_quota_wait(
    policy: HarnessPolicy,
    current: FlowHarness,
    step_moves: u32,
    overnight: bool,
    config: &HarnessConfig,
    snapshot: &HarnessQuotaSnapshot,
    mut compatible: impl FnMut(FlowHarness) -> bool,
    now_secs: u64,
) -> QuotaWakeDecision {
    if policy.is_pinned() || !config.is_ordered() {
        return QuotaWakeDecision::ResumeCurrent {
            harness_reason: None,
        };
    }
    let order = config.effective_order(policy);
    if order.is_empty() {
        return QuotaWakeDecision::ResumeCurrent {
            harness_reason: None,
        };
    }
    let fallback = now_secs.saturating_add(AGENT_QUOTA_FALLBACK_WAIT_SECS);
    if step_moves >= STEP_HARNESS_MOVES_MAX {
        let current_status = snapshot.status(current);
        if current_status.availability.has_quota() {
            let harness_reason =
                reason_for_position(&order, current, overnight, snapshot, &mut compatible, None);
            return QuotaWakeDecision::ResumeCurrent { harness_reason };
        }
        return QuotaWakeDecision::KeepWaiting {
            resets_at_secs: wait_until_for(
                current_status.availability.resets_at_secs(),
                fallback,
                now_secs,
            ),
        };
    }
    let mut installed_out: Vec<(FlowHarness, Option<u64>)> = Vec::new();
    for &candidate in &order {
        if overnight && !candidate.allowed_for_overnight() {
            continue;
        }
        let status = snapshot.status(candidate);
        if !status.availability.is_installed() || !compatible(candidate) {
            continue;
        }
        if status.availability.has_quota() {
            if candidate == current {
                let harness_reason = reason_for_position(
                    &order,
                    current,
                    overnight,
                    snapshot,
                    &mut compatible,
                    None,
                );
                return QuotaWakeDecision::ResumeCurrent { harness_reason };
            }
            let switch_reason = format!("{} quota reset while waiting", candidate.program());
            let harness_reason = reason_for_position(
                &order,
                candidate,
                overnight,
                snapshot,
                &mut compatible,
                None,
            );
            return QuotaWakeDecision::SwitchAndResume {
                to: candidate,
                switch_reason,
                harness_reason,
            };
        }
        installed_out.push((candidate, status.availability.resets_at_secs()));
    }
    let current_status = snapshot.status(current);
    if current_status.availability.has_quota() {
        let harness_reason =
            reason_for_position(&order, current, overnight, snapshot, &mut compatible, None);
        return QuotaWakeDecision::ResumeCurrent { harness_reason };
    }
    if current_status.availability.is_installed()
        && !installed_out.iter().any(|(h, _)| *h == current)
    {
        installed_out.push((current, current_status.availability.resets_at_secs()));
    }
    if installed_out.is_empty() {
        return QuotaWakeDecision::ResumeCurrent {
            harness_reason: None,
        };
    }
    let (_, earliest_secs) = earliest_reset(&installed_out);
    QuotaWakeDecision::KeepWaiting {
        resets_at_secs: wait_until_for(earliest_secs, fallback, now_secs),
    }
}

fn reason_for_position(
    order: &[FlowHarness],
    chosen: FlowHarness,
    overnight: bool,
    snapshot: &HarnessQuotaSnapshot,
    compatible: &mut dyn FnMut(FlowHarness) -> bool,
    exhausted_current: Option<(FlowHarness, u64)>,
) -> Option<String> {
    let pos = order.iter().position(|&h| h == chosen)?;
    if pos == 0 {
        return None;
    }
    let mut skipped = Vec::new();
    for &harness in &order[..pos] {
        let status = snapshot.status(harness);
        if !status.availability.is_installed() {
            skipped.push(status.skip_reason());
        } else if overnight && !harness.allowed_for_overnight() {
            skipped.push(format!("{} not allowed overnight", harness.program()));
        } else if !compatible(harness) {
            skipped.push(format!("{} incompatible effort", harness.program()));
        } else if !status.availability.has_quota() {
            skipped.push(status.skip_reason());
        } else if let Some((current, resets_at_secs)) = exhausted_current
            && harness == current
        {
            skipped.push(format!(
                "{} out until {} UTC",
                harness.program(),
                utc_day_clock(resets_at_secs)
            ));
        }
    }
    if skipped.is_empty() {
        None
    } else {
        Some(skipped.join(", "))
    }
}

#[must_use]
pub fn system_time_from_unix_secs(secs: u64) -> Option<SystemTime> {
    UNIX_EPOCH.checked_add(std::time::Duration::from_secs(secs))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use lune_protocol::telemetry::{TelemetryText, UsedPermille};

    use super::*;

    const NOW: u64 = 1_700_000_000;

    fn window(label: &str, used_permille: u16, resets_at_secs: Option<u64>) -> UsageWindow {
        UsageWindow {
            label: TelemetryText::parse(label).unwrap(),
            used_permille: UsedPermille::try_new(used_permille).unwrap(),
            resets_at: resets_at_secs.map(|s| UNIX_EPOCH + Duration::from_secs(s)),
        }
    }

    fn reading(model: Option<&str>, windows: Vec<UsageWindow>) -> UsageReading {
        UsageReading {
            model: model.map(str::to_owned),
            usage: AgentUsage::new(windows, None).unwrap(),
        }
    }

    fn ordered(harnesses: &[FlowHarness]) -> HarnessConfig {
        HarnessConfig::new(harnesses.to_vec(), [LeaveAtPercent::DEFAULT; HARNESS_COUNT]).unwrap()
    }

    #[test]
    fn choose_for_start_picks_first_installed_with_quota_and_explains_skips() {
        let config = ordered(&[
            FlowHarness::Antigravity,
            FlowHarness::Codex,
            FlowHarness::ClaudeCode,
        ]);
        let mut snap = HarnessQuotaSnapshot::uniform(HarnessAvailability::Available, &config);

        assert_eq!(
            choose_for_start(&config, &snap, |_| true),
            HarnessChoice::Use {
                harness: FlowHarness::Antigravity,
                why: None,
            }
        );

        snap.set(
            FlowHarness::Antigravity,
            HarnessAvailability::Out {
                resets_at_secs: Some(NOW + 3600),
            },
        );
        let choice = choose_for_start(&config, &snap, |_| true);
        match choice {
            HarnessChoice::Use { harness, why } => {
                assert_eq!(harness, FlowHarness::Codex);
                let why = why.expect("skipping first harness explains why");
                assert!(why.contains("agy out until"), "{why}");
            }
            other => panic!("expected Codex, got {other:?}"),
        }

        snap.set(FlowHarness::Codex, HarnessAvailability::NotInstalled);
        snap.set(FlowHarness::ClaudeCode, HarnessAvailability::Unknown);
        let choice = choose_for_start(&config, &snap, |_| true);
        match choice {
            HarnessChoice::Use { harness, why } => {
                assert_eq!(harness, FlowHarness::ClaudeCode);
                let why = why.unwrap();
                assert!(why.contains("agy out until"), "{why}");
                assert!(why.contains("codex not installed"), "{why}");
            }
            other => panic!("expected ClaudeCode, got {other:?}"),
        }
    }

    #[test]
    fn unknown_quota_counts_as_available() {
        let config = ordered(&[FlowHarness::Antigravity, FlowHarness::ClaudeCode]);
        let snap = HarnessQuotaSnapshot::uniform(HarnessAvailability::Unknown, &config);
        assert_eq!(
            choose_for_start(&config, &snap, |_| true),
            HarnessChoice::Use {
                harness: FlowHarness::Antigravity,
                why: None,
            }
        );
    }

    #[test]
    fn all_harnesses_out_picks_earliest_reset() {
        let config = ordered(&[
            FlowHarness::Antigravity,
            FlowHarness::Codex,
            FlowHarness::ClaudeCode,
        ]);
        let mut snap = HarnessQuotaSnapshot::uniform(HarnessAvailability::Available, &config);
        snap.set(
            FlowHarness::Antigravity,
            HarnessAvailability::Out {
                resets_at_secs: Some(NOW + 7200),
            },
        );
        snap.set(
            FlowHarness::Codex,
            HarnessAvailability::Out {
                resets_at_secs: Some(NOW + 600),
            },
        );
        snap.set(
            FlowHarness::ClaudeCode,
            HarnessAvailability::Out {
                resets_at_secs: Some(NOW + 3600),
            },
        );

        let start_choice = choose_for_start(&config, &snap, |_| true);
        assert!(matches!(
            start_choice,
            HarnessChoice::AllOut {
                earliest: FlowHarness::Codex,
                resets_at_secs: Some(t),
                ..
            } if t == NOW + 600
        ));

        let move_choice = choose_for_quota_move(
            HarnessPolicy::Auto,
            FlowHarness::Antigravity,
            0,
            false,
            &config,
            &snap,
            |_| true,
            NOW + 7200,
            NOW,
        );
        assert_eq!(
            move_choice,
            QuotaMoveDecision::Wait {
                resets_at_secs: NOW + 600 + AGENT_QUOTA_RESET_SPARE_SECS,
                earliest_harness: FlowHarness::Codex,
            }
        );
    }

    #[test]
    fn pinned_stays_and_waits_while_fallback_moves_to_order() {
        let config = ordered(&[
            FlowHarness::Antigravity,
            FlowHarness::Codex,
            FlowHarness::ClaudeCode,
        ]);
        let mut snap = HarnessQuotaSnapshot::uniform(HarnessAvailability::Available, &config);
        snap.set(
            FlowHarness::ClaudeCode,
            HarnessAvailability::Out {
                resets_at_secs: Some(NOW + 1800),
            },
        );

        assert_eq!(
            choose_for_quota_move(
                HarnessPolicy::Pinned,
                FlowHarness::ClaudeCode,
                0,
                false,
                &config,
                &snap,
                |_| true,
                NOW + 1800,
                NOW,
            ),
            QuotaMoveDecision::StayAndWait {
                resets_at_secs: NOW + 1800,
            }
        );

        let fallback = choose_for_quota_move(
            HarnessPolicy::Fallback {
                preferred: FlowHarness::ClaudeCode,
            },
            FlowHarness::ClaudeCode,
            0,
            false,
            &config,
            &snap,
            |_| true,
            NOW + 1800,
            NOW,
        );
        match fallback {
            QuotaMoveDecision::Switch {
                to,
                switch_reason,
                harness_reason,
            } => {
                assert_eq!(to, FlowHarness::Antigravity);
                assert!(
                    switch_reason.contains("claude out of quota"),
                    "{switch_reason}"
                );
                assert!(
                    harness_reason
                        .as_deref()
                        .is_some_and(|r| r.contains("claude out until")),
                    "{harness_reason:?}"
                );
            }
            other => panic!("expected switch to agy, got {other:?}"),
        }
    }

    #[test]
    fn maximum_moves_per_step_stops_ping_pong() {
        let config = ordered(&[FlowHarness::Antigravity, FlowHarness::Codex]);
        let mut snap = HarnessQuotaSnapshot::uniform(HarnessAvailability::Available, &config);
        snap.set(
            FlowHarness::Antigravity,
            HarnessAvailability::Out {
                resets_at_secs: Some(NOW + 1200),
            },
        );

        let allowed = choose_for_quota_move(
            HarnessPolicy::Auto,
            FlowHarness::Antigravity,
            STEP_HARNESS_MOVES_MAX - 1,
            false,
            &config,
            &snap,
            |_| true,
            NOW + 1200,
            NOW,
        );
        assert!(matches!(
            allowed,
            QuotaMoveDecision::Switch {
                to: FlowHarness::Codex,
                ..
            }
        ));

        let capped = choose_for_quota_move(
            HarnessPolicy::Auto,
            FlowHarness::Antigravity,
            STEP_HARNESS_MOVES_MAX,
            false,
            &config,
            &snap,
            |_| true,
            NOW + 1200,
            NOW,
        );
        assert_eq!(
            capped,
            QuotaMoveDecision::StayAndWait {
                resets_at_secs: NOW + 1200,
            }
        );
    }

    #[test]
    fn next_step_returns_to_earlier_harness_once_it_has_quota() {
        let config = ordered(&[
            FlowHarness::Antigravity,
            FlowHarness::Codex,
            FlowHarness::ClaudeCode,
        ]);
        let mut snap = HarnessQuotaSnapshot::uniform(HarnessAvailability::Available, &config);

        let back = choose_for_next_step(
            HarnessPolicy::Auto,
            FlowHarness::Codex,
            false,
            &config,
            &snap,
            |_| true,
        )
        .expect("agy has quota again");
        assert_eq!(back.to, FlowHarness::Antigravity);
        assert_eq!(back.harness_reason, None);

        assert_eq!(
            choose_for_next_step(
                HarnessPolicy::Pinned,
                FlowHarness::Codex,
                false,
                &config,
                &snap,
                |_| true,
            ),
            None
        );

        snap.set(
            FlowHarness::Antigravity,
            HarnessAvailability::Out {
                resets_at_secs: Some(NOW + 600),
            },
        );
        assert_eq!(
            choose_for_next_step(
                HarnessPolicy::Auto,
                FlowHarness::Codex,
                false,
                &config,
                &snap,
                |_| true,
            ),
            None
        );
    }

    #[test]
    fn evaluates_model_family_quotas_leave_thresholds_and_refusals() {
        let agy_readings = vec![reading(
            Some("Claude Opus 4.6"),
            vec![
                window("claude", 1000, Some(NOW + 3600)),
                window("pro", 200, Some(NOW + 3600)),
                window("flash", 1000, Some(NOW + 1800)),
            ],
        )];
        assert_eq!(
            evaluate_harness_quota(
                FlowHarness::Antigravity,
                Some("gemini-3.1-pro"),
                &agy_readings,
                None,
                LeaveAtPercent::DEFAULT,
                NOW,
            ),
            HarnessQuotaState::Available
        );
        assert_eq!(
            evaluate_harness_quota(
                FlowHarness::Antigravity,
                Some("claude-opus-4-6"),
                &agy_readings,
                None,
                LeaveAtPercent::DEFAULT,
                NOW,
            ),
            HarnessQuotaState::Out {
                resets_at_secs: Some(NOW + 3600),
            }
        );
        assert_eq!(
            evaluate_harness_quota(
                FlowHarness::Antigravity,
                Some("gemini-2.5-flash"),
                &agy_readings,
                None,
                LeaveAtPercent::DEFAULT,
                NOW,
            ),
            HarnessQuotaState::Out {
                resets_at_secs: Some(NOW + 1800),
            }
        );

        let codex_readings = vec![
            reading(
                Some("gpt-5.3-codex-spark"),
                vec![window("5h", 1000, Some(NOW + 1800))],
            ),
            reading(Some("gpt-5.4"), vec![window("5h", 970, Some(NOW + 3600))]),
        ];
        assert_eq!(
            evaluate_harness_quota(
                FlowHarness::Codex,
                Some("gpt-5.4"),
                &codex_readings,
                None,
                LeaveAtPercent::DEFAULT,
                NOW,
            ),
            HarnessQuotaState::Available
        );
        assert_eq!(
            evaluate_harness_quota(
                FlowHarness::Codex,
                Some("gpt-5.4"),
                &codex_readings,
                None,
                LeaveAtPercent::parse(97).unwrap(),
                NOW,
            ),
            HarnessQuotaState::Out {
                resets_at_secs: Some(NOW + 3600),
            }
        );
        assert_eq!(
            evaluate_harness_quota(
                FlowHarness::Codex,
                Some("gpt-5.3-codex-spark"),
                &codex_readings,
                None,
                LeaveAtPercent::DEFAULT,
                NOW,
            ),
            HarnessQuotaState::Out {
                resets_at_secs: Some(NOW + 1800),
            }
        );

        let only_spark = vec![reading(
            Some("gpt-5.3-codex-spark"),
            vec![window("5h", 1000, Some(NOW + 1800))],
        )];
        assert_eq!(
            evaluate_harness_quota(
                FlowHarness::Codex,
                Some("gpt-5.4"),
                &only_spark,
                None,
                LeaveAtPercent::DEFAULT,
                NOW,
            ),
            HarnessQuotaState::Unknown
        );

        assert_eq!(
            evaluate_harness_quota(
                FlowHarness::Pi,
                None,
                &[],
                Some(NOW + 900),
                LeaveAtPercent::DEFAULT,
                NOW,
            ),
            HarnessQuotaState::Out {
                resets_at_secs: Some(NOW + 900),
            }
        );
        assert_eq!(
            evaluate_harness_quota(
                FlowHarness::Pi,
                None,
                &[],
                Some(NOW + 900),
                LeaveAtPercent::DEFAULT,
                NOW + 900,
            ),
            HarnessQuotaState::Unknown
        );
    }

    #[test]
    fn formats_harness_statuses_clearly() {
        let statuses = [
            HarnessStatus {
                harness: FlowHarness::Antigravity,
                availability: HarnessAvailability::Out {
                    resets_at_secs: Some(0),
                },
                leave_at_percent: LeaveAtPercent::DEFAULT,
            },
            HarnessStatus {
                harness: FlowHarness::Codex,
                availability: HarnessAvailability::Available,
                leave_at_percent: LeaveAtPercent::parse(97).unwrap(),
            },
            HarnessStatus {
                harness: FlowHarness::ClaudeCode,
                availability: HarnessAvailability::Unknown,
                leave_at_percent: LeaveAtPercent::parse(99).unwrap(),
            },
            HarnessStatus {
                harness: FlowHarness::Pi,
                availability: HarnessAvailability::NotInstalled,
                leave_at_percent: LeaveAtPercent::DEFAULT,
            },
        ];
        assert_eq!(
            format_harness_statuses(&statuses).unwrap(),
            "agy (out until Thu 00:00 UTC), codex (available), claude (unknown), pi (not installed)"
        );
    }

    #[test]
    fn choose_for_start_separates_none_compatible_from_none_installed() {
        let config = ordered(&[FlowHarness::Antigravity, FlowHarness::Pi]);
        let installed = HarnessQuotaSnapshot::uniform(HarnessAvailability::Available, &config);
        assert_eq!(
            choose_for_start(&config, &installed, |_| false),
            HarnessChoice::NoneCompatible {
                why: "agy incompatible effort, pi incompatible effort".to_owned(),
            }
        );

        let missing = HarnessQuotaSnapshot::uniform(HarnessAvailability::NotInstalled, &config);
        assert_eq!(
            choose_for_start(&config, &missing, |_| true),
            HarnessChoice::NoneInstalled
        );
    }

    #[test]
    fn reason_for_position_never_reports_available_as_a_skip_reason() {
        let config = ordered(&[
            FlowHarness::Antigravity,
            FlowHarness::Codex,
            FlowHarness::ClaudeCode,
        ]);
        let mut snap = HarnessQuotaSnapshot::uniform(HarnessAvailability::Available, &config);
        snap.set(
            FlowHarness::Codex,
            HarnessAvailability::Out {
                resets_at_secs: Some(NOW + 1800),
            },
        );
        let moved = choose_for_quota_move(
            HarnessPolicy::Auto,
            FlowHarness::Codex,
            0,
            false,
            &config,
            &snap,
            |_| true,
            NOW + 1800,
            NOW,
        );
        match moved {
            QuotaMoveDecision::Switch {
                to, harness_reason, ..
            } => {
                assert_eq!(to, FlowHarness::ClaudeCode);
                let why = harness_reason.unwrap();
                assert!(!why.contains("agy available"), "{why}");
                assert!(why.contains("codex out until"), "{why}");
            }
            other => panic!("expected switch to claude, got {other:?}"),
        }

        let incompatible_reason = choose_for_next_step(
            HarnessPolicy::Auto,
            FlowHarness::ClaudeCode,
            false,
            &config,
            &HarnessQuotaSnapshot::uniform(HarnessAvailability::Available, &config),
            |h| h != FlowHarness::Antigravity,
        )
        .unwrap();
        assert_eq!(incompatible_reason.to, FlowHarness::Codex);
        assert_eq!(
            incompatible_reason.harness_reason.as_deref(),
            Some("agy incompatible effort")
        );
    }

    #[test]
    fn choose_after_quota_wait_at_move_cap_waits_for_current_harness_only() {
        let config = ordered(&[FlowHarness::Antigravity, FlowHarness::Codex]);
        let mut snap = HarnessQuotaSnapshot::uniform(HarnessAvailability::Available, &config);
        snap.set(
            FlowHarness::Antigravity,
            HarnessAvailability::Out {
                resets_at_secs: Some(NOW + 60),
            },
        );
        snap.set(
            FlowHarness::Codex,
            HarnessAvailability::Out {
                resets_at_secs: Some(NOW + 3600),
            },
        );
        assert_eq!(
            choose_after_quota_wait(
                HarnessPolicy::Auto,
                FlowHarness::Codex,
                STEP_HARNESS_MOVES_MAX,
                false,
                &config,
                &snap,
                |_| true,
                NOW,
            ),
            QuotaWakeDecision::KeepWaiting {
                resets_at_secs: NOW + 3600 + AGENT_QUOTA_RESET_SPARE_SECS,
            }
        );
    }

    #[test]
    fn harness_status_of_api_rejects_unspecified_and_stale_resets() {
        let unspecified = api::HarnessQuotaStatus {
            harness: api::Harness::ClaudeCode.into(),
            availability: api::HarnessAvailability::Unspecified.into(),
            resets_at_secs: None,
            leave_at_percent: Some(100),
        };
        assert!(HarnessStatus::of_api(&unspecified).is_err());

        let available_with_reset = api::HarnessQuotaStatus {
            harness: api::Harness::ClaudeCode.into(),
            availability: api::HarnessAvailability::Available.into(),
            resets_at_secs: Some(NOW + 60),
            leave_at_percent: Some(100),
        };
        assert!(HarnessStatus::of_api(&available_with_reset).is_err());

        let not_installed_with_reset = api::HarnessQuotaStatus {
            harness: api::Harness::Pi.into(),
            availability: api::HarnessAvailability::NotInstalled.into(),
            resets_at_secs: Some(NOW + 60),
            leave_at_percent: Some(100),
        };
        assert!(HarnessStatus::of_api(&not_installed_with_reset).is_err());
    }
}

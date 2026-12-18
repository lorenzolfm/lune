pub mod config;
pub mod store;
pub mod synthesize;
pub mod trust;

use lune_protocol::program_resume::{
    ResumeCwdSource, ResumePersistence, ResumeRecord, ResumeSource,
};

use crate::api;
use config::{ConfigState, TrustRule};
use store::RecordSource;
use trust::{GlobalUntrustedReason, RuleUntrustedReason, TrustVerdict};

#[must_use]
pub fn running_as_root() -> bool {
    rustix::process::getuid().is_root() || rustix::process::geteuid().is_root()
}

#[must_use]
pub fn reload(current: &mut ConfigState) -> api::ReloadResumeResponse {
    let next = config::load();
    match next {
        ConfigState::Loaded(config) => {
            let config_path = config.path.as_ref().map(|p| p.display().to_string());
            let warnings = config.warnings.clone();
            let active_rules = u32::try_from(config.rules.len()).unwrap_or(u32::MAX);
            *current = ConfigState::Loaded(config);
            api::ReloadResumeResponse {
                config_path,
                warnings,
                outcome: Some(api::reload_resume_response::Outcome::ReloadedRules(
                    active_rules,
                )),
            }
        }
        ConfigState::Incomplete {
            path,
            error,
            warnings,
        } => {
            let kept_previous_rules = current
                .loaded()
                .map(|cfg| u32::try_from(cfg.rules.len()).unwrap_or(u32::MAX));
            if kept_previous_rules.is_none() {
                *current = ConfigState::Incomplete {
                    path: path.clone(),
                    error: error.clone(),
                    warnings: warnings.clone(),
                };
            }
            api::ReloadResumeResponse {
                config_path: path.map(|p| p.display().to_string()),
                warnings,
                outcome: Some(api::reload_resume_response::Outcome::Failed(
                    api::reload_resume_response::Failed {
                        error,
                        kept_previous_rules,
                    },
                )),
            }
        }
    }
}

#[must_use]
pub fn config_to_api(
    config_state: &ConfigState,
) -> (
    Option<String>,
    Vec<String>,
    api::list_resume_response::Config,
) {
    match config_state {
        ConfigState::Loaded(config) => (
            config.path.as_ref().map(|p| p.display().to_string()),
            config.warnings.clone(),
            api::list_resume_response::Config::Loaded(api::LoadedResumeConfig {
                rules: config.rules.values().map(rule_to_api).collect(),
                disabled_rules: config
                    .disabled
                    .iter()
                    .map(|(name, reason)| api::DisabledRuleInfo {
                        name: name.clone(),
                        reason: reason.clone(),
                    })
                    .collect(),
            }),
        ),
        ConfigState::Incomplete {
            path,
            error,
            warnings,
        } => (
            path.as_ref().map(|p| p.display().to_string()),
            warnings.clone(),
            api::list_resume_response::Config::Error(error.clone()),
        ),
    }
}

#[must_use]
pub fn record_to_api(
    source: RecordSource,
    record: &ResumeRecord,
    chosen: bool,
    persistence: ResumePersistence,
    verdict: &TrustVerdict,
) -> api::ResumeRecordInfo {
    let source = match source {
        RecordSource::Osc7577 => ResumeSource::Osc7577,
        RecordSource::Synthesized => ResumeSource::Synthesized,
    };
    let cwd = record.cwd().map(ResumeCwdSource::to_daemon);
    let placement = record.placement().to_daemon();
    let verdict = match verdict {
        TrustVerdict::Trusted { rule } => {
            api::resume_record_info::Verdict::TrustedRule(rule.clone())
        }
        TrustVerdict::UntrustedGlobal(reason) => {
            api::resume_record_info::Verdict::Untrusted(api::resume_record_info::Untrusted {
                detail: Some(api::resume_record_info::untrusted::Detail::Global(
                    global_reason_to_api(*reason).into(),
                )),
            })
        }
        TrustVerdict::UntrustedRule { rule, reason } => {
            api::resume_record_info::Verdict::Untrusted(api::resume_record_info::Untrusted {
                detail: Some(api::resume_record_info::untrusted::Detail::ByRule(
                    api::resume_record_info::RuleRejected {
                        rule: rule.clone(),
                        reason: rule_reason_to_api(*reason).into(),
                    },
                )),
            })
        }
    };
    api::ResumeRecordInfo {
        source: source.to_daemon().into(),
        owner_pid: record.pid().get(),
        owner_name: record.process_name().as_str().to_owned(),
        argv: record.argv().words().to_vec(),
        cwd,
        placement: placement.into(),
        chosen,
        persistence: persistence.to_daemon().into(),
        reported_at: Some(record.reported_at().to_timestamp()),
        verdict: Some(verdict),
    }
}

fn rule_to_api(rule: &TrustRule) -> api::ResumeRuleInfo {
    let flags = rule
        .flag_counts()
        .map(|(kept, dropped)| api::resume_rule_info::FlagSummary { kept, dropped });
    let dirs = rule
        .dirs
        .as_ref()
        .map_or_default(|dirs| dirs.iter().map(|dir| dir.as_str().to_owned()).collect());
    api::ResumeRuleInfo {
        name: rule.name.clone(),
        builtin: rule.is_builtin(),
        command: rule.command_summary(),
        dirs,
        flags,
        overrides: rule.overrides().to_vec(),
    }
}

fn global_reason_to_api(reason: GlobalUntrustedReason) -> api::GlobalTrustReason {
    match reason {
        GlobalUntrustedReason::ConfigIncomplete => api::GlobalTrustReason::ConfigIncomplete,
        GlobalUntrustedReason::Root => api::GlobalTrustReason::Root,
        GlobalUntrustedReason::NoRule => api::GlobalTrustReason::NoRule,
    }
}

fn rule_reason_to_api(reason: RuleUntrustedReason) -> api::RuleTrustReason {
    match reason {
        RuleUntrustedReason::ProgramDiffers => api::RuleTrustReason::ProgramDiffers,
        RuleUntrustedReason::Wrapped => api::RuleTrustReason::Wrapped,
        RuleUntrustedReason::LaunchUnreadable => api::RuleTrustReason::LaunchUnreadable,
        RuleUntrustedReason::FlagNotListed => api::RuleTrustReason::FlagNotListed,
        RuleUntrustedReason::FlagValue => api::RuleTrustReason::FlagValue,
        RuleUntrustedReason::FlagsDiffer => api::RuleTrustReason::FlagsDiffer,
        RuleUntrustedReason::DirNotAllowed => api::RuleTrustReason::DirNotAllowed,
    }
}

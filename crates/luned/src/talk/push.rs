use std::collections::BTreeSet;

use lune_domain::flows::PauseReason;
use serde::{Deserialize, Serialize};

use crate::journal::{Kind, Noted};
use crate::log;
use crate::notifications::NotificationCategory;

pub const CAUSES_MAX: usize = 512;

const DETAIL_KEY_BYTES_MAX: usize = 160;
const BODY_BYTES_MAX: usize = 240;

const _: () = assert!(CAUSES_MAX > 0);
const _: () = assert!(DETAIL_KEY_BYTES_MAX > 0);
const _: () = assert!(BODY_BYTES_MAX > 0);

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "RawCauseKey", tag = "scope", rename_all = "snake_case")]
pub enum CauseKey {
    Auth { detail: String },
    Worktree { worktree: String, reason: String },
    Agent { terminal: String },
}

#[derive(Deserialize)]
#[serde(tag = "scope", rename_all = "snake_case")]
enum RawCauseKey {
    Auth { detail: String },
    Worktree { worktree: String, reason: String },
    Agent { terminal: String },
}

impl TryFrom<RawCauseKey> for CauseKey {
    type Error = String;

    fn try_from(raw: RawCauseKey) -> Result<Self, Self::Error> {
        match raw {
            RawCauseKey::Auth { detail } => {
                let normalized = normalized_key(&detail);
                if normalized.is_empty() {
                    return Err("auth cause detail must be non-empty".to_owned());
                }
                Ok(CauseKey::Auth { detail: normalized })
            }
            RawCauseKey::Worktree { worktree, reason } => {
                let worktree = worktree.trim();
                if worktree.is_empty() {
                    return Err("worktree cause must name a worktree".to_owned());
                }
                let parsed = PauseReason::from_label(&reason)
                    .filter(|r| r.needs_user_to_clear() && *r != PauseReason::AuthFailed)
                    .ok_or_else(|| format!("invalid worktree pause reason {reason:?}"))?;
                Ok(CauseKey::Worktree {
                    worktree: worktree.to_owned(),
                    reason: parsed.label().to_owned(),
                })
            }
            RawCauseKey::Agent { terminal } => {
                let normalized = normalized_key(&terminal);
                if normalized.is_empty() {
                    return Err("agent cause terminal must be non-empty".to_owned());
                }
                Ok(CauseKey::Agent {
                    terminal: normalized,
                })
            }
        }
    }
}

fn pause_scope(noted: &Noted) -> Option<&str> {
    noted
        .worktree
        .as_deref()
        .or(noted.project.as_deref())
        .or(noted.flow.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn agent_terminal_key(noted: &Noted) -> Option<String> {
    if let (Some(id), Some(made)) = (noted.terminal_id, noted.terminal_made.as_deref()) {
        let made = made.trim();
        if id != 0 && !made.is_empty() {
            return Some(format!("{id}-{made}"));
        }
    }
    let agent = noted
        .agent
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let worktree = noted
        .worktree
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("");
    let raw = if worktree.is_empty() {
        agent.to_owned()
    } else {
        format!("{agent}@{worktree}")
    };
    let normalized = normalized_key(&raw);
    (!normalized.is_empty()).then_some(normalized)
}

impl CauseKey {
    fn for_pause(reason: PauseReason, noted: &Noted) -> Option<CauseKey> {
        if !reason.needs_user_to_clear() {
            return None;
        }
        if reason == PauseReason::AuthFailed {
            let detail = normalized_key(noted.detail.as_deref().unwrap_or(reason.label()));
            if detail.is_empty() {
                return Some(CauseKey::Auth {
                    detail: reason.label().to_owned(),
                });
            }
            return Some(CauseKey::Auth { detail });
        }
        let worktree = pause_scope(noted)?;
        Some(CauseKey::Worktree {
            worktree: worktree.to_owned(),
            reason: reason.label().to_owned(),
        })
    }

    fn for_agent(noted: &Noted) -> Option<CauseKey> {
        agent_terminal_key(noted).map(|terminal| CauseKey::Agent { terminal })
    }

    fn matches_worktree(&self, worktree: &str) -> bool {
        match self {
            CauseKey::Worktree { worktree: held, .. } => held == worktree,
            CauseKey::Auth { .. } | CauseKey::Agent { .. } => false,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PushTarget {
    pub machine: Option<String>,
    pub terminal_id: Option<u32>,
    pub terminal_made: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PushNotice {
    pub title: String,
    pub body: String,
    pub cause: CauseKey,
    pub category: NotificationCategory,
    pub target: PushTarget,
    pub project: Option<String>,
    pub worktree: Option<String>,
    pub pr: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PushOutcome {
    Sent,
    Unconfigured,
}

pub trait PushTransport: Send + Sync {
    fn send(&self, notice: &PushNotice) -> Result<PushOutcome, String>;
}

#[derive(Default)]
pub struct NoopTransport;

impl PushTransport for NoopTransport {
    fn send(&self, notice: &PushNotice) -> Result<PushOutcome, String> {
        log::say(&format!(
            "talk push (APNs #720 not configured): {} — {}",
            notice.title, notice.body
        ));
        Ok(PushOutcome::Unconfigured)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PushDeduper {
    notified: BTreeSet<CauseKey>,
}

impl PushDeduper {
    #[must_use]
    pub fn from_notified(mut notified: BTreeSet<CauseKey>) -> PushDeduper {
        while notified.len() > CAUSES_MAX {
            let _ = notified.pop_first();
        }
        assert!(notified.len() <= CAUSES_MAX);
        PushDeduper { notified }
    }

    #[must_use]
    pub fn notified(&self) -> &BTreeSet<CauseKey> {
        &self.notified
    }

    pub fn forget(&mut self, cause: &CauseKey) {
        self.notified.remove(cause);
    }

    pub fn on_event(&mut self, noted: &Noted) -> Option<PushNotice> {
        match noted.kind {
            Kind::FlowPaused => self.on_pause(noted),
            Kind::FlowStarted | Kind::FlowLanded | Kind::FlowDone | Kind::FlowAborted => {
                if let Some(worktree) = pause_scope(noted) {
                    self.notified
                        .retain(|cause| !cause.matches_worktree(worktree));
                }
                None
            }
            Kind::StepStarted => {
                let worktree = pause_scope(noted);
                self.notified.retain(|cause| {
                    !matches!(cause, CauseKey::Auth { .. })
                        && worktree.is_none_or(|wt| !cause.matches_worktree(wt))
                });
                None
            }
            Kind::AgentWaiting => self.on_agent_waiting(noted),
            Kind::AgentStoppedWaiting | Kind::AgentEnded => {
                if let Some(cause) = CauseKey::for_agent(noted) {
                    self.notified.remove(&cause);
                }
                None
            }
            _ => None,
        }
    }

    fn on_pause(&mut self, noted: &Noted) -> Option<PushNotice> {
        let label = noted.reason.as_deref()?;
        let reason = PauseReason::from_label(label)?;
        let cause = CauseKey::for_pause(reason, noted)?;
        if !self.insert_cause(&cause) {
            return None;
        }
        Some(build_pause_notice(reason, cause, noted))
    }

    fn on_agent_waiting(&mut self, noted: &Noted) -> Option<PushNotice> {
        let cause = CauseKey::for_agent(noted)?;
        if !self.insert_cause(&cause) {
            return None;
        }
        Some(build_agent_notice(cause, noted))
    }

    fn insert_cause(&mut self, cause: &CauseKey) -> bool {
        if self.notified.contains(cause) {
            return false;
        }
        if self.notified.len() >= CAUSES_MAX {
            let _ = self.notified.pop_first();
        }
        let inserted = self.notified.insert(cause.clone());
        assert!(inserted);
        assert!(self.notified.len() <= CAUSES_MAX);
        true
    }
}

fn build_pause_notice(reason: PauseReason, cause: CauseKey, noted: &Noted) -> PushNotice {
    let subject = noted
        .project
        .as_deref()
        .or_else(|| {
            noted
                .worktree
                .as_deref()
                .and_then(|path| path.rsplit('/').find(|seg| !seg.is_empty()))
        })
        .unwrap_or("flow");
    let title = format!("{subject}: {}", reason.label());
    let detail = noted
        .detail
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| reason.remedy().1);
    let body = clamp_text(detail, BODY_BYTES_MAX);
    let category = if reason == PauseReason::AuthFailed {
        NotificationCategory::Auth
    } else {
        NotificationCategory::Error
    };
    PushNotice {
        title,
        body,
        cause,
        category,
        target: PushTarget {
            machine: noted.machine.clone(),
            terminal_id: noted.terminal_id,
            terminal_made: noted.terminal_made.clone(),
        },
        project: noted.project.clone(),
        worktree: noted.worktree.clone(),
        pr: noted.pr.clone(),
    }
}

fn build_agent_notice(cause: CauseKey, noted: &Noted) -> PushNotice {
    let agent = noted
        .agent
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Agent");
    let place = noted.project.as_deref().or_else(|| {
        noted
            .worktree
            .as_deref()
            .and_then(|path| path.rsplit('/').find(|seg| !seg.is_empty()))
    });
    let title = match place {
        Some(place) => format!("{place}: {agent}"),
        None => agent.to_owned(),
    };
    let detail = noted
        .detail
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("you");
    let body = clamp_text(&format!("Waiting on {detail}"), BODY_BYTES_MAX);
    let category = match noted.reason.as_deref() {
        Some("permission") => NotificationCategory::Permission,
        Some("question") => NotificationCategory::Asked,
        Some("auth") => NotificationCategory::Auth,
        _ => NotificationCategory::Wants,
    };
    PushNotice {
        title,
        body,
        cause,
        category,
        target: PushTarget {
            machine: noted.machine.clone(),
            terminal_id: noted.terminal_id,
            terminal_made: noted.terminal_made.clone(),
        },
        project: noted.project.clone(),
        worktree: noted.worktree.clone(),
        pr: noted.pr.clone(),
    }
}

fn normalized_key(text: &str) -> String {
    let first_line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    clamp_text(first_line, DETAIL_KEY_BYTES_MAX)
}

fn clamp_text(text: &str, max_bytes: usize) -> String {
    let trimmed = text.trim();
    if trimmed.len() <= max_bytes {
        return trimmed.to_owned();
    }
    let end = (0..=max_bytes)
        .rfind(|&at| trimmed.is_char_boundary(at))
        .unwrap_or(0);
    trimmed[..end].to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paused(worktree: &str, reason: PauseReason, detail: &str) -> Noted {
        Noted::of(Kind::FlowPaused)
            .project("lune")
            .worktree(worktree)
            .reason(reason.label())
            .detail(detail)
    }

    #[test]
    fn pause_reason_label_round_trips_for_every_variant() {
        for reason in PauseReason::ALL {
            assert_eq!(
                PauseReason::from_label(reason.label()),
                Some(reason),
                "{reason:?}"
            );
        }
        assert_eq!(PauseReason::from_label("not a reason"), None);
    }

    #[test]
    fn pushes_once_per_user_clearable_cause_and_skips_self_clearing_pauses() {
        let mut deduper = PushDeduper::default();

        for reason in PauseReason::ALL {
            let event = paused(&format!("/w/p/{}", reason.label()), reason, "needs help");
            let notice = deduper.on_event(&event);
            assert_eq!(notice.is_some(), reason.needs_user_to_clear(), "{reason:?}");
            assert_eq!(deduper.on_event(&event), None, "repeat {reason:?}");
        }
    }

    #[test]
    fn auth_failure_with_same_detail_dedupes_across_worktrees_and_resets_when_a_step_starts() {
        let mut deduper = PushDeduper::default();
        let first = paused("/w/lune/a", PauseReason::AuthFailed, "token expired");
        let second = paused("/w/elo/b", PauseReason::AuthFailed, "token expired");
        let distinct = paused("/w/elo/c", PauseReason::AuthFailed, "claude not logged in");

        assert!(deduper.on_event(&first).is_some());
        assert_eq!(deduper.on_event(&second), None);
        assert!(deduper.on_event(&distinct).is_some());

        assert_eq!(
            deduper.on_event(&Noted::of(Kind::StepStarted).worktree("/w/lune/a")),
            None
        );
        assert!(deduper.on_event(&second).is_some());
    }

    #[test]
    fn worktree_cause_clears_when_flow_finishes_or_restarts() {
        let mut deduper = PushDeduper::default();
        let dirty = paused("/w/lune/feat", PauseReason::DirtyTree, "uncommitted file");

        assert!(deduper.on_event(&dirty).is_some());
        assert_eq!(deduper.on_event(&dirty), None);

        let merge = paused("/w/lune/feat", PauseReason::MergeFailed, "conflict");
        assert!(deduper.on_event(&merge).is_some());
        assert_eq!(deduper.on_event(&merge), None);

        assert_eq!(
            deduper.on_event(&Noted::of(Kind::FlowLanded).worktree("/w/lune/feat")),
            None
        );
        assert!(deduper.on_event(&dirty).is_some());

        assert_eq!(
            deduper.on_event(&Noted::of(Kind::StepStarted).worktree("/w/lune/feat")),
            None
        );
        assert!(deduper.on_event(&dirty).is_some());
    }

    #[test]
    fn forget_allows_retry_after_failed_delivery_and_serde_rejects_illegal_causes() {
        let mut deduper = PushDeduper::default();
        let dirty = paused("/w/lune/feat", PauseReason::DirtyTree, "uncommitted file");
        let notice = deduper.on_event(&dirty).unwrap();
        deduper.forget(&notice.cause);
        assert!(deduper.on_event(&dirty).is_some());

        assert!(
            serde_json::from_str::<CauseKey>(
                r#"{"scope":"worktree","worktree":"/w/a","reason":"not a real reason"}"#
            )
            .is_err()
        );
        assert!(
            serde_json::from_str::<CauseKey>(
                r#"{"scope":"worktree","worktree":"","reason":"uncommitted changes"}"#
            )
            .is_err()
        );
        assert!(serde_json::from_str::<CauseKey>(r#"{"scope":"auth","detail":"   "}"#).is_err());
        assert!(serde_json::from_str::<CauseKey>(r#"{"scope":"agent","terminal":"  "}"#).is_err());
    }

    #[test]
    fn agent_waiting_dedupes_per_terminal_and_clears_on_stop_or_end() {
        let mut deduper = PushDeduper::default();
        let waiting = Noted::of(Kind::AgentWaiting)
            .project("lune")
            .worktree("/w/lune/feat")
            .agent("claude")
            .reason("permission")
            .detail("a permission prompt")
            .machine("mac-mini")
            .terminal(7, 123_456_789);

        let notice = deduper.on_event(&waiting).unwrap();
        assert_eq!(notice.title, "lune: claude");
        assert_eq!(notice.body, "Waiting on a permission prompt");
        assert_eq!(notice.category, NotificationCategory::Permission);
        assert_eq!(notice.target.machine.as_deref(), Some("mac-mini"));
        assert_eq!(notice.target.terminal_id, Some(7));
        assert_eq!(notice.target.terminal_made.as_deref(), Some("123456789"));
        assert!(notice.body.len() <= BODY_BYTES_MAX);

        assert_eq!(deduper.on_event(&waiting), None);

        let stopped = Noted::of(Kind::AgentStoppedWaiting)
            .agent("claude")
            .terminal(7, 123_456_789);
        assert_eq!(deduper.on_event(&stopped), None);
        assert!(deduper.on_event(&waiting).is_some());

        let ended = Noted::of(Kind::AgentEnded)
            .agent("claude")
            .terminal(7, 123_456_789);
        assert_eq!(deduper.on_event(&ended), None);
        assert!(deduper.on_event(&waiting).is_some());
    }

    #[test]
    fn agent_notice_clamps_body_within_240_bytes() {
        let mut deduper = PushDeduper::default();
        let long_detail = "x".repeat(BODY_BYTES_MAX * 2);
        let waiting = Noted::of(Kind::AgentWaiting)
            .agent("codex")
            .detail(&long_detail)
            .terminal(9, 999);
        let notice = deduper.on_event(&waiting).unwrap();
        assert!(notice.body.len() <= BODY_BYTES_MAX);
    }
}

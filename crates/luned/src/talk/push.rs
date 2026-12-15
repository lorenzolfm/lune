use std::collections::BTreeSet;

use lune_domain::flows::PauseReason;
use serde::{Deserialize, Serialize};

use crate::journal::{Kind, Noted};
use crate::log;

pub const CAUSES_MAX: usize = 512;

const DETAIL_KEY_BYTES_MAX: usize = 160;
const BODY_BYTES_MAX: usize = 240;

const _: () = assert!(CAUSES_MAX > 0);
const _: () = assert!(DETAIL_KEY_BYTES_MAX > 0);
const _: () = assert!(BODY_BYTES_MAX > 0);

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "RawCauseKey", tag = "scope", rename_all = "snake_case")]
pub enum CauseKey {
    /// Auth failures with the same detail across multiple flows share one cause.
    Auth { detail: String },
    /// Other user-clearable pauses are keyed per worktree and pause reason.
    Worktree { worktree: String, reason: String },
}

#[derive(Deserialize)]
#[serde(tag = "scope", rename_all = "snake_case")]
enum RawCauseKey {
    Auth { detail: String },
    Worktree { worktree: String, reason: String },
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

    fn matches_worktree(&self, worktree: &str) -> bool {
        match self {
            CauseKey::Worktree { worktree: held, .. } => held == worktree,
            CauseKey::Auth { .. } => false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PushNotice {
    pub title: String,
    pub body: String,
    pub cause: CauseKey,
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

    /// Removes a remembered cause (for example, when push delivery failed so
    /// a later occurrence can notify instead of being silently suppressed).
    pub fn forget(&mut self, cause: &CauseKey) {
        self.notified.remove(cause);
    }

    /// Inspects a journal event and returns a `PushNotice` if and only if
    /// something new needs the user (a user-clearable flow pause) that has not
    /// already been pushed for this cause.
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
                // A step starting proves auth recovered globally and that any prior
                // pause on this worktree has cleared.
                let worktree = pause_scope(noted);
                self.notified.retain(|cause| {
                    !matches!(cause, CauseKey::Auth { .. })
                        && worktree.is_none_or(|wt| !cause.matches_worktree(wt))
                });
                None
            }
            _ => None,
        }
    }

    fn on_pause(&mut self, noted: &Noted) -> Option<PushNotice> {
        let label = noted.reason.as_deref()?;
        let reason = PauseReason::from_label(label)?;
        let cause = CauseKey::for_pause(reason, noted)?;
        if self.notified.contains(&cause) {
            return None;
        }
        if self.notified.len() >= CAUSES_MAX {
            let _ = self.notified.pop_first();
        }
        let inserted = self.notified.insert(cause.clone());
        assert!(inserted);
        assert!(self.notified.len() <= CAUSES_MAX);
        Some(build_notice(reason, cause, noted))
    }
}

fn build_notice(reason: PauseReason, cause: CauseKey, noted: &Noted) -> PushNotice {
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
    PushNotice {
        title,
        body,
        cause,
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
            // Repeating the exact same pause never pushes a second time.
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

        // Once a step starts, auth causes clear so a future expiry notifies again.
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

        // Another pause reason on the same worktree IS a new cause.
        let merge = paused("/w/lune/feat", PauseReason::MergeFailed, "conflict");
        assert!(deduper.on_event(&merge).is_some());
        assert_eq!(deduper.on_event(&merge), None);

        // Landing clears that worktree's causes.
        assert_eq!(
            deduper.on_event(&Noted::of(Kind::FlowLanded).worktree("/w/lune/feat")),
            None
        );
        assert!(deduper.on_event(&dirty).is_some());

        // Starting a new step on that worktree also clears its prior pause cause.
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
    }
}

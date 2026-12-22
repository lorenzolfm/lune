use std::time::{Duration, SystemTime};

use crate::api;

pub const RESTART_NOTICE_STALE: Duration = Duration::from_mins(5);

pub const RESTART_WAVE_TIMEOUT: Duration = Duration::from_secs(90);

pub const RESTART_FAILURES_MAX: usize = 64;

pub const RESTART_TEXT_BYTES_MAX: usize = 1024;

const ELLIPSIS: &str = "…";

const _: () = assert!(RESTART_NOTICE_STALE.as_secs() > 0);
const _: () = assert!(RESTART_WAVE_TIMEOUT.as_secs() > 0);
const _: () = assert!(RESTART_FAILURES_MAX > 0);
const _: () = assert!(RESTART_TEXT_BYTES_MAX > ELLIPSIS.len() + 64);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RestartFailure {
    pub name: String,
    pub reason: String,
}

impl RestartFailure {
    #[must_use]
    pub fn new(name: impl Into<String>, reason: impl Into<String>) -> Self {
        Self {
            name: one_line(&name.into()),
            reason: one_line(&reason.into()),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SideOutcome {
    pub resumed: usize,
    pub failed: Vec<RestartFailure>,
}

impl SideOutcome {
    fn merge(&mut self, other: SideOutcome) {
        self.resumed = self.resumed.saturating_add(other.resumed);
        for item in other.failed {
            if self.failed.len() < RESTART_FAILURES_MAX {
                self.failed.push(item);
            }
        }
        assert!(self.failed.len() <= RESTART_FAILURES_MAX);
    }

    #[must_use]
    fn is_empty(&self) -> bool {
        self.resumed == 0 && self.failed.is_empty()
    }
}

#[derive(Debug, Default)]
enum SideState {
    #[default]
    Idle,
    Pending(Option<SideOutcome>),
    Done(SideOutcome),
}

impl SideState {
    #[must_use]
    fn is_pending(&self) -> bool {
        matches!(self, SideState::Pending(_))
    }

    fn mark_pending(&mut self) {
        let current = std::mem::take(self);
        *self = match current {
            SideState::Idle => SideState::Pending(None),
            SideState::Pending(existing) => SideState::Pending(existing),
            SideState::Done(existing) => SideState::Pending(Some(existing)),
        };
    }

    fn finish(&mut self, outcome: SideOutcome) {
        let mut combined = match std::mem::take(self) {
            SideState::Idle | SideState::Pending(None) => SideOutcome::default(),
            SideState::Pending(Some(existing)) | SideState::Done(existing) => existing,
        };
        combined.merge(outcome);
        *self = SideState::Done(combined);
    }

    #[must_use]
    fn into_outcome(self) -> SideOutcome {
        match self {
            SideState::Idle | SideState::Pending(None) => SideOutcome::default(),
            SideState::Pending(Some(existing)) | SideState::Done(existing) => existing,
        }
    }
}

#[derive(Debug)]
struct RestartWave {
    started_at: SystemTime,
    flows: SideState,
    agents: SideState,
}

impl RestartWave {
    fn new(started_at: SystemTime) -> Self {
        Self {
            started_at,
            flows: SideState::Idle,
            agents: SideState::Idle,
        }
    }

    #[must_use]
    fn is_pending(&self) -> bool {
        self.flows.is_pending() || self.agents.is_pending()
    }
}

#[derive(Debug, Default)]
pub struct RestartTracker {
    wave: Option<RestartWave>,
    numbered: u64,
    latest: Option<(SystemTime, api::RestartNotice)>,
}

impl RestartTracker {
    pub fn flows_pending(&mut self, at: SystemTime) {
        self.wave
            .get_or_insert_with(|| RestartWave::new(at))
            .flows
            .mark_pending();
        assert!(self.wave.as_ref().is_some_and(RestartWave::is_pending));
    }

    pub fn agents_pending(&mut self, at: SystemTime) {
        self.wave
            .get_or_insert_with(|| RestartWave::new(at))
            .agents
            .mark_pending();
        assert!(self.wave.as_ref().is_some_and(RestartWave::is_pending));
    }

    pub fn flows_done(
        &mut self,
        outcome: SideOutcome,
        at: SystemTime,
    ) -> Option<api::RestartNotice> {
        self.wave
            .get_or_insert_with(|| RestartWave::new(at))
            .flows
            .finish(outcome);
        self.try_finish(at)
    }

    pub fn agents_done(
        &mut self,
        outcome: SideOutcome,
        at: SystemTime,
    ) -> Option<api::RestartNotice> {
        self.wave
            .get_or_insert_with(|| RestartWave::new(at))
            .agents
            .finish(outcome);
        self.try_finish(at)
    }

    pub fn tick(&mut self, now: SystemTime) -> Option<api::RestartNotice> {
        if let Some((at, _)) = &self.latest
            && !is_fresh(*at, now)
        {
            self.latest = None;
        }
        let timed_out = self.wave.as_ref().is_some_and(|wave| {
            now.duration_since(wave.started_at)
                .is_ok_and(|age| age >= RESTART_WAVE_TIMEOUT)
        });
        if timed_out {
            let wave = self.wave.take().expect("checked wave exists");
            return self.finish_wave(wave, now);
        }
        None
    }

    #[must_use]
    pub fn fresh(&self, now: SystemTime) -> Option<api::RestartNotice> {
        self.latest
            .as_ref()
            .filter(|(at, _)| is_fresh(*at, now))
            .map(|(_, notice)| notice.clone())
    }

    #[must_use]
    pub fn is_idle(&self) -> bool {
        self.latest.is_none() && self.wave.is_none()
    }

    fn try_finish(&mut self, at: SystemTime) -> Option<api::RestartNotice> {
        if self.wave.as_ref().is_none_or(RestartWave::is_pending) {
            return None;
        }
        let wave = self.wave.take().expect("checked wave exists");
        self.finish_wave(wave, at)
    }

    fn finish_wave(&mut self, wave: RestartWave, at: SystemTime) -> Option<api::RestartNotice> {
        let flows = wave.flows.into_outcome();
        let agents = wave.agents.into_outcome();
        let (text, warn) = format_summary(&flows, &agents)?;
        self.numbered = self
            .numbered
            .checked_add(1)
            .expect("restart notice counter never overflows u64");
        let notice = api::RestartNotice {
            pid: std::process::id(),
            number: self.numbered,
            text,
            warn,
        };
        assert!(notice.pid > 0);
        assert!(notice.number > 0);
        self.latest = Some((at, notice.clone()));
        Some(notice)
    }
}

fn is_fresh(at: SystemTime, now: SystemTime) -> bool {
    now.duration_since(at)
        .is_ok_and(|age| age <= RESTART_NOTICE_STALE)
        || now < at
}

#[must_use]
pub fn format_summary(flows: &SideOutcome, agents: &SideOutcome) -> Option<(String, bool)> {
    if flows.is_empty() && agents.is_empty() {
        return None;
    }
    let warn = !flows.failed.is_empty() || !agents.failed.is_empty();
    let mut line = format!(
        "Resumed {} and {} after restart",
        count_word(flows.resumed, "flow", "flows"),
        count_word(agents.resumed, "agent", "agents"),
    );
    if warn {
        line.push_str("; not resumed: ");
        let mut first = true;
        for failure in flows
            .failed
            .iter()
            .chain(agents.failed.iter())
            .take(RESTART_FAILURES_MAX)
        {
            if !first {
                line.push_str(", ");
            }
            first = false;
            line.push_str(&one_line(&failure.name));
            line.push_str(" (");
            line.push_str(&one_line(&failure.reason));
            line.push(')');
        }
    }
    let clamped = clamp_line(&line, RESTART_TEXT_BYTES_MAX);
    assert!(!clamped.contains('\n'), "restart summary is one line");
    assert!(!clamped.contains('\r'), "restart summary is one line");
    assert!(clamped.len() <= RESTART_TEXT_BYTES_MAX);
    Some((clamped, warn))
}

fn count_word(count: usize, singular: &str, plural: &str) -> String {
    if count == 1 {
        format!("1 {singular}")
    } else {
        format!("{count} {plural}")
    }
}

pub(crate) fn one_line(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut prev_space = true;
    for ch in text.chars() {
        if ch == '\n' || ch == '\r' || ch == '\t' || ch == ' ' {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

pub(crate) fn clamp_line(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let budget = max_bytes.saturating_sub(ELLIPSIS.len());
    let mut end = 0;
    for (idx, ch) in text.char_indices() {
        let next = idx + ch.len_utf8();
        if next > budget {
            break;
        }
        end = next;
    }
    let mut out = String::with_capacity(end + ELLIPSIS.len());
    out.push_str(text[..end].trim_end());
    out.push_str(ELLIPSIS);
    assert!(out.len() <= max_bytes);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(secs)
    }

    #[test]
    fn silent_when_nothing_resumed_or_failed() {
        let mut tracker = RestartTracker::default();
        tracker.flows_pending(at(10));
        assert!(tracker.flows_done(SideOutcome::default(), at(11)).is_none());
        assert!(tracker.fresh(at(11)).is_none());
    }

    #[test]
    fn waits_for_both_sides_before_emitting_one_combined_line() {
        let mut tracker = RestartTracker::default();
        tracker.flows_pending(at(10));
        tracker.agents_pending(at(10));
        assert!(
            tracker
                .flows_done(
                    SideOutcome {
                        resumed: 3,
                        failed: vec![],
                    },
                    at(12)
                )
                .is_none()
        );
        let notice = tracker
            .agents_done(
                SideOutcome {
                    resumed: 1,
                    failed: vec![RestartFailure::new("claude in main", "user started typing")],
                },
                at(13),
            )
            .unwrap();
        assert_eq!(
            notice.text,
            "Resumed 3 flows and 1 agent after restart; not resumed: claude in main (user started typing)"
        );
        assert!(notice.warn);
        assert_eq!(notice.number, 1);
    }

    #[test]
    fn expires_stale_notice_and_times_out_stuck_side() {
        let mut tracker = RestartTracker::default();
        tracker.flows_pending(at(10));
        tracker.agents_pending(at(10));
        assert!(
            tracker
                .flows_done(
                    SideOutcome {
                        resumed: 2,
                        failed: vec![],
                    },
                    at(12)
                )
                .is_none()
        );
        let notice = tracker
            .tick(at(10 + RESTART_WAVE_TIMEOUT.as_secs()))
            .unwrap();
        assert_eq!(notice.text, "Resumed 2 flows and 0 agents after restart");
        assert!(!notice.warn);
        assert!(
            tracker
                .fresh(at(10 + RESTART_WAVE_TIMEOUT.as_secs()))
                .is_some()
        );
        let expired_at =
            at(10 + RESTART_WAVE_TIMEOUT.as_secs() + RESTART_NOTICE_STALE.as_secs() + 1);
        assert!(tracker.fresh(expired_at).is_none());
        assert!(tracker.tick(expired_at).is_none());
        assert!(tracker.is_idle());
    }

    #[test]
    fn timeout_clears_stuck_wave_even_when_neither_side_reported() {
        let mut tracker = RestartTracker::default();
        tracker.flows_pending(at(10));
        assert!(!tracker.is_idle());
        assert!(
            tracker
                .tick(at(10 + RESTART_WAVE_TIMEOUT.as_secs()))
                .is_none()
        );
        assert!(tracker.is_idle());

        tracker.agents_pending(at(200));
        let notice = tracker
            .agents_done(
                SideOutcome {
                    resumed: 1,
                    failed: vec![],
                },
                at(202),
            )
            .unwrap();
        assert_eq!(notice.text, "Resumed 0 flows and 1 agent after restart");
        assert!(!notice.warn);
        assert_eq!(notice.number, 1);
    }
}

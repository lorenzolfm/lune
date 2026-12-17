use std::time::{Duration, SystemTime};

use lune_protocol::talk::BriefError;
use serde::{Deserialize, Serialize};

use super::config::BriefAt;
use super::tz::{self, LocalDate, LocalDateTime};

pub const AWAY: Duration = Duration::from_hours(4);

pub const SCHEDULE_GRACE: Duration = Duration::from_mins(15);

pub const RETRY_BACKOFF: Duration = Duration::from_mins(5);

pub const SCHEDULED_RETRIES_MAX: u8 = 3;

pub const SCHEDULED_DEFERS_MAX: u8 = 12;

const _: () = assert!(AWAY.as_secs() > 0);
const _: () = assert!(SCHEDULE_GRACE.as_secs() > 0);
const _: () = assert!(RETRY_BACKOFF.as_secs() > 0);
const _: () = assert!(SCHEDULED_RETRIES_MAX > 0);
const _: () = assert!(SCHEDULED_DEFERS_MAX > 0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Now {
    pub utc: SystemTime,
    pub local: LocalDateTime,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BriefTrigger {
    Scheduled { day: LocalDate },
    PhoneOpened,
    PhoneRetry,
    LuneReturned,
}

impl BriefTrigger {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            BriefTrigger::Scheduled { .. } => "scheduled",
            BriefTrigger::PhoneOpened => "phone opened",
            BriefTrigger::PhoneRetry => "phone retry",
            BriefTrigger::LuneReturned => "return after idle",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BriefFinish {
    Completed,
    Deferred,
    Failed(BriefError),
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchedulerState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_scheduled_day: Option<LocalDate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_input_at: Option<SystemTime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_briefed_at: Option<SystemTime>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Idle,
    Preparing { trigger: BriefTrigger },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SlotAttempts {
    day: LocalDate,
    failures: u8,
    defers: u8,
}

#[derive(Clone, Debug)]
pub struct Scheduler {
    state: SchedulerState,
    phase: Phase,
    last_failure: Option<(SystemTime, BriefError)>,
    last_seen_local: Option<LocalDateTime>,
    retry_after: Option<SystemTime>,
    slot_attempts: Option<SlotAttempts>,
}

impl Scheduler {
    #[must_use]
    pub fn new(mut state: SchedulerState, started_at: SystemTime) -> Scheduler {
        if state.last_input_at.is_none() {
            state.last_input_at = Some(started_at);
        }
        Scheduler {
            state,
            phase: Phase::Idle,
            last_failure: None,
            last_seen_local: None,
            retry_after: None,
            slot_attempts: None,
        }
    }

    #[must_use]
    pub fn state(&self) -> &SchedulerState {
        &self.state
    }

    #[must_use]
    pub const fn is_preparing(&self) -> bool {
        matches!(self.phase, Phase::Preparing { .. })
    }

    pub(super) fn brief_error(&self) -> Option<&BriefError> {
        if self.is_preparing() {
            return None;
        }
        self.last_failure.as_ref().map(|(_, error)| error)
    }

    pub(super) fn retry_failed(&mut self) -> Option<BriefTrigger> {
        self.brief_error()?;
        let trigger = BriefTrigger::PhoneRetry;
        self.begin(trigger);
        Some(trigger)
    }

    pub fn sync_last_brief(&mut self, external: Option<SystemTime>) {
        let Some(external) = external else {
            return;
        };
        if let Some((failed_at, _)) = &self.last_failure
            && external > *failed_at
        {
            self.last_failure = None;
        }
        let newer = self
            .state
            .last_briefed_at
            .is_none_or(|kept| external > kept);
        if newer {
            self.state.last_briefed_at = Some(external);
        }
    }

    #[must_use]
    pub fn brief_stale(&self, now: SystemTime) -> bool {
        self.state
            .last_briefed_at
            .is_none_or(|at| now.duration_since(at).is_ok_and(|age| age >= AWAY))
    }

    pub fn tick(&mut self, now: Now, brief_at: Option<BriefAt>) -> Option<BriefTrigger> {
        let prev_local = self.last_seen_local;
        self.last_seen_local = Some(now.local);

        let brief_at = brief_at?;
        if self.is_preparing() || self.in_backoff(now.utc) {
            return None;
        }

        let today = now.local.date;
        if self.state.last_scheduled_day == Some(today) {
            return None;
        }
        let today_attempts = self.slot_attempts.filter(|slot| slot.day == today);
        if let Some(attempts) = today_attempts
            && (attempts.failures >= SCHEDULED_RETRIES_MAX
                || attempts.defers >= SCHEDULED_DEFERS_MAX)
        {
            return None;
        }

        let delta_secs =
            now.local.seconds_since_midnight() - brief_at.time().seconds_since_midnight();
        if delta_secs < 0 {
            return None;
        }

        let delta = Duration::from_secs(delta_secs.cast_unsigned());
        let slot_secs = tz::system_time_to_unix_secs(now.utc).saturating_sub(delta_secs);
        let slot_utc = tz::unix_secs_to_system_time(slot_secs);
        if self.state.last_briefed_at.is_some_and(|at| at >= slot_utc) {
            self.state.last_scheduled_day = Some(today);
            self.slot_attempts = None;
            return None;
        }

        let crossed = prev_local.is_some_and(|prev| {
            prev.date < today || (prev.date == today && prev.time < brief_at.time())
        });
        let within_grace = delta <= SCHEDULE_GRACE;
        let retrying_today = today_attempts.is_some();
        if !crossed && !within_grace && !retrying_today {
            return None;
        }

        let trigger = BriefTrigger::Scheduled { day: today };
        self.begin(trigger);
        Some(trigger)
    }

    pub fn on_phone_opened(&mut self, now: Now) -> Option<BriefTrigger> {
        if self.is_preparing() || self.in_backoff(now.utc) {
            return None;
        }
        if !self.brief_stale(now.utc) {
            return None;
        }
        let trigger = BriefTrigger::PhoneOpened;
        self.begin(trigger);
        Some(trigger)
    }

    pub fn on_user_input(&mut self, now: Now) -> Option<BriefTrigger> {
        let idle_gap = self
            .state
            .last_input_at
            .and_then(|prev| now.utc.duration_since(prev).ok());
        if self.state.last_input_at.is_none_or(|prev| now.utc > prev) {
            self.state.last_input_at = Some(now.utc);
        }

        if self.is_preparing() || self.in_backoff(now.utc) {
            return None;
        }
        let returned_after_idle = idle_gap.is_some_and(|gap| gap >= AWAY);
        if !returned_after_idle || !self.brief_stale(now.utc) {
            return None;
        }
        let trigger = BriefTrigger::LuneReturned;
        self.begin(trigger);
        Some(trigger)
    }

    pub fn on_brief_finished(
        &mut self,
        trigger: BriefTrigger,
        at: SystemTime,
        finish: BriefFinish,
    ) {
        let Phase::Preparing { trigger: active } = self.phase else {
            return;
        };
        if active != trigger {
            return;
        }
        self.phase = Phase::Idle;
        match finish {
            BriefFinish::Completed => {
                self.last_failure = None;
                self.retry_after = None;
                self.slot_attempts = None;
                if self.state.last_briefed_at.is_none_or(|prev| at > prev) {
                    self.state.last_briefed_at = Some(at);
                }
                if let BriefTrigger::Scheduled { day } = trigger {
                    self.state.last_scheduled_day = Some(day);
                }
            }
            BriefFinish::Deferred => {
                self.retry_after = at.checked_add(RETRY_BACKOFF);
                if let BriefTrigger::Scheduled { day } = trigger {
                    let next = match self.slot_attempts {
                        Some(prev) if prev.day == day => SlotAttempts {
                            day,
                            failures: prev.failures,
                            defers: prev.defers.saturating_add(1),
                        },
                        _ => SlotAttempts {
                            day,
                            failures: 0,
                            defers: 1,
                        },
                    };
                    self.slot_attempts = Some(next);
                }
            }
            BriefFinish::Failed(error) => {
                self.last_failure = Some((at, error));
                self.retry_after = at.checked_add(RETRY_BACKOFF);
                if let BriefTrigger::Scheduled { day } = trigger {
                    let next = match self.slot_attempts {
                        Some(prev) if prev.day == day => SlotAttempts {
                            day,
                            failures: prev.failures.saturating_add(1),
                            defers: prev.defers,
                        },
                        _ => SlotAttempts {
                            day,
                            failures: 1,
                            defers: 0,
                        },
                    };
                    self.slot_attempts = Some(next);
                }
            }
        }
    }

    fn begin(&mut self, trigger: BriefTrigger) {
        assert!(!self.is_preparing());
        self.phase = Phase::Preparing { trigger };
    }

    fn in_backoff(&self, now: SystemTime) -> bool {
        self.retry_after.is_some_and(|until| now < until)
    }
}

#[cfg(test)]
mod tests {
    use super::super::tz::{LocalDate, LocalDateTime, unix_secs_to_system_time};
    use super::*;

    fn day(year: i32, month: u8, day: u8) -> LocalDate {
        LocalDate::new(year, month, day).unwrap()
    }

    struct FakeClock {
        offset_secs: i64,
        unix_secs: i64,
    }

    impl FakeClock {
        fn at_local(
            year: i32,
            month: u8,
            day_of_month: u8,
            hour: u8,
            minute: u8,
            second: u8,
            offset_secs: i64,
        ) -> FakeClock {
            let days = day(year, month, day_of_month).days_since_epoch();
            let local_secs =
                days * 86_400 + i64::from(hour) * 3600 + i64::from(minute) * 60 + i64::from(second);
            FakeClock {
                offset_secs,
                unix_secs: local_secs - offset_secs,
            }
        }

        fn now(&self) -> Now {
            Now {
                utc: unix_secs_to_system_time(self.unix_secs),
                local: LocalDateTime::from_unix_with_offset(self.unix_secs, self.offset_secs),
            }
        }

        fn advance(&mut self, delta: Duration) {
            self.unix_secs += i64::try_from(delta.as_secs()).unwrap();
        }
    }

    #[test]
    fn prepares_brief_at_configured_time_once_per_day_and_again_next_morning() {
        let mut clock = FakeClock::at_local(2026, 12, 15, 6, 0, 0, -3 * 3600);
        let brief_at = Some(BriefAt::parse("07:30").unwrap());
        let mut sched = Scheduler::new(SchedulerState::default(), clock.now().utc);

        assert_eq!(sched.tick(clock.now(), brief_at), None);

        clock.advance(Duration::from_secs(89 * 60 + 59));
        assert_eq!(sched.tick(clock.now(), brief_at), None);

        clock.advance(Duration::from_secs(1));
        let trigger = sched.tick(clock.now(), brief_at);
        let today = day(2026, 12, 15);
        assert_eq!(trigger, Some(BriefTrigger::Scheduled { day: today }));
        assert!(sched.is_preparing());

        clock.advance(Duration::from_secs(10));
        assert_eq!(sched.tick(clock.now(), brief_at), None);
        assert_eq!(sched.on_phone_opened(clock.now()), None);

        clock.advance(Duration::from_secs(20));
        sched.on_brief_finished(trigger.unwrap(), clock.now().utc, BriefFinish::Completed);
        assert!(!sched.is_preparing());

        clock.advance(Duration::from_hours(1));
        assert_eq!(sched.tick(clock.now(), brief_at), None);
        assert_eq!(sched.on_phone_opened(clock.now()), None);
        assert_eq!(sched.on_user_input(clock.now()), None);

        clock = FakeClock::at_local(2026, 12, 16, 7, 29, 59, -3 * 3600);
        assert_eq!(sched.tick(clock.now(), brief_at), None);

        clock.advance(Duration::from_secs(1));
        let tomorrow = day(2026, 12, 16);
        assert_eq!(
            sched.tick(clock.now(), brief_at),
            Some(BriefTrigger::Scheduled { day: tomorrow })
        );
    }

    #[test]
    fn prepares_brief_when_clock_jumps_past_brief_at_such_as_after_sleep() {
        let mut clock = FakeClock::at_local(2026, 12, 15, 2, 0, 0, 0);
        let brief_at = Some(BriefAt::parse("07:30").unwrap());
        let mut sched = Scheduler::new(SchedulerState::default(), clock.now().utc);

        assert_eq!(sched.tick(clock.now(), brief_at), None);

        clock.advance(Duration::from_mins(7 * 60 + 15));
        let trigger = sched.tick(clock.now(), brief_at);
        assert_eq!(
            trigger,
            Some(BriefTrigger::Scheduled {
                day: day(2026, 12, 15)
            })
        );
    }

    #[test]
    fn user_input_before_tick_after_sleep_does_not_clobber_scheduled_brief() {
        let mut clock = FakeClock::at_local(2026, 12, 15, 6, 0, 0, 0);
        let brief_at = Some(BriefAt::parse("07:30").unwrap());
        let mut sched = Scheduler::new(SchedulerState::default(), clock.now().utc);
        sched.sync_last_brief(Some(clock.now().utc));
        assert_eq!(sched.tick(clock.now(), brief_at), None);

        clock.advance(Duration::from_mins(3 * 60 + 15));
        assert_eq!(sched.on_user_input(clock.now()), None);
        assert_eq!(sched.on_phone_opened(clock.now()), None);

        assert_eq!(
            sched.tick(clock.now(), brief_at),
            Some(BriefTrigger::Scheduled {
                day: day(2026, 12, 15)
            })
        );
    }

    #[test]
    fn failed_scheduled_brief_after_sleep_still_retries_outside_grace_window() {
        let mut clock = FakeClock::at_local(2026, 12, 15, 2, 0, 0, 0);
        let brief_at = Some(BriefAt::parse("07:30").unwrap());
        let mut sched = Scheduler::new(SchedulerState::default(), clock.now().utc);
        assert_eq!(sched.tick(clock.now(), brief_at), None);

        clock.advance(Duration::from_mins(7 * 60 + 15));
        let first = sched.tick(clock.now(), brief_at).unwrap();
        sched.on_brief_finished(
            first,
            clock.now().utc,
            BriefFinish::Failed(BriefError::for_failure("failed")),
        );

        clock.advance(RETRY_BACKOFF);
        let retry = sched.tick(clock.now(), brief_at);
        assert_eq!(
            retry,
            Some(BriefTrigger::Scheduled {
                day: day(2026, 12, 15)
            })
        );
    }

    #[test]
    fn only_an_accepted_failure_can_be_retried_and_a_later_brief_clears_it() {
        let mut clock = FakeClock::at_local(2026, 12, 15, 7, 30, 0, 0);
        let mut sched = Scheduler::new(SchedulerState::default(), clock.now().utc);
        let error = BriefError::for_failure("failed");
        let failure = BriefFinish::Failed(error.clone());
        assert_eq!(sched.retry_failed(), None);
        let opened = sched.on_phone_opened(clock.now()).unwrap();
        sched.on_brief_finished(BriefTrigger::LuneReturned, clock.now().utc, failure.clone());
        assert!(sched.is_preparing());
        sched.on_brief_finished(opened, clock.now().utc, failure.clone());
        assert_eq!(sched.brief_error(), Some(&error));
        assert_eq!(sched.on_phone_opened(clock.now()), None);
        assert_eq!(sched.retry_failed(), Some(BriefTrigger::PhoneRetry));
        assert_eq!(sched.brief_error(), None);
        assert_eq!(sched.retry_failed(), None);
        sched.on_brief_finished(
            BriefTrigger::PhoneRetry,
            clock.now().utc,
            BriefFinish::Deferred,
        );
        assert_eq!(sched.brief_error(), Some(&error));
        assert_eq!(sched.retry_failed(), Some(BriefTrigger::PhoneRetry));
        sched.on_brief_finished(
            BriefTrigger::PhoneRetry,
            clock.now().utc,
            BriefFinish::Completed,
        );
        sched.on_brief_finished(opened, clock.now().utc, failure.clone());
        assert_eq!(sched.brief_error(), None);
        assert_eq!(sched.retry_failed(), None);

        clock.advance(AWAY);
        assert_eq!(sched.on_phone_opened(clock.now()), Some(opened));
        sched.on_brief_finished(opened, clock.now().utc, failure);
        sched.sync_last_brief(Some(clock.now().utc - AWAY));
        assert_eq!(sched.brief_error(), Some(&error));
        clock.advance(Duration::from_secs(1));
        sched.sync_last_brief(Some(clock.now().utc));
        assert_eq!(sched.brief_error(), None);
        assert_eq!(sched.retry_failed(), None);
    }

    #[test]
    fn phone_retry_in_the_first_second_satisfies_the_scheduled_brief() {
        let mut now = FakeClock::at_local(2026, 12, 15, 7, 30, 0, -3 * 3600).now();
        let brief_at = Some(BriefAt::parse("07:30").unwrap());
        let mut sched = Scheduler::new(SchedulerState::default(), now.utc);
        let scheduled = sched.tick(now, brief_at).unwrap();
        sched.on_brief_finished(
            scheduled,
            now.utc,
            BriefFinish::Failed(BriefError::for_failure("failed")),
        );

        let retry = sched.retry_failed().unwrap();
        now.utc += Duration::from_millis(100);
        sched.on_brief_finished(retry, now.utc, BriefFinish::Completed);
        now.utc += Duration::from_millis(1);
        assert_eq!(sched.tick(now, brief_at), None);
        assert_eq!(sched.state().last_scheduled_day, Some(now.local.date));
    }

    #[test]
    fn deferred_brief_does_not_mark_briefed_and_retries_after_backoff() {
        let mut clock = FakeClock::at_local(2026, 12, 15, 7, 30, 0, 0);
        let brief_at = Some(BriefAt::parse("07:30").unwrap());
        let mut sched = Scheduler::new(SchedulerState::default(), clock.now().utc);

        let first = sched.tick(clock.now(), brief_at).unwrap();
        sched.on_brief_finished(first, clock.now().utc, BriefFinish::Deferred);
        assert_eq!(sched.state().last_briefed_at, None);
        assert_eq!(sched.state().last_scheduled_day, None);

        clock.advance(RETRY_BACKOFF.saturating_sub(Duration::from_secs(1)));
        assert_eq!(sched.tick(clock.now(), brief_at), None);

        clock.advance(Duration::from_secs(1) + SCHEDULE_GRACE);
        assert_eq!(
            sched.tick(clock.now(), brief_at),
            Some(BriefTrigger::Scheduled {
                day: day(2026, 12, 15)
            })
        );
    }

    #[test]
    fn daemon_started_late_in_day_does_not_fire_missed_morning_brief_outside_grace() {
        let clock = FakeClock::at_local(2026, 12, 15, 15, 0, 0, 0);
        let brief_at = Some(BriefAt::parse("07:30").unwrap());
        let mut sched = Scheduler::new(SchedulerState::default(), clock.now().utc);
        assert_eq!(sched.tick(clock.now(), brief_at), None);

        let near = FakeClock::at_local(2026, 12, 15, 7, 35, 0, 0);
        let mut sched_near = Scheduler::new(SchedulerState::default(), near.now().utc);
        assert!(sched_near.tick(near.now(), brief_at).is_some());
    }

    #[test]
    fn prepares_brief_when_phone_opens_if_brief_is_stale() {
        let mut clock = FakeClock::at_local(2026, 12, 15, 10, 0, 0, 0);
        let mut sched = Scheduler::new(SchedulerState::default(), clock.now().utc);

        let trigger = sched.on_phone_opened(clock.now());
        assert_eq!(trigger, Some(BriefTrigger::PhoneOpened));
        clock.advance(Duration::from_secs(15));
        sched.on_brief_finished(trigger.unwrap(), clock.now().utc, BriefFinish::Completed);

        clock.advance(AWAY.saturating_sub(Duration::from_secs(1)));
        assert_eq!(sched.on_phone_opened(clock.now()), None);

        clock.advance(Duration::from_secs(1));
        assert_eq!(
            sched.on_phone_opened(clock.now()),
            Some(BriefTrigger::PhoneOpened)
        );
    }

    #[test]
    fn prepares_brief_when_lune_gets_input_after_four_hours_idle() {
        let mut clock = FakeClock::at_local(2026, 12, 15, 9, 0, 0, 0);
        let mut sched = Scheduler::new(SchedulerState::default(), clock.now().utc);

        clock.advance(Duration::from_secs(5));
        assert_eq!(sched.on_user_input(clock.now()), None);

        sched.sync_last_brief(Some(clock.now().utc));

        for _ in 0..3 {
            clock.advance(Duration::from_hours(2));
            assert_eq!(sched.on_user_input(clock.now()), None);
        }

        clock.advance(AWAY.saturating_sub(Duration::from_secs(1)));
        assert_eq!(sched.on_user_input(clock.now()), None);

        clock.advance(AWAY);
        let trigger = sched.on_user_input(clock.now());
        assert_eq!(trigger, Some(BriefTrigger::LuneReturned));
        clock.advance(Duration::from_secs(10));
        sched.on_brief_finished(trigger.unwrap(), clock.now().utc, BriefFinish::Completed);

        clock.advance(Duration::from_secs(5));
        assert_eq!(sched.on_user_input(clock.now()), None);
    }

    #[test]
    fn failed_scheduled_brief_backs_off_and_stops_after_retry_limit() {
        let mut clock = FakeClock::at_local(2026, 12, 15, 7, 30, 0, 0);
        let brief_at = Some(BriefAt::parse("07:30").unwrap());
        let mut sched = Scheduler::new(SchedulerState::default(), clock.now().utc);

        for attempt in 0..SCHEDULED_RETRIES_MAX {
            let trigger = sched.tick(clock.now(), brief_at);
            assert!(trigger.is_some(), "attempt {attempt}");
            sched.on_brief_finished(
                trigger.unwrap(),
                clock.now().utc,
                BriefFinish::Failed(BriefError::for_failure("failed")),
            );
            clock.advance(RETRY_BACKOFF.saturating_sub(Duration::from_secs(1)));
            assert_eq!(sched.tick(clock.now(), brief_at), None);
            clock.advance(Duration::from_secs(1));
        }

        assert_eq!(sched.tick(clock.now(), brief_at), None);

        let next_day = FakeClock::at_local(2026, 12, 16, 7, 30, 0, 0);
        assert!(sched.tick(next_day.now(), brief_at).is_some());
    }

    #[test]
    fn external_last_talk_after_brief_at_suppresses_duplicate_scheduled_brief() {
        let clock = FakeClock::at_local(2026, 12, 15, 7, 35, 0, 0);
        let brief_at = Some(BriefAt::parse("07:30").unwrap());
        let mut sched = Scheduler::new(SchedulerState::default(), clock.now().utc);
        let briefed_at = FakeClock::at_local(2026, 12, 15, 7, 32, 0, 0).now().utc;
        sched.sync_last_brief(Some(briefed_at));
        assert_eq!(sched.tick(clock.now(), brief_at), None);
        assert_eq!(sched.state().last_scheduled_day, Some(day(2026, 12, 15)));
    }

    #[test]
    fn persisted_state_survives_restart_without_repeating_todays_brief() {
        let clock = FakeClock::at_local(2026, 12, 15, 7, 30, 0, 0);
        let brief_at = Some(BriefAt::parse("07:30").unwrap());
        let mut first = Scheduler::new(SchedulerState::default(), clock.now().utc);
        let trigger = first.tick(clock.now(), brief_at).unwrap();
        first.on_brief_finished(trigger, clock.now().utc, BriefFinish::Completed);

        let mut restarted = Scheduler::new(first.state().clone(), clock.now().utc);
        assert_eq!(restarted.tick(clock.now(), brief_at), None);
        assert_eq!(restarted.on_phone_opened(clock.now()), None);
    }
}

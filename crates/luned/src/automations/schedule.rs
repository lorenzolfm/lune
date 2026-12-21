use std::fmt;
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::api;
use crate::tz::{self, LocalDate, LocalDateTime, TimeOfDay};

pub const DEFAULT_MISSED_RUN_GRACE_MINUTES: u32 = 15;
pub const MISSED_RUN_GRACE_MINUTES_MAX: u32 = 24 * 60;
pub const CRON_EXPR_BYTES_MAX: usize = 256;
const CRON_FIELD_PARTS_MAX: usize = 64;
const SEARCH_DAYS_MAX: usize = 366 * 4;
const SECONDS_PER_MINUTE: i64 = 60;

const _: () = assert!(DEFAULT_MISSED_RUN_GRACE_MINUTES <= MISSED_RUN_GRACE_MINUTES_MAX);
const _: () = assert!(CRON_EXPR_BYTES_MAX > 0);
const _: () = assert!(CRON_FIELD_PARTS_MAX > 0);
const _: () = assert!(SEARCH_DAYS_MAX > 366);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PositiveUnixSecs(i64);

impl PositiveUnixSecs {
    pub fn new(secs: i64) -> Result<PositiveUnixSecs, String> {
        if secs <= 0 {
            return Err("one-shot timestamp must be after 1970-01-01T00:00:00Z".to_owned());
        }
        Ok(PositiveUnixSecs(secs))
    }

    #[must_use]
    pub const fn get(self) -> i64 {
        self.0
    }
}

impl Serialize for PositiveUnixSecs {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        assert!(self.0 > 0);
        serializer.serialize_i64(self.0)
    }
}

impl<'de> Deserialize<'de> for PositiveUnixSecs {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = i64::deserialize(deserializer)?;
        PositiveUnixSecs::new(raw).map_err(serde::de::Error::custom)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Preset {
    Hourly,
    Daily,
    Weekdays,
    Weekly,
}

impl Preset {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Preset::Hourly => "hourly",
            Preset::Daily => "daily",
            Preset::Weekdays => "weekdays",
            Preset::Weekly => "weekly",
        }
    }

    pub fn of_api(raw: i32) -> Result<Preset, String> {
        match api::AutomationPreset::try_from(raw) {
            Ok(api::AutomationPreset::Hourly) => Ok(Preset::Hourly),
            Ok(api::AutomationPreset::Daily) => Ok(Preset::Daily),
            Ok(api::AutomationPreset::Weekdays) => Ok(Preset::Weekdays),
            Ok(api::AutomationPreset::Weekly) => Ok(Preset::Weekly),
            Ok(api::AutomationPreset::Unspecified) | Err(_) => {
                Err("schedule preset must be hourly, daily, weekdays, or weekly".to_owned())
            }
        }
    }

    #[must_use]
    pub const fn to_api(self) -> api::AutomationPreset {
        match self {
            Preset::Hourly => api::AutomationPreset::Hourly,
            Preset::Daily => api::AutomationPreset::Daily,
            Preset::Weekdays => api::AutomationPreset::Weekdays,
            Preset::Weekly => api::AutomationPreset::Weekly,
        }
    }

    #[must_use]
    pub fn to_cron(self, at: Option<TimeOfDay>) -> CronExpr {
        let time = at.unwrap_or_else(|| TimeOfDay::new(9, 0).expect("09:00 is valid"));
        let expr = match self {
            Preset::Hourly => format!("{} * * * *", at.map_or(0, TimeOfDay::minute)),
            Preset::Daily => format!("{} {} * * *", time.minute(), time.hour()),
            Preset::Weekdays => format!("{} {} * * 1-5", time.minute(), time.hour()),
            Preset::Weekly => format!("{} {} * * 1", time.minute(), time.hour()),
        };
        CronExpr::parse(&expr).expect("preset cron expression is always valid")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CronField {
    mask: u64,
    wildcard: bool,
}

impl CronField {
    fn parse(raw: &str, min: u8, max: u8, allow_seven_as_zero: bool) -> Result<CronField, String> {
        assert!(min <= max);
        assert!(max < 64);
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("cron field is empty".to_owned());
        }
        let wildcard = trimmed == "*";
        let mut mask = 0u64;
        let mut parts_count = 0usize;
        for part in trimmed.split(',') {
            parts_count += 1;
            if parts_count > CRON_FIELD_PARTS_MAX {
                return Err(format!(
                    "cron field `{trimmed}` exceeds {CRON_FIELD_PARTS_MAX} elements"
                ));
            }
            let part = part.trim();
            if part.is_empty() {
                return Err(format!("empty list element in cron field `{trimmed}`"));
            }
            let (base, step, has_step) = match part.split_once('/') {
                Some((left, right)) => {
                    let step = parse_ascii_u8(right)
                        .map_err(|()| format!("invalid cron step `{right}`"))?;
                    if step == 0 {
                        return Err("cron step must be at least 1".to_owned());
                    }
                    (left, step, true)
                }
                None => (part, 1u8, false),
            };
            let (start, end) = if base == "*" {
                (min, max)
            } else if let Some((lo_raw, hi_raw)) = base.split_once('-') {
                let lo = parse_cron_value(lo_raw, min, max, allow_seven_as_zero)?;
                let hi = parse_cron_value(hi_raw, min, max, allow_seven_as_zero)?;
                if lo > hi {
                    return Err(format!("cron range `{base}` has start greater than end"));
                }
                (lo, hi)
            } else {
                let single = parse_cron_value(base, min, max, allow_seven_as_zero)?;
                if has_step {
                    (single, max)
                } else {
                    (single, single)
                }
            };
            let mut value = start;
            let mut steps_taken = 0u8;
            while value <= end {
                steps_taken = steps_taken.saturating_add(1);
                assert!(steps_taken <= 64);
                let normalized = if allow_seven_as_zero && value == 7 {
                    0
                } else {
                    value
                };
                assert!(normalized < 64);
                mask |= 1u64 << normalized;
                match value.checked_add(step) {
                    Some(next) => value = next,
                    None => break,
                }
            }
        }
        if mask == 0 {
            return Err(format!("cron field `{trimmed}` matches no values"));
        }
        assert_ne!(mask, 0);
        Ok(CronField { mask, wildcard })
    }

    #[must_use]
    pub const fn matches(&self, value: u8) -> bool {
        if value >= 64 {
            return false;
        }
        (self.mask & (1u64 << value)) != 0
    }

    #[must_use]
    pub const fn is_wildcard(&self) -> bool {
        self.wildcard
    }
}

fn parse_ascii_u8(raw: &str) -> Result<u8, ()> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(());
    }
    raw.parse::<u8>().map_err(|_| ())
}

fn parse_ascii_u16(raw: &str) -> Result<u16, ()> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(());
    }
    raw.parse::<u16>().map_err(|_| ())
}

fn parse_cron_value(raw: &str, min: u8, max: u8, allow_seven_as_zero: bool) -> Result<u8, String> {
    assert!(min <= max);
    assert!(max < 64);
    let parsed = parse_ascii_u8(raw).map_err(|()| format!("invalid cron number `{raw}`"))?;
    let effective_max = if allow_seven_as_zero { 7 } else { max };
    if parsed < min || parsed > effective_max {
        return Err(format!(
            "cron value `{parsed}` out of range {min}..={effective_max}"
        ));
    }
    Ok(parsed)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CronExpr {
    raw: String,
    minute: CronField,
    hour: CronField,
    dom: CronField,
    month: CronField,
    dow: CronField,
}

impl CronExpr {
    pub fn parse(raw: &str) -> Result<CronExpr, String> {
        let trimmed = raw.trim();
        if trimmed.len() > CRON_EXPR_BYTES_MAX {
            return Err(format!(
                "cron expression exceeds {CRON_EXPR_BYTES_MAX} bytes"
            ));
        }
        let fields: Vec<&str> = trimmed.split_whitespace().collect();
        if fields.len() != 5 {
            return Err(format!(
                "cron expression must have 5 fields (minute hour dom month dow), got {}",
                fields.len()
            ));
        }
        let minute = CronField::parse(fields[0], 0, 59, false)?;
        let hour = CronField::parse(fields[1], 0, 23, false)?;
        let dom = CronField::parse(fields[2], 1, 31, false)?;
        let month = CronField::parse(fields[3], 1, 12, false)?;
        let dow = CronField::parse(fields[4], 0, 6, true)?;
        let canonical = fields.join(" ");
        assert!(canonical.len() <= CRON_EXPR_BYTES_MAX);
        Ok(CronExpr {
            raw: canonical,
            minute,
            hour,
            dom,
            month,
            dow,
        })
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.raw
    }

    #[must_use]
    pub fn matches_date(&self, date: LocalDate) -> bool {
        if !self.month.matches(date.month()) {
            return false;
        }
        let day_of_month_match = self.dom.matches(date.day());
        let weekday_match = self.dow.matches(date.weekday());
        if !self.dom.is_wildcard() && !self.dow.is_wildcard() {
            day_of_month_match || weekday_match
        } else {
            day_of_month_match && weekday_match
        }
    }

    #[must_use]
    pub fn next_after(&self, zone: &str, after_unix_secs: i64) -> Option<i64> {
        let start_unix = after_unix_secs
            .div_euclid(SECONDS_PER_MINUTE)
            .checked_add(1)?
            .checked_mul(SECONDS_PER_MINUTE)?;
        assert!(start_unix > after_unix_secs);
        let start_local = tz::local_at_in_zone(zone, start_unix)?;
        let mut date = start_local.date;

        for day_offset in 0..SEARCH_DAYS_MAX {
            if self.matches_date(date) {
                let first_hour = if day_offset == 0 {
                    start_local.time.hour()
                } else {
                    0
                };
                for hour in first_hour..24 {
                    if !self.hour.matches(hour) {
                        continue;
                    }
                    let first_minute = if day_offset == 0 && hour == start_local.time.hour() {
                        start_local.time.minute()
                    } else {
                        0
                    };
                    for minute in first_minute..60 {
                        if !self.minute.matches(minute) {
                            continue;
                        }
                        let Some(time) = TimeOfDay::new(hour, minute) else {
                            continue;
                        };
                        if let Some(candidate) = tz::local_to_unix_secs_in_zone(zone, date, time)
                            && candidate > after_unix_secs
                        {
                            assert!(candidate > after_unix_secs);
                            return Some(candidate);
                        }
                    }
                }
            }
            date = date.next_day();
        }
        None
    }
}

impl Serialize for CronExpr {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.raw)
    }
}

impl<'de> Deserialize<'de> for CronExpr {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        CronExpr::parse(&raw).map_err(serde::de::Error::custom)
    }
}

mod option_time_of_day {
    use super::{Schedule, format_time_of_day};
    use crate::tz::TimeOfDay;
    use serde::{Deserialize, Deserializer, Serializer};

    #[expect(
        clippy::ref_option,
        clippy::trivially_copy_pass_by_ref,
        reason = "serde with attribute passes field by reference"
    )]
    pub fn serialize<S: Serializer>(
        value: &Option<TimeOfDay>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match value {
            Some(time) => serializer.serialize_some(&format_time_of_day(*time)),
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<TimeOfDay>, D::Error> {
        let raw = Option::<String>::deserialize(deserializer)?;
        match raw {
            Some(text) => Schedule::parse_at_time(&text)
                .map(Some)
                .map_err(serde::de::Error::custom),
            None => Ok(None),
        }
    }
}

#[must_use]
pub fn format_time_of_day(time: TimeOfDay) -> String {
    format!("{:02}:{:02}", time.hour(), time.minute())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Schedule {
    Preset {
        preset: Preset,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            with = "option_time_of_day"
        )]
        at_time: Option<TimeOfDay>,
    },
    Cron {
        expression: CronExpr,
    },
    Once {
        at_unix_secs: PositiveUnixSecs,
    },
}

impl Schedule {
    pub fn parse_at_time(raw: &str) -> Result<TimeOfDay, String> {
        let trimmed = raw.trim();
        let (hour_raw, minute_raw) = trimmed
            .split_once(':')
            .ok_or_else(|| format!("time `{trimmed}` must be HH:MM"))?;
        if hour_raw.len() != 2 || minute_raw.len() != 2 {
            return Err(format!("time `{trimmed}` must be HH:MM"));
        }
        let hour = parse_ascii_u8(hour_raw).map_err(|()| format!("invalid hour in `{trimmed}`"))?;
        let minute =
            parse_ascii_u8(minute_raw).map_err(|()| format!("invalid minute in `{trimmed}`"))?;
        TimeOfDay::new(hour, minute).ok_or_else(|| format!("time `{trimmed}` is out of range"))
    }

    pub fn of_api(schedule: Option<api::AutomationSchedule>) -> Result<Schedule, String> {
        let Some(schedule) = schedule else {
            return Err("schedule is required".to_owned());
        };
        let at_time_raw = schedule
            .at_time
            .map(|raw| raw.trim().to_owned())
            .filter(|raw| !raw.is_empty());
        match schedule.kind {
            Some(api::automation_schedule::Kind::Preset(raw)) => {
                let preset = Preset::of_api(raw)?;
                let at_time = at_time_raw
                    .as_deref()
                    .map(Self::parse_at_time)
                    .transpose()?;
                Ok(Schedule::Preset { preset, at_time })
            }
            Some(api::automation_schedule::Kind::Cron(raw)) => {
                if at_time_raw.is_some() {
                    return Err("at_time is only valid for preset schedules".to_owned());
                }
                let expression = CronExpr::parse(&raw)?;
                Ok(Schedule::Cron { expression })
            }
            Some(api::automation_schedule::Kind::Once(ts)) => {
                if at_time_raw.is_some() {
                    return Err("at_time is only valid for preset schedules".to_owned());
                }
                let at = SystemTime::try_from(ts)
                    .map_err(|_| "invalid one-shot timestamp".to_owned())?;
                let at_unix_secs = PositiveUnixSecs::new(tz::system_time_to_unix_secs(at))?;
                Ok(Schedule::Once { at_unix_secs })
            }
            None => Err("schedule must specify preset, cron, or once".to_owned()),
        }
    }

    #[must_use]
    pub fn to_api(&self) -> api::AutomationSchedule {
        match self {
            Schedule::Preset { preset, at_time } => api::AutomationSchedule {
                kind: Some(api::automation_schedule::Kind::Preset(
                    preset.to_api().into(),
                )),
                at_time: at_time.map(format_time_of_day),
            },
            Schedule::Cron { expression } => api::AutomationSchedule {
                kind: Some(api::automation_schedule::Kind::Cron(
                    expression.as_str().to_owned(),
                )),
                at_time: None,
            },
            Schedule::Once { at_unix_secs } => api::AutomationSchedule {
                kind: Some(api::automation_schedule::Kind::Once(
                    prost_types::Timestamp::from(tz::unix_secs_to_system_time(at_unix_secs.get())),
                )),
                at_time: None,
            },
        }
    }

    #[must_use]
    pub fn label(&self) -> String {
        match self {
            Schedule::Preset { preset, at_time } => match at_time {
                Some(at) => format!("{}@{}", preset.as_str(), format_time_of_day(*at)),
                None => preset.as_str().to_owned(),
            },
            Schedule::Cron { expression } => expression.as_str().to_owned(),
            Schedule::Once { at_unix_secs } => {
                let local = LocalDateTime::from_unix_with_offset(at_unix_secs.get(), 0);
                format!(
                    "once {:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
                    local.date.year(),
                    local.date.month(),
                    local.date.day(),
                    local.time.hour(),
                    local.time.minute(),
                    local.second
                )
            }
        }
    }

    #[must_use]
    pub fn next_run_after(&self, zone: &str, after: SystemTime) -> Option<SystemTime> {
        let after_secs = tz::system_time_to_unix_secs(after);
        let next_secs = match self {
            Schedule::Preset { preset, at_time } => {
                preset.to_cron(*at_time).next_after(zone, after_secs)?
            }
            Schedule::Cron { expression } => expression.next_after(zone, after_secs)?,
            Schedule::Once { at_unix_secs } => {
                if at_unix_secs.get() > after_secs {
                    at_unix_secs.get()
                } else {
                    return None;
                }
            }
        };
        assert!(next_secs > after_secs);
        Some(tz::unix_secs_to_system_time(next_secs))
    }
}

impl fmt::Display for Schedule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.label())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DueDecision {
    NotDue,
    RunNow {
        scheduled_for: SystemTime,
        next_run: Option<SystemTime>,
    },
    Missed {
        scheduled_for: SystemTime,
        next_run: Option<SystemTime>,
    },
}

#[must_use]
pub fn evaluate_due(
    schedule: &Schedule,
    zone: &str,
    next_run_at: Option<SystemTime>,
    grace_minutes: u32,
    now: SystemTime,
) -> DueDecision {
    assert!(grace_minutes <= MISSED_RUN_GRACE_MINUTES_MAX);
    let Some(scheduled_for) = next_run_at else {
        return DueDecision::NotDue;
    };
    let Ok(lateness) = now.duration_since(scheduled_for) else {
        return DueDecision::NotDue;
    };
    let grace = Duration::from_secs(u64::from(grace_minutes) * 60);
    let next_run = schedule.next_run_after(zone, now);
    if lateness <= grace {
        DueDecision::RunNow {
            scheduled_for,
            next_run,
        }
    } else {
        DueDecision::Missed {
            scheduled_for,
            next_run,
        }
    }
}

pub fn parse_rfc3339_timestamp(raw: &str) -> Result<SystemTime, String> {
    let trimmed = raw.trim();
    if !trimmed.is_ascii() {
        return Err(format!("invalid RFC 3339 timestamp `{trimmed}`"));
    }
    if let Some(ts) = lune_protocol::telemetry::parse_rfc3339_utc(trimmed) {
        return Ok(ts);
    }
    let bytes = trimmed.as_bytes();
    if bytes.len() < 20 {
        return Err(format!("invalid RFC 3339 timestamp `{trimmed}`"));
    }
    if bytes[4] != b'-'
        || bytes[7] != b'-'
        || !matches!(bytes[10], b'T' | b't' | b' ')
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return Err(format!("invalid RFC 3339 timestamp `{trimmed}`"));
    }
    let year_u16 =
        parse_ascii_u16(&trimmed[0..4]).map_err(|()| format!("invalid year in `{trimmed}`"))?;
    let year = i32::from(year_u16);
    let month =
        parse_ascii_u8(&trimmed[5..7]).map_err(|()| format!("invalid month in `{trimmed}`"))?;
    let day =
        parse_ascii_u8(&trimmed[8..10]).map_err(|()| format!("invalid day in `{trimmed}`"))?;
    let date =
        LocalDate::new(year, month, day).ok_or_else(|| format!("invalid date in `{trimmed}`"))?;
    let hour =
        parse_ascii_u8(&trimmed[11..13]).map_err(|()| format!("invalid hour in `{trimmed}`"))?;
    let minute =
        parse_ascii_u8(&trimmed[14..16]).map_err(|()| format!("invalid minute in `{trimmed}`"))?;
    let second =
        parse_ascii_u8(&trimmed[17..19]).map_err(|()| format!("invalid second in `{trimmed}`"))?;
    let time =
        TimeOfDay::new(hour, minute).ok_or_else(|| format!("invalid time in `{trimmed}`"))?;
    if second >= 60 {
        return Err(format!("invalid second in `{trimmed}`"));
    }
    let rest = &trimmed[19..];
    let rest = if let Some(after_dot) = rest.strip_prefix('.') {
        let digits = after_dot.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return Err(format!("invalid fractional seconds in `{trimmed}`"));
        }
        &after_dot[digits..]
    } else {
        rest
    };
    let offset_secs = if rest.eq_ignore_ascii_case("z") {
        0i64
    } else if rest.len() == 6 && (rest.starts_with('+') || rest.starts_with('-')) {
        let sign = if rest.starts_with('-') { -1i64 } else { 1i64 };
        if &rest[3..4] != ":" {
            return Err(format!("invalid timezone offset in `{trimmed}`"));
        }
        let off_h = parse_ascii_u8(&rest[1..3])
            .map_err(|()| format!("invalid offset hour in `{trimmed}`"))?;
        let off_m = parse_ascii_u8(&rest[4..6])
            .map_err(|()| format!("invalid offset minute in `{trimmed}`"))?;
        if off_h > 23 || off_m > 59 {
            return Err(format!("offset out of range in `{trimmed}`"));
        }
        sign * (i64::from(off_h) * 3600 + i64::from(off_m) * 60)
    } else {
        return Err(format!("missing or invalid timezone offset in `{trimmed}`"));
    };
    let local_secs = date
        .days_since_epoch()
        .checked_mul(86_400)
        .and_then(|d| d.checked_add(time.seconds_since_midnight()))
        .and_then(|d| d.checked_add(i64::from(second)))
        .ok_or_else(|| format!("timestamp overflow in `{trimmed}`"))?;
    let unix_secs = local_secs
        .checked_sub(offset_secs)
        .ok_or_else(|| format!("timestamp overflow in `{trimmed}`"))?;
    if unix_secs <= 0 {
        return Err(format!(
            "timestamp `{trimmed}` must be after 1970-01-01T00:00:00Z"
        ));
    }
    Ok(tz::unix_secs_to_system_time(unix_secs))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utc_time(year: i32, month: u8, day: u8, hour: u8, minute: u8, second: u8) -> SystemTime {
        let date = LocalDate::new(year, month, day).unwrap();
        let time = TimeOfDay::new(hour, minute).unwrap();
        let secs =
            date.days_since_epoch() * 86_400 + time.seconds_since_midnight() + i64::from(second);
        tz::unix_secs_to_system_time(secs)
    }

    #[test]
    fn parses_five_field_cron_and_rejects_invalid() {
        let expr = CronExpr::parse("*/15 9-17 * * 1-5").unwrap();
        assert!(expr.minute.matches(0));
        assert!(expr.minute.matches(45));
        assert!(!expr.minute.matches(10));
        assert!(expr.hour.matches(9));
        assert!(expr.hour.matches(17));
        assert!(!expr.hour.matches(18));
        assert!(expr.dow.matches(1));
        assert!(!expr.dow.matches(0));

        let sunday_seven = CronExpr::parse("0 10 * * 7").unwrap();
        assert!(sunday_seven.dow.matches(0));

        assert!(CronExpr::parse("0 9 * *").is_err());
        assert!(CronExpr::parse("60 9 * * *").is_err());
        assert!(CronExpr::parse("*/0 9 * * *").is_err());
        assert!(CronExpr::parse("0 17-9 * * *").is_err());
        assert!(CronExpr::parse("+0 9 * * *").is_err());
        let oversized = format!("{} * * * *", "0,".repeat(CRON_FIELD_PARTS_MAX + 5));
        assert!(CronExpr::parse(&oversized).is_err());
    }

    #[test]
    fn evaluates_presets_and_weekdays_accurately() {
        let weekdays = Schedule::Preset {
            preset: Preset::Weekdays,
            at_time: Some(TimeOfDay::new(9, 0).unwrap()),
        };
        let friday_after = utc_time(2026, 3, 6, 9, 5, 0);
        let next = weekdays.next_run_after("UTC", friday_after).unwrap();
        assert_eq!(next, utc_time(2026, 3, 9, 9, 0, 0));

        let hourly = Schedule::Preset {
            preset: Preset::Hourly,
            at_time: Some(TimeOfDay::new(0, 30).unwrap()),
        };
        let next_hourly = hourly
            .next_run_after("UTC", utc_time(2026, 3, 6, 10, 10, 0))
            .unwrap();
        assert_eq!(next_hourly, utc_time(2026, 3, 6, 10, 30, 0));
    }

    #[test]
    fn handles_dst_spring_forward_and_fall_back_with_shared_tz() {
        let ny = "EST5EDT,M3.2.0,M11.1.0";
        let spring_gap = Schedule::Cron {
            expression: CronExpr::parse("30 2 * * *").unwrap(),
        };
        let before_spring = utc_time(2026, 3, 8, 6, 0, 0);
        let next = spring_gap.next_run_after(ny, before_spring).unwrap();
        assert_eq!(next, utc_time(2026, 3, 9, 6, 30, 0));

        let morning = Schedule::Preset {
            preset: Preset::Daily,
            at_time: Some(TimeOfDay::new(9, 0).unwrap()),
        };
        let before_spring_morning = utc_time(2026, 3, 8, 6, 0, 0);
        let spring_9am = morning.next_run_after(ny, before_spring_morning).unwrap();
        assert_eq!(spring_9am, utc_time(2026, 3, 8, 13, 0, 0));

        let before_fall_morning = utc_time(2026, 11, 1, 5, 0, 0);
        let fall_9am = morning.next_run_after(ny, before_fall_morning).unwrap();
        assert_eq!(fall_9am, utc_time(2026, 11, 1, 14, 0, 0));
    }

    #[test]
    fn evaluates_missed_run_grace_window() {
        let daily = Schedule::Preset {
            preset: Preset::Daily,
            at_time: Some(TimeOfDay::new(9, 0).unwrap()),
        };
        let due = utc_time(2026, 3, 10, 9, 0, 0);

        let early = evaluate_due(
            &daily,
            "UTC",
            Some(due),
            15,
            utc_time(2026, 3, 10, 8, 59, 0),
        );
        assert_eq!(early, DueDecision::NotDue);

        let within = evaluate_due(
            &daily,
            "UTC",
            Some(due),
            15,
            utc_time(2026, 3, 10, 9, 10, 0),
        );
        assert_eq!(
            within,
            DueDecision::RunNow {
                scheduled_for: due,
                next_run: Some(utc_time(2026, 3, 11, 9, 0, 0)),
            }
        );

        let missed = evaluate_due(
            &daily,
            "UTC",
            Some(due),
            15,
            utc_time(2026, 3, 10, 9, 20, 0),
        );
        assert_eq!(
            missed,
            DueDecision::Missed {
                scheduled_for: due,
                next_run: Some(utc_time(2026, 3, 11, 9, 0, 0)),
            }
        );
    }

    #[test]
    fn parses_rfc3339_timestamps_with_utc_and_offsets_and_rejects_malformed() {
        assert_eq!(
            parse_rfc3339_timestamp("2026-06-01T12:30:00Z").unwrap(),
            utc_time(2026, 6, 1, 12, 30, 0)
        );
        assert_eq!(
            parse_rfc3339_timestamp("2026-06-01T09:30:00-03:00").unwrap(),
            utc_time(2026, 6, 1, 12, 30, 0)
        );
        assert!(parse_rfc3339_timestamp("not-a-timestamp").is_err());
        assert!(parse_rfc3339_timestamp("2026X06Y01T12Z30W00Z").is_err());
        assert!(parse_rfc3339_timestamp("2026-é-01T12:00:00Z").is_err());
        assert!(parse_rfc3339_timestamp("🎉🎉🎉🎉🎉T12:00:00Z").is_err());
        assert!(parse_rfc3339_timestamp("+026-06-01T12:30:00Z").is_err());
        assert!(parse_rfc3339_timestamp("1969-12-31T23:59:59Z").is_err());
        assert!(Schedule::parse_at_time("+9:00").is_err());
    }

    #[test]
    fn rejects_at_time_on_non_preset_schedules() {
        let bad_cron = api::AutomationSchedule {
            kind: Some(api::automation_schedule::Kind::Cron("0 9 * * *".to_owned())),
            at_time: Some("09:00".to_owned()),
        };
        assert!(Schedule::of_api(Some(bad_cron)).is_err());

        let bad_once = api::AutomationSchedule {
            kind: Some(api::automation_schedule::Kind::Once(
                prost_types::Timestamp::from(utc_time(2026, 7, 1, 10, 0, 0)),
            )),
            at_time: Some("09:00".to_owned()),
        };
        assert!(Schedule::of_api(Some(bad_once)).is_err());
    }
}

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use lune_domain::flows::FlowStatus;

const DAY_SECS: i64 = 24 * 60 * 60;
const DAYS_FROM_EPOCH: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];

const _: () = assert!(DAYS_FROM_EPOCH.len() == 7);
const _: () = assert!(DAY_SECS == 86_400);

#[must_use]
pub(crate) fn flow_reset_detail(
    status: FlowStatus,
    limit_resets_at: Option<SystemTime>,
    detail: Option<&str>,
    wall: SystemTime,
) -> Option<String> {
    let fallback = || {
        detail
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
    };
    if !status.waits_for_limit() {
        return fallback();
    }
    let Some(resets_at) = limit_resets_at else {
        return fallback();
    };
    let Ok(at_secs) = resets_at.duration_since(UNIX_EPOCH).map(|d| d.as_secs()) else {
        return fallback();
    };
    let wall_secs = wall.duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs());
    let what = if status.waits_for_agent_quota() {
        "agent quota"
    } else {
        "GitHub's rate limit"
    };
    let when = format_local_clock(at_secs, wall_secs);
    Some(format!("waiting for {what} until {when}"))
}

#[must_use]
pub(crate) fn day_start(wall: SystemTime) -> SystemTime {
    day_start_with(wall, luned::tz::local_offset_secs)
}

fn day_start_with(wall: SystemTime, offset_at: impl Fn(i64) -> i64) -> SystemTime {
    let Some(wall_secs) = wall
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|since| i64::try_from(since.as_secs()).ok())
    else {
        return wall;
    };
    let now_offset = offset_at(wall_secs);
    let midnight = (wall_secs + now_offset).div_euclid(DAY_SECS) * DAY_SECS;
    let start = midnight - now_offset;
    let start = midnight - offset_at(start);
    let start = u64::try_from(start.clamp(0, wall_secs)).expect("a clamped second is not negative");
    UNIX_EPOCH + Duration::from_secs(start)
}

#[derive(Clone, Copy)]
enum LocalOffsets {
    Resolved { target: i64, wall: Option<i64> },
    Unresolved,
}

#[must_use]
pub(crate) fn format_local_clock(unix_secs: u64, wall_secs: Option<u64>) -> String {
    let offsets = match i64::try_from(unix_secs)
        .ok()
        .and_then(luned::tz::try_local_offset_secs)
    {
        Some(target) => LocalOffsets::Resolved {
            target,
            wall: wall_secs
                .and_then(|secs| i64::try_from(secs).ok())
                .and_then(luned::tz::try_local_offset_secs),
        },
        None => LocalOffsets::Unresolved,
    };
    format_clock_with_offsets(unix_secs, wall_secs, offsets)
}

#[must_use]
fn format_clock_with_offsets(
    unix_secs: u64,
    wall_secs: Option<u64>,
    offsets: LocalOffsets,
) -> String {
    let Ok(unix_i64) = i64::try_from(unix_secs) else {
        return format!("{} UTC", lune_domain::flows::utc_day_clock(unix_secs));
    };
    let (target_offset, wall_offset, suffix) = match offsets {
        LocalOffsets::Resolved { target, wall } => (target, wall.unwrap_or(target), ""),
        LocalOffsets::Unresolved => (0, 0, " UTC"),
    };
    let Some(local_secs) = unix_i64.checked_add(target_offset) else {
        return format!("{} UTC", lune_domain::flows::utc_day_clock(unix_secs));
    };
    let target_day = local_secs.div_euclid(DAY_SECS);
    let same_day = wall_secs
        .and_then(|w| i64::try_from(w).ok())
        .and_then(|w| w.checked_add(wall_offset))
        .is_some_and(|w| w.div_euclid(DAY_SECS) == target_day);
    let of_day = local_secs.rem_euclid(DAY_SECS);
    let hour = of_day / 3600;
    let minute = (of_day % 3600) / 60;
    assert!((0..24).contains(&hour), "hour is within 0..24");
    assert!((0..60).contains(&minute), "minute is within 0..60");
    if same_day {
        format!("{hour:02}:{minute:02}{suffix}")
    } else {
        let weekday = usize::try_from(target_day.rem_euclid(7))
            .expect("euclidean remainder mod 7 fits usize");
        assert!(weekday < DAYS_FROM_EPOCH.len());
        format!("{} {hour:02}:{minute:02}{suffix}", DAYS_FROM_EPOCH[weekday])
    }
}

#[cfg(test)]
mod tests {
    use lune_domain::flows::PauseReason;

    use super::*;

    #[test]
    fn a_day_starts_at_its_local_midnight_even_when_the_clock_changed_since() {
        const HOUR: i64 = 3600;
        let at = |secs: i64| UNIX_EPOCH + Duration::from_secs(u64::try_from(secs).unwrap());
        let midnight = 20_000 * DAY_SECS;
        for offset in [0, -3 * HOUR, 5 * HOUR + 1800, 14 * HOUR, -12 * HOUR] {
            for into in [0, 1, 13 * HOUR, DAY_SECS - 1] {
                assert_eq!(
                    day_start_with(at(midnight + into - offset), |_| offset),
                    at(midnight - offset),
                    "{offset} {into}"
                );
            }
        }
        let forward = midnight - 2 * HOUR + 3 * HOUR;
        let changes = |secs: i64| if secs < forward { 2 * HOUR } else { 3 * HOUR };
        assert_eq!(
            day_start_with(at(midnight + 9 * HOUR), changes),
            at(midnight - 2 * HOUR),
            "the day began before the clock went forward"
        );
        assert_eq!(day_start_with(at(5), |_| -HOUR), at(0));
    }

    #[test]
    fn formats_same_day_and_other_day_with_explicit_offset() {
        let wall = 1_700_000_000_u64;
        let same_day = wall + 3600;
        let next_day = wall + 30 * 3600;
        let minus_8 = LocalOffsets::Resolved {
            target: -8 * 3600,
            wall: Some(-8 * 3600),
        };
        assert_eq!(
            format_clock_with_offsets(same_day, Some(wall), minus_8),
            "15:13"
        );
        assert_eq!(
            format_clock_with_offsets(next_day, Some(wall), minus_8),
            "Wed 20:13"
        );
        assert_eq!(
            format_clock_with_offsets(
                same_day,
                Some(wall),
                LocalOffsets::Resolved {
                    target: 0,
                    wall: Some(0),
                },
            ),
            "23:13"
        );
        assert_eq!(
            format_clock_with_offsets(same_day, Some(wall), LocalOffsets::Unresolved),
            "23:13 UTC"
        );
    }

    #[test]
    fn dst_transition_night_uses_each_timestamps_own_offset_for_same_day() {
        let day = luned::tz::LocalDate::new(2026, 3, 8)
            .unwrap()
            .days_since_epoch();
        let wall_sat_2330_pst = day * DAY_SECS + 7 * 3600 + 30 * 60;
        let target_sun_0330_pdt = day * DAY_SECS + 10 * 3600 + 30 * 60;
        assert_eq!(
            format_clock_with_offsets(
                u64::try_from(target_sun_0330_pdt).unwrap(),
                Some(u64::try_from(wall_sat_2330_pst).unwrap()),
                LocalOffsets::Resolved {
                    target: -7 * 3600,
                    wall: Some(-8 * 3600),
                },
            ),
            "Sun 03:30"
        );
    }

    #[test]
    fn flow_reset_detail_falls_back_when_timestamp_is_absent() {
        let quota = FlowStatus::Paused {
            reason: PauseReason::AgentQuotaLimited,
            taken_over: false,
            notice_dismissed: false,
        };
        let wall = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        assert_eq!(
            flow_reset_detail(
                quota,
                None,
                Some("waiting for agent quota until 18:20 UTC"),
                wall
            )
            .as_deref(),
            Some("waiting for agent quota until 18:20 UTC")
        );
        let with_reset = flow_reset_detail(
            quota,
            Some(wall + Duration::from_secs(3600)),
            Some("waiting for agent quota until 18:20 UTC"),
            wall,
        )
        .unwrap();
        assert!(with_reset.starts_with("waiting for agent quota until "));
        assert_ne!(with_reset, "waiting for agent quota until 18:20 UTC");
    }
}

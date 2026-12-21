use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use lune_domain::flows::FlowStatus;

const DAY_SECS: i64 = 24 * 60 * 60;
const DAYS_FROM_EPOCH: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
const ZONEINFO_DIR: &str = "/usr/share/zoneinfo";
const LOCALTIME_PATH: &str = "/etc/localtime";
const TZIF_HEADER_LEN: usize = 44;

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
pub(crate) fn format_local_clock(unix_secs: u64, wall_secs: Option<u64>) -> String {
    let offset = i64::try_from(unix_secs).ok().and_then(local_offset_secs);
    format_clock_with_offset(unix_secs, wall_secs, offset)
}

#[must_use]
fn format_clock_with_offset(
    unix_secs: u64,
    wall_secs: Option<u64>,
    offset_secs: Option<i64>,
) -> String {
    let Ok(unix_i64) = i64::try_from(unix_secs) else {
        return format!("{} UTC", lune_domain::flows::utc_day_clock(unix_secs));
    };
    let (effective_offset, suffix) = match offset_secs {
        Some(offset) => (offset, ""),
        None => (0, " UTC"),
    };
    let Some(local_secs) = unix_i64.checked_add(effective_offset) else {
        return format!("{} UTC", lune_domain::flows::utc_day_clock(unix_secs));
    };
    let target_day = local_secs.div_euclid(DAY_SECS);
    let same_day = wall_secs
        .and_then(|w| i64::try_from(w).ok())
        .and_then(|w| w.checked_add(effective_offset))
        .is_some_and(|w| w.div_euclid(DAY_SECS) == target_day);
    let of_day = local_secs.rem_euclid(DAY_SECS);
    let hour = of_day / 3600;
    let minute = (of_day % 3600) / 60;
    if same_day {
        format!("{hour:02}:{minute:02}{suffix}")
    } else {
        let weekday = usize::try_from(target_day.rem_euclid(7)).unwrap_or(0);
        format!("{} {hour:02}:{minute:02}{suffix}", DAYS_FROM_EPOCH[weekday])
    }
}

fn local_offset_secs(unix_secs: i64) -> Option<i64> {
    if let Ok(tz) = std::env::var("TZ") {
        let tz = tz.trim();
        if tz.is_empty() || matches!(tz, "UTC" | "UTC0" | "GMT" | "GMT0" | "Z") {
            return Some(0);
        }
        if let Some(path_spec) = tz.strip_prefix(':') {
            return offset_from_tz_path(path_spec, unix_secs);
        }
        if let Some(offset) = parse_posix_tz_offset(tz, unix_secs) {
            return Some(offset);
        }
        return offset_from_tz_path(tz, unix_secs);
    }
    let bytes = std::fs::read(LOCALTIME_PATH).ok()?;
    parse_tzif_offset(&bytes, unix_secs)
}

fn offset_from_tz_path(spec: &str, unix_secs: i64) -> Option<i64> {
    if spec.is_empty() {
        return None;
    }
    let path = if spec.starts_with('/') {
        PathBuf::from(spec)
    } else {
        let dir = std::env::var("TZDIR").unwrap_or_else(|_| ZONEINFO_DIR.to_owned());
        Path::new(&dir).join(spec)
    };
    let bytes = std::fs::read(path).ok()?;
    parse_tzif_offset(&bytes, unix_secs)
}

fn read_be_u32(bytes: &[u8], offset: usize) -> Option<usize> {
    let slice: [u8; 4] = bytes.get(offset..offset + 4)?.try_into().ok()?;
    usize::try_from(u32::from_be_bytes(slice)).ok()
}

fn read_be_i32(bytes: &[u8], offset: usize) -> Option<i32> {
    let slice: [u8; 4] = bytes.get(offset..offset + 4)?.try_into().ok()?;
    Some(i32::from_be_bytes(slice))
}

fn read_be_i64(bytes: &[u8], offset: usize) -> Option<i64> {
    let slice: [u8; 8] = bytes.get(offset..offset + 8)?.try_into().ok()?;
    Some(i64::from_be_bytes(slice))
}

struct TzifCounts {
    isutcnt: usize,
    isstdcnt: usize,
    leapcnt: usize,
    timecnt: usize,
    typecnt: usize,
    charcnt: usize,
}

fn parse_tzif_header(bytes: &[u8], start: usize) -> Option<(u8, TzifCounts)> {
    let header = bytes.get(start..start + TZIF_HEADER_LEN)?;
    if !header.starts_with(b"TZif") {
        return None;
    }
    let version = header[4];
    let counts = TzifCounts {
        isutcnt: read_be_u32(header, 20)?,
        isstdcnt: read_be_u32(header, 24)?,
        leapcnt: read_be_u32(header, 28)?,
        timecnt: read_be_u32(header, 32)?,
        typecnt: read_be_u32(header, 36)?,
        charcnt: read_be_u32(header, 40)?,
    };
    Some((version, counts))
}

fn parse_tzif_offset(bytes: &[u8], unix_secs: i64) -> Option<i64> {
    let (version, counts) = parse_tzif_header(bytes, 0)?;
    if matches!(version, b'2' | b'3') {
        let v1_body = counts
            .timecnt
            .checked_mul(5)?
            .checked_add(counts.typecnt.checked_mul(6)?)?
            .checked_add(counts.charcnt)?
            .checked_add(counts.leapcnt.checked_mul(8)?)?
            .checked_add(counts.isstdcnt)?
            .checked_add(counts.isutcnt)?;
        let v2_start = TZIF_HEADER_LEN.checked_add(v1_body)?;
        let (_, v2_counts) = parse_tzif_header(bytes, v2_start)?;
        return parse_tzif_block(bytes, v2_start + TZIF_HEADER_LEN, &v2_counts, 8, unix_secs);
    }
    parse_tzif_block(bytes, TZIF_HEADER_LEN, &counts, 4, unix_secs)
}

fn parse_tzif_block(
    bytes: &[u8],
    data_start: usize,
    counts: &TzifCounts,
    time_size: usize,
    unix_secs: i64,
) -> Option<i64> {
    if counts.typecnt == 0 {
        return None;
    }
    let times_len = counts.timecnt.checked_mul(time_size)?;
    let types_start = data_start.checked_add(times_len)?;
    let ttinfo_start = types_start.checked_add(counts.timecnt)?;
    let ttinfo_len = counts.typecnt.checked_mul(6)?;
    let chars_start = ttinfo_start.checked_add(ttinfo_len)?;
    let leap_size = if time_size == 8 { 12 } else { 8 };
    let block_end = chars_start
        .checked_add(counts.charcnt)?
        .checked_add(counts.leapcnt.checked_mul(leap_size)?)?
        .checked_add(counts.isstdcnt)?
        .checked_add(counts.isutcnt)?;
    if block_end > bytes.len() {
        return None;
    }

    let read_time = |index: usize| -> Option<i64> {
        let pos = data_start + index * time_size;
        if time_size == 8 {
            read_be_i64(bytes, pos)
        } else {
            read_be_i32(bytes, pos).map(i64::from)
        }
    };

    let read_utoff = |type_idx: usize| -> Option<i64> {
        if type_idx >= counts.typecnt {
            return None;
        }
        read_be_i32(bytes, ttinfo_start + type_idx * 6).map(i64::from)
    };

    if counts.timecnt == 0 {
        return read_utoff(0);
    }

    let last_transition = read_time(counts.timecnt - 1)?;
    if unix_secs >= last_transition && time_size == 8 {
        if let Some(footer) = bytes.get(block_end..)
            && let Ok(text) = std::str::from_utf8(footer)
        {
            let trimmed = text.trim();
            if !trimmed.is_empty()
                && let Some(offset) = parse_posix_tz_offset(trimmed, unix_secs)
            {
                return Some(offset);
            }
        }
        let type_idx = usize::from(*bytes.get(types_start + counts.timecnt - 1)?);
        return read_utoff(type_idx);
    }

    let mut chosen: Option<usize> = None;
    for index in 0..counts.timecnt {
        let transition = read_time(index)?;
        if transition <= unix_secs {
            chosen = Some(index);
        } else {
            break;
        }
    }
    let type_idx = match chosen {
        Some(index) => usize::from(*bytes.get(types_start + index)?),
        None => 0,
    };
    read_utoff(type_idx)
}

fn parse_tz_name(input: &str) -> Option<&str> {
    if let Some(rest) = input.strip_prefix('<') {
        let end = rest.find('>')?;
        if end < 3 {
            return None;
        }
        return Some(&rest[end + 1..]);
    }
    let len = input.bytes().take_while(u8::is_ascii_alphabetic).count();
    if len < 3 {
        return None;
    }
    Some(&input[len..])
}

fn parse_hms_offset(input: &str) -> Option<(i64, &str)> {
    let (sign, rest) = if let Some(rest) = input.strip_prefix('-') {
        (-1_i64, rest)
    } else if let Some(rest) = input.strip_prefix('+') {
        (1_i64, rest)
    } else {
        (1_i64, input)
    };
    let (hours, rest) = take_digits(rest)?;
    let (minutes, rest) = if let Some(after_colon) = rest.strip_prefix(':') {
        take_digits(after_colon)?
    } else {
        (0, rest)
    };
    let (seconds, rest) = if let Some(after_colon) = rest.strip_prefix(':') {
        take_digits(after_colon)?
    } else {
        (0, rest)
    };
    let total = hours
        .checked_mul(3600)?
        .checked_add(minutes.checked_mul(60)?)?
        .checked_add(seconds)?;
    Some((sign * total, rest))
}

fn take_digits(input: &str) -> Option<(i64, &str)> {
    let len = input.bytes().take_while(u8::is_ascii_digit).count();
    if len == 0 {
        return None;
    }
    let value: i64 = input[..len].parse().ok()?;
    Some((value, &input[len..]))
}

struct DstRule {
    month: u8,
    week: u8,
    weekday: u8,
    at_secs: i64,
}

fn parse_dst_rule(input: &str) -> Option<DstRule> {
    let rest = input.strip_prefix('M')?;
    let (month, rest) = take_digits(rest)?;
    let rest = rest.strip_prefix('.')?;
    let (week, rest) = take_digits(rest)?;
    let rest = rest.strip_prefix('.')?;
    let (weekday, rest) = take_digits(rest)?;
    let at_secs = if let Some(time_str) = rest.strip_prefix('/') {
        let (secs, tail) = parse_hms_offset(time_str)?;
        if !tail.is_empty() {
            return None;
        }
        secs
    } else if rest.is_empty() {
        2 * 3600
    } else {
        return None;
    };
    if !(1..=12).contains(&month) || !(1..=5).contains(&week) || !(0..=6).contains(&weekday) {
        return None;
    }
    Some(DstRule {
        month: u8::try_from(month).ok()?,
        week: u8::try_from(week).ok()?,
        weekday: u8::try_from(weekday).ok()?,
        at_secs,
    })
}

fn parse_posix_tz_offset(spec: &str, unix_secs: i64) -> Option<i64> {
    let rest = parse_tz_name(spec)?;
    let (std_raw, rest) = parse_hms_offset(rest)?;
    let std_offset = -std_raw;
    if rest.is_empty() {
        return Some(std_offset);
    }
    let rest = parse_tz_name(rest)?;
    let (dst_offset, rest) = if rest.is_empty() || rest.starts_with(',') {
        (std_offset + 3600, rest)
    } else {
        let (dst_raw, after) = parse_hms_offset(rest)?;
        (-dst_raw, after)
    };
    let Some(rules) = rest.strip_prefix(',') else {
        return if rest.is_empty() {
            Some(std_offset)
        } else {
            None
        };
    };
    let (start_str, end_str) = rules.split_once(',')?;
    let start_rule = parse_dst_rule(start_str)?;
    let end_rule = parse_dst_rule(end_str)?;
    let (year, _, _) = civil_from_days((unix_secs + std_offset).div_euclid(DAY_SECS));
    let dst_start = rule_transition_utc(year, &start_rule, std_offset);
    let dst_end = rule_transition_utc(year, &end_rule, dst_offset);
    let in_dst = if dst_start <= dst_end {
        unix_secs >= dst_start && unix_secs < dst_end
    } else {
        unix_secs >= dst_start || unix_secs < dst_end
    };
    Some(if in_dst { dst_offset } else { std_offset })
}

fn rule_transition_utc(year: i64, rule: &DstRule, active_offset: i64) -> i64 {
    let month = i64::from(rule.month);
    let month_start = days_from_civil(year, month, 1);
    let start_wday = (month_start + 4).rem_euclid(7);
    let want_wday = i64::from(rule.weekday);
    let delta = (want_wday - start_wday).rem_euclid(7);
    let days_in_month = days_from_civil(
        if month == 12 { year + 1 } else { year },
        if month == 12 { 1 } else { month + 1 },
        1,
    ) - month_start;
    let mut day_offset = delta + i64::from(rule.week - 1) * 7;
    if day_offset >= days_in_month {
        day_offset -= 7;
    }
    (month_start + day_offset) * DAY_SECS + rule.at_secs - active_offset
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let doe = shifted.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { year + 1 } else { year };
    (year, month, day)
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let adjusted = if month <= 2 { year - 1 } else { year };
    let era = adjusted.div_euclid(400);
    let yoe = adjusted.rem_euclid(400);
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use lune_domain::flows::PauseReason;

    use super::*;

    #[test]
    fn formats_same_day_and_other_day_with_explicit_offset() {
        let wall = 1_700_000_000_u64;
        let same_day = wall + 3600;
        let next_day = wall + 30 * 3600;
        assert_eq!(
            format_clock_with_offset(same_day, Some(wall), Some(-8 * 3600)),
            "15:13"
        );
        assert_eq!(
            format_clock_with_offset(next_day, Some(wall), Some(-8 * 3600)),
            "Wed 20:13"
        );
        assert_eq!(
            format_clock_with_offset(same_day, Some(wall), None),
            "23:13 UTC"
        );
    }

    #[test]
    fn parses_posix_tz_standard_and_dst_offsets() {
        assert_eq!(parse_posix_tz_offset("UTC0", 1_700_000_000), Some(0));
        assert_eq!(
            parse_posix_tz_offset("IST-5:30", 1_700_000_000),
            Some(19_800)
        );
        let winter = days_from_civil(2026, 1, 15) * DAY_SECS + 12 * 3600;
        let summer = days_from_civil(2026, 7, 15) * DAY_SECS + 12 * 3600;
        let pacific = "PST8PDT,M3.2.0,M11.1.0";
        assert_eq!(parse_posix_tz_offset(pacific, winter), Some(-8 * 3600));
        assert_eq!(parse_posix_tz_offset(pacific, summer), Some(-7 * 3600));
    }

    #[test]
    fn parses_minimal_tzif_v2_file() {
        let mut bytes = Vec::new();
        for version in *b"22" {
            bytes.extend_from_slice(b"TZif");
            bytes.push(version);
            bytes.extend_from_slice(&[0; 15]);
            bytes.extend_from_slice(&0_u32.to_be_bytes());
            bytes.extend_from_slice(&0_u32.to_be_bytes());
            bytes.extend_from_slice(&0_u32.to_be_bytes());
            bytes.extend_from_slice(&0_u32.to_be_bytes());
            bytes.extend_from_slice(&1_u32.to_be_bytes());
            bytes.extend_from_slice(&4_u32.to_be_bytes());
            bytes.extend_from_slice(&(-18_000_i32).to_be_bytes());
            bytes.push(0);
            bytes.push(0);
            bytes.extend_from_slice(b"EST\0");
        }
        assert_eq!(parse_tzif_offset(&bytes, 1_700_000_000), Some(-18_000));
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

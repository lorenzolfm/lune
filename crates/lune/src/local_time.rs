use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use lune_domain::flows::FlowStatus;

const DAY_SECS: i64 = 24 * 60 * 60;
const DAYS_FROM_EPOCH: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
const ZONEINFO_DIRS: [&str; 3] = [
    "/usr/share/zoneinfo",
    "/etc/zoneinfo",
    "/var/db/timezone/zoneinfo",
];
const LOCALTIME_PATH: &str = "/etc/localtime";
const TZIF_HEADER_LEN: usize = 44;
const TZIF_BYTES_MAX: usize = 65_536;
const TZIF_TRANSITIONS_MAX: usize = TZIF_BYTES_MAX / 5;
const BINARY_SEARCH_STEPS_MAX: usize = 32;
const OFFSET_HOURS_MAX: i64 = 24;
const RULE_HOURS_MAX: i64 = 167;
const MINUTES_MAX: i64 = 59;
const SECONDS_MAX: i64 = 59;
const YEAR_MIN: i64 = 1;
const YEAR_MAX: i64 = 9_999;

const _: () = assert!(TZIF_HEADER_LEN < TZIF_BYTES_MAX);
const _: () = assert!(DAYS_FROM_EPOCH.len() == 7);
const _: () = assert!(DAY_SECS == 86_400);

struct CachedTzif {
    path: PathBuf,
    stamp: Option<(SystemTime, u64)>,
    bytes: Arc<[u8]>,
}

static TZIF_CACHE: OnceLock<Mutex<Option<CachedTzif>>> = OnceLock::new();

#[derive(Clone, Copy, PartialEq, Eq)]
enum TimeWidth {
    Bits32,
    Bits64,
}

impl TimeWidth {
    const fn time_bytes(self) -> usize {
        match self {
            TimeWidth::Bits32 => 4,
            TimeWidth::Bits64 => 8,
        }
    }

    const fn leap_bytes(self) -> usize {
        match self {
            TimeWidth::Bits32 => 8,
            TimeWidth::Bits64 => 12,
        }
    }
}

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
    day_start_with(wall, |secs| local_offset_secs(secs).unwrap_or(0))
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

#[must_use]
pub(crate) fn format_local_clock(unix_secs: u64, wall_secs: Option<u64>) -> String {
    let target_offset = i64::try_from(unix_secs).ok().and_then(local_offset_secs);
    let wall_offset = match target_offset {
        Some(_) => wall_secs
            .and_then(|secs| i64::try_from(secs).ok())
            .and_then(local_offset_secs),
        None => None,
    };
    format_clock_with_offsets(unix_secs, wall_secs, target_offset, wall_offset)
}

#[must_use]
fn format_clock_with_offsets(
    unix_secs: u64,
    wall_secs: Option<u64>,
    target_offset_secs: Option<i64>,
    wall_offset_secs: Option<i64>,
) -> String {
    let Ok(unix_i64) = i64::try_from(unix_secs) else {
        return format!("{} UTC", lune_domain::flows::utc_day_clock(unix_secs));
    };
    let (target_offset, wall_offset, suffix) = match target_offset_secs {
        Some(offset) => (offset, wall_offset_secs.unwrap_or(offset), ""),
        None => (0, 0, " UTC"),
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

fn local_offset_secs(unix_secs: i64) -> Option<i64> {
    if let Ok(tz) = std::env::var("TZ") {
        let tz = tz.trim();
        if tz.is_empty() || matches!(tz, "UTC" | "UTC0" | "GMT" | "GMT0" | "Z") {
            return Some(0);
        }
        if let Some(path_spec) = tz.strip_prefix(':') {
            if path_spec.is_empty() {
                return offset_from_tz_file(Path::new(LOCALTIME_PATH), unix_secs);
            }
            return offset_from_tz_path(path_spec, unix_secs);
        }
        if let Some(offset) = parse_posix_tz_offset(tz, unix_secs) {
            return Some(offset);
        }
        return offset_from_tz_path(tz, unix_secs);
    }
    offset_from_tz_file(Path::new(LOCALTIME_PATH), unix_secs)
}

fn offset_from_tz_path(spec: &str, unix_secs: i64) -> Option<i64> {
    if spec.is_empty() {
        return None;
    }
    if spec.starts_with('/') {
        return offset_from_tz_file(Path::new(spec), unix_secs);
    }
    if let Ok(dir) = std::env::var("TZDIR")
        && !dir.is_empty()
    {
        return offset_from_tz_file(&Path::new(&dir).join(spec), unix_secs);
    }
    for dir in ZONEINFO_DIRS {
        if let Some(offset) = offset_from_tz_file(&Path::new(dir).join(spec), unix_secs) {
            return Some(offset);
        }
    }
    None
}

fn offset_from_tz_file(path: &Path, unix_secs: i64) -> Option<i64> {
    let bytes = read_tzif_bytes(path)?;
    assert!(bytes.len() <= TZIF_BYTES_MAX);
    parse_tzif_offset(&bytes, unix_secs)
}

fn read_tzif_bytes(path: &Path) -> Option<Arc<[u8]>> {
    let meta = std::fs::metadata(path).ok()?;
    let max_u64 = u64::try_from(TZIF_BYTES_MAX).expect("TZIF_BYTES_MAX fits u64");
    if !meta.is_file() || meta.len() > max_u64 {
        return None;
    }
    let stamp = meta.modified().ok().map(|modified| (modified, meta.len()));
    let cache = TZIF_CACHE.get_or_init(|| Mutex::new(None));
    if let Some(stamp) = stamp {
        let guard = cache.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(cached) = guard.as_ref()
            && cached.path == path
            && cached.stamp == Some(stamp)
        {
            return Some(Arc::clone(&cached.bytes));
        }
    }
    let file = File::open(path).ok()?;
    let opened = file.metadata().ok()?;
    if !opened.is_file() || opened.len() > max_u64 {
        return None;
    }
    let capacity = usize::try_from(opened.len())
        .unwrap_or(0)
        .min(TZIF_BYTES_MAX);
    let mut bytes = Vec::with_capacity(capacity);
    let limit = u64::try_from(TZIF_BYTES_MAX + 1).expect("TZIF_BYTES_MAX + 1 fits u64");
    file.take(limit).read_to_end(&mut bytes).ok()?;
    if bytes.len() > TZIF_BYTES_MAX {
        return None;
    }
    let shared: Arc<[u8]> = Arc::from(bytes);
    let opened_stamp = opened
        .modified()
        .ok()
        .map(|modified| (modified, opened.len()));
    let mut guard = cache.lock().unwrap_or_else(PoisonError::into_inner);
    *guard = Some(CachedTzif {
        path: path.to_path_buf(),
        stamp: opened_stamp,
        bytes: Arc::clone(&shared),
    });
    assert!(shared.len() <= TZIF_BYTES_MAX);
    Some(shared)
}

fn read_be_u32(bytes: &[u8], offset: usize) -> Option<usize> {
    let end = offset.checked_add(4)?;
    let slice: [u8; 4] = bytes.get(offset..end)?.try_into().ok()?;
    usize::try_from(u32::from_be_bytes(slice)).ok()
}

fn read_be_i32(bytes: &[u8], offset: usize) -> Option<i32> {
    let end = offset.checked_add(4)?;
    let slice: [u8; 4] = bytes.get(offset..end)?.try_into().ok()?;
    Some(i32::from_be_bytes(slice))
}

fn read_be_i64(bytes: &[u8], offset: usize) -> Option<i64> {
    let end = offset.checked_add(8)?;
    let slice: [u8; 8] = bytes.get(offset..end)?.try_into().ok()?;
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
    let end = start.checked_add(TZIF_HEADER_LEN)?;
    let header = bytes.get(start..end)?;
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
    if bytes.len() > TZIF_BYTES_MAX {
        return None;
    }
    let (version, counts) = parse_tzif_header(bytes, 0)?;
    match version {
        b'2' | b'3' | b'4' => {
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
            let data_start = v2_start.checked_add(TZIF_HEADER_LEN)?;
            parse_tzif_block(bytes, data_start, &v2_counts, TimeWidth::Bits64, unix_secs)
        }
        0 => parse_tzif_block(
            bytes,
            TZIF_HEADER_LEN,
            &counts,
            TimeWidth::Bits32,
            unix_secs,
        ),
        _ => None,
    }
}

fn parse_tzif_footer(bytes: &[u8], block_end: usize, unix_secs: i64) -> Option<i64> {
    let footer = bytes.get(block_end..)?;
    let text = std::str::from_utf8(footer).ok()?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    parse_posix_tz_offset(trimmed, unix_secs)
}

fn parse_tzif_block(
    bytes: &[u8],
    data_start: usize,
    counts: &TzifCounts,
    width: TimeWidth,
    unix_secs: i64,
) -> Option<i64> {
    if counts.typecnt == 0 || counts.timecnt > TZIF_TRANSITIONS_MAX {
        return None;
    }
    let time_bytes = width.time_bytes();
    let times_len = counts.timecnt.checked_mul(time_bytes)?;
    let types_start = data_start.checked_add(times_len)?;
    let ttinfo_start = types_start.checked_add(counts.timecnt)?;
    let ttinfo_len = counts.typecnt.checked_mul(6)?;
    let chars_start = ttinfo_start.checked_add(ttinfo_len)?;
    let block_end = chars_start
        .checked_add(counts.charcnt)?
        .checked_add(counts.leapcnt.checked_mul(width.leap_bytes())?)?
        .checked_add(counts.isstdcnt)?
        .checked_add(counts.isutcnt)?;
    if block_end > bytes.len() {
        return None;
    }

    let read_time = |index: usize| -> Option<i64> {
        assert!(index < counts.timecnt);
        let pos = data_start.checked_add(index.checked_mul(time_bytes)?)?;
        match width {
            TimeWidth::Bits64 => read_be_i64(bytes, pos),
            TimeWidth::Bits32 => read_be_i32(bytes, pos).map(i64::from),
        }
    };

    let read_utoff = |type_idx: usize| -> Option<i64> {
        if type_idx >= counts.typecnt {
            return None;
        }
        let pos = ttinfo_start.checked_add(type_idx.checked_mul(6)?)?;
        read_be_i32(bytes, pos).map(i64::from)
    };

    if counts.timecnt == 0 {
        if width == TimeWidth::Bits64
            && let Some(offset) = parse_tzif_footer(bytes, block_end, unix_secs)
        {
            return Some(offset);
        }
        return read_utoff(0);
    }

    let last_index = counts.timecnt - 1;
    let last_transition = read_time(last_index)?;
    if unix_secs >= last_transition {
        if width == TimeWidth::Bits64
            && let Some(offset) = parse_tzif_footer(bytes, block_end, unix_secs)
        {
            return Some(offset);
        }
        let type_idx = usize::from(*bytes.get(types_start.checked_add(last_index)?)?);
        return read_utoff(type_idx);
    }

    let mut lo = 0usize;
    let mut hi = counts.timecnt;
    let mut steps = 0usize;
    while lo < hi {
        assert!(steps < BINARY_SEARCH_STEPS_MAX);
        steps += 1;
        let mid = lo + (hi - lo) / 2;
        if read_time(mid)? <= unix_secs {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    assert!(lo <= counts.timecnt);
    let type_idx = if lo == 0 {
        0
    } else {
        usize::from(*bytes.get(types_start.checked_add(lo - 1)?)?)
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

fn parse_hms_offset(input: &str, hours_max: i64) -> Option<(i64, &str)> {
    assert!(hours_max > 0);
    assert!(hours_max <= RULE_HOURS_MAX);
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
    if hours > hours_max || minutes > MINUTES_MAX || seconds > SECONDS_MAX {
        return None;
    }
    let total = hours
        .checked_mul(3600)?
        .checked_add(minutes.checked_mul(60)?)?
        .checked_add(seconds)?;
    Some((total.checked_mul(sign)?, rest))
}

fn take_digits(input: &str) -> Option<(i64, &str)> {
    let len = input.bytes().take_while(u8::is_ascii_digit).count();
    if len == 0 {
        return None;
    }
    let value: i64 = input[..len].parse().ok()?;
    Some((value, &input[len..]))
}

enum DstDate {
    MonthWeekDay { month: u8, week: u8, weekday: u8 },
    JulianNoLeap { day: u16 },
    JulianZero { day: u16 },
}

struct DstRule {
    date: DstDate,
    at_secs: i64,
}

fn parse_dst_rule(input: &str) -> Option<DstRule> {
    let (date_str, time_str) = match input.split_once('/') {
        Some((date, time)) => (date, Some(time)),
        None => (input, None),
    };
    let at_secs = match time_str {
        Some(time_str) => {
            let (secs, tail) = parse_hms_offset(time_str, RULE_HOURS_MAX)?;
            if !tail.is_empty() {
                return None;
            }
            secs
        }
        None => 2 * 3600,
    };
    let date = if let Some(rest) = date_str.strip_prefix('M') {
        let (month, rest) = take_digits(rest)?;
        let rest = rest.strip_prefix('.')?;
        let (week, rest) = take_digits(rest)?;
        let rest = rest.strip_prefix('.')?;
        let (weekday, rest) = take_digits(rest)?;
        if !rest.is_empty() {
            return None;
        }
        if !(1..=12).contains(&month) || !(1..=5).contains(&week) || !(0..=6).contains(&weekday) {
            return None;
        }
        DstDate::MonthWeekDay {
            month: u8::try_from(month).ok()?,
            week: u8::try_from(week).ok()?,
            weekday: u8::try_from(weekday).ok()?,
        }
    } else if let Some(rest) = date_str.strip_prefix('J') {
        let (day, rest) = take_digits(rest)?;
        if !rest.is_empty() || !(1..=365).contains(&day) {
            return None;
        }
        DstDate::JulianNoLeap {
            day: u16::try_from(day).ok()?,
        }
    } else {
        let (day, rest) = take_digits(date_str)?;
        if !rest.is_empty() || !(0..=365).contains(&day) {
            return None;
        }
        DstDate::JulianZero {
            day: u16::try_from(day).ok()?,
        }
    };
    Some(DstRule { date, at_secs })
}

fn parse_posix_tz_offset(spec: &str, unix_secs: i64) -> Option<i64> {
    let rest = parse_tz_name(spec)?;
    let (std_raw, rest) = parse_hms_offset(rest, OFFSET_HOURS_MAX)?;
    let std_offset = std_raw.checked_neg()?;
    if rest.is_empty() {
        return Some(std_offset);
    }
    let rest = parse_tz_name(rest)?;
    let (dst_offset, rest) = if rest.starts_with(',') {
        (std_offset.checked_add(3600)?, rest)
    } else if rest.is_empty() {
        return None;
    } else {
        let (dst_raw, after) = parse_hms_offset(rest, OFFSET_HOURS_MAX)?;
        (dst_raw.checked_neg()?, after)
    };
    let rules = rest.strip_prefix(',')?;
    let (start_str, end_str) = rules.split_once(',')?;
    let start_rule = parse_dst_rule(start_str)?;
    let end_rule = parse_dst_rule(end_str)?;
    let local_std = unix_secs.checked_add(std_offset)?;
    let (year, _, _) = civil_from_days(local_std.div_euclid(DAY_SECS))?;
    if !(YEAR_MIN..=YEAR_MAX).contains(&year) {
        return None;
    }
    let dst_start = rule_transition_utc(year, &start_rule, std_offset)?;
    let dst_end = rule_transition_utc(year, &end_rule, dst_offset)?;
    let in_dst = if dst_start <= dst_end {
        unix_secs >= dst_start && unix_secs < dst_end
    } else {
        unix_secs >= dst_start || unix_secs < dst_end
    };
    Some(if in_dst { dst_offset } else { std_offset })
}

const fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn rule_transition_utc(year: i64, rule: &DstRule, active_offset: i64) -> Option<i64> {
    assert!((YEAR_MIN..=YEAR_MAX).contains(&year));
    let day_number = match rule.date {
        DstDate::MonthWeekDay {
            month,
            week,
            weekday,
        } => {
            assert!((1..=12).contains(&month));
            assert!((1..=5).contains(&week));
            assert!((0..=6).contains(&weekday));
            let month = i64::from(month);
            let month_start = days_from_civil(year, month, 1);
            let start_wday = (month_start + 4).rem_euclid(7);
            let want_wday = i64::from(weekday);
            let delta = (want_wday - start_wday).rem_euclid(7);
            let days_in_month = days_from_civil(
                if month == 12 { year + 1 } else { year },
                if month == 12 { 1 } else { month + 1 },
                1,
            ) - month_start;
            let mut day_offset = delta + i64::from(week - 1) * 7;
            if day_offset >= days_in_month {
                day_offset -= 7;
            }
            assert!((0..days_in_month).contains(&day_offset));
            month_start + day_offset
        }
        DstDate::JulianNoLeap { day } => {
            assert!((1..=365).contains(&day));
            let jan1 = days_from_civil(year, 1, 1);
            let leap_shift = i64::from(is_leap_year(year) && day >= 60);
            jan1 + i64::from(day - 1) + leap_shift
        }
        DstDate::JulianZero { day } => {
            assert!(day <= 365);
            days_from_civil(year, 1, 1) + i64::from(day)
        }
    };
    day_number
        .checked_mul(DAY_SECS)?
        .checked_add(rule.at_secs)?
        .checked_sub(active_offset)
}

fn civil_from_days(days: i64) -> Option<(i64, i64, i64)> {
    let shifted = days.checked_add(719_468)?;
    let era = shifted.div_euclid(146_097);
    let doe = shifted.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let year = yoe.checked_add(era.checked_mul(400)?)?;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 {
        year.checked_add(1)?
    } else {
        year
    };
    assert!((1..=12).contains(&month));
    assert!((1..=31).contains(&day));
    Some((year, month, day))
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    assert!((1..=12).contains(&month));
    assert!((1..=31).contains(&day));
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
    use lune_domain::flows::PauseReason;

    use super::*;

    fn tzif_header(version: u8, timecnt: u32, typecnt: u32, charcnt: u32) -> [u8; TZIF_HEADER_LEN] {
        let mut header = [0u8; TZIF_HEADER_LEN];
        header[..4].copy_from_slice(b"TZif");
        header[4] = version;
        header[32..36].copy_from_slice(&timecnt.to_be_bytes());
        header[36..40].copy_from_slice(&typecnt.to_be_bytes());
        header[40..44].copy_from_slice(&charcnt.to_be_bytes());
        header
    }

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
        assert_eq!(
            format_clock_with_offsets(same_day, Some(wall), Some(-8 * 3600), Some(-8 * 3600)),
            "15:13"
        );
        assert_eq!(
            format_clock_with_offsets(next_day, Some(wall), Some(-8 * 3600), Some(-8 * 3600)),
            "Wed 20:13"
        );
        assert_eq!(
            format_clock_with_offsets(same_day, Some(wall), None, None),
            "23:13 UTC"
        );
    }

    #[test]
    fn dst_transition_night_uses_each_timestamps_own_offset_for_same_day() {
        let wall_sat_2330_pst = days_from_civil(2026, 3, 8) * DAY_SECS + 7 * 3600 + 30 * 60;
        let target_sun_0330_pdt = days_from_civil(2026, 3, 8) * DAY_SECS + 10 * 3600 + 30 * 60;
        assert_eq!(
            format_clock_with_offsets(
                u64::try_from(target_sun_0330_pdt).unwrap(),
                Some(u64::try_from(wall_sat_2330_pst).unwrap()),
                Some(-7 * 3600),
                Some(-8 * 3600),
            ),
            "Sun 03:30"
        );
    }

    #[test]
    fn parses_posix_tz_standard_dst_and_julian_rules() {
        assert_eq!(parse_posix_tz_offset("UTC0", 1_700_000_000), Some(0));
        assert_eq!(
            parse_posix_tz_offset("IST-5:30", 1_700_000_000),
            Some(19_800)
        );
        assert_eq!(parse_posix_tz_offset("EST5EDT", 1_700_000_000), None);
        assert_eq!(parse_posix_tz_offset("UTC99:00", 1_700_000_000), None);
        assert_eq!(parse_posix_tz_offset("UTC0:60", 1_700_000_000), None);

        let winter = days_from_civil(2026, 1, 15) * DAY_SECS + 12 * 3600;
        let summer = days_from_civil(2026, 7, 15) * DAY_SECS + 12 * 3600;
        let pacific = "PST8PDT,M3.2.0,M11.1.0";
        assert_eq!(parse_posix_tz_offset(pacific, winter), Some(-8 * 3600));
        assert_eq!(parse_posix_tz_offset(pacific, summer), Some(-7 * 3600));

        let julian_noleap = "FOO0BAR-1,J60/2,J300/2";
        let leap_feb28 = days_from_civil(2024, 2, 28) * DAY_SECS + 12 * 3600;
        let leap_feb29 = days_from_civil(2024, 2, 29) * DAY_SECS + 12 * 3600;
        let leap_mar01_after = days_from_civil(2024, 3, 1) * DAY_SECS + 3 * 3600;
        assert_eq!(parse_posix_tz_offset(julian_noleap, leap_feb28), Some(0));
        assert_eq!(parse_posix_tz_offset(julian_noleap, leap_feb29), Some(0));
        assert_eq!(
            parse_posix_tz_offset(julian_noleap, leap_mar01_after),
            Some(3600)
        );

        let permanent_dst = "EST5EDT,0/0,J365/25";
        assert_eq!(
            parse_posix_tz_offset(permanent_dst, winter),
            Some(-4 * 3600)
        );
        assert_eq!(
            parse_posix_tz_offset(permanent_dst, summer),
            Some(-4 * 3600)
        );

        assert_eq!(
            parse_posix_tz_offset("CET-1CEST,M3.5.0,M10.5.0/3", i64::MAX),
            None
        );
        assert_eq!(
            parse_posix_tz_offset("PST8PDT,M3.2.0,M11.1.0", i64::MAX),
            None
        );
        assert_eq!(
            parse_posix_tz_offset("PST8PDT,M3.2.0,M11.1.0", i64::MIN),
            None
        );
    }

    #[test]
    fn parses_tzif_v2_v4_transitions_and_zero_transition_footer() {
        for version in *b"234" {
            let mut bytes = Vec::new();
            for _ in 0..2 {
                bytes.extend_from_slice(&tzif_header(version, 0, 1, 4));
                bytes.extend_from_slice(&(-18_000_i32).to_be_bytes());
                bytes.push(0);
                bytes.push(0);
                bytes.extend_from_slice(b"EST\0");
            }
            assert_eq!(parse_tzif_offset(&bytes, 1_700_000_000), Some(-18_000));
            bytes.extend_from_slice(b"\nEST5EDT,M3.2.0,M11.1.0\n");
            let summer = days_from_civil(2026, 7, 15) * DAY_SECS + 12 * 3600;
            assert_eq!(parse_tzif_offset(&bytes, summer), Some(-14_400));
        }

        let mut bad_version = Vec::new();
        bad_version.extend_from_slice(&tzif_header(b'9', 0, 1, 4));
        bad_version.extend_from_slice(&0_i32.to_be_bytes());
        bad_version.push(0);
        bad_version.push(0);
        bad_version.extend_from_slice(b"UTC\0");
        assert_eq!(parse_tzif_offset(&bad_version, 1_700_000_000), None);

        let mut with_transitions = Vec::new();
        with_transitions.extend_from_slice(&tzif_header(b'2', 0, 1, 4));
        with_transitions.extend_from_slice(&0_i32.to_be_bytes());
        with_transitions.push(0);
        with_transitions.push(0);
        with_transitions.extend_from_slice(b"UTC\0");
        with_transitions.extend_from_slice(&tzif_header(b'2', 3, 2, 8));
        for ts in [1_000_i64, 2_000, 3_000] {
            with_transitions.extend_from_slice(&ts.to_be_bytes());
        }
        with_transitions.extend_from_slice(&[1, 0, 1]);
        with_transitions.extend_from_slice(&(-18_000_i32).to_be_bytes());
        with_transitions.extend_from_slice(&[0, 0]);
        with_transitions.extend_from_slice(&(-14_400_i32).to_be_bytes());
        with_transitions.extend_from_slice(&[1, 4]);
        with_transitions.extend_from_slice(b"EST\0EDT\0");
        assert_eq!(parse_tzif_offset(&with_transitions, 500), Some(-18_000));
        assert_eq!(parse_tzif_offset(&with_transitions, 1_000), Some(-14_400));
        assert_eq!(parse_tzif_offset(&with_transitions, 1_999), Some(-14_400));
        assert_eq!(parse_tzif_offset(&with_transitions, 2_000), Some(-18_000));
        assert_eq!(parse_tzif_offset(&with_transitions, 3_000), Some(-14_400));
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

    #[test]
    fn read_tzif_bytes_rejects_oversized_files_and_caches_valid_ones() {
        let dir = tempfile::tempdir().unwrap();
        let huge = dir.path().join("huge");
        std::fs::write(&huge, vec![0u8; TZIF_BYTES_MAX + 1]).unwrap();
        assert!(read_tzif_bytes(&huge).is_none());

        let small = dir.path().join("small");
        let mut bytes = Vec::new();
        for _ in 0..2 {
            bytes.extend_from_slice(&tzif_header(b'2', 0, 1, 4));
            bytes.extend_from_slice(&(-18_000_i32).to_be_bytes());
            bytes.push(0);
            bytes.push(0);
            bytes.extend_from_slice(b"EST\0");
        }
        std::fs::write(&small, &bytes).unwrap();
        let first = read_tzif_bytes(&small).unwrap();
        let second = read_tzif_bytes(&small).unwrap();
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(offset_from_tz_file(&small, 1_700_000_000), Some(-18_000));
    }
}

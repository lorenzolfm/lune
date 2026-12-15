use std::env;
use std::fs::File;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

const SECONDS_PER_MINUTE: i64 = 60;
const SECONDS_PER_HOUR: i64 = 60 * SECONDS_PER_MINUTE;
const SECONDS_PER_DAY: i64 = 24 * SECONDS_PER_HOUR;

const TZIF_BYTES_MAX: usize = 512 * 1024;
const TZIF_HEADER_BYTES: usize = 44;
const TZIF_MAX_TRANSITIONS: usize = 65_536;
const TZIF_MAX_TYPES: usize = 4096;

const OFFSET_SECS_MAX: i64 = 18 * SECONDS_PER_HOUR;

const _: () = assert!(TZIF_BYTES_MAX > TZIF_HEADER_BYTES);
const _: () = assert!(TZIF_MAX_TRANSITIONS > 0);
const _: () = assert!(TZIF_MAX_TYPES > 0);
const _: () = assert!(OFFSET_SECS_MAX > 0);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct LocalDate {
    pub year: i32,
    pub month: u8,
    pub day: u8,
}

impl LocalDate {
    #[must_use]
    pub fn from_days_since_epoch(days: i64) -> LocalDate {
        // Howard Hinnant's civil_from_days algorithm (valid for negative & positive dates).
        let shifted = days + 719_468;
        let era = shifted.div_euclid(146_097);
        let day_of_era = shifted.rem_euclid(146_097);
        let year_of_era =
            (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
        let year = year_of_era + era * 400;
        let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
        let month_prime = (5 * day_of_year + 2) / 153;
        let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
        let month = if month_prime < 10 {
            month_prime + 3
        } else {
            month_prime - 9
        };
        let year = year + i64::from(month <= 2);
        let year = i32::try_from(year).unwrap_or(i32::MAX);
        let month = u8::try_from(month).expect("month fits u8");
        let day = u8::try_from(day).expect("day fits u8");
        assert!((1..=12).contains(&month));
        assert!((1..=31).contains(&day));
        LocalDate { year, month, day }
    }

    #[must_use]
    pub fn days_since_epoch(self) -> i64 {
        assert!((1..=12).contains(&self.month));
        assert!((1..=31).contains(&self.day));
        let year = i64::from(self.year) - i64::from(self.month <= 2);
        let era = year.div_euclid(400);
        let year_of_era = year.rem_euclid(400);
        let month = i64::from(self.month);
        let day = i64::from(self.day);
        let month_prime = if month > 2 { month - 3 } else { month + 9 };
        let day_of_year = (153 * month_prime + 2) / 5 + day - 1;
        let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
        era * 146_097 + day_of_era - 719_468
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct TimeOfDay {
    pub hour: u8,
    pub minute: u8,
}

impl TimeOfDay {
    #[must_use]
    pub const fn new(hour: u8, minute: u8) -> Option<TimeOfDay> {
        if hour < 24 && minute < 60 {
            Some(TimeOfDay { hour, minute })
        } else {
            None
        }
    }

    #[must_use]
    pub const fn minutes_since_midnight(self) -> u16 {
        (self.hour as u16) * 60 + (self.minute as u16)
    }

    #[must_use]
    pub const fn seconds_since_midnight(self) -> i64 {
        (self.hour as i64) * SECONDS_PER_HOUR + (self.minute as i64) * SECONDS_PER_MINUTE
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct LocalDateTime {
    pub date: LocalDate,
    pub time: TimeOfDay,
    pub second: u8,
}

impl LocalDateTime {
    #[must_use]
    pub fn from_unix_with_offset(unix_secs: i64, offset_secs: i64) -> LocalDateTime {
        let local_secs = unix_secs.saturating_add(offset_secs);
        let days = local_secs.div_euclid(SECONDS_PER_DAY);
        let of_day = local_secs.rem_euclid(SECONDS_PER_DAY);
        let hour = u8::try_from(of_day / SECONDS_PER_HOUR).expect("hour < 24");
        let minute =
            u8::try_from((of_day % SECONDS_PER_HOUR) / SECONDS_PER_MINUTE).expect("minute < 60");
        let second = u8::try_from(of_day % SECONDS_PER_MINUTE).expect("second < 60");
        assert!(hour < 24 && minute < 60 && second < 60);
        LocalDateTime {
            date: LocalDate::from_days_since_epoch(days),
            time: TimeOfDay { hour, minute },
            second,
        }
    }

    #[must_use]
    pub fn seconds_since_midnight(self) -> i64 {
        self.time.seconds_since_midnight() + i64::from(self.second)
    }
}

#[must_use]
pub fn local_now(at: SystemTime) -> LocalDateTime {
    let unix_secs = system_time_to_unix_secs(at);
    let offset = local_offset_secs(unix_secs);
    LocalDateTime::from_unix_with_offset(unix_secs, offset)
}

#[must_use]
pub fn system_time_to_unix_secs(at: SystemTime) -> i64 {
    match at.duration_since(UNIX_EPOCH) {
        Ok(since) => i64::try_from(since.as_secs()).unwrap_or(i64::MAX),
        Err(before) => {
            let secs = i64::try_from(before.duration().as_secs()).unwrap_or(i64::MAX);
            secs.saturating_neg()
        }
    }
}

#[must_use]
pub fn unix_secs_to_system_time(unix_secs: i64) -> SystemTime {
    if unix_secs >= 0 {
        UNIX_EPOCH + Duration::from_secs(unix_secs.cast_unsigned())
    } else {
        UNIX_EPOCH
            .checked_sub(Duration::from_secs(unix_secs.unsigned_abs()))
            .unwrap_or(UNIX_EPOCH)
    }
}

#[must_use]
pub fn local_offset_secs(unix_secs: i64) -> i64 {
    if let Ok(tz) = env::var("TZ") {
        let trimmed = tz.trim();
        if !trimmed.is_empty() {
            if let Some(offset) = offset_from_tz_env(trimmed, unix_secs) {
                return offset;
            }
            return 0;
        }
    }
    offset_from_tzif_file(Path::new("/etc/localtime"), unix_secs).unwrap_or(0)
}

fn offset_from_tz_env(tz: &str, unix_secs: i64) -> Option<i64> {
    if tz.eq_ignore_ascii_case("UTC") || tz.eq_ignore_ascii_case("GMT") {
        return Some(0);
    }
    let path_spec = tz.strip_prefix(':').unwrap_or(tz);
    if path_spec.starts_with('/') {
        return offset_from_tzif_file(Path::new(path_spec), unix_secs);
    }
    if let Some(offset) = parse_posix_tz_fixed_offset(tz) {
        return Some(offset);
    }
    if !path_spec.contains("..") {
        let candidates = [
            env::var_os("TZDIR").map(|dir| PathBuf::from(dir).join(path_spec)),
            Some(PathBuf::from("/usr/share/zoneinfo").join(path_spec)),
            Some(PathBuf::from("/etc/zoneinfo").join(path_spec)),
        ];
        for candidate in candidates.into_iter().flatten() {
            if let Some(offset) = offset_from_tzif_file(&candidate, unix_secs) {
                return Some(offset);
            }
        }
    }
    None
}

fn offset_from_tzif_file(path: &Path, unix_secs: i64) -> Option<i64> {
    let file = File::open(path).ok()?;
    let limit = u64::try_from(TZIF_BYTES_MAX).expect("TZIF_BYTES_MAX fits u64");
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() > TZIF_BYTES_MAX {
        return None;
    }
    parse_tzif_offset(&bytes, unix_secs)
}

pub(crate) fn parse_tzif_offset(bytes: &[u8], unix_secs: i64) -> Option<i64> {
    if bytes.len() < TZIF_HEADER_BYTES || &bytes[0..4] != b"TZif" {
        return None;
    }
    let version = bytes[4];
    let v1 = read_header(bytes, 0)?;
    let v1_data_len = v1.data_len(4)?;
    let v2_offset = TZIF_HEADER_BYTES.checked_add(v1_data_len)?;
    if matches!(version, b'2' | b'3' | b'4')
        && v2_offset
            .checked_add(TZIF_HEADER_BYTES)
            .is_some_and(|end| end <= bytes.len())
        && &bytes[v2_offset..v2_offset + 4] == b"TZif"
    {
        let v2 = read_header(bytes, v2_offset)?;
        let data_start = v2_offset + TZIF_HEADER_BYTES;
        return resolve_block(bytes, data_start, v2, 8, unix_secs);
    }
    resolve_block(bytes, TZIF_HEADER_BYTES, v1, 4, unix_secs)
}

#[derive(Clone, Copy)]
struct TzifHeader {
    isutcnt: usize,
    isstdcnt: usize,
    leapcnt: usize,
    timecnt: usize,
    typecnt: usize,
    charcnt: usize,
}

impl TzifHeader {
    fn data_len(self, time_size: usize) -> Option<usize> {
        let transitions = self.timecnt.checked_mul(time_size)?;
        let type_indices = self.timecnt;
        let ttinfos = self.typecnt.checked_mul(6)?;
        let leaps = self.leapcnt.checked_mul(time_size.checked_add(4)?)?;
        transitions
            .checked_add(type_indices)?
            .checked_add(ttinfos)?
            .checked_add(self.charcnt)?
            .checked_add(leaps)?
            .checked_add(self.isstdcnt)?
            .checked_add(self.isutcnt)
    }
}

fn read_be_u32(bytes: &[u8], at: usize) -> Option<usize> {
    let slice: [u8; 4] = bytes.get(at..at + 4)?.try_into().ok()?;
    usize::try_from(u32::from_be_bytes(slice)).ok()
}

fn read_header(bytes: &[u8], offset: usize) -> Option<TzifHeader> {
    if bytes.get(offset..offset + 4) != Some(b"TZif") {
        return None;
    }
    let header = TzifHeader {
        isutcnt: read_be_u32(bytes, offset + 20)?,
        isstdcnt: read_be_u32(bytes, offset + 24)?,
        leapcnt: read_be_u32(bytes, offset + 28)?,
        timecnt: read_be_u32(bytes, offset + 32)?,
        typecnt: read_be_u32(bytes, offset + 36)?,
        charcnt: read_be_u32(bytes, offset + 40)?,
    };
    if header.typecnt == 0
        || header.typecnt > TZIF_MAX_TYPES
        || header.timecnt > TZIF_MAX_TRANSITIONS
    {
        return None;
    }
    Some(header)
}

fn resolve_block(
    bytes: &[u8],
    data_start: usize,
    header: TzifHeader,
    time_size: usize,
    unix_secs: i64,
) -> Option<i64> {
    let data_len = header.data_len(time_size)?;
    let data_end = data_start.checked_add(data_len)?;
    if data_end > bytes.len() {
        return None;
    }
    let trans_end = data_start.checked_add(header.timecnt.checked_mul(time_size)?)?;
    let idx_end = trans_end.checked_add(header.timecnt)?;
    let ttinfo_end = idx_end.checked_add(header.typecnt.checked_mul(6)?)?;
    assert!(ttinfo_end <= data_end);

    let read_time = |i: usize| -> Option<i64> {
        let at = data_start + i * time_size;
        if time_size == 8 {
            let raw: [u8; 8] = bytes.get(at..at + 8)?.try_into().ok()?;
            Some(i64::from_be_bytes(raw))
        } else {
            let raw: [u8; 4] = bytes.get(at..at + 4)?.try_into().ok()?;
            Some(i64::from(i32::from_be_bytes(raw)))
        }
    };
    let read_ttinfo = |type_idx: usize| -> Option<(i64, bool)> {
        if type_idx >= header.typecnt {
            return None;
        }
        let at = idx_end + type_idx * 6;
        let utoff_raw: [u8; 4] = bytes.get(at..at + 4)?.try_into().ok()?;
        let utoff = i64::from(i32::from_be_bytes(utoff_raw));
        let is_dst = *bytes.get(at + 4)? != 0;
        if utoff.abs() > OFFSET_SECS_MAX {
            return None;
        }
        Some((utoff, is_dst))
    };

    if header.timecnt == 0 {
        return read_ttinfo(0).map(|(utoff, _)| utoff);
    }

    // Binary search for the rightmost transition <= unix_secs.
    let mut lo = 0usize;
    let mut hi = header.timecnt;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if read_time(mid)? <= unix_secs {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }

    if lo == 0 {
        for type_idx in 0..header.typecnt {
            let (utoff, is_dst) = read_ttinfo(type_idx)?;
            if !is_dst {
                return Some(utoff);
            }
        }
        return read_ttinfo(0).map(|(utoff, _)| utoff);
    }

    if lo == header.timecnt
        && time_size == 8
        && let Some(footer_offset) = parse_tzif_footer_offset(&bytes[data_end..])
    {
        return Some(footer_offset);
    }

    let type_idx = usize::from(*bytes.get(trans_end + lo - 1)?);
    read_ttinfo(type_idx).map(|(utoff, _)| utoff)
}

fn parse_tzif_footer_offset(tail: &[u8]) -> Option<i64> {
    let rest = tail.strip_prefix(b"\n")?;
    let end = rest.iter().position(|&b| b == b'\n')?;
    let line = std::str::from_utf8(&rest[..end]).ok()?.trim();
    if line.is_empty() {
        return None;
    }
    // Only apply simple fixed-offset footers (no DST transition rule after comma);
    // for DST rules, fall back to the last transition in the v2 table (which extends to 2038+).
    if line.contains(',') {
        return None;
    }
    parse_posix_tz_fixed_offset(line)
}

pub(crate) fn parse_posix_tz_fixed_offset(spec: &str) -> Option<i64> {
    let bytes = spec.as_bytes();
    let mut i = 0usize;
    if bytes.get(i) == Some(&b'<') {
        i += 1;
        let start = i;
        while i < bytes.len() && bytes[i] != b'>' {
            i += 1;
        }
        if i == start || i >= bytes.len() {
            return None;
        }
        i += 1;
    } else {
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
            i += 1;
        }
        if i - start < 3 {
            return None;
        }
    }
    if i >= bytes.len() {
        return None;
    }
    // POSIX TZ sign convention: positive sign means WEST of UTC (negative UTC offset).
    let west = match bytes[i] {
        b'+' => {
            i += 1;
            true
        }
        b'-' => {
            i += 1;
            false
        }
        b'0'..=b'9' => true,
        _ => return None,
    };
    let (hours, next) = parse_digits(bytes, i, 1..=2)?;
    i = next;
    let mut minutes = 0i64;
    let mut seconds = 0i64;
    if bytes.get(i) == Some(&b':') {
        let (m, next) = parse_digits(bytes, i + 1, 2..=2)?;
        if m >= 60 {
            return None;
        }
        minutes = m;
        i = next;
        if bytes.get(i) == Some(&b':') {
            let (s, next) = parse_digits(bytes, i + 1, 2..=2)?;
            if s >= 60 {
                return None;
            }
            seconds = s;
            i = next;
        }
    }
    // If anything follows (such as DST rules), do not pretend it is a fixed offset.
    if i != bytes.len() {
        return None;
    }
    let total = hours * SECONDS_PER_HOUR + minutes * SECONDS_PER_MINUTE + seconds;
    if total > OFFSET_SECS_MAX {
        return None;
    }
    Some(if west { -total } else { total })
}

fn parse_digits(
    bytes: &[u8],
    start: usize,
    len_range: std::ops::RangeInclusive<usize>,
) -> Option<(i64, usize)> {
    let mut i = start;
    let mut value = 0i64;
    while i < bytes.len() && bytes[i].is_ascii_digit() && i - start < *len_range.end() {
        value = value * 10 + i64::from(bytes[i] - b'0');
        i += 1;
    }
    let count = i - start;
    if !len_range.contains(&count) {
        return None;
    }
    Some((value, i))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_date_round_trips_across_leap_years_and_centuries() {
        let cases = [
            (
                0,
                LocalDate {
                    year: 1970,
                    month: 1,
                    day: 1,
                },
            ),
            (
                11_016,
                LocalDate {
                    year: 2000,
                    month: 2,
                    day: 29,
                },
            ),
            (
                11_017,
                LocalDate {
                    year: 2000,
                    month: 3,
                    day: 1,
                },
            ),
            (
                20_088,
                LocalDate {
                    year: 2024,
                    month: 12,
                    day: 31,
                },
            ),
            (
                20_801,
                LocalDate {
                    year: 2026,
                    month: 12,
                    day: 14,
                },
            ),
            (
                47_541,
                LocalDate {
                    year: 2100,
                    month: 3,
                    day: 1,
                },
            ),
            (
                -1,
                LocalDate {
                    year: 1969,
                    month: 12,
                    day: 31,
                },
            ),
        ];
        for (days, date) in cases {
            assert_eq!(LocalDate::from_days_since_epoch(days), date, "{days}");
            assert_eq!(date.days_since_epoch(), days, "{date:?}");
        }
    }

    #[test]
    fn unix_with_offset_shifts_date_across_midnight_both_ways() {
        // 2026-12-15 01:00:00 UTC -> 2026-12-14 22:00:00 at -03:00
        let utc_secs = LocalDate {
            year: 2026,
            month: 12,
            day: 15,
        }
        .days_since_epoch()
            * SECONDS_PER_DAY
            + SECONDS_PER_HOUR;
        let sao_paulo = LocalDateTime::from_unix_with_offset(utc_secs, -3 * SECONDS_PER_HOUR);
        assert_eq!(
            sao_paulo,
            LocalDateTime {
                date: LocalDate {
                    year: 2026,
                    month: 12,
                    day: 14
                },
                time: TimeOfDay {
                    hour: 22,
                    minute: 0
                },
                second: 0,
            }
        );

        // 2026-12-14 22:30:00 UTC -> 2026-12-15 07:30:00 at +09:00
        let utc_evening = LocalDate {
            year: 2026,
            month: 12,
            day: 14,
        }
        .days_since_epoch()
            * SECONDS_PER_DAY
            + 22 * SECONDS_PER_HOUR
            + 30 * SECONDS_PER_MINUTE;
        let tokyo = LocalDateTime::from_unix_with_offset(utc_evening, 9 * SECONDS_PER_HOUR);
        assert_eq!(
            tokyo,
            LocalDateTime {
                date: LocalDate {
                    year: 2026,
                    month: 12,
                    day: 15
                },
                time: TimeOfDay {
                    hour: 7,
                    minute: 30
                },
                second: 0,
            }
        );
    }

    #[test]
    fn parses_fixed_posix_tz_offsets_and_rejects_dst_or_malformed() {
        assert_eq!(parse_posix_tz_fixed_offset("UTC0"), Some(0));
        assert_eq!(parse_posix_tz_fixed_offset("BRT3"), Some(-3 * 3600));
        assert_eq!(parse_posix_tz_fixed_offset("<-03>3"), Some(-3 * 3600));
        assert_eq!(parse_posix_tz_fixed_offset("<+09>-9"), Some(9 * 3600));
        assert_eq!(
            parse_posix_tz_fixed_offset("IST-5:30"),
            Some(5 * 3600 + 30 * 60)
        );
        assert_eq!(parse_posix_tz_fixed_offset("EST5EDT,M3.2.0,M11.1.0"), None);
        assert_eq!(parse_posix_tz_fixed_offset("America/Sao_Paulo"), None);
    }

    #[test]
    fn parses_synthetic_tzif_v2_transitions() {
        // Build a minimal valid TZif v2 file: empty v1 block, v2 block with 2 transitions.
        let mut buf = Vec::new();
        let push_header = |out: &mut Vec<u8>, timecnt: u32, typecnt: u32| {
            out.extend_from_slice(b"TZif2");
            out.extend_from_slice(&[0u8; 15]);
            out.extend_from_slice(&0u32.to_be_bytes()); // isutcnt
            out.extend_from_slice(&0u32.to_be_bytes()); // isstdcnt
            out.extend_from_slice(&0u32.to_be_bytes()); // leapcnt
            out.extend_from_slice(&timecnt.to_be_bytes());
            out.extend_from_slice(&typecnt.to_be_bytes());
            out.extend_from_slice(&0u32.to_be_bytes()); // charcnt
        };
        // v1: 0 transitions, 1 type (+0)
        push_header(&mut buf, 0, 1);
        buf.extend_from_slice(&0i32.to_be_bytes());
        buf.extend_from_slice(&[0, 0]);
        // v2: 2 transitions at t=1000 (-10800) and t=2000 (-7200)
        push_header(&mut buf, 2, 2);
        buf.extend_from_slice(&1000i64.to_be_bytes());
        buf.extend_from_slice(&2000i64.to_be_bytes());
        buf.extend_from_slice(&[0u8, 1u8]);
        // type 0: -3h standard
        buf.extend_from_slice(&(-10_800i32).to_be_bytes());
        buf.extend_from_slice(&[0, 0]);
        // type 1: -2h dst
        buf.extend_from_slice(&(-7_200i32).to_be_bytes());
        buf.extend_from_slice(&[1, 0]);
        buf.extend_from_slice(b"\n<-03>3\n");

        assert_eq!(parse_tzif_offset(&buf, 500), Some(-10_800));
        assert_eq!(parse_tzif_offset(&buf, 1000), Some(-10_800));
        assert_eq!(parse_tzif_offset(&buf, 1999), Some(-10_800));
        // Past last transition, fixed footer <-03>3 applies (-10800).
        assert_eq!(parse_tzif_offset(&buf, 2500), Some(-10_800));
    }

    #[test]
    fn real_etc_localtime_parses_when_present() {
        let path = Path::new("/etc/localtime");
        if path.exists() {
            let offset = offset_from_tzif_file(path, 1_765_000_000);
            assert!(offset.is_some(), "/etc/localtime should parse");
        }
    }
}

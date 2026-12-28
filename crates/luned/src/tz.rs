use std::env;
use std::fs::{self, File};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rustix::fs::{Mode, OFlags};
use serde::{Deserialize, Serialize};

use crate::stamp::FileStamp;

const SECONDS_PER_MINUTE: i64 = 60;
const SECONDS_PER_HOUR: i64 = 60 * SECONDS_PER_MINUTE;
const SECONDS_PER_DAY: i64 = 24 * SECONDS_PER_HOUR;
const EPOCH_THURSDAY: i64 = 4;

const LOCALTIME_PATH: &str = "/etc/localtime";
const ZONEINFO_DIRS: [&str; 3] = [
    "/usr/share/zoneinfo",
    "/etc/zoneinfo",
    "/var/db/timezone/zoneinfo",
];

const TZIF_BYTES_MAX: usize = 512 * 1024;
const TZIF_HEADER_BYTES: usize = 44;
const TZIF_MAX_TRANSITIONS: usize = 65_536;
const TZIF_MAX_TYPES: usize = 4096;
const POSIX_TZ_BYTES_MAX: usize = 256;

const OFFSET_SECS_MAX: i64 = 18 * SECONDS_PER_HOUR;
const RULE_TIME_HOURS_MAX: i64 = 167;
const DEFAULT_RULE_TIME_SECS: i64 = 2 * SECONDS_PER_HOUR;

const _: () = assert!(TZIF_BYTES_MAX > TZIF_HEADER_BYTES);
const _: () = assert!(TZIF_MAX_TRANSITIONS > 0);
const _: () = assert!(TZIF_MAX_TYPES > 0);
const _: () = assert!(POSIX_TZ_BYTES_MAX > 0);
const _: () = assert!(OFFSET_SECS_MAX > 0);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "RawLocalDate")]
pub struct LocalDate {
    year: i32,
    month: u8,
    day: u8,
}

#[derive(Deserialize)]
struct RawLocalDate {
    year: i32,
    month: u8,
    day: u8,
}

impl TryFrom<RawLocalDate> for LocalDate {
    type Error = String;

    fn try_from(raw: RawLocalDate) -> Result<Self, Self::Error> {
        LocalDate::new(raw.year, raw.month, raw.day).ok_or_else(|| {
            format!(
                "invalid calendar date {:04}-{:02}-{:02}",
                raw.year, raw.month, raw.day
            )
        })
    }
}

#[must_use]
const fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

#[must_use]
const fn days_in_month(year: i32, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

impl LocalDate {
    #[must_use]
    pub const fn new(year: i32, month: u8, day: u8) -> Option<LocalDate> {
        if month < 1 || month > 12 {
            return None;
        }
        let max_day = days_in_month(year, month);
        if day < 1 || day > max_day {
            return None;
        }
        Some(LocalDate { year, month, day })
    }

    #[must_use]
    pub const fn year(self) -> i32 {
        self.year
    }

    #[must_use]
    pub const fn month(self) -> u8 {
        self.month
    }

    #[must_use]
    pub const fn day(self) -> u8 {
        self.day
    }

    #[must_use]
    fn try_from_days_since_epoch(days: i64) -> Option<LocalDate> {
        let shifted = days.checked_add(719_468)?;
        let era = shifted.div_euclid(146_097);
        let day_of_era = shifted.rem_euclid(146_097);
        let year_of_era =
            (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
        let year = era.checked_mul(400)?.checked_add(year_of_era)?;
        let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
        let month_prime = (5 * day_of_year + 2) / 153;
        let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
        let month = if month_prime < 10 {
            month_prime + 3
        } else {
            month_prime - 9
        };
        let year = year.checked_add(i64::from(month <= 2))?;
        let year = i32::try_from(year).ok()?;
        let month = u8::try_from(month).ok()?;
        let day = u8::try_from(day).ok()?;
        LocalDate::new(year, month, day)
    }

    #[must_use]
    pub fn from_days_since_epoch(days: i64) -> LocalDate {
        let shifted = days.saturating_add(719_468);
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
        let year = i32::try_from(year.clamp(i64::from(i32::MIN), i64::from(i32::MAX)))
            .expect("clamped year fits i32");
        let month = u8::try_from(month).expect("month fits u8");
        let day = u8::try_from(day).expect("day fits u8");
        let date = LocalDate::new(year, month, day).expect("civil_from_days yields valid date");
        assert!((1..=12).contains(&date.month));
        assert!((1..=days_in_month(date.year, date.month)).contains(&date.day));
        date
    }

    #[must_use]
    pub fn days_since_epoch(self) -> i64 {
        assert!((1..=12).contains(&self.month));
        assert!((1..=days_in_month(self.year, self.month)).contains(&self.day));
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

    #[must_use]
    pub fn weekday(self) -> u8 {
        let dow = (self.days_since_epoch() + EPOCH_THURSDAY).rem_euclid(7);
        u8::try_from(dow).expect("weekday fits u8")
    }

    #[must_use]
    pub fn next_day(self) -> LocalDate {
        LocalDate::from_days_since_epoch(self.days_since_epoch().saturating_add(1))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TimeOfDay {
    hour: u8,
    minute: u8,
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
    pub const fn hour(self) -> u8 {
        self.hour
    }

    #[must_use]
    pub const fn minute(self) -> u8 {
        self.minute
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
        let time = TimeOfDay::new(hour, minute).expect("valid time of day");
        assert!(second < 60);
        LocalDateTime {
            date: LocalDate::from_days_since_epoch(days),
            time,
            second,
        }
    }

    #[must_use]
    pub fn seconds_since_midnight(self) -> i64 {
        assert!(self.second < 60);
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
        UNIX_EPOCH
            .checked_add(Duration::from_secs(unix_secs.cast_unsigned()))
            .unwrap_or(UNIX_EPOCH)
    } else {
        UNIX_EPOCH
            .checked_sub(Duration::from_secs(unix_secs.unsigned_abs()))
            .unwrap_or(UNIX_EPOCH)
    }
}

#[derive(Clone, Copy)]
struct RelativeZone<'a>(&'a str);

impl<'a> RelativeZone<'a> {
    fn parse(raw: &'a str) -> Option<Self> {
        if raw.is_empty()
            || raw.len() > POSIX_TZ_BYTES_MAX
            || raw.starts_with('/')
            || raw.starts_with(':')
            || raw.contains('\\')
            || raw.contains("..")
            || raw.chars().any(char::is_control)
        {
            return None;
        }
        Some(Self(raw))
    }

    const fn as_str(self) -> &'a str {
        self.0
    }
}

enum TzEnvSpec<'a> {
    Utc,
    Localtime,
    AbsoluteFile(&'a Path),
    ZoneinfoFile(RelativeZone<'a>),
    PosixOrZoneinfo(&'a str),
    Invalid,
}

impl<'a> TzEnvSpec<'a> {
    fn parse(tz_env: Option<&'a str>) -> Self {
        let Some(raw) = tz_env else {
            return Self::Localtime;
        };
        let tz = raw.trim();
        if tz.is_empty()
            || tz.eq_ignore_ascii_case("UTC")
            || tz.eq_ignore_ascii_case("GMT")
            || tz.eq_ignore_ascii_case("Z")
        {
            return Self::Utc;
        }
        if tz.chars().any(char::is_control) {
            return Self::Invalid;
        }
        if let Some(path_spec) = tz.strip_prefix(':') {
            if path_spec.is_empty() {
                return Self::Localtime;
            }
            if path_spec.starts_with('/') {
                return Self::AbsoluteFile(Path::new(path_spec));
            }
            return match RelativeZone::parse(path_spec) {
                Some(zone) => Self::ZoneinfoFile(zone),
                None => Self::Invalid,
            };
        }
        if tz.starts_with('/') {
            return Self::AbsoluteFile(Path::new(tz));
        }
        Self::PosixOrZoneinfo(tz)
    }
}

#[must_use]
pub fn try_local_offset_secs(unix_secs: i64) -> Option<i64> {
    try_local_offset_secs_with(
        env::var("TZ").ok().as_deref(),
        Path::new(LOCALTIME_PATH),
        unix_secs,
    )
}

fn try_local_offset_secs_with(
    tz_env: Option<&str>,
    localtime: &Path,
    unix_secs: i64,
) -> Option<i64> {
    match TzEnvSpec::parse(tz_env) {
        TzEnvSpec::Utc => Some(0),
        TzEnvSpec::Localtime => offset_from_tzif_file(localtime, unix_secs),
        TzEnvSpec::AbsoluteFile(path) => offset_from_tzif_file(path, unix_secs),
        TzEnvSpec::ZoneinfoFile(zone) => offset_from_zoneinfo_dirs(zone, unix_secs),
        TzEnvSpec::PosixOrZoneinfo(spec) => {
            if let Some(offset) = parse_posix_tz_offset(spec, unix_secs) {
                return Some(offset);
            }
            let zone = RelativeZone::parse(spec)?;
            offset_from_zoneinfo_dirs(zone, unix_secs)
        }
        TzEnvSpec::Invalid => None,
    }
}

#[must_use]
pub fn local_offset_secs(unix_secs: i64) -> i64 {
    try_local_offset_secs(unix_secs).unwrap_or(0)
}

#[must_use]
pub fn offset_secs_for_zone(zone: &str, unix_secs: i64) -> Option<i64> {
    let trimmed = zone.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("local") {
        return Some(local_offset_secs(unix_secs));
    }
    let safe = RelativeZone::parse(trimmed)?;
    offset_from_zone_name(safe, unix_secs)
}

#[must_use]
pub fn local_at_in_zone(zone: &str, unix_secs: i64) -> Option<LocalDateTime> {
    let offset = offset_secs_for_zone(zone, unix_secs)?;
    Some(LocalDateTime::from_unix_with_offset(unix_secs, offset))
}

#[must_use]
pub fn format_in_zone(at: SystemTime, zone: &str) -> String {
    let unix_secs = system_time_to_unix_secs(at);
    let offset_secs = offset_secs_for_zone(zone, unix_secs).unwrap_or(0);
    format_unix_with_offset(unix_secs, offset_secs)
}

#[must_use]
fn format_unix_with_offset(unix_secs: i64, offset_secs: i64) -> String {
    let local = LocalDateTime::from_unix_with_offset(unix_secs, offset_secs);
    let sign = if offset_secs < 0 { '-' } else { '+' };
    let abs_secs = offset_secs.unsigned_abs();
    let offset_hours = abs_secs / 3600;
    let offset_minutes = (abs_secs % 3600) / 60;
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}{}{:02}:{:02}",
        local.date.year(),
        local.date.month(),
        local.date.day(),
        local.time.hour(),
        local.time.minute(),
        local.second,
        sign,
        offset_hours,
        offset_minutes,
    )
}

pub fn validate_zone(zone: &str) -> Result<(), String> {
    if zone.chars().any(char::is_control) {
        return Err(format!("invalid timezone `{zone}`"));
    }
    let trimmed = zone.trim();
    if trimmed.is_empty() {
        return Err("timezone is blank".to_owned());
    }
    if trimmed.len() > POSIX_TZ_BYTES_MAX {
        return Err(format!("timezone exceeds {POSIX_TZ_BYTES_MAX} bytes"));
    }
    if !is_safe_zone_name(trimmed) {
        return Err(format!("invalid timezone `{trimmed}`"));
    }
    offset_secs_for_zone(trimmed, 0)
        .map(|_| ())
        .ok_or_else(|| format!("unknown timezone `{trimmed}`"))
}

fn is_safe_zone_name(trimmed: &str) -> bool {
    RelativeZone::parse(trimmed).is_some()
}

#[must_use]
pub fn local_to_unix_secs_in_zone(zone: &str, date: LocalDate, time: TimeOfDay) -> Option<i64> {
    let naive_unix = date
        .days_since_epoch()
        .checked_mul(SECONDS_PER_DAY)?
        .checked_add(time.seconds_since_midnight())?;
    let probe_offsets = [
        offset_secs_for_zone(zone, naive_unix.saturating_sub(SECONDS_PER_DAY))?,
        offset_secs_for_zone(zone, naive_unix)?,
        offset_secs_for_zone(zone, naive_unix.saturating_add(SECONDS_PER_DAY))?,
    ];
    let mut best: Option<i64> = None;
    for offset in probe_offsets {
        let candidate = naive_unix.saturating_sub(offset);
        let actual_offset = offset_secs_for_zone(zone, candidate)?;
        let local = LocalDateTime::from_unix_with_offset(candidate, actual_offset);
        if local.date == date && local.time == time && local.second == 0 {
            best = Some(best.map_or(candidate, |prev| prev.min(candidate)));
        }
    }
    if let Some(chosen) = best {
        let verified_offset = offset_secs_for_zone(zone, chosen).expect("zone offset exists");
        let verified = LocalDateTime::from_unix_with_offset(chosen, verified_offset);
        assert_eq!(verified.date, date);
        assert_eq!(verified.time, time);
    }
    best
}

fn offset_from_zoneinfo_dirs(zone: RelativeZone<'_>, unix_secs: i64) -> Option<i64> {
    let tzdir = env::var_os("TZDIR")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from);
    offset_from_zoneinfo_dirs_in(zone, tzdir.as_deref(), &ZONEINFO_DIRS, unix_secs)
}

fn offset_from_zoneinfo_dirs_in(
    zone: RelativeZone<'_>,
    tzdir: Option<&Path>,
    dirs: &[&str],
    unix_secs: i64,
) -> Option<i64> {
    let rel = zone.as_str();
    if let Some(dir) = tzdir
        && let Some(offset) = offset_from_tzif_file(&dir.join(rel), unix_secs)
    {
        return Some(offset);
    }
    for dir in dirs {
        if let Some(offset) = offset_from_tzif_file(&Path::new(dir).join(rel), unix_secs) {
            return Some(offset);
        }
    }
    None
}

fn offset_from_zone_name(zone: RelativeZone<'_>, unix_secs: i64) -> Option<i64> {
    let tz = zone.as_str();
    if tz.eq_ignore_ascii_case("UTC") || tz.eq_ignore_ascii_case("GMT") {
        return Some(0);
    }
    if let Some(offset) = parse_posix_tz_offset(tz, unix_secs) {
        return Some(offset);
    }
    offset_from_zoneinfo_dirs(zone, unix_secs)
}

struct CachedTzif {
    path: PathBuf,
    meta: FileStamp,
    bytes: Vec<u8>,
}

struct TzifCache {
    entry: Option<CachedTzif>,
}

enum CacheLookup {
    Hit(Option<i64>),
    Miss,
}

impl TzifCache {
    const fn new() -> Self {
        Self { entry: None }
    }

    fn lookup(&self, path: &Path, meta: &FileStamp, unix_secs: i64) -> CacheLookup {
        let Some(cached) = self.entry.as_ref() else {
            return CacheLookup::Miss;
        };
        if cached.path == path && cached.meta == *meta {
            CacheLookup::Hit(parse_tzif_offset(&cached.bytes, unix_secs))
        } else {
            CacheLookup::Miss
        }
    }

    fn store(&mut self, path: PathBuf, meta: FileStamp, bytes: Vec<u8>) {
        self.entry = Some(CachedTzif { path, meta, bytes });
    }
}

static TZIF_CACHE: Mutex<TzifCache> = Mutex::new(TzifCache::new());

fn offset_from_tzif_file(path: &Path, unix_secs: i64) -> Option<i64> {
    offset_from_tzif_file_with_cache(&TZIF_CACHE, path, unix_secs).0
}

fn offset_from_tzif_file_with_cache(
    cache: &Mutex<TzifCache>,
    path: &Path,
    unix_secs: i64,
) -> (Option<i64>, bool) {
    let Ok(meta) = fs::metadata(path) else {
        return (None, false);
    };
    if !meta.is_file() {
        return (None, false);
    }
    let limit = u64::try_from(TZIF_BYTES_MAX).expect("TZIF_BYTES_MAX fits u64");
    if meta.len() > limit {
        return (None, false);
    }
    let stamp = FileStamp::of(&meta);
    {
        let guard = cache.lock().unwrap_or_else(PoisonError::into_inner);
        if let CacheLookup::Hit(offset) = guard.lookup(path, &stamp, unix_secs) {
            return (offset, false);
        }
    }
    let flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let Ok(fd) = rustix::fs::open(path, flags, Mode::empty()) else {
        return (None, false);
    };
    let file = File::from(fd);
    let Ok(file_meta) = file.metadata() else {
        return (None, true);
    };
    if !file_meta.is_file() {
        return (None, true);
    }
    let mut bytes = Vec::new();
    if file.take(limit + 1).read_to_end(&mut bytes).is_err() {
        return (None, true);
    }
    if bytes.len() > TZIF_BYTES_MAX {
        return (None, true);
    }
    let offset = parse_tzif_offset(&bytes, unix_secs);
    let file_stamp = FileStamp::of(&file_meta);
    let mut guard = cache.lock().unwrap_or_else(PoisonError::into_inner);
    guard.store(path.to_path_buf(), file_stamp, bytes);
    (offset, true)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TzifVersion {
    V1,
    V2Plus(u8),
}

impl TzifVersion {
    const fn parse(byte: u8) -> Option<Self> {
        match byte {
            0 => Some(Self::V1),
            b'2' | b'3' | b'4' => Some(Self::V2Plus(byte)),
            _ => None,
        }
    }
}

pub(crate) fn parse_tzif_offset(bytes: &[u8], unix_secs: i64) -> Option<i64> {
    if bytes.len() < TZIF_HEADER_BYTES || &bytes[0..4] != b"TZif" {
        return None;
    }
    let version = TzifVersion::parse(bytes[4])?;
    let v1 = read_header(bytes, 0)?;
    match version {
        TzifVersion::V1 => resolve_block(bytes, TZIF_HEADER_BYTES, v1, 4, unix_secs),
        TzifVersion::V2Plus(expected) => {
            let v1_data_len = v1.data_len(4)?;
            let v2_offset = TZIF_HEADER_BYTES.checked_add(v1_data_len)?;
            if v2_offset.checked_add(4).and_then(|i| bytes.get(i)) != Some(&expected) {
                return None;
            }
            let v2 = read_header(bytes, v2_offset)?;
            let data_start = v2_offset.checked_add(TZIF_HEADER_BYTES)?;
            resolve_block(bytes, data_start, v2, 8, unix_secs)
        }
    }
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
    assert!(time_size == 4 || time_size == 8);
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
        if time_size == 8
            && let Some(footer_offset) = parse_tzif_footer_offset(&bytes[data_end..], unix_secs)
        {
            return Some(footer_offset);
        }
        return read_ttinfo(0).map(|(utoff, _)| utoff);
    }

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
        && let Some(footer_offset) = parse_tzif_footer_offset(&bytes[data_end..], unix_secs)
    {
        return Some(footer_offset);
    }

    let type_idx = usize::from(*bytes.get(trans_end + lo - 1)?);
    read_ttinfo(type_idx).map(|(utoff, _)| utoff)
}

fn parse_tzif_footer_offset(tail: &[u8], unix_secs: i64) -> Option<i64> {
    let rest = tail.strip_prefix(b"\n")?;
    let end = rest.iter().position(|&b| b == b'\n')?;
    let line = std::str::from_utf8(&rest[..end]).ok()?.trim();
    if line.is_empty() {
        return None;
    }
    parse_posix_tz_offset(line, unix_secs)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RuleDate {
    JulianNoLeap(u16),
    JulianZeroBased(u16),
    MonthWeekDay { month: u8, week: u8, day: u8 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TransitionRule {
    date: RuleDate,
    time_secs: i64,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum TransitionKind {
    End,
    Start,
}

impl TransitionRule {
    fn unix_secs_for_year(self, year: i32, offset_before_secs: i64) -> Option<i64> {
        let days = match self.date {
            RuleDate::JulianNoLeap(n) => {
                assert!((1..=365).contains(&n));
                let jan1 = LocalDate::new(year, 1, 1)
                    .expect("Jan 1 is valid")
                    .days_since_epoch();
                let zero_based = if is_leap_year(year) && n >= 60 {
                    i64::from(n)
                } else {
                    i64::from(n - 1)
                };
                jan1.checked_add(zero_based)?
            }
            RuleDate::JulianZeroBased(n) => {
                assert!(n <= 365);
                let jan1 = LocalDate::new(year, 1, 1)
                    .expect("Jan 1 is valid")
                    .days_since_epoch();
                jan1.checked_add(i64::from(n))?
            }
            RuleDate::MonthWeekDay { month, week, day } => {
                assert!((1..=12).contains(&month));
                assert!((1..=5).contains(&week));
                assert!(day <= 6);
                let first = LocalDate::new(year, month, 1)
                    .expect("day 1 is valid")
                    .days_since_epoch();
                let first_dow = (first + EPOCH_THURSDAY).rem_euclid(7);
                let shift = (i64::from(day) - first_dow).rem_euclid(7);
                let mut dom = 1 + shift + i64::from(week - 1) * 7;
                let max_day = i64::from(days_in_month(year, month));
                if dom > max_day {
                    dom -= 7;
                }
                assert!((1..=max_day).contains(&dom));
                first.checked_add(dom - 1)?
            }
        };
        days.checked_mul(SECONDS_PER_DAY)?
            .checked_add(self.time_secs)?
            .checked_sub(offset_before_secs)
    }
}

pub(crate) fn parse_posix_tz_offset(spec: &str, unix_secs: i64) -> Option<i64> {
    if spec.is_empty() || spec.len() > POSIX_TZ_BYTES_MAX {
        return None;
    }
    let bytes = spec.as_bytes();
    let i = skip_tz_name(bytes, 0)?;
    let (std_offset, i) = parse_posix_offset(bytes, i)?;
    if i == bytes.len() {
        return Some(std_offset);
    }
    let i = skip_tz_name(bytes, i)?;
    let (dst_offset, i) = if i < bytes.len() && bytes[i] != b',' {
        parse_posix_offset(bytes, i)?
    } else {
        let candidate = std_offset.checked_add(SECONDS_PER_HOUR)?;
        if candidate.abs() > OFFSET_SECS_MAX {
            return None;
        }
        (candidate, i)
    };
    if bytes.get(i) != Some(&b',') {
        return None;
    }
    let (start_rule, i) = parse_transition_rule(bytes, i + 1)?;
    if bytes.get(i) != Some(&b',') {
        return None;
    }
    let (end_rule, i) = parse_transition_rule(bytes, i + 1)?;
    if i != bytes.len() {
        return None;
    }

    let year = LocalDate::try_from_days_since_epoch(unix_secs.div_euclid(SECONDS_PER_DAY))?.year();
    let prev_year = year.checked_sub(1)?;
    let next_year = year.checked_add(1)?;
    let mut transitions = [
        (
            start_rule.unix_secs_for_year(prev_year, std_offset)?,
            TransitionKind::Start,
            dst_offset,
        ),
        (
            end_rule.unix_secs_for_year(prev_year, dst_offset)?,
            TransitionKind::End,
            std_offset,
        ),
        (
            start_rule.unix_secs_for_year(year, std_offset)?,
            TransitionKind::Start,
            dst_offset,
        ),
        (
            end_rule.unix_secs_for_year(year, dst_offset)?,
            TransitionKind::End,
            std_offset,
        ),
        (
            start_rule.unix_secs_for_year(next_year, std_offset)?,
            TransitionKind::Start,
            dst_offset,
        ),
        (
            end_rule.unix_secs_for_year(next_year, dst_offset)?,
            TransitionKind::End,
            std_offset,
        ),
    ];
    transitions.sort_unstable_by_key(|&(at, kind, _)| (at, kind));
    let mut active = match transitions[0].1 {
        TransitionKind::Start => std_offset,
        TransitionKind::End => dst_offset,
    };
    for &(at, _, offset) in &transitions {
        if at <= unix_secs {
            active = offset;
        } else {
            break;
        }
    }
    Some(active)
}

fn skip_tz_name(bytes: &[u8], mut i: usize) -> Option<usize> {
    if bytes.get(i) == Some(&b'<') {
        i += 1;
        let start = i;
        while i < bytes.len() && bytes[i] != b'>' {
            i += 1;
        }
        if i == start || i >= bytes.len() {
            return None;
        }
        Some(i + 1)
    } else {
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
            i += 1;
        }
        if i - start < 3 {
            return None;
        }
        Some(i)
    }
}

fn parse_posix_offset(bytes: &[u8], mut i: usize) -> Option<(i64, usize)> {
    if i >= bytes.len() {
        return None;
    }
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
    let total = hours * SECONDS_PER_HOUR + minutes * SECONDS_PER_MINUTE + seconds;
    if total > OFFSET_SECS_MAX {
        return None;
    }
    Some((if west { -total } else { total }, i))
}

fn parse_transition_rule(bytes: &[u8], mut i: usize) -> Option<(TransitionRule, usize)> {
    let date = match *bytes.get(i)? {
        b'M' => {
            let (month, next) = parse_digits(bytes, i + 1, 1..=2)?;
            if bytes.get(next) != Some(&b'.') {
                return None;
            }
            let (week, next) = parse_digits(bytes, next + 1, 1..=1)?;
            if bytes.get(next) != Some(&b'.') {
                return None;
            }
            let (day, next) = parse_digits(bytes, next + 1, 1..=1)?;
            if !(1..=12).contains(&month) || !(1..=5).contains(&week) || !(0..=6).contains(&day) {
                return None;
            }
            i = next;
            RuleDate::MonthWeekDay {
                month: u8::try_from(month).ok()?,
                week: u8::try_from(week).ok()?,
                day: u8::try_from(day).ok()?,
            }
        }
        b'J' => {
            let (n, next) = parse_digits(bytes, i + 1, 1..=3)?;
            if !(1..=365).contains(&n) {
                return None;
            }
            i = next;
            RuleDate::JulianNoLeap(u16::try_from(n).ok()?)
        }
        b'0'..=b'9' => {
            let (n, next) = parse_digits(bytes, i, 1..=3)?;
            if !(0..=365).contains(&n) {
                return None;
            }
            i = next;
            RuleDate::JulianZeroBased(u16::try_from(n).ok()?)
        }
        _ => return None,
    };

    let time_secs = if bytes.get(i) == Some(&b'/') {
        let (secs, next) = parse_rule_time(bytes, i + 1)?;
        i = next;
        secs
    } else {
        DEFAULT_RULE_TIME_SECS
    };

    Some((TransitionRule { date, time_secs }, i))
}

fn parse_rule_time(bytes: &[u8], mut i: usize) -> Option<(i64, usize)> {
    let negative = match *bytes.get(i)? {
        b'-' => {
            i += 1;
            true
        }
        b'+' => {
            i += 1;
            false
        }
        b'0'..=b'9' => false,
        _ => return None,
    };
    let (hours, next) = parse_digits(bytes, i, 1..=3)?;
    if hours > RULE_TIME_HOURS_MAX {
        return None;
    }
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
    let total = hours * SECONDS_PER_HOUR + minutes * SECONDS_PER_MINUTE + seconds;
    Some((if negative { -total } else { total }, i))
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

    fn date(year: i32, month: u8, day: u8) -> LocalDate {
        LocalDate::new(year, month, day).unwrap()
    }

    fn utc(year: i32, month: u8, day: u8, hour: u8, minute: u8, second: u8) -> i64 {
        date(year, month, day).days_since_epoch() * SECONDS_PER_DAY
            + i64::from(hour) * SECONDS_PER_HOUR
            + i64::from(minute) * SECONDS_PER_MINUTE
            + i64::from(second)
    }

    #[test]
    fn rejects_invalid_calendar_dates_in_constructor_and_serde() {
        assert!(LocalDate::new(2024, 2, 29).is_some());
        assert!(LocalDate::new(2025, 2, 29).is_none());
        assert!(LocalDate::new(2026, 0, 1).is_none());
        assert!(LocalDate::new(2026, 13, 1).is_none());
        assert!(LocalDate::new(2026, 4, 31).is_none());
        assert!(serde_json::from_str::<LocalDate>(r#"{"year":2026,"month":2,"day":30}"#).is_err());
        assert!(serde_json::from_str::<LocalDate>(r#"{"year":2026,"month":0,"day":1}"#).is_err());
        assert_eq!(
            serde_json::from_str::<LocalDate>(r#"{"year":2026,"month":12,"day":15}"#).unwrap(),
            date(2026, 12, 15)
        );
    }

    #[test]
    fn civil_date_round_trips_across_leap_years_and_centuries() {
        let cases = [
            (0, date(1970, 1, 1)),
            (11_016, date(2000, 2, 29)),
            (11_017, date(2000, 3, 1)),
            (20_088, date(2024, 12, 31)),
            (20_801, date(2026, 12, 14)),
            (47_541, date(2100, 3, 1)),
            (-1, date(1969, 12, 31)),
        ];
        for (days, expected) in cases {
            assert_eq!(LocalDate::from_days_since_epoch(days), expected, "{days}");
            assert_eq!(expected.days_since_epoch(), days, "{expected:?}");
        }
    }

    #[test]
    fn unix_with_offset_shifts_date_across_midnight_both_ways() {
        let utc_secs = utc(2026, 12, 15, 1, 0, 0);
        let sao_paulo = LocalDateTime::from_unix_with_offset(utc_secs, -3 * SECONDS_PER_HOUR);
        assert_eq!(
            sao_paulo,
            LocalDateTime {
                date: date(2026, 12, 14),
                time: TimeOfDay::new(22, 0).unwrap(),
                second: 0,
            }
        );

        let utc_evening = utc(2026, 12, 14, 22, 30, 0);
        let tokyo = LocalDateTime::from_unix_with_offset(utc_evening, 9 * SECONDS_PER_HOUR);
        assert_eq!(
            tokyo,
            LocalDateTime {
                date: date(2026, 12, 15),
                time: TimeOfDay::new(7, 30).unwrap(),
                second: 0,
            }
        );
    }

    #[test]
    fn parses_fixed_and_dst_posix_tz_offsets_across_hemispheres() {
        let summer_2026 = utc(2026, 7, 15, 12, 0, 0);
        let winter_2026 = utc(2026, 1, 15, 12, 0, 0);

        assert_eq!(parse_posix_tz_offset("UTC0", winter_2026), Some(0));
        assert_eq!(parse_posix_tz_offset("BRT3", winter_2026), Some(-3 * 3600));
        assert_eq!(
            parse_posix_tz_offset("<-03>3", winter_2026),
            Some(-3 * 3600)
        );
        assert_eq!(
            parse_posix_tz_offset("<+09>-9", winter_2026),
            Some(9 * 3600)
        );
        assert_eq!(
            parse_posix_tz_offset("IST-5:30", winter_2026),
            Some(5 * 3600 + 30 * 60)
        );
        assert_eq!(
            parse_posix_tz_offset("America/Sao_Paulo", winter_2026),
            None
        );

        let ny = "EST5EDT,M3.2.0,M11.1.0";
        assert_eq!(parse_posix_tz_offset(ny, winter_2026), Some(-5 * 3600));
        assert_eq!(parse_posix_tz_offset(ny, summer_2026), Some(-4 * 3600));
        assert_eq!(
            parse_posix_tz_offset(ny, utc(2026, 3, 8, 6, 59, 59)),
            Some(-5 * 3600)
        );
        assert_eq!(
            parse_posix_tz_offset(ny, utc(2026, 3, 8, 7, 0, 0)),
            Some(-4 * 3600)
        );
        assert_eq!(
            parse_posix_tz_offset(ny, utc(2026, 11, 1, 5, 59, 59)),
            Some(-4 * 3600)
        );
        assert_eq!(
            parse_posix_tz_offset(ny, utc(2026, 11, 1, 6, 0, 0)),
            Some(-5 * 3600)
        );

        let london = "GMT0BST,M3.5.0/1,M10.5.0";
        assert_eq!(parse_posix_tz_offset(london, winter_2026), Some(0));
        assert_eq!(parse_posix_tz_offset(london, summer_2026), Some(3600));

        let sydney = "AEST-10AEDT,M10.1.0,M4.1.0/3";
        assert_eq!(parse_posix_tz_offset(sydney, winter_2026), Some(11 * 3600));
        assert_eq!(parse_posix_tz_offset(sydney, summer_2026), Some(10 * 3600));
    }

    #[test]
    fn parses_synthetic_slim_tzif_v2_with_dst_footer_and_empty_transitions() {
        let build_tzif = |transitions: &[(i64, u8)], footer: &[u8]| -> Vec<u8> {
            let mut buf = Vec::new();
            let push_header = |out: &mut Vec<u8>, timecnt: u32, typecnt: u32| {
                let isutcnt = 0u32;
                let isstdcnt = 0u32;
                let leapcnt = 0u32;
                let charcnt = 0u32;
                out.extend_from_slice(b"TZif2");
                out.extend_from_slice(&[0u8; 15]);
                out.extend_from_slice(&isutcnt.to_be_bytes());
                out.extend_from_slice(&isstdcnt.to_be_bytes());
                out.extend_from_slice(&leapcnt.to_be_bytes());
                out.extend_from_slice(&timecnt.to_be_bytes());
                out.extend_from_slice(&typecnt.to_be_bytes());
                out.extend_from_slice(&charcnt.to_be_bytes());
            };
            push_header(&mut buf, 0, 1);
            buf.extend_from_slice(&0i32.to_be_bytes());
            buf.extend_from_slice(&[0, 0]);
            push_header(&mut buf, u32::try_from(transitions.len()).unwrap(), 2);
            for &(t, _) in transitions {
                buf.extend_from_slice(&t.to_be_bytes());
            }
            for &(_, ty) in transitions {
                buf.push(ty);
            }
            buf.extend_from_slice(&(-18_000i32).to_be_bytes());
            buf.extend_from_slice(&[0, 0]);
            buf.extend_from_slice(&(-14_400i32).to_be_bytes());
            buf.extend_from_slice(&[1, 0]);
            buf.extend_from_slice(footer);
            buf
        };

        let slim_ny = build_tzif(&[(1_194_156_000, 0)], b"\nEST5EDT,M3.2.0,M11.1.0\n");
        assert_eq!(
            parse_tzif_offset(&slim_ny, utc(2026, 7, 15, 12, 0, 0)),
            Some(-4 * 3600)
        );
        assert_eq!(
            parse_tzif_offset(&slim_ny, utc(2026, 1, 15, 12, 0, 0)),
            Some(-5 * 3600)
        );

        let zero_trans = build_tzif(&[], b"\nEST5EDT,M3.2.0,M11.1.0\n");
        assert_eq!(
            parse_tzif_offset(&zero_trans, utc(2026, 7, 15, 12, 0, 0)),
            Some(-4 * 3600)
        );
    }

    #[test]
    fn real_etc_localtime_parses_when_present() {
        let path = Path::new("/etc/localtime");
        if path.exists() {
            let cache = Mutex::new(TzifCache::new());
            let (first, loaded_first) =
                offset_from_tzif_file_with_cache(&cache, path, 1_765_000_000);
            assert!(first.is_some(), "/etc/localtime should parse");
            assert!(loaded_first);
            let (second, loaded_second) =
                offset_from_tzif_file_with_cache(&cache, path, 1_765_000_000);
            assert_eq!(second, first);
            assert!(!loaded_second);
        }
    }

    #[test]
    fn tzif_cache_reuses_unchanged_file_and_invalidates_on_metadata_change() {
        let build_fixed_tzif = |offset_secs: i32, footer: &[u8]| -> Vec<u8> {
            let mut buf = Vec::new();
            let push_header = |out: &mut Vec<u8>, timecnt: u32, typecnt: u32| {
                out.extend_from_slice(b"TZif2");
                out.extend_from_slice(&[0u8; 15]);
                out.extend_from_slice(&0u32.to_be_bytes());
                out.extend_from_slice(&0u32.to_be_bytes());
                out.extend_from_slice(&0u32.to_be_bytes());
                out.extend_from_slice(&timecnt.to_be_bytes());
                out.extend_from_slice(&typecnt.to_be_bytes());
                out.extend_from_slice(&0u32.to_be_bytes());
            };
            push_header(&mut buf, 0, 1);
            buf.extend_from_slice(&offset_secs.to_be_bytes());
            buf.extend_from_slice(&[0, 0]);
            push_header(&mut buf, 0, 1);
            buf.extend_from_slice(&offset_secs.to_be_bytes());
            buf.extend_from_slice(&[0, 0]);
            buf.extend_from_slice(footer);
            buf
        };

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("localtime");
        let ts = utc(2026, 7, 15, 12, 0, 0);
        fs::write(&path, build_fixed_tzif(-18_000, b"\nEST5\n")).unwrap();

        let cache = Mutex::new(TzifCache::new());
        assert_eq!(
            offset_from_tzif_file_with_cache(&cache, &path, ts),
            (Some(-5 * 3600), true)
        );
        assert_eq!(
            offset_from_tzif_file_with_cache(&cache, &path, ts),
            (Some(-5 * 3600), false)
        );

        let replacement = dir.path().join("replacement");
        fs::write(&replacement, build_fixed_tzif(32_400, b"\nJST-9\n")).unwrap();
        fs::rename(&replacement, &path).unwrap();
        assert_eq!(
            offset_from_tzif_file_with_cache(&cache, &path, ts),
            (Some(9 * 3600), true)
        );
        assert_eq!(
            offset_from_tzif_file_with_cache(&cache, &path, ts),
            (Some(9 * 3600), false)
        );

        fs::write(&path, build_fixed_tzif(-10_800, b"\n<-03>3\n")).unwrap();
        assert_eq!(
            offset_from_tzif_file_with_cache(&cache, &path, ts),
            (Some(-3 * 3600), true)
        );

        let file = File::options().write(true).open(&path).unwrap();
        let shifted = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        file.set_modified(shifted).unwrap();
        drop(file);
        assert_eq!(
            offset_from_tzif_file_with_cache(&cache, &path, ts),
            (Some(-3 * 3600), true)
        );
        assert_eq!(
            offset_from_tzif_file_with_cache(&cache, &path, ts),
            (Some(-3 * 3600), false)
        );

        crate::stamp::rewritten_with_its_old_times(
            &path,
            &build_fixed_tzif(-14_400, b"\n<-04>4\n"),
        );
        assert_eq!(
            offset_from_tzif_file_with_cache(&cache, &path, ts),
            (Some(-4 * 3600), true)
        );

        let other = dir.path().join("other");
        fs::write(&other, build_fixed_tzif(3600, b"\nCET-1\n")).unwrap();
        assert_eq!(
            offset_from_tzif_file_with_cache(&cache, &other, ts),
            (Some(3600), true)
        );
        assert_eq!(
            offset_from_tzif_file_with_cache(&cache, &path, ts),
            (Some(-4 * 3600), true)
        );
    }

    #[test]
    fn validate_zone_rejects_arbitrary_paths_and_accepts_named_zones() {
        assert!(validate_zone("local").is_ok());
        assert!(validate_zone("UTC").is_ok());
        assert!(validate_zone("GMT").is_ok());
        assert!(validate_zone("EST5EDT,M3.2.0,M11.1.0").is_ok());

        for bad in [
            "",
            "   ",
            "/etc/localtime",
            ":/etc/localtime",
            ":UTC",
            "../etc/localtime",
            "America\\New_York",
            "UTC\n",
            "UTC\0",
        ] {
            assert!(validate_zone(bad).is_err(), "accepted bad zone {bad:?}");
            if !bad.trim().is_empty() && !bad.chars().any(char::is_control) {
                assert_eq!(offset_secs_for_zone(bad, 0), None);
            }
        }
        assert_eq!(offset_secs_for_zone("UT\nC", 0), None);
        assert_eq!(offset_secs_for_zone("UTC\0", 0), None);
    }

    #[test]
    fn format_in_zone_renders_explicit_numeric_offsets() {
        let winter = unix_secs_to_system_time(1_768_485_600);
        assert_eq!(format_in_zone(winter, "UTC"), "2026-01-15T14:00:00+00:00");
        assert_eq!(
            format_in_zone(winter, "EST5EDT,M3.2.0,M11.1.0"),
            "2026-01-15T09:00:00-05:00"
        );
        assert_eq!(
            format_in_zone(winter, "IST-5:30"),
            "2026-01-15T19:30:00+05:30"
        );
        assert_eq!(
            format_in_zone(winter, "Invalid/Zone"),
            "2026-01-15T14:00:00+00:00"
        );
    }

    fn build_fixed_tzif(offset_secs: i32, footer: &[u8]) -> Vec<u8> {
        let mut buf = Vec::new();
        let push_header = |out: &mut Vec<u8>, timecnt: u32, typecnt: u32| {
            out.extend_from_slice(b"TZif2");
            out.extend_from_slice(&[0u8; 15]);
            out.extend_from_slice(&0u32.to_be_bytes());
            out.extend_from_slice(&0u32.to_be_bytes());
            out.extend_from_slice(&0u32.to_be_bytes());
            out.extend_from_slice(&timecnt.to_be_bytes());
            out.extend_from_slice(&typecnt.to_be_bytes());
            out.extend_from_slice(&0u32.to_be_bytes());
        };
        push_header(&mut buf, 0, 1);
        buf.extend_from_slice(&offset_secs.to_be_bytes());
        buf.extend_from_slice(&[0, 0]);
        push_header(&mut buf, 0, 1);
        buf.extend_from_slice(&offset_secs.to_be_bytes());
        buf.extend_from_slice(&[0, 0]);
        buf.extend_from_slice(footer);
        buf
    }

    #[test]
    fn try_local_offset_secs_handles_z_colon_and_unresolved_zones() {
        let dir = tempfile::tempdir().unwrap();
        let localtime = dir.path().join("localtime");
        let missing = dir.path().join("missing");
        let ts = utc(2026, 7, 15, 12, 0, 0);
        fs::write(&localtime, build_fixed_tzif(-18_000, b"\nEST5\n")).unwrap();

        assert_eq!(try_local_offset_secs_with(Some("Z"), &missing, ts), Some(0));
        assert_eq!(try_local_offset_secs_with(Some("z"), &missing, ts), Some(0));
        assert_eq!(
            try_local_offset_secs_with(Some("UTC"), &missing, ts),
            Some(0)
        );
        assert_eq!(
            try_local_offset_secs_with(Some("UTC0"), &missing, ts),
            Some(0)
        );
        assert_eq!(
            try_local_offset_secs_with(Some(":"), &localtime, ts),
            Some(-5 * 3600)
        );
        assert_eq!(try_local_offset_secs_with(Some(":"), &missing, ts), None);
        assert_eq!(
            try_local_offset_secs_with(None, &localtime, ts),
            Some(-5 * 3600)
        );
        assert_eq!(try_local_offset_secs_with(None, &missing, ts), None);
        assert_eq!(
            try_local_offset_secs_with(Some(""), &localtime, ts),
            Some(0)
        );
        assert_eq!(try_local_offset_secs_with(Some(""), &missing, ts), Some(0));
        assert_eq!(
            try_local_offset_secs_with(Some("   "), &localtime, ts),
            Some(0)
        );
        assert_eq!(
            try_local_offset_secs_with(Some(":../localtime"), &localtime, ts),
            None
        );
        assert_eq!(
            try_local_offset_secs_with(Some("UT\nC"), &localtime, ts),
            None
        );
        assert_eq!(
            try_local_offset_secs_with(Some("Invalid/Zone"), &localtime, ts),
            None
        );
        assert_eq!(
            local_offset_secs(ts),
            try_local_offset_secs(ts).unwrap_or(0)
        );
    }

    #[test]
    fn zoneinfo_search_includes_macos_dir_and_respects_order() {
        assert_eq!(
            ZONEINFO_DIRS,
            [
                "/usr/share/zoneinfo",
                "/etc/zoneinfo",
                "/var/db/timezone/zoneinfo",
            ]
        );

        let dir = tempfile::tempdir().unwrap();
        let tzdir = dir.path().join("tzdir");
        let first = dir.path().join("first");
        let second = dir.path().join("second");
        let third = dir.path().join("third");
        fs::create_dir_all(third.join("Test")).unwrap();
        let ts = utc(2026, 7, 15, 12, 0, 0);
        fs::write(
            third.join("Test/Zone"),
            build_fixed_tzif(32_400, b"\nJST-9\n"),
        )
        .unwrap();

        let search = [
            first.to_str().unwrap(),
            second.to_str().unwrap(),
            third.to_str().unwrap(),
        ];
        let zone = RelativeZone::parse("Test/Zone").unwrap();
        assert_eq!(
            offset_from_zoneinfo_dirs_in(zone, Some(&tzdir), &search, ts),
            Some(9 * 3600)
        );

        fs::create_dir_all(tzdir.join("Test")).unwrap();
        fs::write(
            tzdir.join("Test/Zone"),
            build_fixed_tzif(-10_800, b"\n<-03>3\n"),
        )
        .unwrap();
        assert_eq!(
            offset_from_zoneinfo_dirs_in(zone, Some(&tzdir), &search, ts),
            Some(-3 * 3600)
        );
    }

    #[test]
    fn parse_tzif_rejects_unknown_versions_and_truncated_v2_blocks() {
        let mut v1 = Vec::new();
        v1.extend_from_slice(b"TZif\0");
        v1.extend_from_slice(&[0u8; 15]);
        v1.extend_from_slice(&0u32.to_be_bytes());
        v1.extend_from_slice(&0u32.to_be_bytes());
        v1.extend_from_slice(&0u32.to_be_bytes());
        v1.extend_from_slice(&0u32.to_be_bytes());
        v1.extend_from_slice(&1u32.to_be_bytes());
        v1.extend_from_slice(&0u32.to_be_bytes());
        v1.extend_from_slice(&(-18_000i32).to_be_bytes());
        v1.extend_from_slice(&[0, 0]);
        assert_eq!(
            parse_tzif_offset(&v1, utc(2026, 1, 15, 12, 0, 0)),
            Some(-18_000)
        );

        let mut bad_version = v1.clone();
        bad_version[4] = b'9';
        assert_eq!(
            parse_tzif_offset(&bad_version, utc(2026, 1, 15, 12, 0, 0)),
            None
        );

        let mut truncated_v2 = v1.clone();
        truncated_v2[4] = b'2';
        assert_eq!(
            parse_tzif_offset(&truncated_v2, utc(2026, 1, 15, 12, 0, 0)),
            None
        );

        let mut mismatched_v2 = build_fixed_tzif(-18_000, b"\nEST5\n");
        let v2_start = TZIF_HEADER_BYTES + 6;
        mismatched_v2[v2_start + 4] = b'3';
        assert_eq!(
            parse_tzif_offset(&mismatched_v2, utc(2026, 1, 15, 12, 0, 0)),
            None
        );
    }

    #[test]
    fn parse_posix_tz_handles_permanent_dst_julian_leap_and_extreme_timestamps() {
        let permanent_dst = "EST5EDT,0/0,J365/25";
        assert_eq!(
            parse_posix_tz_offset(permanent_dst, utc(2026, 1, 1, 4, 59, 59)),
            Some(-4 * 3600)
        );
        assert_eq!(
            parse_posix_tz_offset(permanent_dst, utc(2026, 1, 1, 5, 0, 0)),
            Some(-4 * 3600)
        );
        assert_eq!(
            parse_posix_tz_offset(permanent_dst, utc(2026, 7, 15, 12, 0, 0)),
            Some(-4 * 3600)
        );
        assert_eq!(
            parse_posix_tz_offset(permanent_dst, utc(2024, 1, 1, 5, 0, 0)),
            Some(-4 * 3600)
        );
        assert_eq!(
            parse_posix_tz_offset(permanent_dst, utc(2024, 2, 29, 12, 0, 0)),
            Some(-4 * 3600)
        );

        let julian_noleap = "FOO0BAR-1,J60/2,J300/2";
        assert_eq!(
            parse_posix_tz_offset(julian_noleap, utc(2024, 2, 28, 12, 0, 0)),
            Some(0)
        );
        assert_eq!(
            parse_posix_tz_offset(julian_noleap, utc(2024, 2, 29, 12, 0, 0)),
            Some(0)
        );
        assert_eq!(
            parse_posix_tz_offset(julian_noleap, utc(2024, 3, 1, 3, 0, 0)),
            Some(3600)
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
}

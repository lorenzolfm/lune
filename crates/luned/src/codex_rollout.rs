use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, ErrorKind, Read as _, Seek as _, SeekFrom};
use std::num::NonZeroU64;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use lune_protocol::telemetry::{
    AgentTelemetry, AgentUsage, ContextWindow, TelemetryText, UsageWindow, UsedPermille,
    parse_rfc3339_utc, share_windows, window_label,
};
use serde::Deserialize;
use serde_json::Value;

use crate::resume::trust;
use crate::statuses::{ActiveStatus, SOURCE_AGENTS_MAX};
use crate::transcripts::Folder;
use crate::watch::Troubles;

const SESSIONS: &str = "sessions";

const READ_BYTES_MAX: u64 = 64 * 1024 * 1024;

const LINE_BYTES_MAX: usize = 1024 * 1024;

const CHUNK_BYTES: usize = 64 * 1024;

const MILLIS_PER_DAY: u64 = 24 * 60 * 60 * 1000;

const DAY_ROLLOUTS_MAX: usize = 4096;

const DAYS_SOUGHT: usize = 3;

const LIMIT_BYTES_MAX: usize = 128;

const _: () = assert!(CHUNK_BYTES > 0);
const _: () = assert!(DAY_ROLLOUTS_MAX > 0);
const _: () = assert!(CHUNK_BYTES <= LINE_BYTES_MAX);
const _: () = assert!((LINE_BYTES_MAX as u64) < READ_BYTES_MAX);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Civil {
    year: i64,
    month: i64,
    day: i64,
}

fn civil(epoch_day: i64) -> Civil {
    let shifted = epoch_day + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    assert!((1..=12).contains(&month));
    assert!((1..=31).contains(&day));
    Civil { year, month, day }
}

fn day_made(session: &str) -> Option<i64> {
    if !trust::is_uuid(session) || session.as_bytes()[14] != b'7' {
        return None;
    }
    let millis = format!("{}{}", &session[..8], &session[9..13]);
    let millis = u64::from_str_radix(&millis, 16).ok()?;
    i64::try_from(millis / MILLIS_PER_DAY).ok()
}

type Listed = Result<Vec<PathBuf>, String>;

fn listed(sessions: &Path, epoch_day: i64) -> Listed {
    assert!(!sessions.as_os_str().is_empty(), "sessions folder is named");
    let date = civil(epoch_day);
    let folder = sessions
        .join(format!("{:04}", date.year))
        .join(format!("{:02}", date.month))
        .join(format!("{:02}", date.day));
    let unread = |error: io::Error| format!("{}: {error}", folder.display());
    let entries = match fs::read_dir(&folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(unread(error)),
    };
    let mut files = Vec::new();
    for entry in entries.take(DAY_ROLLOUTS_MAX + 1) {
        files.push(entry.map_err(unread)?.path());
    }
    if files.len() > DAY_ROLLOUTS_MAX {
        return Err(format!(
            "{} holds more than {DAY_ROLLOUTS_MAX} files, so lune reads no further",
            folder.display()
        ));
    }
    files.sort();
    assert!(files.len() <= DAY_ROLLOUTS_MAX);
    Ok(files)
}

pub(crate) struct DayCache {
    sessions: PathBuf,
    days: HashMap<i64, Listed>,
}

impl DayCache {
    pub(crate) fn in_codex(codex: &Folder) -> Self {
        Self::in_sessions(codex.join(SESSIONS))
    }

    fn in_sessions(sessions: PathBuf) -> Self {
        assert!(!sessions.as_os_str().is_empty(), "sessions folder is named");
        Self {
            sessions,
            days: HashMap::new(),
        }
    }

    pub(crate) fn rollout_of(&mut self, session: &str) -> Result<Option<PathBuf>, String> {
        let Some(made) = day_made(session) else {
            return Ok(None);
        };
        let ending = format!("-{session}.jsonl");
        let sought: [i64; DAYS_SOUGHT] = [made, made - 1, made + 1];
        let mut unread: Option<String> = None;
        for epoch_day in sought {
            let files = self
                .days
                .entry(epoch_day)
                .or_insert_with(|| listed(&self.sessions, epoch_day));
            let files = match files {
                Ok(files) => files,
                Err(why) => {
                    unread.get_or_insert_with(|| why.clone());
                    continue;
                }
            };
            assert!(files.len() <= DAY_ROLLOUTS_MAX);
            for file in &*files {
                let matches = file
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("rollout-") && name.ends_with(&ending));
                if !matches {
                    continue;
                }
                match fs::metadata(file) {
                    Ok(metadata) if metadata.is_file() => {
                        assert!(
                            file.starts_with(&self.sessions),
                            "rollout stays within sessions folder"
                        );
                        return Ok(Some(file.clone()));
                    }
                    Ok(_) => {}
                    Err(error)
                        if matches!(
                            error.kind(),
                            ErrorKind::NotFound | ErrorKind::NotADirectory
                        ) => {}
                    Err(error) => {
                        unread.get_or_insert_with(|| format!("{}: {error}", file.display()));
                    }
                }
            }
        }
        match unread {
            Some(why) => Err(why),
            None => Ok(None),
        }
    }

    fn days_cached(&self) -> usize {
        self.days.len()
    }
}

#[derive(Deserialize)]
struct Record {
    timestamp: Option<Value>,
    #[serde(rename = "type")]
    kind: String,
    payload: Option<Payload>,
}

#[derive(Deserialize)]
struct Payload {
    #[serde(rename = "type")]
    kind: Option<Value>,
    role: Option<Value>,
    content: Option<Value>,
    model: Option<Value>,
    effort: Option<Value>,
    collaboration_mode: Option<Value>,
    thread_settings: Option<Value>,
    info: Option<Value>,
    rate_limits: Option<Value>,
}

fn named(raw: Option<&Value>) -> Option<TelemetryText> {
    TelemetryText::parse(raw?.as_str()?)
}

fn effort_of(raw: Option<&Value>) -> Option<TelemetryText> {
    TelemetryText::parse(&raw?.as_str()?.to_ascii_lowercase())
}

fn context_of(info: &Value) -> Option<ContextWindow> {
    let window = info
        .get("model_context_window")
        .and_then(Value::as_u64)
        .and_then(NonZeroU64::new)?;
    let last = info.get("last_token_usage")?;
    let count = |name: &str| last.get(name).and_then(Value::as_u64);
    let used = count("total_tokens").or_else(|| {
        let input = count("input_tokens")?;
        Some(input.saturating_add(count("output_tokens").unwrap_or(0)))
    })?;
    Some(ContextWindow {
        used_permille: UsedPermille::of_ratio(used, window),
        window_tokens: Some(window),
        used_tokens: Some(used),
    })
}

fn window_of(raw: &Value) -> Option<UsageWindow> {
    let label = window_label(raw.get("window_minutes").and_then(Value::as_u64)?)?;
    let used_permille = UsedPermille::of_percent(raw.get("used_percent").and_then(Value::as_f64)?)?;
    let resets_at = raw
        .get("resets_at")
        .and_then(Value::as_u64)
        .filter(|secs| *secs > 0)
        .and_then(|secs| UNIX_EPOCH.checked_add(Duration::from_secs(secs)));
    Some(UsageWindow {
        label,
        used_permille,
        resets_at,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RolloutState {
    pub telemetry: Option<AgentTelemetry>,
    pub status: Option<(ActiveStatus, Option<SystemTime>)>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Told {
    model: Option<TelemetryText>,
    effort: Option<TelemetryText>,
    context: Option<ContextWindow>,
    limit: Option<String>,
    windows: Vec<UsageWindow>,
    status: Option<(ActiveStatus, Option<SystemTime>)>,
}

impl Told {
    fn hear(&mut self, line: &[u8]) {
        let Ok(Record {
            timestamp,
            kind,
            payload: Some(payload),
        }) = serde_json::from_slice::<Record>(line)
        else {
            return;
        };
        let at = timestamp
            .as_ref()
            .and_then(Value::as_str)
            .and_then(parse_rfc3339_utc);
        let event = payload.kind.as_ref().and_then(Value::as_str);
        match (kind.as_str(), event) {
            ("session_meta", _) => {
                if self.status.is_none() {
                    self.status = Some((ActiveStatus::Idle, at));
                }
            }
            ("response_item", Some("message")) => {
                if payload.role.as_ref().and_then(Value::as_str) == Some("user")
                    && payload
                        .content
                        .as_ref()
                        .is_some_and(crate::transcripts::codex_has_user_prompt)
                {
                    self.status = Some((ActiveStatus::Working, at));
                }
            }
            (
                "response_item",
                Some(
                    "function_call"
                    | "custom_tool_call"
                    | "function_call_output"
                    | "custom_tool_call_output",
                ),
            )
            | ("event_msg", Some("task_started" | "user_message")) => {
                self.status = Some((ActiveStatus::Working, at));
            }
            ("event_msg", Some("task_complete")) => {
                self.status = Some((ActiveStatus::Done { message: None }, at));
            }
            ("event_msg", Some("turn_aborted")) => {
                self.status = Some((ActiveStatus::Stopped, at));
            }
            ("event_msg", Some("error")) => {
                self.status = Some((ActiveStatus::Error { message: None }, at));
            }
            ("turn_context", _) => {
                let Some(model) = named(payload.model.as_ref()) else {
                    return;
                };
                let mode = payload.collaboration_mode.as_ref();
                let set = mode.and_then(|mode| mode.get("settings")?.get("reasoning_effort"));
                self.model = Some(model);
                self.effort = effort_of(payload.effort.as_ref()).or_else(|| effort_of(set));
            }
            ("event_msg", Some("thread_settings_applied")) => {
                let Some(settings) = payload.thread_settings.as_ref() else {
                    return;
                };
                let Some(model) = named(settings.get("model")) else {
                    return;
                };
                self.model = Some(model);
                self.effort = effort_of(settings.get("reasoning_effort"));
            }
            ("event_msg", Some("token_count")) => {
                if let Some(context) = payload.info.as_ref().and_then(context_of) {
                    self.context = Some(context);
                }
                let Some(limits) = payload.rate_limits.as_ref().filter(|raw| raw.is_object())
                else {
                    return;
                };
                let window = |name: &str| limits.get(name).and_then(window_of);
                self.limit = limits
                    .get("limit_id")
                    .and_then(Value::as_str)
                    .filter(|limit| limit.len() <= LIMIT_BYTES_MAX)
                    .map(str::to_owned);
                self.windows = window("primary")
                    .into_iter()
                    .chain(window("secondary"))
                    .collect();
            }
            _ => {}
        }
    }

    fn telemetry(&self) -> Option<AgentTelemetry> {
        let usage = AgentUsage::new(self.windows.clone(), None);
        AgentTelemetry::new(self.model.clone(), self.effort.clone(), self.context, usage)
    }

    fn status(&self) -> Option<(ActiveStatus, Option<SystemTime>)> {
        self.status.clone()
    }
}

fn next_line(reader: &mut impl BufRead, line: &mut Vec<u8>) -> io::Result<Option<u64>> {
    line.clear();
    let mut consumed = 0u64;
    loop {
        let chunk = reader.fill_buf()?;
        if chunk.is_empty() {
            return Ok(None);
        }
        let newline = chunk.iter().position(|byte| *byte == b'\n');
        let kept = newline.unwrap_or(chunk.len());
        let taken = newline.map_or(chunk.len(), |newline| newline + 1);
        let room = (LINE_BYTES_MAX + 1).saturating_sub(line.len());
        line.extend_from_slice(&chunk[..kept.min(room)]);
        reader.consume(taken);
        consumed += u64::try_from(taken).expect("a chunk held in memory fits a u64");
        assert!(line.len() <= LINE_BYTES_MAX + 1);
        if newline.is_some() {
            return Ok(Some(consumed));
        }
    }
}

#[cfg(test)]
pub(crate) fn status_of_rollout_bytes(bytes: &[u8]) -> Option<(ActiveStatus, Option<SystemTime>)> {
    let mut told = Told::default();
    for line in bytes.split(|byte| *byte == b'\n') {
        if !line.is_empty() {
            told.hear(line);
        }
    }
    told.status()
}

struct Rollout {
    path: PathBuf,
    inode: Option<u64>,
    offset: u64,
    told: Told,
}

impl Rollout {
    fn of(path: PathBuf) -> Rollout {
        Rollout {
            path,
            inode: None,
            offset: 0,
            told: Told::default(),
        }
    }

    fn read_on(&mut self, read_bytes_max: u64) -> io::Result<()> {
        assert!(read_bytes_max > 0);
        let mut file = File::open(&self.path)?;
        let metadata = file.metadata()?;
        let size = metadata.len();
        if self.inode != Some(metadata.ino()) || size < self.offset {
            self.inode = Some(metadata.ino());
            self.offset = 0;
            self.told = Told::default();
        }
        if size == self.offset {
            return Ok(());
        }
        let start = self.offset.max(size.saturating_sub(read_bytes_max));
        assert!(size - start <= read_bytes_max);
        let mut whole = start == self.offset;
        file.seek(SeekFrom::Start(start))?;
        let mut reader = BufReader::with_capacity(CHUNK_BYTES, file.take(size - start));
        let mut line = Vec::new();
        let mut offset = start;
        while let Some(consumed) = next_line(&mut reader, &mut line)? {
            offset += consumed;
            if whole && line.len() <= LINE_BYTES_MAX {
                self.told.hear(&line);
            }
            whole = true;
        }
        assert!(offset >= self.offset);
        assert!(offset <= size);
        self.offset = offset;
        Ok(())
    }
}

pub struct Rollouts {
    sessions: PathBuf,
    followed: HashMap<String, Rollout>,
    troubles: Troubles,
}

impl Rollouts {
    #[must_use]
    pub fn new(codex: &Path) -> Rollouts {
        Rollouts {
            sessions: codex.join(SESSIONS),
            followed: HashMap::new(),
            troubles: Troubles::default(),
        }
    }

    fn follow(&mut self, session: &str, cache: &mut DayCache) -> Option<&mut Rollout> {
        if !self.followed.contains_key(session) {
            match cache.rollout_of(session) {
                Ok(Some(path)) => {
                    self.followed.insert(session.to_owned(), Rollout::of(path));
                }
                Ok(None) => {}
                Err(why) => self.troubles.say(why),
            }
        }
        self.followed.get_mut(session)
    }

    #[cfg(test)]
    pub fn telemetry(&mut self, sessions: &[&str]) -> HashMap<String, AgentTelemetry> {
        self.observe(sessions)
            .into_iter()
            .filter_map(|(session, state)| Some((session, state.telemetry?)))
            .collect()
    }

    pub fn observe(&mut self, sessions: &[&str]) -> HashMap<String, RolloutState> {
        assert!(sessions.len() <= SOURCE_AGENTS_MAX);
        let wanted: HashSet<&str> = sessions.iter().copied().collect();
        self.followed
            .retain(|session, _| wanted.contains(session.as_str()));
        let mut cache = DayCache::in_sessions(self.sessions.clone());
        let mut seen_sessions: HashSet<&str> = HashSet::with_capacity(sessions.len());
        let mut heard: Vec<(String, Option<String>, AgentTelemetry)> = Vec::new();
        let mut statuses: HashMap<String, (ActiveStatus, Option<SystemTime>)> = HashMap::new();
        for session in sessions {
            if !seen_sessions.insert(*session) {
                continue;
            }
            let Some(rollout) = self.follow(session, &mut cache) else {
                continue;
            };
            match rollout.read_on(READ_BYTES_MAX) {
                Ok(()) => {}
                Err(error) if error.kind() == ErrorKind::NotFound => {
                    self.followed.remove(*session);
                    continue;
                }
                Err(error) => {
                    let unread = format!("{} is unread: {error}", rollout.path.display());
                    self.troubles.say(unread);
                }
            }
            let Some(rollout) = self.followed.get(*session) else {
                continue;
            };
            if let Some(telemetry) = rollout.told.telemetry() {
                heard.push(((*session).to_owned(), rollout.told.limit.clone(), telemetry));
            }
            if let Some(status) = rollout.told.status() {
                statuses.insert((*session).to_owned(), status);
            }
        }
        let mut limits: Vec<String> = heard
            .iter()
            .filter_map(|(_, limit, _)| limit.clone())
            .collect();
        limits.sort_unstable();
        limits.dedup();
        for limit in &limits {
            let drawn = heard
                .iter_mut()
                .filter(|(_, drawn, _)| drawn.as_ref() == Some(limit))
                .map(|(_, _, telemetry)| telemetry);
            share_windows(drawn);
        }
        self.troubles.done();
        assert!(cache.days_cached() <= DAYS_SOUGHT * sessions.len());
        assert!(self.followed.len() <= sessions.len());
        assert!(heard.len() <= sessions.len());
        assert!(statuses.len() <= sessions.len());
        let mut result: HashMap<String, RolloutState> = HashMap::new();
        for (session, _, telemetry) in heard {
            result.insert(
                session,
                RolloutState {
                    telemetry: Some(telemetry),
                    status: None,
                },
            );
        }
        for (session, status) in statuses {
            result
                .entry(session)
                .and_modify(|state| state.status = Some(status.clone()))
                .or_insert(RolloutState {
                    telemetry: None,
                    status: Some(status),
                });
        }
        assert!(result.len() <= sessions.len());
        result
    }
}

#[cfg(test)]
mod tests {
    use std::fs::{self, OpenOptions};
    use std::io::Write as _;

    use serde_json::json;

    use super::*;

    const THREAD: &str = "01a223e1-1914-7891-893b-a1ce5b19251a";

    const OTHER: &str = "01a223e1-2f28-7b50-b2bb-9f2fa007c110";

    fn rollout(codex: &Path, day: &str, thread: &str) -> PathBuf {
        let folder = codex.join(SESSIONS).join(day);
        fs::create_dir_all(&folder).unwrap();
        folder.join(format!("rollout-2026-11-28T17-38-04-{thread}.jsonl"))
    }

    fn append(file: &Path, text: &str) {
        let mut open = OpenOptions::new()
            .create(true)
            .append(true)
            .open(file)
            .unwrap();
        open.write_all(text.as_bytes()).unwrap();
    }

    fn turn(model: &str, effort: Option<&str>) -> String {
        let record = json!({
            "timestamp": "2026-11-28T20:38:45.194Z",
            "type": "turn_context",
            "payload": {
                "turn_id": "t",
                "model": model,
                "collaboration_mode": { "settings": { "reasoning_effort": "low" } },
                "effort": effort,
                "summary": "none",
            },
        });
        format!("{record}\n")
    }

    fn tokens(used: Option<u64>, limit: &str, primary: f64, resets_at: u64) -> String {
        let info = used.map(|used| {
            json!({
                "total_token_usage": { "total_tokens": 371_133 },
                "last_token_usage": { "input_tokens": used - 25, "output_tokens": 25, "total_tokens": used },
                "model_context_window": 475_000,
            })
        });
        let record = json!({
            "type": "event_msg",
            "payload": {
                "type": "token_count",
                "info": info,
                "rate_limits": {
                    "limit_id": limit,
                    "primary": { "used_percent": primary, "window_minutes": 300, "resets_at": resets_at },
                    "secondary": { "used_percent": 1.0, "window_minutes": 10_080, "resets_at": 1_796_487_619_u64 },
                    "credits": { "has_credits": false },
                },
            },
        });
        format!("{record}\n")
    }

    fn shown(telemetry: &AgentTelemetry) -> Vec<(String, u16)> {
        let usage = telemetry.usage().unwrap();
        let shown =
            |window: &UsageWindow| (window.label.as_str().to_owned(), window.used_permille.get());
        usage.windows().iter().map(shown).collect()
    }

    #[test]
    fn a_day_since_the_epoch_is_the_date_codex_files_a_rollout_under() {
        let date = |year, month, day| Civil { year, month, day };
        assert_eq!(civil(0), date(1970, 1, 1));
        assert_eq!(civil(-1), date(1969, 12, 31));
        assert_eq!(civil(59), date(1970, 3, 1));
        assert_eq!(civil(19_782), date(2024, 2, 29));
        assert_eq!(civil(day_made(THREAD).unwrap()), date(2026, 11, 28));
        assert_eq!(day_made("01a223e1-1914-4891-893b-a1ce5b19251a"), None);
        assert_eq!(day_made("not a thread"), None);
    }

    #[test]
    fn a_thread_tells_its_model_effort_context_and_limits_as_codex_writes_them() {
        let scratch = tempfile::tempdir().unwrap();
        let codex = scratch.path();
        let file = rollout(codex, "2026/11/28", THREAD);
        let mut rollouts = Rollouts::new(codex);
        assert!(rollouts.telemetry(&[THREAD]).is_empty());

        append(
            &file,
            "{\"type\":\"session_meta\",\"payload\":{\"id\":\"x\"}}\n",
        );
        append(&file, &turn("gpt-6.2-sol", Some("High")));
        append(&file, &tokens(None, "codex", 4.0, 1_795_900_819));
        let told = rollouts.telemetry(&[THREAD]);
        let telemetry = &told[THREAD];
        assert_eq!(telemetry.model().unwrap().as_str(), "gpt-6.2-sol");
        assert_eq!(telemetry.effort().unwrap().as_str(), "high");
        assert_eq!(telemetry.context(), None);
        assert_eq!(
            shown(telemetry),
            [("5h".to_owned(), 40), ("7d".to_owned(), 10)]
        );
        assert_eq!(
            telemetry.usage().unwrap().windows()[0].resets_at,
            Some(UNIX_EPOCH + Duration::from_secs(1_795_900_819))
        );

        let later = tokens(Some(62_805), "codex", 6.0, 1_795_900_819);
        let (start, end) = later.split_at(later.len() / 2);
        append(&file, "not json\n");
        append(&file, start);
        assert_eq!(
            rollouts.telemetry(&[THREAD])[THREAD].context(),
            None,
            "a line Codex is still writing is not read"
        );
        append(&file, end);
        append(&file, &turn("gpt-6.2-terra", None));
        let told = rollouts.telemetry(&[THREAD]);
        let telemetry = &told[THREAD];
        assert_eq!(telemetry.model().unwrap().as_str(), "gpt-6.2-terra");
        assert_eq!(telemetry.effort().unwrap().as_str(), "low");
        let context = telemetry.context().unwrap();
        assert_eq!(context.used_tokens, Some(62_805));
        assert_eq!(context.window_tokens.map(NonZeroU64::get), Some(475_000));
        assert_eq!(context.used_permille.get(), 132);
        assert_eq!(
            shown(telemetry),
            [("5h".to_owned(), 60), ("7d".to_owned(), 10)]
        );

        fs::write(&file, turn("gpt-6.2-luna", Some("medium"))).unwrap();
        let told = rollouts.telemetry(&[THREAD]);
        let telemetry = &told[THREAD];
        assert_eq!(telemetry.model().unwrap().as_str(), "gpt-6.2-luna");
        assert_eq!(
            telemetry.usage(),
            None,
            "a rollout that shrank is read anew"
        );

        assert!(rollouts.telemetry(&[]).is_empty());
        assert!(rollouts.followed.is_empty());
    }

    #[test]
    fn threads_on_one_limit_share_its_freshest_windows_and_a_line_too_long_is_skipped() {
        let scratch = tempfile::tempdir().unwrap();
        let codex = scratch.path();
        let idle = rollout(codex, "2026/11/27", THREAD);
        let busy = rollout(codex, "2026/11/29", OTHER);
        let padding = "x".repeat(LINE_BYTES_MAX);
        append(&idle, &turn("gpt-6.2-sol", Some("high")));
        append(&idle, &tokens(Some(1_000), "codex", 4.0, 1_795_900_819));
        append(
            &idle,
            &format!(
                "{{\"type\":\"turn_context\",\"payload\":{{\"model\":\"long\",\"pad\":\"{padding}\"}}}}\n"
            ),
        );
        append(&busy, &turn("gpt-6.2-spark", None));
        append(&busy, &tokens(Some(2_000), "codex", 31.0, 1_795_900_819));

        let mut rollouts = Rollouts::new(codex);
        let told = rollouts.telemetry(&[THREAD, OTHER, THREAD]);
        assert_eq!(told.len(), 2);
        assert_eq!(told[THREAD].model().unwrap().as_str(), "gpt-6.2-sol");
        for thread in [THREAD, OTHER] {
            assert_eq!(
                shown(&told[thread]),
                [("5h".to_owned(), 310), ("7d".to_owned(), 10)],
                "{thread}"
            );
        }

        append(
            &busy,
            &tokens(Some(2_000), "codex_spark", 80.0, 1_795_900_819),
        );
        let told = rollouts.telemetry(&[THREAD, OTHER]);
        assert_eq!(shown(&told[THREAD])[0], ("5h".to_owned(), 40));
        assert_eq!(shown(&told[OTHER])[0], ("5h".to_owned(), 800));
    }

    #[test]
    fn a_rollout_longer_than_the_read_limit_is_read_from_its_end_past_the_line_it_lands_in() {
        let scratch = tempfile::tempdir().unwrap();
        let file = rollout(scratch.path(), "2026/11/28", THREAD);
        let old = turn("gpt-6.2-sol", Some("high"));
        let landed_in = tokens(Some(1_000), "codex", 4.0, 1_795_900_819);
        let new = turn("gpt-6.2-terra", Some("medium"));
        let limit = u64::try_from(new.len() + landed_in.len() / 2).unwrap();
        let size = || fs::metadata(&file).unwrap().len();
        let model = |rollout: &Rollout| rollout.told.model.as_ref().unwrap().as_str().to_owned();
        append(&file, &old);
        append(&file, &landed_in);
        append(&file, &new);
        assert!(size() > limit);

        let mut rollout = Rollout::of(file.clone());
        rollout.read_on(limit).unwrap();
        assert_eq!(model(&rollout), "gpt-6.2-terra");
        assert_eq!(rollout.told.effort.as_ref().unwrap().as_str(), "medium");
        assert_eq!(
            rollout.told.context, None,
            "the line the limit lands in is not read"
        );
        assert_eq!(rollout.told.windows, Vec::new());
        assert_eq!(rollout.offset, size());

        let newest = turn("gpt-6.2-luna", None);
        assert!(u64::try_from(newest.len()).unwrap() < limit);
        append(&file, &landed_in);
        append(&file, &newest);
        rollout.read_on(limit).unwrap();
        assert_eq!(model(&rollout), "gpt-6.2-luna");
        assert_eq!(
            rollout.told.context, None,
            "more than the limit written since the last read is read from its end too"
        );
        assert_eq!(rollout.offset, size());

        append(&file, &landed_in);
        rollout.read_on(READ_BYTES_MAX).unwrap();
        assert_eq!(model(&rollout), "gpt-6.2-luna");
        assert_eq!(rollout.told.context.unwrap().used_tokens, Some(1_000));
        assert_eq!(rollout.told.limit.as_deref(), Some("codex"));
        assert_eq!(rollout.offset, size());
    }

    #[test]
    fn a_rollout_written_anew_under_its_name_is_read_from_its_start() {
        let scratch = tempfile::tempdir().unwrap();
        let codex = scratch.path();
        let file = rollout(codex, "2026/11/28", THREAD);
        append(&file, &turn("gpt-6.2-sol", Some("high")));
        append(&file, &tokens(Some(1_000), "codex", 4.0, 1_795_900_819));
        let mut rollouts = Rollouts::new(codex);
        let told = rollouts.telemetry(&[THREAD]);
        assert!(told[THREAD].usage().is_some());
        let read = fs::metadata(&file).unwrap().len();

        let anew = file.with_extension("new");
        append(&anew, &turn("gpt-6.2-luna", Some("low")));
        append(
            &anew,
            &format!("{}\n", "x".repeat(usize::try_from(read).unwrap())),
        );
        assert!(fs::metadata(&anew).unwrap().len() > read);
        fs::rename(&anew, &file).unwrap();
        let told = rollouts.telemetry(&[THREAD]);
        assert_eq!(told[THREAD].model().unwrap().as_str(), "gpt-6.2-luna");
        assert_eq!(told[THREAD].usage(), None);
    }

    #[test]
    fn a_day_with_more_rollouts_than_are_listed_is_unread_and_a_long_limit_id_is_no_limit() {
        let scratch = tempfile::tempdir().unwrap();
        let codex = scratch.path();
        let file = rollout(codex, "2026/11/28", THREAD);
        append(&file, &turn("gpt-6.2-sol", Some("high")));
        let long = "l".repeat(LIMIT_BYTES_MAX + 1);
        append(&file, &tokens(Some(1_000), &long, 4.0, 1_795_900_819));
        let mut rollouts = Rollouts::new(codex);
        let told = rollouts.telemetry(&[THREAD]);
        assert_eq!(shown(&told[THREAD])[0], ("5h".to_owned(), 40));
        assert_eq!(rollouts.followed[THREAD].told.limit, None);

        let made = day_made(OTHER).unwrap();
        let sessions = codex.join(SESSIONS);
        assert_eq!(
            listed(&sessions, made).unwrap(),
            std::slice::from_ref(&file)
        );
        assert_eq!(listed(&sessions, made + 1), Ok(Vec::new()));
        for extra in 0..DAY_ROLLOUTS_MAX {
            append(&file.with_extension(extra.to_string()), "");
        }
        let why = listed(&sessions, made).unwrap_err();
        assert!(why.contains("holds more than"), "{why}");
        assert!(rollouts.telemetry(&[THREAD, OTHER]).contains_key(THREAD));
        assert!(!rollouts.followed.contains_key(OTHER));
    }

    #[test]
    fn rollout_of_surfaces_metadata_errors_on_an_unstatable_day_folder() {
        use std::os::unix::fs::PermissionsExt as _;

        let scratch = tempfile::tempdir().unwrap();
        let codex = scratch.path();
        let file = rollout(codex, "2026/11/28", THREAD);
        append(&file, &turn("gpt-6.2-sol", Some("high")));
        let day = file.parent().unwrap();
        fs::set_permissions(day, fs::Permissions::from_mode(0o444)).unwrap();

        let codex_folder = Folder::parse(codex.to_owned()).unwrap();
        let mut cache = DayCache::in_codex(&codex_folder);
        let error = cache.rollout_of(THREAD).unwrap_err();
        assert!(error.contains(&file.display().to_string()), "{error}");

        fs::set_permissions(day, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn injected_user_context_messages_keep_fresh_codex_session_idle() {
        let injected = concat!(
            "{\"timestamp\":\"2026-12-13T00:00:00Z\",\"type\":\"session_meta\",\"payload\":{\"id\":\"019a0000-0000-7000-8000-000000000001\"}}\n",
            "{\"timestamp\":\"2026-12-13T00:00:01Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"<environment_context>cwd=/w</environment_context>\"}]}}\n",
            "{\"timestamp\":\"2026-12-13T00:00:02Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"# AGENTS.md instructions for /w\"}]}}\n",
        );
        let (status, _) = status_of_rollout_bytes(injected.as_bytes()).unwrap();
        assert_eq!(status, ActiveStatus::Idle);

        let with_prompt = format!(
            "{injected}{{\"timestamp\":\"2026-12-13T00:00:03Z\",\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"user\",\"content\":[{{\"type\":\"input_text\",\"text\":\"fix the bug\"}}]}}}}\n"
        );
        let (status, _) = status_of_rollout_bytes(with_prompt.as_bytes()).unwrap();
        assert_eq!(status, ActiveStatus::Working);
    }
}

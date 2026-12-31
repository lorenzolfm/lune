use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt::{self, Write as _};
use std::fs::{self, File};
use std::io::{self, Read as _, Seek as _, SeekFrom};
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use lune_domain::agent::Harness;
use lune_domain::projects::{Cwd, Dir, PATH_BYTES_MAX};
use lune_domain::reviews::{FindingState, FindingTag, ReviewFinding};
use lune_protocol::said::Said;
pub use lune_protocol::turn::{SESSION_ID_BYTES_MAX, SessionId};
use serde_json::Value;

use crate::agent::Agent;
use crate::api::{self, On, TranscriptEndsRequest};
use crate::keeps;

const WINDOW_BYTES: u64 = 2 * 1024 * 1024;

pub const TAILS_BYTES: usize = 512 * 1024;

pub const IDS_MAX: usize = 32;

pub const STEPS_MAX: usize = 64;

const PI_ENTRIES_MAX: usize = 1 << 16;

const TURN_CALLS_MAX: usize = 256;

const PATCH_LINES_MAX: usize = 64;

pub(crate) const TITLE_CHARS: usize = 120;
const ASKED_CHARS: usize = 500;
const STEP_CHARS: usize = 300;

const CUT_CHARS: usize = 100;

const KINDS: [&str; 4] = [
    r#""type":"ai-title""#,
    r#""type":"last-prompt""#,
    r#""type":"user""#,
    r#""type":"assistant""#,
];

const CLAUDE_TURN_END: &str = r#""subtype":"turn_duration""#;

const AGY_KINDS: [&str; 2] = [r#""type":"USER_INPUT""#, r#""type":"PLANNER_RESPONSE""#];

const PI_KINDS: [&str; 3] = [
    r#""role":"user""#,
    r#""role":"assistant""#,
    r#""role":"toolResult""#,
];

const CODEX_KINDS: [&str; 8] = [
    r#""role":"user""#,
    r#""role":"assistant""#,
    r#""type":"function_call""#,
    r#""type":"function_call_output""#,
    r#""type":"custom_tool_call""#,
    r#""type":"custom_tool_call_output""#,
    r#""type":"task_complete""#,
    r#""type":"turn_aborted""#,
];

const ALL_KINDS: [&str; 6] = [
    r#""type":"ai-title""#,
    r#""type":"last-prompt""#,
    r#""type":"user""#,
    r#""type":"assistant""#,
    r#""type":"USER_INPUT""#,
    r#""type":"PLANNER_RESPONSE""#,
];

const ON_WHAT_FIELDS: [&str; 15] = [
    "description",
    "command",
    "file_path",
    "pattern",
    "url",
    "query",
    "prompt",
    "toolSummary",
    "CommandLine",
    "Path",
    "Description",
    "Query",
    "Url",
    "path",
    "cmd",
];

const _: () = assert!(IDS_MAX <= crate::statuses::AGENTS_MAX);
const _: () = assert!(ALL_KINDS.len() == KINDS.len() + AGY_KINDS.len());
const _: () = assert!(WINDOW_BYTES > 0);
const _: () = assert!(WINDOW_BYTES < u64::MAX);
const _: () = assert!(WINDOW_BYTES < usize::MAX as u64);
const _: () = assert!(TAILS_BYTES > 0);
const _: () = assert!(TAILS_BYTES as u64 <= WINDOW_BYTES);
const _: () = assert!(PATH_BYTES_MAX > 1);
const _: () = assert!(STEPS_MAX > 0);
const _: () = assert!(TURN_CALLS_MAX > 0);
const _: () = assert!(PATCH_LINES_MAX > 0);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Folder(PathBuf);

impl Folder {
    #[must_use]
    pub fn parse(path: PathBuf) -> Option<Self> {
        path.is_absolute().then_some(Self(path))
    }

    #[must_use]
    pub fn as_path(&self) -> &Path {
        &self.0
    }

    #[must_use]
    pub fn into_path_buf(self) -> PathBuf {
        self.0
    }
}

impl Deref for Folder {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

impl AsRef<Path> for Folder {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Folders {
    pub claude: Option<Folder>,
    pub agy: Option<Folder>,
    pub pi: Option<Folder>,
    pub codex: Option<Folder>,
}

impl Folders {
    #[must_use]
    pub fn folder(&self, harness: TranscriptHarness) -> Option<&Folder> {
        match harness {
            TranscriptHarness::Claude => self.claude.as_ref(),
            TranscriptHarness::Antigravity => self.agy.as_ref(),
            TranscriptHarness::Pi => self.pi.as_ref(),
            TranscriptHarness::Codex => self.codex.as_ref(),
        }
    }

    pub fn find(
        &self,
        harness: TranscriptHarness,
        id: &SessionId,
        runs_in: &RunsIn,
    ) -> io::Result<Option<PathBuf>> {
        match runs_in.located(harness, id) {
            Located::Named(path) => return Ok(Some(path.to_owned())),
            Located::Unreachable(error) => return Err(error),
            Located::LookUp => {}
        }
        let Some(root) = self.folder(harness) else {
            return Ok(None);
        };
        let looked = lookup(harness, root, std::slice::from_ref(id), runs_in);
        let found = looked
            .path(id)
            .map_err(|why| io::Error::other(why.to_owned()))?
            .cloned();
        if let Some(path) = &found {
            assert!(
                !path.as_os_str().is_empty(),
                "a found transcript has a non-empty path"
            );
        }
        Ok(found)
    }

    #[must_use]
    pub(crate) fn find_many(
        &self,
        harness: TranscriptHarness,
        ids: &[SessionId],
        runs_in: &RunsIn,
    ) -> HashMap<SessionId, io::Result<Option<PathBuf>>> {
        assert!(
            ids.len() <= crate::statuses::AGENTS_MAX,
            "a transcript lookup stays within AGENTS_MAX"
        );
        let mut resolved = HashMap::with_capacity(ids.len());
        let mut wanted = Vec::new();
        let mut seen = HashSet::with_capacity(ids.len());
        for id in ids {
            if !seen.insert(id) {
                continue;
            }
            match runs_in.located(harness, id) {
                Located::Named(path) => {
                    assert!(
                        !path.as_os_str().is_empty(),
                        "a named transcript has a non-empty path"
                    );
                    let replaced = resolved.insert(id.clone(), Ok(Some(path.to_owned())));
                    assert!(replaced.is_none(), "each unique id is resolved once");
                }
                Located::Unreachable(error) => {
                    let replaced = resolved.insert(id.clone(), Err(error));
                    assert!(replaced.is_none(), "each unique id is resolved once");
                }
                Located::LookUp => {
                    wanted.push(id.clone());
                }
            }
        }
        if !wanted.is_empty() {
            if let Some(root) = self.folder(harness) {
                let looked = lookup(harness, root, &wanted, runs_in);
                for id in wanted {
                    let found = match looked.path(&id) {
                        Ok(path) => Ok(path.cloned()),
                        Err(why) => Err(io::Error::other(why.to_owned())),
                    };
                    if let Ok(Some(path)) = &found {
                        assert!(
                            !path.as_os_str().is_empty(),
                            "a found transcript has a non-empty path"
                        );
                    }
                    let replaced = resolved.insert(id, found);
                    assert!(replaced.is_none(), "each unique id is resolved once");
                }
            } else {
                for id in wanted {
                    let replaced = resolved.insert(id, Ok(None));
                    assert!(replaced.is_none(), "each unique id is resolved once");
                }
            }
        }
        assert_eq!(
            resolved.len(),
            seen.len(),
            "each unique id is resolved once"
        );
        resolved
    }

    #[must_use]
    pub fn enumerate_sessions(
        &self,
        harness_filter: Option<TranscriptHarness>,
        max_files: usize,
        deadline: Instant,
    ) -> (Vec<SessionFile>, bool) {
        assert!(max_files > 0, "session enumeration scans at least one file");
        let mut files = Vec::new();
        let mut truncated = false;
        for harness in TranscriptHarness::ALL {
            if harness_filter.is_some_and(|wanted| wanted != harness) {
                continue;
            }
            if deadline_reached(deadline) {
                truncated = true;
                break;
            }
            if let Some(root) = self.folder(harness) {
                truncated |= enumerate_harness_sessions(harness, root, deadline, &mut files);
            }
        }
        if files.len() > max_files {
            files.select_nth_unstable_by(max_files, compare_session_files);
            files.truncate(max_files);
            truncated = true;
        }
        files.sort_by(compare_session_files);
        (files, truncated)
    }
}

pub const HARNESS_SESSIONS_MAX: usize = 8192;
const DEADLINE_CHECK_ENTRIES: usize = 64;

const _: () = assert!(HARNESS_SESSIONS_MAX > 0);
const _: () = assert!(DEADLINE_CHECK_ENTRIES > 0);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionFile {
    pub harness: TranscriptHarness,
    pub session_id: SessionId,
    pub path: PathBuf,
    pub size: u64,
    pub modified: SystemTime,
}

pub const AGY_HISTORY_BYTES_MAX: u64 = 4 * 1024 * 1024;

const _: () = assert!(AGY_HISTORY_BYTES_MAX > 0);

#[derive(Debug, Default)]
struct AgyWorkspacesState {
    read_at: Option<(u64, SystemTime)>,
    by_session: HashMap<SessionId, Dir>,
}

#[derive(Debug)]
pub struct AgyWorkspacesSnapshot(Arc<AgyWorkspacesState>);

impl AgyWorkspacesSnapshot {
    #[must_use]
    pub fn of(&self, session: &SessionId) -> Option<&Dir> {
        self.0.by_session.get(session)
    }
}

#[derive(Debug, Default)]
pub struct AgyWorkspaces {
    state: RwLock<Arc<AgyWorkspacesState>>,
}

impl AgyWorkspaces {
    fn snapshot(&self) -> AgyWorkspacesSnapshot {
        AgyWorkspacesSnapshot(Arc::clone(
            &self.state.read().unwrap_or_else(PoisonError::into_inner),
        ))
    }

    pub fn refresh(&self, folders: &Folders) -> AgyWorkspacesSnapshot {
        let Some(agy) = folders.folder(TranscriptHarness::Antigravity) else {
            return self.snapshot();
        };
        let path = agy.join("history.jsonl");
        let Ok(meta) = fs::metadata(&path) else {
            return self.snapshot();
        };
        let read_at = Some((meta.len(), meta.modified().unwrap_or(UNIX_EPOCH)));
        let current = self.snapshot();
        if current.0.read_at == read_at {
            return current;
        }
        let Ok(history) = agy_history(&path) else {
            return current;
        };
        let by_session = history
            .lines()
            .filter_map(|line| {
                let record: Value = serde_json::from_str(line).ok()?;
                let session = SessionId::parse(record["conversationId"].as_str()?)?;
                Some((session, said_cwd(&record["workspace"])?))
            })
            .collect();
        let next = Arc::new(AgyWorkspacesState {
            read_at,
            by_session,
        });
        *self.state.write().unwrap_or_else(PoisonError::into_inner) = Arc::clone(&next);
        AgyWorkspacesSnapshot(next)
    }
}

fn agy_history(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let start = file.metadata()?.len().saturating_sub(AGY_HISTORY_BYTES_MAX);
    file.seek(SeekFrom::Start(start))?;
    let mut history = Vec::new();
    file.take(AGY_HISTORY_BYTES_MAX).read_to_end(&mut history)?;
    Ok(String::from_utf8_lossy(&history).into_owned())
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ExtractedLine {
    pub title: Option<String>,
    pub cwd: Option<Dir>,
    pub user_text: Option<String>,
    pub assistant_text: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LineField {
    Title,
    Cwd,
    UserText,
    AssistantText,
}

pub(crate) fn extract_line(harness: TranscriptHarness, line: &str) -> ExtractedLine {
    let Ok(record) = serde_json::from_str::<Value>(line) else {
        return ExtractedLine::default();
    };
    if record["isSidechain"].as_bool() == Some(true) {
        return ExtractedLine::default();
    }
    match harness {
        TranscriptHarness::Claude => extract_claude_line(&record),
        TranscriptHarness::Antigravity => extract_agy_line(&record),
        TranscriptHarness::Pi => extract_pi_line(&record),
        TranscriptHarness::Codex => extract_codex_line(&record),
    }
}

pub(crate) fn line_might_say(harness: TranscriptHarness, field: LineField, line: &str) -> bool {
    let of_type = |value| has_json_str_field(line, r#""type""#, value);
    let of_role = |value| has_json_str_field(line, r#""role""#, value);
    match (harness, field) {
        (TranscriptHarness::Claude, LineField::Title) => of_type(r#""ai-title""#),
        (TranscriptHarness::Claude, LineField::Cwd) => has_json_key(line, r#""cwd""#),
        (TranscriptHarness::Claude, LineField::UserText) => of_type(r#""user""#),
        (TranscriptHarness::Claude, LineField::AssistantText) => of_type(r#""assistant""#),
        (TranscriptHarness::Antigravity, LineField::UserText) => of_type(r#""USER_INPUT""#),
        (TranscriptHarness::Antigravity, LineField::AssistantText) => {
            of_type(r#""PLANNER_RESPONSE""#)
        }
        (TranscriptHarness::Pi, LineField::Cwd) => of_type(r#""session""#),
        (TranscriptHarness::Codex, LineField::Cwd) => of_type(r#""session_meta""#),
        (TranscriptHarness::Pi | TranscriptHarness::Codex, LineField::UserText) => {
            of_role(r#""user""#)
        }
        (TranscriptHarness::Pi, LineField::AssistantText) => of_role(r#""assistant""#),
        (TranscriptHarness::Codex, LineField::AssistantText) => {
            of_role(r#""assistant""#) || of_type(r#""task_complete""#)
        }
        (TranscriptHarness::Antigravity, LineField::Title | LineField::Cwd)
        | (TranscriptHarness::Pi | TranscriptHarness::Codex, LineField::Title) => false,
    }
}

pub(crate) fn extraction_rewrites(harness: TranscriptHarness, raw: &str) -> bool {
    match harness {
        TranscriptHarness::Claude => raw.contains("pasted_content"),
        TranscriptHarness::Pi => raw.contains("<skill name="),
        TranscriptHarness::Antigravity | TranscriptHarness::Codex => false,
    }
}

fn has_json_str_field(line: &str, key: &str, value: &str) -> bool {
    let bytes = line.as_bytes();
    let key_bytes = key.as_bytes();
    let mut start = 0;
    while let Some(rel) = line[start..].find(value) {
        let pos = start + rel;
        if precedes_json_key_colon(&bytes[..pos], key_bytes) {
            return true;
        }
        start = pos + value.len();
    }
    false
}

fn precedes_json_key_colon(before: &[u8], key: &[u8]) -> bool {
    let mut end = before.len();
    while end > 0 && matches!(before[end - 1], b' ' | b'\t' | b'\r' | b'\n') {
        end -= 1;
    }
    if end == 0 || before[end - 1] != b':' {
        return false;
    }
    end -= 1;
    while end > 0 && matches!(before[end - 1], b' ' | b'\t' | b'\r' | b'\n') {
        end -= 1;
    }
    before[..end].ends_with(key)
}

fn has_json_key(line: &str, key: &str) -> bool {
    let bytes = line.as_bytes();
    let mut start = 0;
    while let Some(rel) = line[start..].find(key) {
        let mut pos = start + rel + key.len();
        while pos < bytes.len() && matches!(bytes[pos], b' ' | b'\t' | b'\r' | b'\n') {
            pos += 1;
        }
        if pos < bytes.len() && bytes[pos] == b':' {
            return true;
        }
        start = start + rel + key.len();
    }
    false
}

fn said_cwd(value: &Value) -> Option<Dir> {
    Dir::parse_normalized(value.as_str()?).ok()
}

fn extract_claude_line(record: &Value) -> ExtractedLine {
    let mut out = ExtractedLine {
        cwd: said_cwd(&record["cwd"]),
        ..ExtractedLine::default()
    };
    match record["type"].as_str() {
        Some("ai-title") => {
            out.title = record["aiTitle"]
                .as_str()
                .map(|title| one_line(title, TITLE_CHARS))
                .filter(|title| !title.is_empty());
        }
        Some("user") => {
            let is_meta = record["isMeta"].as_bool() == Some(true);
            let is_compact = record["isCompactSummary"].as_bool() == Some(true);
            if !is_meta && !is_compact {
                out.user_text = typed_by_you(&record["message"]["content"]);
            }
        }
        Some("assistant") => {
            let parts: Vec<&str> = record["message"]["content"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|block| block["type"] == "text")
                .filter_map(|block| block["text"].as_str())
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .collect();
            if !parts.is_empty() {
                out.assistant_text = Some(parts.join(" "));
            }
        }
        _ => {}
    }
    out
}

fn extract_agy_line(record: &Value) -> ExtractedLine {
    let mut out = ExtractedLine::default();
    match record["type"].as_str() {
        Some("USER_INPUT") => {
            if record["source"].as_str() != Some("SYSTEM") {
                out.user_text = record["content"]
                    .as_str()
                    .and_then(agy_user_text)
                    .map(str::to_owned);
            }
        }
        Some("PLANNER_RESPONSE") => {
            out.assistant_text = record["content"]
                .as_str()
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_owned);
        }
        _ => {}
    }
    out
}

fn extract_pi_line(record: &Value) -> ExtractedLine {
    let mut out = ExtractedLine::default();
    if record["type"] == "session" {
        out.cwd = said_cwd(&record["cwd"]);
        return out;
    }
    if record["type"] != "message" {
        return out;
    }
    let message = &record["message"];
    match message["role"].as_str() {
        Some("user") => {
            out.user_text = pi_typed(&message["content"]);
        }
        Some("assistant") => {
            let parts: Vec<&str> = message["content"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|block| block["type"] == "text")
                .filter_map(|block| block["text"].as_str())
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .collect();
            if !parts.is_empty() {
                out.assistant_text = Some(parts.join(" "));
            }
        }
        _ => {}
    }
    out
}

fn extract_codex_line(record: &Value) -> ExtractedLine {
    let mut out = ExtractedLine::default();
    if record["type"] == "session_meta" {
        out.cwd = said_cwd(&record["payload"]["cwd"]);
        return out;
    }
    match codex_record(record) {
        Some(CodexRecord::UserPrompt(text)) => {
            out.user_text = Some(text);
        }
        Some(CodexRecord::AssistantTexts(texts)) => {
            let joined: Vec<&str> = texts.iter().map(Trimmed::as_str).collect();
            if !joined.is_empty() {
                out.assistant_text = Some(joined.join(" "));
            }
        }
        Some(CodexRecord::TaskComplete {
            last_message: Some(message),
        }) => {
            out.assistant_text = Some(message.as_str().to_owned());
        }
        _ => {}
    }
    out
}

fn compare_session_files(left: &SessionFile, right: &SessionFile) -> std::cmp::Ordering {
    right
        .modified
        .cmp(&left.modified)
        .then_with(|| left.path.cmp(&right.path))
}

fn deadline_reached(deadline: Instant) -> bool {
    Instant::now() >= deadline
}

fn entry_is_dir(entry: &fs::DirEntry) -> bool {
    match entry.file_type() {
        Ok(kind) if kind.is_dir() => true,
        Ok(kind) if kind.is_symlink() => entry.path().is_dir(),
        Ok(_) => false,
        Err(_) => entry.path().is_dir(),
    }
}

fn push_session_file_with_meta(
    harness: TranscriptHarness,
    session_id: SessionId,
    path: PathBuf,
    meta: &fs::Metadata,
    out: &mut Vec<SessionFile>,
) {
    if !meta.is_file() {
        return;
    }
    let modified = meta.modified().unwrap_or(UNIX_EPOCH);
    out.push(SessionFile {
        harness,
        session_id,
        path,
        size: meta.len(),
        modified,
    });
}

fn push_session_file(
    harness: TranscriptHarness,
    session_id: SessionId,
    path: PathBuf,
    out: &mut Vec<SessionFile>,
) {
    let Ok(meta) = fs::metadata(&path) else {
        return;
    };
    push_session_file_with_meta(harness, session_id, path, &meta, out);
}

fn push_session_entry(
    harness: TranscriptHarness,
    session_id: SessionId,
    entry: &fs::DirEntry,
    out: &mut Vec<SessionFile>,
) {
    let path = entry.path();
    let meta = match entry.file_type() {
        Ok(kind) if kind.is_file() => entry.metadata(),
        Ok(kind) if kind.is_dir() => return,
        Ok(_) | Err(_) => fs::metadata(&path),
    };
    let Ok(meta) = meta else {
        return;
    };
    push_session_file_with_meta(harness, session_id, path, &meta, out);
}

fn enumerate_harness_sessions(
    harness: TranscriptHarness,
    root: &Folder,
    deadline: Instant,
    out: &mut Vec<SessionFile>,
) -> bool {
    let max_len = out.len() + HARNESS_SESSIONS_MAX;
    let hit_cap = match harness {
        TranscriptHarness::Claude => enumerate_claude_sessions(root, max_len, deadline, out),
        TranscriptHarness::Antigravity => enumerate_agy_sessions(root, max_len, deadline, out),
        TranscriptHarness::Pi => enumerate_pi_sessions(root, max_len, deadline, out),
        TranscriptHarness::Codex => enumerate_codex_sessions(root, max_len, deadline, out),
    };
    assert!(out.len() <= max_len, "a harness keeps to its own cap");
    hit_cap
}

fn scan_dir_entries(
    dir: &Path,
    max_len: usize,
    deadline: Instant,
    out: &mut Vec<SessionFile>,
    mut visit: impl FnMut(&fs::DirEntry, &str, &mut Vec<SessionFile>),
) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for (index, entry) in entries.flatten().enumerate() {
        if index.is_multiple_of(DEADLINE_CHECK_ENTRIES) && deadline_reached(deadline) {
            return true;
        }
        if out.len() >= max_len {
            return true;
        }
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        visit(&entry, name, out);
    }
    false
}

fn scan_session_files(
    dir: &Path,
    harness: TranscriptHarness,
    max_len: usize,
    deadline: Instant,
    out: &mut Vec<SessionFile>,
    mut parse_id: impl FnMut(&str) -> Option<SessionId>,
) -> bool {
    scan_dir_entries(dir, max_len, deadline, out, |entry, name, out| {
        let Some(id) = parse_id(name) else {
            return;
        };
        push_session_entry(harness, id, entry, out);
    })
}

fn enumerate_claude_sessions(
    root: &Path,
    max_len: usize,
    deadline: Instant,
    out: &mut Vec<SessionFile>,
) -> bool {
    let dirs = claude_project_dirs(&root.join("projects"));
    for dir in dirs {
        if deadline_reached(deadline) {
            return true;
        }
        if scan_session_files(
            &dir,
            TranscriptHarness::Claude,
            max_len,
            deadline,
            out,
            |name| name.strip_suffix(".jsonl").and_then(SessionId::parse),
        ) {
            return true;
        }
    }
    false
}

fn enumerate_agy_sessions(
    root: &Path,
    max_len: usize,
    deadline: Instant,
    out: &mut Vec<SessionFile>,
) -> bool {
    scan_dir_entries(
        &root.join("brain"),
        max_len,
        deadline,
        out,
        |entry, name, out| {
            if !entry_is_dir(entry) {
                return;
            }
            let Some(id) = SessionId::parse(name) else {
                return;
            };
            let transcript = entry.path().join(".system_generated/logs/transcript.jsonl");
            push_session_file(TranscriptHarness::Antigravity, id, transcript, out);
        },
    )
}

fn enumerate_pi_sessions(
    root: &Path,
    max_len: usize,
    deadline: Instant,
    out: &mut Vec<SessionFile>,
) -> bool {
    let Ok(folders) = fs::read_dir(root.join("sessions")) else {
        return false;
    };
    for folder in folders.flatten() {
        if deadline_reached(deadline) {
            return true;
        }
        if !entry_is_dir(&folder) {
            continue;
        }
        if scan_session_files(
            &folder.path(),
            TranscriptHarness::Pi,
            max_len,
            deadline,
            out,
            |name| pi_session_id_from_name(name).and_then(SessionId::parse),
        ) {
            return true;
        }
    }
    false
}

const UUID_BYTES: usize = 36;

fn sorted_subdirs_desc(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut dirs: Vec<PathBuf> = entries
        .flatten()
        .filter(entry_is_dir)
        .map(|entry| entry.path())
        .collect();
    dirs.sort_by(|left, right| right.cmp(left));
    dirs
}

fn codex_rollout_session_id(name: &str) -> Option<SessionId> {
    let stem = name.strip_prefix("rollout-")?.strip_suffix(".jsonl")?;
    let id = stem.get(stem.len().checked_sub(UUID_BYTES)?..)?;
    crate::resume::trust::is_uuid(id)
        .then(|| SessionId::parse(id))
        .flatten()
}

fn enumerate_codex_sessions(
    root: &Path,
    max_len: usize,
    deadline: Instant,
    out: &mut Vec<SessionFile>,
) -> bool {
    let sessions = root.join("sessions");
    for year in sorted_subdirs_desc(&sessions) {
        if deadline_reached(deadline) {
            return true;
        }
        for month in sorted_subdirs_desc(&year) {
            if deadline_reached(deadline) {
                return true;
            }
            for day in sorted_subdirs_desc(&month) {
                if deadline_reached(deadline) {
                    return true;
                }
                if scan_session_files(
                    &day,
                    TranscriptHarness::Codex,
                    max_len,
                    deadline,
                    out,
                    codex_rollout_session_id,
                ) {
                    return true;
                }
            }
        }
    }
    false
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct TranscriptFile(Arc<Path>);

#[derive(Debug)]
enum Located<'a> {
    Named(&'a Path),
    LookUp,
    Unreachable(io::Error),
}

impl TranscriptFile {
    pub fn parse(text: &str) -> Result<Self, &'static str> {
        if text.len() > PATH_BYTES_MAX {
            return Err("is longer than PATH_BYTES_MAX bytes");
        }
        if text.chars().any(char::is_control) {
            return Err("has a control character");
        }
        if text == "/" {
            return Err("is the root folder");
        }
        let path = Path::new(text);
        if !path.is_absolute() {
            return Err("is not absolute");
        }
        let transcript = TranscriptFile(Arc::from(path));
        transcript.assert_bounded();
        Ok(transcript)
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        self.assert_bounded();
        &self.0
    }

    #[must_use]
    pub fn answers(&self) -> bool {
        !matches!(self.located(), Located::LookUp)
    }

    fn assert_bounded(&self) {
        assert!(self.0.is_absolute(), "a named transcript is absolute");
        assert!(
            self.0.as_os_str().len() <= PATH_BYTES_MAX,
            "a named transcript is at most PATH_BYTES_MAX bytes"
        );
    }

    fn located(&self) -> Located<'_> {
        self.assert_bounded();
        match fs::metadata(&self.0) {
            Ok(metadata) if metadata.is_file() => Located::Named(&self.0),
            Ok(_) => Located::LookUp,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                Located::LookUp
            }
            Err(error) => Located::Unreachable(io::Error::new(
                error.kind(),
                format!("{}: {error}", self.0.display()),
            )),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TranscriptHarness {
    Claude,
    Antigravity,
    Pi,
    Codex,
}

impl TranscriptHarness {
    pub const ALL: [TranscriptHarness; 4] = [
        TranscriptHarness::Claude,
        TranscriptHarness::Antigravity,
        TranscriptHarness::Pi,
        TranscriptHarness::Codex,
    ];

    #[must_use]
    pub const fn index(self) -> usize {
        match self {
            TranscriptHarness::Claude => 0,
            TranscriptHarness::Antigravity => 1,
            TranscriptHarness::Pi => 2,
            TranscriptHarness::Codex => 3,
        }
    }

    #[must_use]
    pub const fn harness(self) -> Harness {
        match self {
            TranscriptHarness::Claude => Harness::ClaudeCode,
            TranscriptHarness::Antigravity => Harness::Antigravity,
            TranscriptHarness::Pi => Harness::Pi,
            TranscriptHarness::Codex => Harness::Codex,
        }
    }

    #[must_use]
    pub const fn of(harness: Harness) -> Option<TranscriptHarness> {
        let mut index = 0;
        while index < TranscriptHarness::ALL.len() {
            let reader = TranscriptHarness::ALL[index];
            if reader.harness().is(harness) {
                return Some(reader);
            }
            index += 1;
        }
        None
    }

    const fn kinds(self) -> &'static [&'static str] {
        match self {
            TranscriptHarness::Claude => &KINDS,
            TranscriptHarness::Antigravity => &AGY_KINDS,
            TranscriptHarness::Pi => &PI_KINDS,
            TranscriptHarness::Codex => &CODEX_KINDS,
        }
    }

    const fn note_fn(self) -> fn(&Value) -> Note {
        match self {
            TranscriptHarness::Claude => note_claude,
            TranscriptHarness::Antigravity => note_agy,
            TranscriptHarness::Pi => note_pi,
            TranscriptHarness::Codex => note_codex,
        }
    }
}

const fn transcript_harness_indices_match_all() -> bool {
    let mut index = 0;
    while index < TranscriptHarness::ALL.len() {
        if TranscriptHarness::ALL[index].index() != index {
            return false;
        }
        index += 1;
    }
    true
}

const _: () = assert!(
    transcript_harness_indices_match_all(),
    "TranscriptHarness::index matches its slot in TranscriptHarness::ALL"
);

const fn every_transcript_harness_has_one_reader() -> bool {
    let mut harness = 0;
    while harness < Harness::ALL.len() {
        let of = Harness::ALL[harness];
        let mut readers = 0;
        let mut index = 0;
        while index < TranscriptHarness::ALL.len() {
            if TranscriptHarness::ALL[index].harness().is(of) {
                readers += 1;
            }
            index += 1;
        }
        let wanted = if of.topics().has_transcript() { 1 } else { 0 };
        if readers != wanted {
            return false;
        }
        harness += 1;
    }
    true
}

const _: () = assert!(
    every_transcript_harness_has_one_reader(),
    "each harness declaring transcript topics has one TranscriptHarness reader in transcripts.rs"
);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TailLines(String);

impl TailLines {
    pub fn new(lines: String) -> Result<Self, String> {
        if lines.len() > TAILS_BYTES {
            return Err(format!(
                "transcript end: {} bytes, of {TAILS_BYTES} at the most",
                lines.len()
            ));
        }
        Ok(TailLines(lines))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

pub type Ends = HashMap<SessionId, Result<TranscriptEnd, String>>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TranscriptEnd {
    Claude(TailLines),
    Antigravity(TailLines),
    Pi(TailLines),
    Codex(TailLines),
}

impl TranscriptEnd {
    fn of(harness: TranscriptHarness, lines: TailLines) -> Self {
        match harness {
            TranscriptHarness::Claude => TranscriptEnd::Claude(lines),
            TranscriptHarness::Antigravity => TranscriptEnd::Antigravity(lines),
            TranscriptHarness::Pi => TranscriptEnd::Pi(lines),
            TranscriptHarness::Codex => TranscriptEnd::Codex(lines),
        }
    }

    #[must_use]
    pub fn lines(&self) -> &str {
        match self {
            TranscriptEnd::Claude(lines)
            | TranscriptEnd::Antigravity(lines)
            | TranscriptEnd::Pi(lines)
            | TranscriptEnd::Codex(lines) => lines.as_str(),
        }
    }

    #[must_use]
    pub fn to_api(&self) -> api::transcript_ends_response::TranscriptEnd {
        let (harness, lines) = match self {
            TranscriptEnd::Claude(lines) => (api::Harness::ClaudeCode, lines),
            TranscriptEnd::Antigravity(lines) => (api::Harness::Antigravity, lines),
            TranscriptEnd::Pi(lines) => (api::Harness::Pi, lines),
            TranscriptEnd::Codex(lines) => (api::Harness::Codex, lines),
        };
        api::transcript_ends_response::TranscriptEnd {
            harness: harness.into(),
            lines: lines.as_str().to_owned(),
        }
    }

    pub fn of_api(said: api::transcript_ends_response::TranscriptEnd) -> Result<Self, String> {
        let lines = TailLines::new(said.lines)?;
        let harness = match api::Harness::try_from(said.harness) {
            Ok(api::Harness::Unspecified) => return Err("it names no harness".to_owned()),
            Ok(api::Harness::Custom) => {
                return Err("custom agents have no transcript reader".to_owned());
            }
            Ok(_) => Harness::said(Some(said.harness))?,
            Err(_) => {
                return Err(format!(
                    "harness {} is one this lune does not know",
                    said.harness
                ));
            }
        };
        if let Some(why) = harness.topics().unread_why() {
            return Err(why.to_owned());
        }
        let reader =
            TranscriptHarness::of(harness).expect("a harness with transcript topics has a reader");
        Ok(TranscriptEnd::of(reader, lines))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reading {
    ids: Vec<SessionId>,
    share: usize,
}

impl Reading {
    pub fn new(ids: Vec<SessionId>, share: usize) -> Result<Reading, String> {
        if ids.len() > IDS_MAX {
            return Err(too_many(ids.len()));
        }
        if share == 0 {
            return Err("share: no bytes of each transcript".to_owned());
        }
        if ids.len().max(1).saturating_mul(share) > TAILS_BYTES {
            return Err(format!(
                "share: {share} bytes of each of {} transcripts, of {TAILS_BYTES} together at the \
                 most",
                ids.len()
            ));
        }
        Ok(Reading { ids, share })
    }

    #[must_use]
    pub fn ids(&self) -> &[SessionId] {
        &self.ids
    }

    #[must_use]
    pub fn share(&self) -> usize {
        self.share
    }

    pub fn shared<K>(groups: Vec<(K, Vec<SessionId>)>) -> Result<Vec<(K, Reading)>, String> {
        let count: usize = groups.iter().map(|(_, ids)| ids.len()).sum();
        if count > IDS_MAX {
            return Err(too_many(count));
        }
        let share = TAILS_BYTES / count.max(1);
        Ok(groups
            .into_iter()
            .map(|(with, ids)| (with, Reading { ids, share }))
            .collect())
    }

    pub fn of(ids: &[String], share: u32) -> Result<Reading, String> {
        let parsed: Option<Vec<SessionId>> = ids.iter().map(|id| SessionId::parse(id)).collect();
        let Some(parsed) = parsed else {
            let named = ids.iter().find(|id| SessionId::parse(id).is_none());
            return Err(format!(
                "ids: {:?} names no session",
                named.map_or("", String::as_str)
            ));
        };
        Reading::new(parsed, usize::try_from(share).unwrap_or(usize::MAX))
    }

    #[must_use]
    pub fn asked(&self, on: Option<On>) -> TranscriptEndsRequest {
        let ids = self.ids.iter().map(|id| id.as_str().to_owned()).collect();
        let share = u32::try_from(self.share).unwrap_or(u32::MAX);
        TranscriptEndsRequest { on, ids, share }
    }

    #[must_use]
    pub(crate) fn ends(&self, folders: &Folders, runs_in: &RunsIn) -> Ends {
        assert!(self.ids.len() <= IDS_MAX, "reading stays within IDS_MAX");
        let mut ends: Ends = HashMap::new();
        for harness in TranscriptHarness::ALL {
            let mut wanted: Vec<(SessionId, Located<'_>)> = Vec::new();
            for id in &self.ids {
                if !matches!(ends.get(id), Some(Ok(_)))
                    && runs_in.may_hold(harness, id)
                    && !wanted.iter().any(|(wanted_id, _)| wanted_id == id)
                {
                    wanted.push((id.clone(), runs_in.located(harness, id)));
                }
            }
            assert!(wanted.len() <= self.ids.len(), "each id is wanted once");
            let unnamed: Vec<SessionId> = wanted
                .iter()
                .filter(|(_, located)| matches!(located, Located::LookUp))
                .map(|(id, _)| id.clone())
                .collect();
            let root = folders.folder(harness).filter(|_| !unnamed.is_empty());
            let looked = root.map(|root| lookup(harness, root, &unnamed, runs_in));
            for (id, located) in wanted {
                let found = match located {
                    Located::Named(path) => Ok(Some(path)),
                    Located::Unreachable(error) => Err(error.to_string()),
                    Located::LookUp => match &looked {
                        Some(looked) => looked
                            .path(&id)
                            .map(|path| path.map(PathBuf::as_path))
                            .map_err(|why| format!("it was not found, and {why}")),
                        None => Ok(None),
                    },
                };
                let read = match found {
                    Ok(None) => continue,
                    Ok(Some(path)) => match end(path, self.share, harness.kinds()) {
                        Ok(tail) => Ok(TranscriptEnd::of(harness, tail)),
                        Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                        Err(error) => Err(format!("{}: {error}", path.display())),
                    },
                    Err(why) => Err(why),
                };
                match read {
                    Ok(end) => {
                        ends.insert(id, Ok(end));
                    }
                    Err(why) => {
                        ends.entry(id).or_insert(Err(why));
                    }
                }
            }
        }
        assert!(
            ends.len() <= self.ids.len(),
            "at most one transcript end per requested id"
        );
        ends
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum Holds {
    #[default]
    NotRun,
    Unnamed,
    Named(TranscriptFile),
}

impl Holds {
    fn run(&mut self, transcript: Option<&TranscriptFile>) {
        let Some(named) = transcript else {
            if matches!(self, Holds::NotRun) {
                *self = Holds::Unnamed;
            }
            return;
        };
        if let Holds::Named(kept) = &*self
            && kept <= named
        {
            return;
        }
        *self = Holds::Named(named.clone());
    }
}

#[derive(Clone, Copy)]
enum HarnessRun<'a> {
    Claude(&'a Cwd),
    Antigravity,
    Pi(Option<&'a TranscriptFile>),
    Codex,
}

impl HarnessRun<'_> {
    const fn harness(&self) -> TranscriptHarness {
        match self {
            HarnessRun::Claude(_) => TranscriptHarness::Claude,
            HarnessRun::Antigravity => TranscriptHarness::Antigravity,
            HarnessRun::Pi(_) => TranscriptHarness::Pi,
            HarnessRun::Codex => TranscriptHarness::Codex,
        }
    }
}

#[derive(Debug, Default)]
struct Runs {
    claude: BTreeSet<Cwd>,
    antigravity: bool,
    pi: Holds,
    codex: bool,
}

impl Runs {
    fn run(&mut self, run: HarnessRun<'_>) {
        let reader = run.harness();
        match run {
            HarnessRun::Claude(cwd) => {
                self.claude.insert(cwd.clone());
            }
            HarnessRun::Antigravity => self.antigravity = true,
            HarnessRun::Pi(transcript) => self.pi.run(transcript),
            HarnessRun::Codex => self.codex = true,
        }
        assert!(
            self.runs_in(reader),
            "an agent's session runs in its harness"
        );
    }

    fn runs_in(&self, harness: TranscriptHarness) -> bool {
        match harness {
            TranscriptHarness::Claude => !self.claude.is_empty(),
            TranscriptHarness::Antigravity => self.antigravity,
            TranscriptHarness::Pi => self.pi != Holds::NotRun,
            TranscriptHarness::Codex => self.codex,
        }
    }

    fn transcript(&self, harness: TranscriptHarness) -> Option<&TranscriptFile> {
        match (harness, &self.pi) {
            (TranscriptHarness::Pi, Holds::Named(transcript)) => Some(transcript),
            (TranscriptHarness::Pi, Holds::NotRun | Holds::Unnamed)
            | (
                TranscriptHarness::Claude
                | TranscriptHarness::Antigravity
                | TranscriptHarness::Codex,
                _,
            ) => None,
        }
    }
}

#[derive(Debug, Default)]
pub struct RunsIn {
    known: HashMap<SessionId, Runs>,
}

impl RunsIn {
    #[must_use]
    pub fn of(agents: &[Agent]) -> Self {
        let mut known: HashMap<SessionId, Runs> = HashMap::new();
        for agent in agents {
            let Some(reader) = TranscriptHarness::of(agent.harness) else {
                continue;
            };
            let Some(id) = agent
                .session_id
                .as_ref()
                .and_then(|id| SessionId::parse(id.as_str()))
            else {
                continue;
            };
            assert!(
                agent.transcript.is_none() || reader == TranscriptHarness::Pi,
                "only pi names its transcript"
            );
            let run = match reader {
                TranscriptHarness::Claude => HarnessRun::Claude(&agent.cwd),
                TranscriptHarness::Antigravity => HarnessRun::Antigravity,
                TranscriptHarness::Pi => HarnessRun::Pi(agent.transcript.as_ref()),
                TranscriptHarness::Codex => HarnessRun::Codex,
            };
            known.entry(id).or_default().run(run);
        }
        assert!(known.len() <= agents.len(), "at most one entry per agent");
        RunsIn { known }
    }

    #[must_use]
    pub fn claude_cwds(&self, id: &SessionId) -> &BTreeSet<Cwd> {
        const EMPTY: &BTreeSet<Cwd> = &BTreeSet::new();
        self.known.get(id).map_or(EMPTY, |runs| &runs.claude)
    }

    #[must_use]
    pub fn transcript(
        &self,
        harness: TranscriptHarness,
        id: &SessionId,
    ) -> Option<&TranscriptFile> {
        self.known.get(id)?.transcript(harness)
    }

    fn located(&self, harness: TranscriptHarness, id: &SessionId) -> Located<'_> {
        self.transcript(harness, id)
            .map_or(Located::LookUp, TranscriptFile::located)
    }

    fn may_hold(&self, harness: TranscriptHarness, id: &SessionId) -> bool {
        self.known.get(id).is_none_or(|runs| runs.runs_in(harness))
    }
}

fn agy_file(agy: &Path, id: &SessionId) -> Option<PathBuf> {
    assert_ne!(id.as_str(), "");
    assert!(!id.as_str().contains('/'));
    let path = agy
        .join("brain")
        .join(id.as_str())
        .join(".system_generated/logs/transcript.jsonl");
    path.is_file().then_some(path)
}

#[derive(Debug, PartialEq, Eq)]
enum Lookup {
    Resolved(HashMap<SessionId, Result<PathBuf, String>>),
    Partial {
        found: HashMap<SessionId, PathBuf>,
        why: String,
    },
}

impl Lookup {
    fn of(found: HashMap<SessionId, PathBuf>, unread: Option<String>, wanted: usize) -> Self {
        assert!(
            found.len() <= wanted,
            "found sessions cannot exceed wanted count"
        );
        match unread {
            Some(why) if found.len() < wanted => Lookup::Partial { found, why },
            _ => Lookup::Resolved(found.into_iter().map(|(id, path)| (id, Ok(path))).collect()),
        }
    }

    fn each(ids: &[SessionId], path: impl Fn(&SessionId) -> Option<PathBuf>) -> Self {
        Lookup::Resolved(
            ids.iter()
                .filter_map(|id| Some((id.clone(), Ok(path(id)?))))
                .collect(),
        )
    }

    fn path(&self, id: &SessionId) -> Result<Option<&PathBuf>, &str> {
        match self {
            Lookup::Resolved(entries) => match entries.get(id) {
                Some(Ok(path)) => Ok(Some(path)),
                Some(Err(why)) => Err(why.as_str()),
                None => Ok(None),
            },
            Lookup::Partial { found, why } => found.get(id).map(Some).ok_or(why.as_str()),
        }
    }
}

fn lookup(
    harness: TranscriptHarness,
    root: &Folder,
    ids: &[SessionId],
    runs_in: &RunsIn,
) -> Lookup {
    assert!(
        ids.len() <= crate::statuses::AGENTS_MAX,
        "a transcript lookup stays within AGENTS_MAX"
    );
    match harness {
        TranscriptHarness::Claude => claude_sessions(root, ids, runs_in),
        TranscriptHarness::Antigravity => Lookup::each(ids, |id| agy_file(root, id)),
        TranscriptHarness::Pi => pi_sessions(root, ids, PI_ENTRIES_MAX),
        TranscriptHarness::Codex => codex_sessions(root, ids),
    }
}

fn claude_sessions(claude: &Folder, ids: &[SessionId], runs_in: &RunsIn) -> Lookup {
    assert!(
        ids.len() <= crate::statuses::AGENTS_MAX,
        "a claude lookup stays within AGENTS_MAX"
    );
    let projects = claude.join("projects");
    let mut dirs = None;
    let mut entries = HashMap::new();
    for id in ids {
        if entries.contains_key(id) {
            continue;
        }
        let expected = runs_in
            .claude_cwds(id)
            .iter()
            .find_map(|cwd| find_in_expected_dir(&projects, cwd, id));
        let found = expected.or_else(|| {
            let scanned = dirs.get_or_insert_with(|| project_dirs(&projects));
            found_in(scanned, id)
        });
        if let Some(path) = found {
            entries.insert(id.clone(), Ok(path));
        }
    }
    assert!(entries.len() <= ids.len());
    Lookup::Resolved(entries)
}

fn codex_sessions(codex: &Folder, ids: &[SessionId]) -> Lookup {
    assert!(
        ids.len() <= crate::statuses::AGENTS_MAX,
        "a codex lookup stays within AGENTS_MAX"
    );
    let mut cache = crate::codex_rollout::DayCache::in_codex(codex);
    let mut entries = HashMap::new();
    for id in ids {
        if entries.contains_key(id) {
            continue;
        }
        match cache.rollout_of(id.as_str()) {
            Ok(Some(path)) => {
                entries.insert(id.clone(), Ok(path));
            }
            Ok(None) => {}
            Err(why) => {
                entries.insert(id.clone(), Err(why));
            }
        }
    }
    assert!(entries.len() <= ids.len());
    Lookup::Resolved(entries)
}

enum Unlisted {
    Over(String),
    Unread(String),
}

fn pi_sessions(pi: &Path, ids: &[SessionId], entries_max: usize) -> Lookup {
    assert!(
        ids.len() <= crate::statuses::AGENTS_MAX,
        "a pi lookup stays within AGENTS_MAX"
    );
    assert!(entries_max > 0, "a pi lookup reads some entries");
    let wanted: HashMap<&str, &SessionId> = ids.iter().map(|id| (id.as_str(), id)).collect();
    if wanted.is_empty() {
        return Lookup::Resolved(HashMap::new());
    }
    let mut entries_read = 0;
    let mut found: HashMap<SessionId, PathBuf> = HashMap::new();
    let mut unread = None;
    let folders = match pi_listed(&pi.join("sessions"), &mut entries_read, entries_max) {
        Ok(folders) => folders,
        Err(Unlisted::Over(why) | Unlisted::Unread(why)) => {
            return Lookup::of(found, Some(why), wanted.len());
        }
    };
    for folder in folders.iter().filter(|folder| folder.is_dir()) {
        let folder_found =
            match pi_scan_folder(folder, &wanted, &found, &mut entries_read, entries_max) {
                Ok(folder_found) => folder_found,
                Err(Unlisted::Over(why)) => {
                    unread = Some(why);
                    break;
                }
                Err(Unlisted::Unread(why)) => {
                    unread.get_or_insert(why);
                    continue;
                }
            };
        for (id, path) in folder_found {
            let replaced = found.insert(id, path);
            assert!(
                replaced.is_none(),
                "pi_scan_folder only returns unfound ids"
            );
        }
        if found.len() == wanted.len() {
            break;
        }
    }
    assert!(entries_read <= entries_max);
    assert!(
        found.len() <= wanted.len(),
        "at most one session per asked id"
    );
    for (id, path) in &found {
        assert_eq!(pi_session_id(path), Some(id.as_str()));
    }
    Lookup::of(found, unread, wanted.len())
}

fn pi_scan_folder(
    folder: &Path,
    wanted: &HashMap<&str, &SessionId>,
    found: &HashMap<SessionId, PathBuf>,
    entries_read: &mut usize,
    entries_max: usize,
) -> Result<HashMap<SessionId, PathBuf>, Unlisted> {
    assert!(entries_max > 0, "a pi folder scan reads some entries");
    assert!(*entries_read <= entries_max);
    assert!(found.len() < wanted.len(), "some wanted ids remain unfound");
    let unread = |error: io::Error| Unlisted::Unread(format!("{}: {error}", folder.display()));
    let entries = match fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(HashMap::new()),
        Err(error) => return Err(unread(error)),
    };
    let mut folder_found: HashMap<SessionId, PathBuf> = HashMap::new();
    for entry in entries {
        if *entries_read < entries_max {
            *entries_read += 1;
        } else {
            return Err(Unlisted::Over(format!(
                "{}: pi's sessions are over {entries_max} entries, so lune reads no further",
                folder.display()
            )));
        }
        let entry = entry.map_err(unread)?;
        let file_name = entry.file_name();
        let Some(id) = file_name.to_str().and_then(pi_session_id_from_name) else {
            continue;
        };
        let Some(&session_id) = wanted.get(id) else {
            continue;
        };
        if found.contains_key(session_id) {
            continue;
        }
        let path = entry.path();
        if folder_found
            .get(session_id)
            .is_some_and(|kept| kept <= &path)
        {
            continue;
        }
        if path.is_file() {
            folder_found.insert(session_id.clone(), path);
        }
    }
    assert!(*entries_read <= entries_max);
    assert!(
        folder_found.len() <= wanted.len() - found.len(),
        "a pi folder scan finds at most the remaining wanted ids"
    );
    Ok(folder_found)
}

fn pi_listed(
    folder: &Path,
    entries_read: &mut usize,
    entries_max: usize,
) -> Result<Vec<PathBuf>, Unlisted> {
    let unread = |error: io::Error| Unlisted::Unread(format!("{}: {error}", folder.display()));
    let entries = match fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(unread(error)),
    };
    let mut paths = Vec::new();
    for entry in entries {
        if *entries_read < entries_max {
            *entries_read += 1;
        } else {
            return Err(Unlisted::Over(format!(
                "{}: pi's sessions are over {entries_max} entries, so lune reads no further",
                folder.display()
            )));
        }
        paths.push(entry.map_err(unread)?.path());
    }
    paths.sort();
    assert!(*entries_read <= entries_max);
    Ok(paths)
}

fn pi_session_id_from_name(name: &str) -> Option<&str> {
    let (stamp, id) = name.strip_suffix(".jsonl")?.rsplit_once('_')?;
    (!stamp.is_empty()).then_some(id)
}

fn pi_session_id(path: &Path) -> Option<&str> {
    pi_session_id_from_name(path.file_name()?.to_str()?)
}

pub const PROJECT_DIRS_MAX: usize = 4096;

const _: () = assert!(PROJECT_DIRS_MAX > 0);

#[must_use]
pub fn claude_project_dir_name(cwd: &Cwd) -> String {
    cwd.as_str()
        .replace(|ch: char| !ch.is_ascii_alphanumeric(), "-")
}

#[must_use]
pub fn find_in_expected_dir(projects: &Path, cwd: &Cwd, id: &SessionId) -> Option<PathBuf> {
    find_in(&[projects.join(claude_project_dir_name(cwd))], id)
}

#[must_use]
pub fn claude_project_dirs(projects: &Path) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = fs::read_dir(projects)
        .into_iter()
        .flatten()
        .take(PROJECT_DIRS_MAX)
        .filter_map(|entry| Some(entry.ok()?.path()))
        .collect();
    assert!(dirs.len() <= PROJECT_DIRS_MAX);
    dirs.sort();
    dirs
}

#[must_use]
pub fn find_in(dirs: &[PathBuf], id: &SessionId) -> Option<PathBuf> {
    assert!(dirs.len() <= PROJECT_DIRS_MAX);
    let file = format!("{}.jsonl", id.as_str());
    dirs.iter()
        .map(|dir| dir.join(&file))
        .find(|path| path.is_file())
}

fn project_dirs(projects: &Path) -> Vec<PathBuf> {
    claude_project_dirs(projects)
}

fn found_in(dirs: &[PathBuf], id: &SessionId) -> Option<PathBuf> {
    find_in(dirs, id)
}

#[must_use]
pub fn find(projects: &Path, id: &SessionId) -> Option<PathBuf> {
    found_in(&project_dirs(projects), id)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShareBytes(usize);

impl ShareBytes {
    pub const fn new(bytes: usize) -> Result<Self, &'static str> {
        if bytes == 0 {
            return Err("a tail keeps at least one byte");
        }
        if bytes > WINDOW_BYTES as usize {
            return Err("a tail's share fits within the window");
        }
        Ok(Self(bytes))
    }

    #[must_use]
    pub const fn constant<const BYTES: usize>() -> Self {
        const {
            assert!(BYTES > 0, "a tail keeps at least one byte");
            assert!(
                BYTES <= WINDOW_BYTES as usize,
                "a tail's share fits within the window"
            );
        }
        Self(BYTES)
    }

    #[must_use]
    pub const fn get(self) -> usize {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StepsMax(usize);

impl StepsMax {
    pub const fn new(steps: usize) -> Result<Self, &'static str> {
        if steps > STEPS_MAX {
            return Err("steps kept fit within the maximum");
        }
        Ok(Self(steps))
    }

    #[must_use]
    pub const fn constant<const STEPS: usize>() -> Self {
        const {
            assert!(STEPS <= STEPS_MAX, "steps kept fit within the maximum");
        }
        Self(STEPS)
    }

    #[must_use]
    pub const fn get(self) -> usize {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TailLimits {
    share_bytes_max: ShareBytes,
    steps_max: StepsMax,
}

impl TailLimits {
    #[must_use]
    pub const fn new(share_bytes_max: ShareBytes, steps_max: StepsMax) -> Self {
        Self {
            share_bytes_max,
            steps_max,
        }
    }

    #[must_use]
    pub const fn share_bytes_max(self) -> ShareBytes {
        self.share_bytes_max
    }

    #[must_use]
    pub const fn steps_max(self) -> StepsMax {
        self.steps_max
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileIdentity {
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileStamp {
    identity: FileIdentity,
    bytes: u64,
}

impl FileStamp {
    fn of(meta: &fs::Metadata) -> Self {
        #[cfg(unix)]
        let identity = {
            use std::os::unix::fs::MetadataExt as _;
            FileIdentity {
                dev: meta.dev(),
                ino: meta.ino(),
            }
        };
        #[cfg(not(unix))]
        let identity = FileIdentity {};
        FileStamp {
            identity,
            bytes: meta.len(),
        }
    }
}

#[derive(Debug)]
struct KeptRecord {
    offset: u64,
    bytes: usize,
    note: Note,
}

#[derive(Debug)]
struct KeptWindow {
    records: VecDeque<KeptRecord>,
    bytes: usize,
    share_bytes_max: ShareBytes,
}

impl KeptWindow {
    fn new(share_bytes_max: ShareBytes) -> Self {
        Self {
            records: VecDeque::new(),
            bytes: 0,
            share_bytes_max,
        }
    }

    fn push(&mut self, offset: u64, record: &str, harness: TranscriptHarness) {
        if let Some(last) = self.records.back() {
            assert!(
                offset > last.offset,
                "records arrive at strictly increasing offsets"
            );
        }
        if !harness.kinds().iter().any(|kind| record.contains(kind)) {
            return;
        }
        let bytes = record.len() + 1;
        if bytes > self.share_bytes_max.get() {
            self.records.clear();
            self.bytes = 0;
            return;
        }
        self.records.push_back(KeptRecord {
            offset,
            bytes,
            note: noted(record, harness.note_fn()),
        });
        self.bytes += bytes;
        while self.bytes > self.share_bytes_max.get() {
            self.forget_first();
        }
        assert!(self.bytes <= self.share_bytes_max.get());
    }

    fn evict_before(&mut self, window_offset: u64) {
        while self
            .records
            .front()
            .is_some_and(|record| record.offset < window_offset)
        {
            self.forget_first();
        }
        if let Some(first) = self.records.front() {
            assert!(first.offset >= window_offset);
        }
    }

    fn forget_first(&mut self) {
        let forgot = self
            .records
            .pop_front()
            .expect("a tail forgetting a record keeps at least one");
        assert!(
            self.bytes >= forgot.bytes,
            "kept bytes cover every kept record"
        );
        self.bytes -= forgot.bytes;
        if self.records.is_empty() {
            assert_eq!(self.bytes, 0);
        }
    }

    fn notes(&self) -> impl Iterator<Item = Cow<'_, Note>> {
        self.records
            .iter()
            .map(|record| Cow::Borrowed(&record.note))
    }
}

#[derive(Debug)]
enum TailState {
    Unread,
    Torn {
        identity: FileIdentity,
        read_offset: u64,
    },
    Aligned {
        identity: FileIdentity,
        read_offset: u64,
        pending_bytes: u64,
        kept: KeptWindow,
    },
}

impl TailState {
    fn seen_stamp(&self) -> Option<FileStamp> {
        match self {
            TailState::Unread => None,
            TailState::Torn {
                identity,
                read_offset,
            } => Some(FileStamp {
                identity: *identity,
                bytes: *read_offset,
            }),
            TailState::Aligned {
                identity,
                read_offset,
                pending_bytes,
                ..
            } => Some(FileStamp {
                identity: *identity,
                bytes: *read_offset + *pending_bytes,
            }),
        }
    }
}

#[derive(Debug)]
pub struct Tail {
    path: PathBuf,
    harness: TranscriptHarness,
    limits: TailLimits,
    state: TailState,
}

impl Tail {
    pub fn new(
        path: PathBuf,
        harness: TranscriptHarness,
        limits: TailLimits,
    ) -> Result<Tail, &'static str> {
        if path.as_os_str().is_empty() {
            return Err("a tail reads a named path");
        }
        Ok(Tail {
            path,
            harness,
            limits,
            state: TailState::Unread,
        })
    }

    #[must_use]
    pub const fn harness(&self) -> TranscriptHarness {
        self.harness
    }

    pub fn grown(&mut self) -> io::Result<Option<Digest>> {
        if self.state.seen_stamp() == Some(FileStamp::of(&fs::metadata(&self.path)?)) {
            return Ok(None);
        }
        let mut file = File::open(&self.path)?;
        let stamp = FileStamp::of(&file.metadata()?);
        if self.state.seen_stamp() == Some(stamp) {
            return Ok(None);
        }
        let limits = self.limits;
        let harness = self.harness;
        match &mut self.state {
            TailState::Torn {
                identity,
                read_offset,
            } if *identity == stamp.identity
                && stamp.bytes >= *read_offset
                && stamp.bytes - *read_offset <= WINDOW_BYTES =>
            {
                let appended_bytes =
                    read_slice(&mut file, *read_offset, stamp.bytes - *read_offset)?;
                self.state = apply_torn(
                    *identity,
                    *read_offset,
                    &appended_bytes,
                    stamp.bytes,
                    limits.share_bytes_max,
                    harness,
                );
            }
            TailState::Aligned {
                identity,
                read_offset,
                pending_bytes,
                kept,
            } if *identity == stamp.identity
                && stamp.bytes >= *read_offset + *pending_bytes
                && stamp.bytes - *read_offset <= WINDOW_BYTES =>
            {
                let appended_bytes =
                    read_slice(&mut file, *read_offset, stamp.bytes - *read_offset)?;
                let trailing = take_aligned(read_offset, kept, &appended_bytes, harness);
                kept.evict_before(stamp.bytes.saturating_sub(WINDOW_BYTES));
                *pending_bytes = trailing;
            }
            _ => {
                let window_offset = stamp.bytes.saturating_sub(WINDOW_BYTES);
                if window_offset == 0 {
                    let appended_bytes = read_slice(&mut file, 0, stamp.bytes)?;
                    let mut read_offset = 0;
                    let mut kept = KeptWindow::new(limits.share_bytes_max);
                    let pending_bytes =
                        take_aligned(&mut read_offset, &mut kept, &appended_bytes, harness);
                    self.state = TailState::Aligned {
                        identity: stamp.identity,
                        read_offset,
                        pending_bytes,
                        kept,
                    };
                } else {
                    let read_offset = window_offset - 1;
                    let appended_bytes =
                        read_slice(&mut file, read_offset, stamp.bytes - read_offset)?;
                    self.state = apply_torn(
                        stamp.identity,
                        read_offset,
                        &appended_bytes,
                        stamp.bytes,
                        limits.share_bytes_max,
                        harness,
                    );
                }
            }
        }
        let digest = match &self.state {
            TailState::Unread | TailState::Torn { .. } => Digest {
                title: None,
                asked: None,
                steps: Vec::new(),
            },
            TailState::Aligned { kept, .. } => fold(kept.notes(), self.limits.steps_max),
        };
        assert!(digest.steps.len() <= self.limits.steps_max.get());
        Ok(Some(digest))
    }
}

fn read_slice(file: &mut File, seek_offset: u64, read_bytes: u64) -> io::Result<Vec<u8>> {
    assert!(
        read_bytes <= WINDOW_BYTES + 1,
        "a look reads no more than the window"
    );
    file.seek(SeekFrom::Start(seek_offset))?;
    let capacity = usize::try_from(read_bytes).expect("window read fits in memory");
    let mut appended_bytes = Vec::with_capacity(capacity);
    file.take(read_bytes).read_to_end(&mut appended_bytes)?;
    let read_actual = u64::try_from(appended_bytes.len()).expect("slice length fits in u64");
    if read_actual < read_bytes {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "transcript shrank while reading",
        ));
    }
    assert_eq!(read_actual, read_bytes);
    Ok(appended_bytes)
}

fn apply_torn(
    identity: FileIdentity,
    mut read_offset: u64,
    appended_bytes: &[u8],
    file_bytes: u64,
    share_bytes_max: ShareBytes,
    harness: TranscriptHarness,
) -> TailState {
    let read_len = u64::try_from(appended_bytes.len()).expect("slice length fits in u64");
    assert_eq!(
        read_offset + read_len,
        file_bytes,
        "torn read reaches the file's end"
    );
    let Some(end) = appended_bytes.iter().position(|&byte| byte == b'\n') else {
        return TailState::Torn {
            identity,
            read_offset: file_bytes,
        };
    };
    read_offset += u64::try_from(end).expect("line length fits in u64") + 1;
    let mut kept = KeptWindow::new(share_bytes_max);
    let pending_bytes = take_aligned(
        &mut read_offset,
        &mut kept,
        &appended_bytes[end + 1..],
        harness,
    );
    kept.evict_before(file_bytes.saturating_sub(WINDOW_BYTES));
    TailState::Aligned {
        identity,
        read_offset,
        pending_bytes,
        kept,
    }
}

fn take_aligned(
    read_offset: &mut u64,
    kept: &mut KeptWindow,
    appended_bytes: &[u8],
    harness: TranscriptHarness,
) -> u64 {
    let read_max = usize::try_from(WINDOW_BYTES + 1).expect("window fits in memory");
    assert!(
        appended_bytes.len() <= read_max,
        "a look takes no more than the window"
    );
    let read_before = *read_offset;
    let mut rest = appended_bytes;
    while let Some(end) = rest.iter().position(|&byte| byte == b'\n') {
        let record = String::from_utf8_lossy(&rest[..end]);
        let record = record.strip_suffix('\r').unwrap_or(&record);
        kept.push(*read_offset, record, harness);
        let line_bytes = u64::try_from(end).expect("line length fits in u64") + 1;
        *read_offset += line_bytes;
        rest = &rest[end + 1..];
    }
    let consumed = *read_offset - read_before;
    let trailing = u64::try_from(rest.len()).expect("slice length fits in u64");
    let total = u64::try_from(appended_bytes.len()).expect("slice length fits in u64");
    assert_eq!(
        consumed + trailing,
        total,
        "every byte read is consumed or awaits newline"
    );
    trailing
}

pub fn last_said(path: &Path, chars_max: usize) -> io::Result<Option<String>> {
    Ok(last_said_in(
        end(path, TAILS_BYTES, &ALL_KINDS)?.as_str(),
        chars_max,
    ))
}

pub fn pi_last_said(path: &Path, chars_max: usize) -> io::Result<Option<String>> {
    Ok(pi_last_said_in(
        end(path, TAILS_BYTES, &PI_KINDS)?.as_str(),
        chars_max,
    ))
}

pub fn said_after(path: &Path, from: u64, chars_max: usize) -> io::Result<Option<String>> {
    let window = window_after(path, from)?;
    Ok(window.and_then(|window| last_said_in(&window, chars_max)))
}

pub fn claude_turn_ended_after(path: &Path, from: u64) -> io::Result<bool> {
    let window = window_after(path, from)?;
    Ok(window.is_some_and(|window| window.lines().any(|line| line.contains(CLAUDE_TURN_END))))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LastTurn {
    Ended(Option<String>),
    Interrupted,
    Open,
    Unasked,
}

pub fn claude_last_turn(path: &Path, chars_max: usize) -> io::Result<LastTurn> {
    let window = window_after(path, 0)?;
    Ok(window.map_or(LastTurn::Unasked, |window| last_turn_in(&window, chars_max)))
}

#[must_use]
pub fn find_codex(codex: &Folder, session: &SessionId) -> Option<PathBuf> {
    let mut cache = crate::codex_rollout::DayCache::in_codex(codex);
    cache.rollout_of(session.as_str()).ok().flatten()
}

pub fn codex_last_said(path: &Path, chars_max: usize) -> io::Result<Option<String>> {
    Ok(codex_last_said_in(
        end(path, TAILS_BYTES, &CODEX_KINDS)?.as_str(),
        chars_max,
    ))
}

pub fn codex_said_after(path: &Path, from: u64, chars_max: usize) -> io::Result<Option<String>> {
    let window = window_after(path, from)?;
    Ok(window.and_then(|window| codex_last_said_in(&window, chars_max)))
}

pub fn codex_turn_ended_after(path: &Path, from: u64) -> io::Result<bool> {
    let window = window_after(path, from)?;
    Ok(window.is_some_and(|window| {
        window.lines().any(|line| {
            serde_json::from_str::<Value>(line)
                .ok()
                .and_then(|record| codex_record(&record))
                .is_some_and(|parsed| {
                    matches!(
                        parsed,
                        CodexRecord::TaskComplete { .. } | CodexRecord::TurnAborted
                    )
                })
        })
    }))
}

pub fn codex_last_turn(path: &Path, chars_max: usize) -> io::Result<LastTurn> {
    let window = window_after(path, 0)?;
    Ok(window.map_or(LastTurn::Unasked, |window| {
        codex_last_turn_in(&window, chars_max)
    }))
}

fn codex_last_said_in(window: &str, chars_max: usize) -> Option<String> {
    assert!(chars_max > 0, "something of what was said is kept");
    for line in window.lines().rev() {
        let Ok(record) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        match codex_record(&record) {
            Some(CodexRecord::AssistantTexts(texts)) => {
                if let Some(last) = texts.last() {
                    return Some(cut(last.as_str(), chars_max));
                }
            }
            Some(CodexRecord::TaskComplete {
                last_message: Some(last),
            }) => {
                return Some(cut(last.as_str(), chars_max));
            }
            _ => {}
        }
    }
    None
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TurnClose {
    Ended,
    Interrupted,
}

fn codex_last_turn_in(window: &str, chars_max: usize) -> LastTurn {
    let lines: Vec<&str> = window.lines().collect();
    let mut close: Option<TurnClose> = None;
    for (at, line) in lines.iter().enumerate().rev() {
        let Ok(record) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        match codex_record(&record) {
            Some(CodexRecord::TaskComplete { .. }) => {
                close.get_or_insert(TurnClose::Ended);
            }
            Some(CodexRecord::TurnAborted) => {
                close.get_or_insert(TurnClose::Interrupted);
            }
            Some(CodexRecord::UserPrompt(_)) => {
                return match close {
                    Some(TurnClose::Interrupted) => LastTurn::Interrupted,
                    None => LastTurn::Open,
                    Some(TurnClose::Ended) => {
                        LastTurn::Ended(codex_last_said_in(&lines[at + 1..].join("\n"), chars_max))
                    }
                };
            }
            _ => {}
        }
    }
    match close {
        Some(TurnClose::Interrupted) => LastTurn::Interrupted,
        Some(TurnClose::Ended) => LastTurn::Ended(codex_last_said_in(window, chars_max)),
        None => LastTurn::Unasked,
    }
}

fn last_turn_in(window: &str, chars_max: usize) -> LastTurn {
    let lines: Vec<&str> = window.lines().collect();
    let mut ended = false;
    for (at, line) in lines.iter().enumerate().rev() {
        if line.contains(CLAUDE_TURN_END) {
            ended = true;
            continue;
        }
        let Ok(record) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let theirs = ["isMeta", "isSidechain", "isCompactSummary"]
            .iter()
            .any(|flag| record[*flag].as_bool() == Some(true));
        if record["type"] != "user" || theirs {
            continue;
        }
        let content = &record["message"]["content"];
        if said_text(content).is_some_and(|text| text.trim_start().starts_with(INTERRUPTED)) {
            return LastTurn::Interrupted;
        }
        if !prompted(content) {
            continue;
        }
        if !ended {
            return LastTurn::Open;
        }
        return LastTurn::Ended(last_said_in(&lines[at + 1..].join("\n"), chars_max));
    }
    if ended {
        LastTurn::Ended(last_said_in(window, chars_max))
    } else {
        LastTurn::Unasked
    }
}

fn window_after(path: &Path, from: u64) -> io::Result<Option<String>> {
    let mut file = File::open(path)?;
    let length = file.metadata()?.len();
    if length <= from {
        return Ok(None);
    }
    let start = from.max(length.saturating_sub(WINDOW_BYTES));
    assert!(start < length, "a read past the offset reads something");
    assert!(
        length - start <= WINDOW_BYTES,
        "a read past the offset keeps to the window"
    );
    file.seek(SeekFrom::Start(start))?;
    let mut window = Vec::new();
    file.take(WINDOW_BYTES).read_to_end(&mut window)?;
    Ok(Some(String::from_utf8_lossy(&window).into_owned()))
}

fn last_said_in(end: &str, chars_max: usize) -> Option<String> {
    assert!(chars_max > 0, "something of what was said is kept");
    for line in end.lines().rev() {
        let Ok(record) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if record["isSidechain"].as_bool() == Some(true) {
            continue;
        }
        if record["type"] == "PLANNER_RESPONSE" {
            if let Some(said) = record["content"]
                .as_str()
                .map(str::trim)
                .filter(|text| !text.is_empty())
            {
                return Some(cut(said, chars_max));
            }
            continue;
        }
        if record["type"] != "assistant" {
            continue;
        }
        let blocks = record["message"]["content"]
            .as_array()
            .into_iter()
            .flatten()
            .rev();
        let texts = blocks.filter(|block| block["type"] == "text");
        let mut texts = texts
            .filter_map(|block| block["text"].as_str())
            .map(str::trim);
        if let Some(said) = texts.find(|text| !text.is_empty()) {
            return Some(cut(said, chars_max));
        }
    }
    None
}

fn pi_last_said_in(end: &str, chars_max: usize) -> Option<String> {
    assert!(chars_max > 0, "something of what was said is kept");
    for line in end.lines().rev() {
        let Ok(record) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if record["type"] != "message" {
            continue;
        }
        let message = &record["message"];
        if message["role"] != "assistant" {
            continue;
        }
        match &message["content"] {
            Value::String(text) => {
                let said = text.trim();
                if !said.is_empty() {
                    return Some(cut(said, chars_max));
                }
            }
            Value::Array(blocks) => {
                let mut texts = blocks
                    .iter()
                    .rev()
                    .filter(|block| block["type"] == "text")
                    .filter_map(|block| block["text"].as_str())
                    .map(str::trim);
                if let Some(said) = texts.find(|text| !text.is_empty()) {
                    return Some(cut(said, chars_max));
                }
            }
            _ => {}
        }
    }
    None
}

fn cut(text: &str, chars_max: usize) -> String {
    let kept = match text.char_indices().nth(chars_max) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text.to_owned(),
    };
    assert!(
        kept.chars().count() <= chars_max + 1,
        "the cut keeps {chars_max} and an ellipsis"
    );
    if !text.is_empty() {
        assert!(!kept.is_empty(), "a cut of some text keeps some");
    }
    kept
}

fn too_many(count: usize) -> String {
    format!("ids: {count} transcripts, of {IDS_MAX} at the most")
}

fn end(path: &Path, share: usize, kinds: &[&str]) -> io::Result<TailLines> {
    assert!(share <= TAILS_BYTES, "a tail share fits within the maximum");
    let mut file = File::open(path)?;
    let length = file.metadata()?.len();
    file.seek(SeekFrom::Start(length.saturating_sub(WINDOW_BYTES)))?;
    let mut window = Vec::new();
    file.take(WINDOW_BYTES).read_to_end(&mut window)?;
    let window = String::from_utf8_lossy(&window);
    let told_of = |record: &&str| kinds.iter().any(|kind| record.contains(kind));
    let mut kept: Vec<&str> = Vec::new();
    let mut taken = 0;
    for record in window.lines().rev().filter(told_of) {
        taken += record.len() + 1;
        if taken > share {
            break;
        }
        kept.push(record);
    }
    kept.reverse();
    Ok(TailLines::new(kept.join("\n")).expect("end stops within TAILS_BYTES"))
}

#[derive(Debug, PartialEq, Eq)]
pub struct Digest {
    pub title: Option<Said>,
    pub asked: Option<Asked>,
    pub steps: Vec<String>,
}

impl Digest {
    #[must_use]
    pub fn lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        if let Some(title) = &self.title {
            lines.push(format!("Title: {title}"));
        }
        if let Some(asked) = &self.asked {
            lines.push(format!("The developer last asked it: {asked}"));
        }
        if self.steps.is_empty() {
            lines.push("Its transcript says nothing more.".to_owned());
        } else {
            lines.push("Lately, oldest first:".to_owned());
            lines.extend(self.steps.iter().map(|step| format!("- {step}")));
        }
        lines
    }
}

#[must_use]
pub fn digest_end(end: &TranscriptEnd, steps_max: StepsMax) -> Digest {
    let digest = match end {
        TranscriptEnd::Claude(lines) => fold(notes(lines, note_claude), steps_max),
        TranscriptEnd::Antigravity(lines) => fold(notes(lines, note_agy), steps_max),
        TranscriptEnd::Pi(lines) => fold(notes(lines, note_pi), steps_max),
        TranscriptEnd::Codex(lines) => fold(notes(lines, note_codex), steps_max),
    };
    assert!(digest.steps.len() <= steps_max.get());
    digest
}

pub const SUGGESTED_COMMANDS_MAX: usize = 20;
const SUGGESTED_COMMAND_BYTES_MAX: usize = 8192;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SuggestedCommand(String);

impl SuggestedCommand {
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let lines: Vec<String> = raw
            .lines()
            .map(|line| {
                let stripped = line
                    .trim_start()
                    .strip_prefix("$ ")
                    .unwrap_or(line)
                    .trim_end();
                stripped
                    .chars()
                    .filter(|&ch| (!ch.is_control() || ch == '\t') && !is_bidi_control(ch))
                    .collect::<String>()
            })
            .collect();
        let start = lines.iter().position(|line| !line.trim().is_empty())?;
        let end = lines
            .iter()
            .rposition(|line| !line.trim().is_empty())
            .expect("non-empty line at start exists");
        let joined = lines[start..=end].join("\n");
        assert!(!joined.is_empty(), "trimmed non-empty line produces text");
        if joined.len() > SUGGESTED_COMMAND_BYTES_MAX {
            return None;
        }
        Some(Self(joined))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    #[must_use]
    pub fn into_string(self) -> String {
        self.0
    }
}

impl Deref for SuggestedCommand {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for SuggestedCommand {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SuggestedCommand {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

struct SuggestedCommandCollector {
    seen: HashSet<SuggestedCommand>,
    commands: Vec<SuggestedCommand>,
}

impl SuggestedCommandCollector {
    fn new() -> Self {
        Self {
            seen: HashSet::new(),
            commands: Vec::new(),
        }
    }

    fn is_full(&self) -> bool {
        self.commands.len() >= SUGGESTED_COMMANDS_MAX
    }

    fn extend(&mut self, candidates: impl Iterator<Item = SuggestedCommand>) {
        for command in candidates {
            if self.is_full() {
                break;
            }
            if self.seen.insert(command.clone()) {
                self.commands.push(command);
            }
        }
        assert!(self.commands.len() <= SUGGESTED_COMMANDS_MAX);
        assert_eq!(self.seen.len(), self.commands.len());
    }

    fn into_vec(self) -> Vec<SuggestedCommand> {
        assert!(self.commands.len() <= SUGGESTED_COMMANDS_MAX);
        assert_eq!(self.seen.len(), self.commands.len());
        self.commands
    }
}

#[must_use]
pub fn suggested_commands(end: &TranscriptEnd) -> Vec<SuggestedCommand> {
    let texts = recent_assistant_texts(end);
    let mut collector = SuggestedCommandCollector::new();
    let mut untagged_fallback: Vec<Vec<SuggestedCommand>> = Vec::new();
    for text in &texts {
        let parsed = parse_assistant_text(text);
        collector.extend(parsed.primary.into_iter().rev());
        if collector.is_full() {
            return collector.into_vec();
        }
        if !parsed.untagged.is_empty() {
            untagged_fallback.push(parsed.untagged);
        }
    }
    for blocks in untagged_fallback {
        collector.extend(blocks.into_iter().rev());
        if collector.is_full() {
            break;
        }
    }
    collector.into_vec()
}

fn recent_assistant_texts(end: &TranscriptEnd) -> Vec<String> {
    let mut texts = Vec::new();
    match end {
        TranscriptEnd::Claude(lines) => {
            for line in lines.as_str().lines().rev() {
                let Ok(record) = serde_json::from_str::<Value>(line) else {
                    continue;
                };
                if record["isSidechain"].as_bool() == Some(true) || record["type"] != "assistant" {
                    continue;
                }
                for block in record["message"]["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .rev()
                {
                    if block["type"] != "text" {
                        continue;
                    }
                    if let Some(text) = block["text"].as_str()
                        && !text.trim().is_empty()
                    {
                        texts.push(text.to_owned());
                    }
                }
            }
        }
        TranscriptEnd::Codex(lines) => {
            for line in lines.as_str().lines().rev() {
                let Ok(record) = serde_json::from_str::<Value>(line) else {
                    continue;
                };
                if record["isSidechain"].as_bool() == Some(true) {
                    continue;
                }
                match codex_record(&record) {
                    Some(CodexRecord::AssistantTexts(items)) => {
                        for item in items.into_iter().rev() {
                            texts.push(item.as_str().to_owned());
                        }
                    }
                    Some(CodexRecord::TaskComplete {
                        last_message: Some(last),
                    }) => {
                        texts.push(last.as_str().to_owned());
                    }
                    _ => {}
                }
            }
        }
        TranscriptEnd::Pi(lines) => {
            for line in lines.as_str().lines().rev() {
                let Ok(record) = serde_json::from_str::<Value>(line) else {
                    continue;
                };
                if record["isSidechain"].as_bool() == Some(true) || record["type"] != "message" {
                    continue;
                }
                let message = &record["message"];
                if message["role"] != "assistant" {
                    continue;
                }
                for block in message["content"].as_array().into_iter().flatten().rev() {
                    if block["type"] != "text" {
                        continue;
                    }
                    if let Some(text) = block["text"].as_str()
                        && !text.trim().is_empty()
                    {
                        texts.push(text.to_owned());
                    }
                }
            }
        }
        TranscriptEnd::Antigravity(lines) => {
            for line in lines.as_str().lines().rev() {
                let Ok(record) = serde_json::from_str::<Value>(line) else {
                    continue;
                };
                if record["isSidechain"].as_bool() == Some(true)
                    || record["type"] != "PLANNER_RESPONSE"
                {
                    continue;
                }
                if let Some(text) = record["content"].as_str()
                    && !text.trim().is_empty()
                {
                    texts.push(text.to_owned());
                }
            }
        }
    }
    texts
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FenceMarker {
    Backtick,
    Tilde,
}

impl FenceMarker {
    const fn ch(self) -> char {
        match self {
            Self::Backtick => '`',
            Self::Tilde => '~',
        }
    }
}

const SHELL_FENCE_TAGS: [&str; 8] = [
    "sh",
    "bash",
    "zsh",
    "shell",
    "fish",
    "console",
    "shellsession",
    "bash-session",
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum FenceKind {
    Shell,
    Untagged,
    Other,
}

impl FenceKind {
    fn from_info(info: &str) -> Self {
        match info.split_whitespace().next() {
            None => Self::Untagged,
            Some(tag)
                if SHELL_FENCE_TAGS
                    .iter()
                    .any(|candidate| tag.eq_ignore_ascii_case(candidate)) =>
            {
                Self::Shell
            }
            Some(_) => Self::Other,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FenceOpening {
    marker: FenceMarker,
    min_count: usize,
}

impl FenceOpening {
    const MIN_COUNT: usize = 3;

    fn parse(trimmed: &str) -> Option<(Self, FenceKind)> {
        let marker = match trimmed.chars().next()? {
            '`' => FenceMarker::Backtick,
            '~' => FenceMarker::Tilde,
            _ => return None,
        };
        let ch = marker.ch();
        let count = trimmed.chars().take_while(|&c| c == ch).count();
        if count < Self::MIN_COUNT {
            return None;
        }
        let info = &trimmed[count..];
        if marker == FenceMarker::Backtick && info.contains('`') {
            return None;
        }
        let opening = Self {
            marker,
            min_count: count,
        };
        assert!(opening.min_count >= Self::MIN_COUNT);
        Some((opening, FenceKind::from_info(info)))
    }

    fn is_closed_by(self, trimmed: &str) -> bool {
        assert!(self.min_count >= Self::MIN_COUNT);
        let ch = self.marker.ch();
        let count = trimmed.chars().take_while(|&c| c == ch).count();
        count >= self.min_count && trimmed[count..].trim().is_empty()
    }
}

enum OpenFenceBody<'a> {
    Shell(Vec<&'a str>),
    Untagged(Vec<&'a str>),
    Other,
}

struct OpenFence<'a> {
    opening: FenceOpening,
    body: OpenFenceBody<'a>,
}

struct ParsedAssistantText {
    primary: Vec<SuggestedCommand>,
    untagged: Vec<SuggestedCommand>,
}

fn push_parsed_fence(target: &mut Vec<SuggestedCommand>, lines: &[&str]) {
    if lines.is_empty() {
        return;
    }
    let joined = lines.join("\n");
    if let Some(command) = SuggestedCommand::parse(&joined) {
        target.push(command);
    }
}

fn parse_assistant_text(text: &str) -> ParsedAssistantText {
    let mut primary = Vec::new();
    let mut untagged = Vec::new();
    let mut open: Option<OpenFence<'_>> = None;
    for line in text.lines() {
        let trimmed = line.trim_start();
        match open.take() {
            Some(mut fence) => {
                if fence.opening.is_closed_by(trimmed) {
                    match fence.body {
                        OpenFenceBody::Shell(lines) => push_parsed_fence(&mut primary, &lines),
                        OpenFenceBody::Untagged(lines) => push_parsed_fence(&mut untagged, &lines),
                        OpenFenceBody::Other => {}
                    }
                } else {
                    match &mut fence.body {
                        OpenFenceBody::Shell(lines) | OpenFenceBody::Untagged(lines) => {
                            lines.push(line);
                        }
                        OpenFenceBody::Other => {}
                    }
                    open = Some(fence);
                }
            }
            None => {
                if let Some((opening, kind)) = FenceOpening::parse(trimmed) {
                    let body = match kind {
                        FenceKind::Shell => OpenFenceBody::Shell(Vec::new()),
                        FenceKind::Untagged => OpenFenceBody::Untagged(Vec::new()),
                        FenceKind::Other => OpenFenceBody::Other,
                    };
                    open = Some(OpenFence { opening, body });
                } else if trimmed.starts_with("$ ")
                    && let Some(command) = SuggestedCommand::parse(trimmed)
                {
                    primary.push(command);
                }
            }
        }
    }
    if let Some(OpenFence {
        body: OpenFenceBody::Shell(lines),
        ..
    }) = open
    {
        push_parsed_fence(&mut primary, &lines);
    }
    ParsedAssistantText { primary, untagged }
}

const fn is_bidi_control(ch: char) -> bool {
    matches!(
        ch,
        '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Note {
    Silent,
    Titled(Said),
    Recorded(Asked),
    Typed(Asked),
    Stepped { first: Said, rest: Vec<Said> },
}

impl Note {
    fn stepped(steps: Vec<Said>) -> Self {
        let mut steps = steps.into_iter();
        match steps.next() {
            Some(first) => Note::Stepped {
                first,
                rest: steps.collect(),
            },
            None => Note::Silent,
        }
    }
}

fn notes(end: &TailLines, of: fn(&Value) -> Note) -> impl Iterator<Item = Cow<'static, Note>> + '_ {
    end.as_str()
        .lines()
        .map(move |line| Cow::Owned(noted(line, of)))
}

fn noted(line: &str, of: fn(&Value) -> Note) -> Note {
    let line_max = usize::try_from(WINDOW_BYTES + 1).expect("window fits in memory");
    assert!(line.len() <= line_max, "a record fits within the window");
    assert!(!line.as_bytes().contains(&b'\n'), "a record is one line");
    let Ok(record) = serde_json::from_str::<Value>(line) else {
        return Note::Silent;
    };
    if record["isSidechain"].as_bool() == Some(true) {
        return Note::Silent;
    }
    of(&record)
}

fn fold<'a>(notes: impl IntoIterator<Item = Cow<'a, Note>>, steps_max: StepsMax) -> Digest {
    let steps_max = steps_max.get();
    let mut title: Option<Cow<'a, Said>> = None;
    let mut asked: Option<Cow<'a, Asked>> = None;
    let mut last: VecDeque<Cow<'a, str>> = VecDeque::with_capacity(steps_max);
    for note in notes {
        match note {
            Cow::Borrowed(Note::Silent) | Cow::Owned(Note::Silent) => {}
            Cow::Borrowed(Note::Titled(said)) => title = Some(Cow::Borrowed(said)),
            Cow::Owned(Note::Titled(said)) => title = Some(Cow::Owned(said)),
            Cow::Borrowed(Note::Recorded(prompt)) => {
                if asked.as_deref().is_none_or(|typed| !prompt.cuts(typed)) {
                    asked = Some(Cow::Borrowed(prompt));
                }
            }
            Cow::Owned(Note::Recorded(prompt)) => {
                if asked.as_deref().is_none_or(|typed| !prompt.cuts(typed)) {
                    asked = Some(Cow::Owned(prompt));
                }
            }
            Cow::Borrowed(Note::Typed(typed)) => asked = Some(Cow::Borrowed(typed)),
            Cow::Owned(Note::Typed(typed)) => asked = Some(Cow::Owned(typed)),
            Cow::Borrowed(Note::Stepped { first, rest }) => {
                push_step(&mut last, Cow::Borrowed(first.as_str()), steps_max);
                for step in rest {
                    push_step(&mut last, Cow::Borrowed(step.as_str()), steps_max);
                }
            }
            Cow::Owned(Note::Stepped { first, rest }) => {
                push_step(&mut last, Cow::Owned(String::from(first)), steps_max);
                for step in rest {
                    push_step(&mut last, Cow::Owned(String::from(step)), steps_max);
                }
            }
        }
    }
    assert!(last.len() <= steps_max);
    Digest {
        title: title.map(Cow::into_owned),
        asked: asked.map(Cow::into_owned),
        steps: last.into_iter().map(Cow::into_owned).collect(),
    }
}

fn note_claude(record: &Value) -> Note {
    assert_ne!(record["isSidechain"].as_bool(), Some(true));
    match record["type"].as_str() {
        Some("ai-title") => record["aiTitle"]
            .as_str()
            .and_then(|title| Said::new(one_line(title, TITLE_CHARS)))
            .map_or(Note::Silent, Note::Titled),
        Some("last-prompt") => {
            let prompt = record["lastPrompt"].as_str().and_then(Asked::recorded);
            prompt.map_or(Note::Silent, Note::Recorded)
        }
        Some("user") => {
            let is_meta = record["isMeta"].as_bool() == Some(true);
            let is_compact_summary = record["isCompactSummary"].as_bool() == Some(true);
            if is_meta || is_compact_summary {
                return Note::Silent;
            }
            typed_by_you(&record["message"]["content"])
                .map_or(Note::Silent, |typed| Note::Typed(Asked::typed(&typed)))
        }
        Some("assistant") => {
            let blocks = record["message"]["content"]
                .as_array()
                .into_iter()
                .flatten();
            Note::stepped(blocks.filter_map(step).collect())
        }
        _ => Note::Silent,
    }
}

fn note_agy(record: &Value) -> Note {
    assert_ne!(record["isSidechain"].as_bool(), Some(true));
    match record["type"].as_str() {
        Some("USER_INPUT") => {
            if record["source"].as_str() == Some("SYSTEM") {
                return Note::Silent;
            }
            record["content"]
                .as_str()
                .and_then(agy_user_text)
                .map_or(Note::Silent, |typed| Note::Typed(Asked::typed(typed)))
        }
        Some("PLANNER_RESPONSE") => {
            let mut stepped = Vec::new();
            if let Some(text) = record["content"]
                .as_str()
                .map(str::trim)
                .filter(|text| !text.is_empty())
            {
                stepped.extend(Said::new(format!("said: {}", one_line(text, STEP_CHARS))));
            }
            for call in record["tool_calls"].as_array().into_iter().flatten() {
                let Some(name) = call["name"].as_str().and_then(Trimmed::parse) else {
                    continue;
                };
                let what = on_what(&agy_args(&call["args"]));
                stepped.extend(Said::new(ran(&name, what.as_ref())));
            }
            Note::stepped(stepped)
        }
        _ => Note::Silent,
    }
}

fn note_pi(record: &Value) -> Note {
    assert_ne!(record["isSidechain"].as_bool(), Some(true));
    if record["type"] != "message" {
        return Note::Silent;
    }
    let message = &record["message"];
    match message["role"].as_str() {
        Some("user") => pi_typed(&message["content"])
            .map_or(Note::Silent, |typed| Note::Typed(Asked::typed(&typed))),
        Some("assistant") => {
            let blocks = message["content"].as_array().into_iter().flatten();
            Note::stepped(blocks.filter_map(pi_step).collect())
        }
        _ => Note::Silent,
    }
}

const PI_SKILL_OPEN: &str = "<skill name=\"";
const PI_SKILL_CLOSE: &str = "</skill>";

fn pi_typed(content: &Value) -> Option<String> {
    let text = match content {
        Value::String(text) => text.as_str(),
        Value::Array(blocks) => blocks
            .iter()
            .find(|block| block["type"] == "text")
            .and_then(|block| block["text"].as_str())?,
        _ => return None,
    };
    let text = text.trim();
    let typed = match text.strip_prefix(PI_SKILL_OPEN) {
        Some(skill) => pi_skill_typed(skill)?,
        None if text.starts_with('<') => return None,
        None => text.to_owned(),
    };
    (!typed.is_empty()).then_some(typed)
}

fn pi_skill_typed(skill: &str) -> Option<String> {
    let (name, body) = skill.split_once('"')?;
    if name.is_empty() || name.contains(|c: char| c.is_whitespace() || c == '<') {
        return None;
    }
    let (_, rest) = body.rsplit_once(PI_SKILL_CLOSE)?;
    let rest = rest.trim();
    let typed = if rest.is_empty() {
        format!("/skill:{name}")
    } else {
        format!("/skill:{name} {rest}")
    };
    assert!(typed.starts_with("/skill:"), "a skill is told as typed");
    assert!(
        !typed.contains(PI_SKILL_CLOSE),
        "what follows the last </skill> holds none"
    );
    Some(typed)
}

fn pi_step(block: &Value) -> Option<Said> {
    let text = match block["type"].as_str()? {
        "text" => {
            let text = block["text"].as_str()?.trim();
            (!text.is_empty()).then(|| format!("said: {}", one_line(text, STEP_CHARS)))?
        }
        "toolCall" => {
            let name = Trimmed::parse(block["name"].as_str()?)?;
            let what = on_what(&block["arguments"]);
            ran(&name, what.as_ref())
        }
        _ => return None,
    };
    Said::new(text)
}

const CODEX_AGENTS_PREFIX: &str = "# AGENTS.md instructions for ";

enum CodexRecord {
    UserPrompt(String),
    AssistantTexts(Vec<Trimmed>),
    ToolCall { id: Option<String>, tool: ToolCall },
    CallOutput { id: String },
    TaskComplete { last_message: Option<Trimmed> },
    TurnAborted,
}

fn codex_record(record: &Value) -> Option<CodexRecord> {
    let payload = &record["payload"];
    match (record["type"].as_str(), payload["type"].as_str()) {
        (Some("response_item"), Some("message")) => match payload["role"].as_str() {
            Some("user") => codex_typed(&payload["content"]).map(CodexRecord::UserPrompt),
            Some("assistant") if codex_assistant_phase_shown(&payload["phase"]) => {
                let texts: Vec<Trimmed> = payload["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|block| block["type"] == "output_text")
                    .filter_map(|block| block["text"].as_str().and_then(Trimmed::parse))
                    .collect();
                (!texts.is_empty()).then_some(CodexRecord::AssistantTexts(texts))
            }
            _ => None,
        },
        (Some("response_item"), Some("function_call")) => {
            let name = Trimmed::parse(payload["name"].as_str()?)?;
            let what = codex_function_what(&payload["arguments"]);
            let id = payload["call_id"]
                .as_str()
                .filter(|id| !id.is_empty())
                .map(str::to_owned);
            Some(CodexRecord::ToolCall {
                id,
                tool: ToolCall::new(name, what),
            })
        }
        (Some("response_item"), Some("custom_tool_call")) => {
            let name = Trimmed::parse(payload["name"].as_str()?)?;
            let what = codex_custom_what(&name, &payload["input"]);
            let id = payload["call_id"]
                .as_str()
                .filter(|id| !id.is_empty())
                .map(str::to_owned);
            Some(CodexRecord::ToolCall {
                id,
                tool: ToolCall::new(name, what),
            })
        }
        (Some("response_item"), Some("function_call_output" | "custom_tool_call_output")) => {
            let id = payload["call_id"].as_str()?.to_owned();
            Some(CodexRecord::CallOutput { id })
        }
        (Some("event_msg"), Some("task_complete")) => Some(CodexRecord::TaskComplete {
            last_message: payload["last_agent_message"]
                .as_str()
                .and_then(Trimmed::parse),
        }),
        (Some("event_msg"), Some("turn_aborted")) => Some(CodexRecord::TurnAborted),
        _ => None,
    }
}

fn note_codex(record: &Value) -> Note {
    assert_ne!(record["isSidechain"].as_bool(), Some(true));
    match codex_record(record) {
        Some(CodexRecord::UserPrompt(typed)) => Note::Typed(Asked::typed(&typed)),
        Some(CodexRecord::AssistantTexts(texts)) => {
            let steps = texts
                .into_iter()
                .filter_map(|text| {
                    Said::new(format!("said: {}", one_line(text.as_str(), STEP_CHARS)))
                })
                .collect();
            Note::stepped(steps)
        }
        Some(CodexRecord::ToolCall { tool, .. }) => Said::new(ran(&tool.name, tool.what.as_ref()))
            .map_or(Note::Silent, |step| Note::stepped(vec![step])),
        Some(
            CodexRecord::CallOutput { .. }
            | CodexRecord::TaskComplete { .. }
            | CodexRecord::TurnAborted,
        )
        | None => Note::Silent,
    }
}

fn codex_assistant_phase_shown(phase: &Value) -> bool {
    phase.is_null() || matches!(phase.as_str(), Some("commentary" | "final_answer"))
}

#[must_use]
pub(crate) fn codex_has_user_prompt(content: &Value) -> bool {
    codex_typed(content).is_some()
}

fn codex_typed(content: &Value) -> Option<String> {
    let mine = |text: &str| {
        let text = text.trim();
        let injected = text.starts_with('<') || text.starts_with(CODEX_AGENTS_PREFIX);
        (!text.is_empty() && !injected).then(|| text.to_owned())
    };
    let typed = match content {
        Value::String(text) => mine(text),
        Value::Array(blocks) => blocks
            .iter()
            .filter(|block| block["type"] == "input_text")
            .filter_map(|block| block["text"].as_str())
            .find_map(mine),
        _ => None,
    }?;
    assert_ne!(typed, "");
    assert!(!typed.starts_with('<'));
    assert!(!typed.starts_with(CODEX_AGENTS_PREFIX));
    Some(typed)
}

fn codex_function_what(raw: &Value) -> Option<Trimmed> {
    match raw {
        Value::Object(map) => on_what_object(map),
        Value::String(text) => match serde_json::from_str::<Value>(text) {
            Ok(Value::Object(map)) => on_what_object(&map),
            _ => None,
        },
        _ => None,
    }
}

fn codex_custom_what(name: &Trimmed, raw: &Value) -> Option<Trimmed> {
    match raw {
        Value::Object(map) => on_what_object(map),
        Value::String(text) => {
            if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(text) {
                return on_what_object(&map);
            }
            let target = (name.as_str() == "apply_patch")
                .then(|| codex_patch_target(text))
                .flatten();
            Trimmed::parse(target.unwrap_or(text))
        }
        _ => None,
    }
}

fn codex_patch_target(patch: &str) -> Option<&str> {
    const HEADERS: [&str; 3] = ["*** Update File: ", "*** Add File: ", "*** Delete File: "];
    let target = patch.lines().take(PATCH_LINES_MAX).find_map(|line| {
        HEADERS
            .iter()
            .find_map(|header| line.strip_prefix(header))
            .map(str::trim)
            .filter(|path| !path.is_empty())
    })?;
    assert_ne!(target, "");
    assert!(!target.contains('\n'));
    Some(target)
}

fn ran(name: &Trimmed, what: Option<&Trimmed>) -> String {
    match what {
        Some(what) => format!("ran {name}: {}", one_line(what.as_str(), STEP_CHARS)),
        None => format!("ran {name}"),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Trimmed(String);

impl Trimmed {
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        (!trimmed.is_empty()).then(|| Self(trimmed.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Deref for Trimmed {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Trimmed {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolCall {
    name: Trimmed,
    what: Option<Trimmed>,
}

impl ToolCall {
    #[must_use]
    pub fn new(name: Trimmed, what: Option<Trimmed>) -> Self {
        Self { name, what }
    }

    #[must_use]
    pub fn name(&self) -> &str {
        self.name.as_str()
    }

    #[must_use]
    pub fn what(&self) -> Option<&str> {
        self.what.as_deref()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Turn {
    pub tool: Option<ToolCall>,
    pub said: Option<Trimmed>,
}

struct Call {
    id: String,
    tool: ToolCall,
}

impl Call {
    fn of(block: &Value, input: &Value) -> Option<Self> {
        let id = block["id"].as_str()?;
        let name = Trimmed::parse(block["name"].as_str()?)?;
        let what = on_what(input);
        Some(Call {
            id: id.to_owned(),
            tool: ToolCall::new(name, what),
        })
    }
}

impl Turn {
    #[must_use]
    pub fn of(end: &TranscriptEnd) -> Turn {
        match end {
            TranscriptEnd::Claude(lines) => turn_of_claude(lines.as_str()),
            TranscriptEnd::Antigravity(lines) => turn_of_agy(lines.as_str()),
            TranscriptEnd::Pi(lines) => turn_of_pi(lines.as_str()),
            TranscriptEnd::Codex(lines) => turn_of_codex(lines),
        }
    }
}

fn turn_of_claude(end: &str) -> Turn {
    let mut calls: Vec<Call> = Vec::new();
    let mut said = None;
    for line in end.lines() {
        let Ok(record) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if record["isSidechain"].as_bool() == Some(true) {
            continue;
        }
        let blocks = record["message"]["content"]
            .as_array()
            .into_iter()
            .flatten();
        match record["type"].as_str() {
            Some("assistant") => {
                for block in blocks {
                    match block["type"].as_str() {
                        Some("text") => {
                            let text = block["text"].as_str().and_then(Trimmed::parse);
                            said = text.or(said);
                        }
                        Some("tool_use") => calls.extend(Call::of(block, &block["input"])),
                        _ => {}
                    }
                }
            }
            Some("user") => {
                for block in blocks.filter(|block| block["type"] == "tool_result") {
                    if let Some(answered) = block["tool_use_id"].as_str() {
                        calls.retain(|call| call.id != answered);
                    }
                }
            }
            _ => {}
        }
    }
    let tool = calls.pop().map(|call| call.tool);
    Turn { tool, said }
}

fn turn_of_pi(end: &str) -> Turn {
    let mut calls: Vec<Call> = Vec::new();
    let mut said = None;
    for line in end.lines() {
        let Ok(record) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if record["type"] != "message" {
            continue;
        }
        let message = &record["message"];
        match message["role"].as_str() {
            Some("assistant") => {
                for block in message["content"].as_array().into_iter().flatten() {
                    match block["type"].as_str() {
                        Some("text") => {
                            let text = block["text"].as_str().and_then(Trimmed::parse);
                            said = text.or(said);
                        }
                        Some("toolCall") => calls.extend(Call::of(block, &block["arguments"])),
                        _ => {}
                    }
                }
            }
            Some("toolResult") => {
                if let Some(answered) = message["toolCallId"].as_str() {
                    calls.retain(|call| call.id != answered);
                }
            }
            Some("user") => calls.clear(),
            _ => {}
        }
    }
    let tool = calls.pop().map(|call| call.tool);
    Turn { tool, said }
}

fn turn_of_agy(end: &str) -> Turn {
    let mut tool = None;
    let mut said = None;
    for line in end.lines() {
        let Ok(record) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if record["isSidechain"].as_bool() == Some(true) {
            continue;
        }
        match record["type"].as_str() {
            Some("USER_INPUT") => {
                tool = None;
            }
            Some("PLANNER_RESPONSE") => {
                if let Some(text) = record["content"].as_str().and_then(Trimmed::parse) {
                    said = Some(text);
                }
                tool = None;
                for call in record["tool_calls"].as_array().into_iter().flatten() {
                    if let Some(name) = call["name"].as_str().and_then(Trimmed::parse) {
                        let what = on_what(&agy_args(&call["args"]));
                        tool = Some(ToolCall::new(name, what));
                    }
                }
            }
            _ => {}
        }
    }
    Turn { tool, said }
}

fn push_turn_call(calls: &mut VecDeque<Call>, call: Call) {
    assert!(calls.len() <= TURN_CALLS_MAX);
    if calls.len() == TURN_CALLS_MAX {
        calls.pop_front();
    }
    calls.push_back(call);
    assert!(calls.len() <= TURN_CALLS_MAX);
}

fn turn_of_codex(end: &TailLines) -> Turn {
    let end = end.as_str();
    assert!(end.len() <= TAILS_BYTES, "a tail fits within TAILS_BYTES");
    let mut calls: VecDeque<Call> = VecDeque::new();
    let mut said = None;
    for line in end.lines() {
        let Ok(record) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        match codex_record(&record) {
            Some(CodexRecord::AssistantTexts(texts)) => {
                if let Some(last) = texts.into_iter().last() {
                    said = Some(last);
                }
            }
            Some(CodexRecord::UserPrompt(_) | CodexRecord::TurnAborted) => calls.clear(),
            Some(CodexRecord::ToolCall { id: Some(id), tool }) => {
                push_turn_call(&mut calls, Call { id, tool });
            }
            Some(CodexRecord::ToolCall { id: None, .. }) | None => {}
            Some(CodexRecord::CallOutput { id }) => calls.retain(|call| call.id != id),
            Some(CodexRecord::TaskComplete { last_message }) => {
                calls.clear();
                said = last_message.or(said);
            }
        }
    }
    assert!(calls.len() <= TURN_CALLS_MAX);
    let tool = calls.pop_back().map(|call| call.tool);
    Turn { tool, said }
}

fn push_step<T>(last: &mut VecDeque<T>, step: T, steps_max: usize) {
    assert!(last.len() <= steps_max);
    if steps_max == 0 {
        return;
    }
    if last.len() == steps_max {
        last.pop_front();
    }
    last.push_back(step);
    assert!(last.len() <= steps_max);
}

fn agy_user_text(content: &str) -> Option<&str> {
    let text = if let Some((_, rest)) = content.split_once("<USER_REQUEST>") {
        rest.split_once("</USER_REQUEST>")
            .map_or(rest, |(inner, _)| inner)
    } else if content.trim_start().starts_with("<SYSTEM_MESSAGE>") {
        return None;
    } else {
        content
    };
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    assert_ne!(text, "");
    Some(text)
}

fn agy_args(raw: &Value) -> Value {
    let Value::Object(map) = raw else {
        return Value::Null;
    };
    let mut decoded = serde_json::Map::new();
    for key in ON_WHAT_FIELDS {
        let Some(value) = map.get(key) else {
            continue;
        };
        let value = match value {
            Value::String(text) => {
                Value::String(serde_json::from_str::<String>(text).unwrap_or_else(|_| text.clone()))
            }
            other => other.clone(),
        };
        decoded.insert(key.to_owned(), value);
    }
    if let Some(value) = map.get("questions") {
        let value = match value {
            Value::String(text) => {
                serde_json::from_str::<Value>(text).unwrap_or_else(|_| value.clone())
            }
            other => other.clone(),
        };
        decoded.insert("questions".to_owned(), value);
    }
    assert!(decoded.len() <= ON_WHAT_FIELDS.len() + 1);
    Value::Object(decoded)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Asked {
    Whole(String),
    Cut(String),
}

impl Asked {
    fn typed(text: &str) -> Self {
        let line = spaced(text);
        if line.chars().count() <= ASKED_CHARS {
            return Asked::Whole(line);
        }
        Asked::Cut(line.chars().take(ASKED_CHARS - 1).collect())
    }

    fn recorded(text: &str) -> Option<Self> {
        let line = spaced(text);
        if line.is_empty() {
            return None;
        }
        Some(match line.strip_suffix('…') {
            Some(start) if line.chars().count() >= CUT_CHARS => {
                Asked::Cut(start.chars().take(ASKED_CHARS - 1).collect())
            }
            _ => Asked::typed(&line),
        })
    }

    fn cuts(&self, whole: &Asked) -> bool {
        match (self, whole) {
            (Asked::Whole(_), _) => self == whole,
            (Asked::Cut(start), Asked::Whole(text) | Asked::Cut(text)) => text.starts_with(start),
        }
    }

    #[must_use]
    pub fn same(&self, other: &Asked) -> bool {
        self.cuts(other) || other.cuts(self)
    }
}

impl fmt::Display for Asked {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Asked::Whole(text) => formatter.write_str(text),
            Asked::Cut(start) => write!(formatter, "{start}…"),
        }
    }
}

const INTERRUPTED: &str = "[Request interrupted by user";

fn said_text(content: &Value) -> Option<&str> {
    match content {
        Value::String(text) => Some(text.as_str()),
        Value::Array(blocks) => blocks
            .iter()
            .find(|b| b["type"] == "text")
            .and_then(|b| b["text"].as_str()),
        _ => None,
    }
}

fn typed_by_you(content: &Value) -> Option<String> {
    let text = said_text(content)?;
    let text = without_paste_marks(text);
    let text = text.trim();
    let theirs = text.starts_with('<') || text.starts_with(INTERRUPTED);
    (!text.is_empty() && !theirs).then(|| text.to_owned())
}

const CLAUDE_WRAPS: [&str; 5] = [
    "<task-notification>",
    "<command-",
    "<local-command-",
    "<bash-",
    "<system-reminder>",
];

fn prompted(content: &Value) -> bool {
    let Some(text) = said_text(content) else {
        return false;
    };
    let text = text.trim();
    let wrapped = CLAUDE_WRAPS.iter().any(|wrap| text.starts_with(wrap));
    !text.is_empty() && !wrapped && !text.starts_with(INTERRUPTED)
}

fn without_paste_marks(text: &str) -> String {
    let mut bare = String::with_capacity(text.len());
    let mut left = text;
    while let Some((before, after)) = left.split_once("<pasted_content id=\"") {
        bare.push_str(before);
        left = after.split_once("\">").map_or(after, |(_, rest)| rest);
    }
    bare.push_str(left);
    bare.replace("</pasted_content>", "")
}

fn step(block: &Value) -> Option<Said> {
    let text = match block["type"].as_str()? {
        "text" => {
            let text = block["text"].as_str()?.trim();
            (!text.is_empty()).then(|| format!("said: {}", one_line(text, STEP_CHARS)))?
        }
        "tool_use" => {
            let name = Trimmed::parse(block["name"].as_str()?)?;
            let what = on_what(&block["input"]);
            ran(&name, what.as_ref())
        }
        _ => return None,
    };
    Said::new(text)
}

fn on_what_object(object: &serde_json::Map<String, Value>) -> Option<Trimmed> {
    ON_WHAT_FIELDS
        .iter()
        .find_map(|field| object.get(*field)?.as_str().and_then(Trimmed::parse))
        .or_else(|| {
            object
                .get("questions")?
                .get(0)?
                .get("question")?
                .as_str()
                .and_then(Trimmed::parse)
        })
}

fn on_what(input: &Value) -> Option<Trimmed> {
    on_what_object(input.as_object()?)
}

#[must_use]
pub fn one_line(text: &str, chars: usize) -> String {
    let line = spaced(text);
    if line.chars().count() <= chars {
        return line;
    }
    let mut cut: String = line.chars().take(chars.saturating_sub(1)).collect();
    cut.push('…');
    cut
}

fn spaced(text: &str) -> String {
    let words: Vec<&str> = text.split_whitespace().collect();
    words.join(" ")
}

pub const HANDOFF_TOKENS_DEFAULT: u32 = 16_000;

pub const HANDOFF_TOKENS_MIN: u32 = 64;

pub const HANDOFF_TOKENS_MAX: u32 = 64_000;

pub const HANDOFF_CHARS_PER_TOKEN: usize = 4;

pub const HANDOFF_KEPT_KIND: &str = "handoffs";

pub const HANDOFF_FOLDER_BYTES_MAX: u64 = 64 * 1024 * 1024;

const HANDOFF_TOOL_SUMMARY_CHARS: usize = 200;

const HANDOFF_TURNS_MAX: usize = 256;

const HANDOFF_TOOLS_PER_TURN_MAX: usize = 32;

const HANDOFF_TRUNCATED_TURN_TOKENS_MIN: usize = 16;

const _: () = assert!(size_of::<usize>() >= size_of::<u32>());
const _: () = assert!(HANDOFF_TOKENS_MIN > 0);
const _: () = assert!(HANDOFF_TOKENS_DEFAULT >= HANDOFF_TOKENS_MIN);
const _: () = assert!(HANDOFF_TOKENS_DEFAULT <= HANDOFF_TOKENS_MAX);
const _: () = assert!(HANDOFF_CHARS_PER_TOKEN > 0);
const _: () = assert!(HANDOFF_FOLDER_BYTES_MAX > 0);
const _: () = assert!(HANDOFF_TURNS_MAX > 0);
const _: () = assert!(HANDOFF_TOOLS_PER_TURN_MAX > 0);
const _: () = assert!(HANDOFF_TRUNCATED_TURN_TOKENS_MIN > 0);
const _: () = assert!(HANDOFF_TRUNCATED_TURN_TOKENS_MIN < HANDOFF_TOKENS_MIN as usize);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HandoffBudget(u32);

impl HandoffBudget {
    pub const DEFAULT: Self = Self(HANDOFF_TOKENS_DEFAULT);

    pub fn parse(tokens: u32) -> Result<Self, String> {
        if !(HANDOFF_TOKENS_MIN..=HANDOFF_TOKENS_MAX).contains(&tokens) {
            return Err(format!(
                "must be in {HANDOFF_TOKENS_MIN}..={HANDOFF_TOKENS_MAX}"
            ));
        }
        Ok(Self(tokens))
    }

    #[must_use]
    pub const fn tokens(self) -> usize {
        self.0 as usize
    }

    #[must_use]
    pub const fn tokens_u32(self) -> u32 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandoffRole {
    User,
    Assistant,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HandoffTurn {
    pub role: HandoffRole,
    pub text: String,
    pub tools: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HandoffFinding {
    pub id: String,
    pub path: String,
    pub lines: String,
    pub tag: String,
    pub summary: String,
    pub body: Option<String>,
}

impl HandoffFinding {
    #[must_use]
    pub fn from_review_finding(finding: &ReviewFinding) -> Option<Self> {
        match finding.state() {
            FindingState::Pending { .. } | FindingState::NotFixed { .. } => {}
            FindingState::Posted { .. }
            | FindingState::Fixed { .. }
            | FindingState::Filed { .. } => {
                return None;
            }
        }
        let lines = match finding.lines().start_line() {
            Some(start) => format!("{start}-{}", finding.lines().line()),
            None => finding.lines().line().to_string(),
        };
        let tag = match finding.tag() {
            FindingTag::Comment => "comment",
            FindingTag::Fix => "fix",
            FindingTag::FollowUp => "follow-up",
            FindingTag::Drop => "drop",
        };
        Some(Self {
            id: finding.id().as_str().to_owned(),
            path: finding.path().as_str().to_owned(),
            lines,
            tag: tag.to_owned(),
            summary: finding.summary().as_str().to_owned(),
            body: finding.body_str().map(str::to_owned),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HandoffContent {
    Transcript {
        turns_included: usize,
        turns_omitted: usize,
    },
    Fallback {
        notice: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HandoffBundle {
    pub markdown: String,
    pub estimated_tokens: usize,
    pub findings_included: usize,
    pub content: HandoffContent,
}

impl HandoffBundle {
    #[must_use]
    pub const fn has_transcript(&self) -> bool {
        matches!(self.content, HandoffContent::Transcript { .. })
    }

    #[must_use]
    pub const fn turns_included(&self) -> usize {
        match self.content {
            HandoffContent::Transcript { turns_included, .. } => turns_included,
            HandoffContent::Fallback { .. } => 0,
        }
    }

    #[must_use]
    pub const fn turns_omitted(&self) -> usize {
        match self.content {
            HandoffContent::Transcript { turns_omitted, .. } => turns_omitted,
            HandoffContent::Fallback { .. } => 0,
        }
    }

    #[must_use]
    pub fn notice(&self) -> Option<&str> {
        match &self.content {
            HandoffContent::Transcript { .. } => None,
            HandoffContent::Fallback { notice } => Some(notice.as_str()),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum HandoffSource<'a> {
    Transcript(&'a ExtractedTranscript),
    Fallback(&'a str),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeptHandoff {
    pub path: String,
    pub bundle: HandoffBundle,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtractedTranscript {
    pub original_prompt: Option<String>,
    pub turns: Vec<HandoffTurn>,
}

fn strip_nul(text: &str) -> String {
    let cleaned = if text.as_bytes().contains(&0) {
        text.replace('\0', "")
    } else {
        text.to_owned()
    };
    assert!(!cleaned.as_bytes().contains(&0));
    cleaned
}

fn already_recorded_paragraph(existing: &str, candidate: &str) -> bool {
    existing == candidate
        || existing
            .strip_suffix(candidate)
            .is_some_and(|prefix| prefix.ends_with("\n\n"))
}

#[must_use]
pub fn estimate_tokens(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    let tokens = text.chars().count().div_ceil(HANDOFF_CHARS_PER_TOKEN);
    assert!(tokens > 0);
    tokens
}

fn truncate_to_tokens(text: &str, max_tokens: usize) -> String {
    if max_tokens == 0 {
        return String::new();
    }
    let max_chars = max_tokens.saturating_mul(HANDOFF_CHARS_PER_TOKEN);
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    assert!(out.chars().count() <= max_chars);
    if !text.is_empty() {
        assert_ne!(out, "");
    }
    out
}

fn extract_turn_parts(
    harness: TranscriptHarness,
    record: &Value,
) -> (Option<String>, Option<String>, Vec<String>) {
    if record["isSidechain"].as_bool() == Some(true) {
        return (None, None, Vec::new());
    }
    let (user, assistant, tools) = match harness {
        TranscriptHarness::Claude => match record["type"].as_str() {
            Some("user") => {
                if record["isMeta"].as_bool() == Some(true)
                    || record["isCompactSummary"].as_bool() == Some(true)
                {
                    return (None, None, Vec::new());
                }
                (
                    typed_by_you(&record["message"]["content"]),
                    None,
                    Vec::new(),
                )
            }
            Some("assistant") => {
                let mut texts = Vec::new();
                let mut tools = Vec::new();
                for block in record["message"]["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                {
                    match block["type"].as_str() {
                        Some("text") => {
                            if let Some(text) = block["text"].as_str().map(str::trim)
                                && !text.is_empty()
                            {
                                texts.push(text.to_owned());
                            }
                        }
                        Some("tool_use") => {
                            if let Some(name) = block["name"].as_str().and_then(Trimmed::parse) {
                                let what = on_what(&block["input"]);
                                tools.push(one_line(
                                    &ran(&name, what.as_ref()),
                                    HANDOFF_TOOL_SUMMARY_CHARS,
                                ));
                            }
                        }
                        _ => {}
                    }
                }
                let assistant = (!texts.is_empty()).then(|| texts.join("\n"));
                (None, assistant, tools)
            }
            _ => (None, None, Vec::new()),
        },
        TranscriptHarness::Antigravity => match record["type"].as_str() {
            Some("USER_INPUT") => {
                if record["source"].as_str() == Some("SYSTEM") {
                    return (None, None, Vec::new());
                }
                (
                    record["content"]
                        .as_str()
                        .and_then(agy_user_text)
                        .map(str::to_owned),
                    None,
                    Vec::new(),
                )
            }
            Some("PLANNER_RESPONSE") => {
                let assistant = record["content"]
                    .as_str()
                    .map(str::trim)
                    .filter(|text| !text.is_empty())
                    .map(str::to_owned);
                let mut tools = Vec::new();
                for call in record["tool_calls"].as_array().into_iter().flatten() {
                    if let Some(name) = call["name"].as_str().and_then(Trimmed::parse) {
                        let what = on_what(&agy_args(&call["args"]));
                        tools.push(one_line(
                            &ran(&name, what.as_ref()),
                            HANDOFF_TOOL_SUMMARY_CHARS,
                        ));
                    }
                }
                (None, assistant, tools)
            }
            _ => (None, None, Vec::new()),
        },
        TranscriptHarness::Pi => {
            if record["type"] != "message" {
                return (None, None, Vec::new());
            }
            let message = &record["message"];
            match message["role"].as_str() {
                Some("user") => (pi_typed(&message["content"]), None, Vec::new()),
                Some("assistant") => {
                    let mut texts = Vec::new();
                    let mut tools = Vec::new();
                    for block in message["content"].as_array().into_iter().flatten() {
                        match block["type"].as_str() {
                            Some("text") => {
                                if let Some(text) = block["text"].as_str().map(str::trim)
                                    && !text.is_empty()
                                {
                                    texts.push(text.to_owned());
                                }
                            }
                            Some("toolCall") => {
                                if let Some(name) = block["name"].as_str().and_then(Trimmed::parse)
                                {
                                    let what = on_what(&block["arguments"]);
                                    tools.push(one_line(
                                        &ran(&name, what.as_ref()),
                                        HANDOFF_TOOL_SUMMARY_CHARS,
                                    ));
                                }
                            }
                            _ => {}
                        }
                    }
                    let assistant = (!texts.is_empty()).then(|| texts.join("\n"));
                    (None, assistant, tools)
                }
                _ => (None, None, Vec::new()),
            }
        }
        TranscriptHarness::Codex => match codex_record(record) {
            Some(CodexRecord::UserPrompt(text)) => (Some(text), None, Vec::new()),
            Some(CodexRecord::AssistantTexts(texts)) => {
                let joined = texts
                    .into_iter()
                    .map(|text| text.as_str().to_owned())
                    .collect::<Vec<_>>()
                    .join("\n");
                (None, (!joined.is_empty()).then_some(joined), Vec::new())
            }
            Some(CodexRecord::ToolCall { tool, .. }) => (
                None,
                None,
                vec![one_line(
                    &ran(&tool.name, tool.what.as_ref()),
                    HANDOFF_TOOL_SUMMARY_CHARS,
                )],
            ),
            Some(CodexRecord::TaskComplete {
                last_message: Some(text),
            }) => (None, Some(text.as_str().to_owned()), Vec::new()),
            Some(
                CodexRecord::TaskComplete { last_message: None }
                | CodexRecord::CallOutput { .. }
                | CodexRecord::TurnAborted,
            )
            | None => (None, None, Vec::new()),
        },
    };
    let clean_opt = |opt: Option<String>| {
        opt.map(|text| strip_nul(&text))
            .filter(|text| !text.trim().is_empty())
    };
    let tools = tools
        .into_iter()
        .map(|tool| strip_nul(&tool))
        .filter(|tool| !tool.trim().is_empty())
        .collect();
    (clean_opt(user), clean_opt(assistant), tools)
}

fn push_bounded_tools(target: &mut Vec<String>, incoming: Vec<String>) {
    assert!(target.len() <= HANDOFF_TOOLS_PER_TURN_MAX);
    target.extend(incoming);
    if target.len() > HANDOFF_TOOLS_PER_TURN_MAX {
        let drop_count = target.len() - HANDOFF_TOOLS_PER_TURN_MAX;
        target.drain(0..drop_count);
    }
    assert!(target.len() <= HANDOFF_TOOLS_PER_TURN_MAX);
}

fn push_handoff_record(
    turns: &mut VecDeque<HandoffTurn>,
    user: Option<String>,
    assistant: Option<String>,
    tools: Vec<String>,
) {
    assert!(turns.len() <= HANDOFF_TURNS_MAX);
    if let Some(text) = user {
        if turns.len() == HANDOFF_TURNS_MAX {
            turns.pop_front();
        }
        turns.push_back(HandoffTurn {
            role: HandoffRole::User,
            text,
            tools: Vec::new(),
        });
        assert!(turns.len() <= HANDOFF_TURNS_MAX);
        return;
    }
    if assistant.is_none() && tools.is_empty() {
        return;
    }
    if let Some(last) = turns.back_mut()
        && last.role == HandoffRole::Assistant
    {
        if let Some(text) = assistant
            && !already_recorded_paragraph(&last.text, &text)
        {
            if !last.text.is_empty() {
                last.text.push_str("\n\n");
            }
            last.text.push_str(&text);
        }
        push_bounded_tools(&mut last.tools, tools);
        return;
    }
    let mut bounded_tools = Vec::new();
    push_bounded_tools(&mut bounded_tools, tools);
    if turns.len() == HANDOFF_TURNS_MAX {
        turns.pop_front();
    }
    turns.push_back(HandoffTurn {
        role: HandoffRole::Assistant,
        text: assistant.unwrap_or_default(),
        tools: bounded_tools,
    });
    assert!(turns.len() <= HANDOFF_TURNS_MAX);
}

fn extract_turns_from_lines(harness: TranscriptHarness, lines: &str) -> ExtractedTranscript {
    let mut original_prompt = None;
    let mut turns = VecDeque::new();
    for line in lines.lines() {
        let Ok(record) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let (user, assistant, tools) = extract_turn_parts(harness, &record);
        if original_prompt.is_none()
            && let Some(first) = &user
        {
            original_prompt = Some(first.clone());
        }
        push_handoff_record(&mut turns, user, assistant, tools);
    }
    assert!(turns.len() <= HANDOFF_TURNS_MAX);
    ExtractedTranscript {
        original_prompt,
        turns: turns.into_iter().collect(),
    }
}

fn read_first_user_prompt(path: &Path, harness: TranscriptHarness) -> io::Result<Option<String>> {
    let file = File::open(path)?;
    let mut head = Vec::new();
    let limit = u64::try_from(TAILS_BYTES).expect("TAILS_BYTES fits in u64");
    file.take(limit).read_to_end(&mut head)?;
    let head = String::from_utf8_lossy(&head);
    for line in head.lines() {
        let Ok(record) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let (user, _, _) = extract_turn_parts(harness, &record);
        if user.is_some() {
            return Ok(user);
        }
    }
    Ok(None)
}

pub fn extract_transcript(
    path: &Path,
    harness: TranscriptHarness,
) -> io::Result<ExtractedTranscript> {
    let file = File::open(path)?;
    let length = file.metadata()?.len();
    if length <= WINDOW_BYTES {
        let mut buf = Vec::new();
        file.take(WINDOW_BYTES).read_to_end(&mut buf)?;
        let content = String::from_utf8_lossy(&buf);
        return Ok(extract_turns_from_lines(harness, &content));
    }
    let original_prompt = read_first_user_prompt(path, harness)?;
    let tail = end(path, TAILS_BYTES, harness.kinds())?;
    let mut extracted = extract_turns_from_lines(harness, tail.as_str());
    if original_prompt.is_some() {
        extracted.original_prompt = original_prompt;
    }
    Ok(extracted)
}

fn format_handoff_turn(turn: &HandoffTurn) -> String {
    let mut out = String::new();
    match turn.role {
        HandoffRole::User => {
            out.push_str("### User\n\n");
            out.push_str(strip_nul(&turn.text).trim());
            out.push('\n');
        }
        HandoffRole::Assistant => {
            out.push_str("### Assistant\n\n");
            let cleaned = strip_nul(&turn.text);
            let trimmed = cleaned.trim();
            if !trimmed.is_empty() {
                out.push_str(trimmed);
                out.push('\n');
            }
            if !turn.tools.is_empty() {
                if !trimmed.is_empty() {
                    out.push('\n');
                }
                out.push_str("Tools:\n");
                for tool in &turn.tools {
                    let tool = strip_nul(tool);
                    writeln!(out, "- {tool}").expect("writing to String is infallible");
                }
            }
        }
    }
    assert!(!out.as_bytes().contains(&0));
    out
}

fn format_handoff_finding(finding: &HandoffFinding) -> String {
    let mut out = format!(
        "- [{}] `{}:{}` ({}): {}\n",
        strip_nul(&finding.id),
        strip_nul(&finding.path),
        strip_nul(&finding.lines),
        strip_nul(&finding.tag),
        strip_nul(&finding.summary),
    );
    if let Some(body) = &finding.body {
        let cleaned = strip_nul(body);
        let trimmed = cleaned.trim();
        if !trimmed.is_empty() {
            writeln!(out, "  {}", one_line(trimmed, 240)).expect("writing to String is infallible");
        }
    }
    assert!(!out.as_bytes().contains(&0));
    out
}

fn omission_notice(turns_omitted: usize, budget: usize) -> String {
    assert!(turns_omitted > 0);
    format!("_({turns_omitted} earlier turn(s) omitted to fit the {budget}-token budget.)_\n\n")
}

#[must_use]
pub fn build_handoff_bundle(
    source_harness: Option<Harness>,
    session_id: Option<&SessionId>,
    cwd: &Dir,
    source: HandoffSource<'_>,
    findings: &[HandoffFinding],
    budget: HandoffBudget,
) -> HandoffBundle {
    let budget_tokens = budget.tokens();
    assert!(budget_tokens >= HANDOFF_TOKENS_MIN as usize);
    assert!(budget_tokens <= HANDOFF_TOKENS_MAX as usize);

    let (extracted, notice) = match source {
        HandoffSource::Transcript(extracted) => {
            assert!(
                extracted.original_prompt.is_some() || !extracted.turns.is_empty(),
                "transcript handoff source must hold a prompt or turn"
            );
            (Some(extracted), None)
        }
        HandoffSource::Fallback(notice) => {
            let notice = strip_nul(notice);
            assert!(
                !notice.trim().is_empty(),
                "fallback notice must be non-empty"
            );
            (None, Some(notice))
        }
    };

    let mut markdown = String::from("# Session Handoff\n\n");
    if let Some(harness) = source_harness {
        writeln!(markdown, "- Source harness: {}", harness.program())
            .expect("writing to String is infallible");
    }
    if let Some(id) = session_id {
        writeln!(markdown, "- Source session: {}", id.as_str())
            .expect("writing to String is infallible");
    }
    writeln!(markdown, "- Worktree: {}", strip_nul(cwd.as_str()))
        .expect("writing to String is infallible");
    if let Some(note) = &notice {
        writeln!(markdown, "- Note: {note}").expect("writing to String is infallible");
    }
    markdown.push('\n');

    let mut used = estimate_tokens(&markdown);

    let recent_turns: &[HandoffTurn] = match extracted {
        Some(extracted) => {
            if extracted.turns.first().is_some_and(|first| {
                first.role == HandoffRole::User
                    && extracted.original_prompt.as_deref() == Some(first.text.as_str())
            }) {
                &extracted.turns[1..]
            } else {
                &extracted.turns
            }
        }
        None => &[],
    };

    if let Some(original) = extracted.and_then(|t| t.original_prompt.as_deref()) {
        let original = strip_nul(original);
        let heading = "## Original Request\n\n";
        let overhead = estimate_tokens(heading) + 1;
        let remaining = budget_tokens.saturating_sub(used.saturating_add(overhead));
        if remaining > 0 {
            let cap = if !findings.is_empty() || !recent_turns.is_empty() {
                (remaining / 2)
                    .max(HANDOFF_TRUNCATED_TURN_TOKENS_MIN)
                    .min(remaining)
            } else {
                remaining
            };
            let body = if estimate_tokens(&original) <= cap {
                original
            } else {
                truncate_to_tokens(&original, cap)
            };
            if !body.is_empty() {
                markdown.push_str(heading);
                markdown.push_str(&body);
                markdown.push_str("\n\n");
                used = estimate_tokens(&markdown);
            }
        }
    }

    let mut findings_included = 0usize;
    if !findings.is_empty() {
        let heading = "## Open Review Findings\n\n";
        let heading_tokens = estimate_tokens(heading);
        if used.saturating_add(heading_tokens) < budget_tokens {
            let mut section = String::from(heading);
            let mut section_tokens = heading_tokens;
            for finding in findings {
                let formatted = format_handoff_finding(finding);
                let cost = estimate_tokens(&formatted);
                if used.saturating_add(section_tokens).saturating_add(cost) > budget_tokens {
                    break;
                }
                section.push_str(&formatted);
                section_tokens += cost;
                findings_included += 1;
            }
            if findings_included > 0 {
                markdown.push_str(&section);
                markdown.push('\n');
                used = estimate_tokens(&markdown);
            }
        }
    }

    let mut turns_included = 0usize;
    let mut turns_omitted = 0usize;
    if !recent_turns.is_empty() {
        let heading = "## Recent Conversation\n\n";
        let heading_tokens = estimate_tokens(heading);
        let max_notice_tokens = if recent_turns.len() > 1 {
            estimate_tokens(&omission_notice(recent_turns.len(), budget_tokens))
        } else {
            0
        };
        let mut selected_rev = Vec::new();
        let mut turns_tokens = 0usize;
        for (idx, turn) in recent_turns.iter().rev().enumerate() {
            let formatted = format_handoff_turn(turn);
            let cost = estimate_tokens(&formatted) + 1;
            let earlier_remaining = recent_turns.len() - (idx + 1);
            let reserved_notice = if earlier_remaining > 0 {
                max_notice_tokens
            } else {
                0
            };
            if used
                .saturating_add(heading_tokens)
                .saturating_add(reserved_notice)
                .saturating_add(turns_tokens)
                .saturating_add(cost)
                <= budget_tokens
            {
                selected_rev.push(formatted);
                turns_tokens += cost;
            } else {
                break;
            }
        }
        if selected_rev.is_empty()
            && let Some(newest) = recent_turns.last()
        {
            let earlier_remaining = recent_turns.len() - 1;
            let reserved_notice = if earlier_remaining > 0 {
                max_notice_tokens
            } else {
                0
            };
            let avail = budget_tokens.saturating_sub(
                used.saturating_add(heading_tokens)
                    .saturating_add(reserved_notice)
                    .saturating_add(1),
            );
            if avail >= HANDOFF_TRUNCATED_TURN_TOKENS_MIN {
                let formatted = format_handoff_turn(newest);
                selected_rev.push(truncate_to_tokens(&formatted, avail));
            }
        }
        turns_included = selected_rev.len();
        turns_omitted = recent_turns.len() - turns_included;
        if turns_included > 0 {
            markdown.push_str(heading);
            if turns_omitted > 0 {
                markdown.push_str(&omission_notice(turns_omitted, budget_tokens));
            }
            for formatted in selected_rev.into_iter().rev() {
                markdown.push_str(&formatted);
                markdown.push('\n');
            }
        }
    }

    assert!(!markdown.as_bytes().contains(&0));
    assert!(findings_included <= findings.len());
    let estimated_tokens = estimate_tokens(&markdown);
    let content = if let Some(notice) = notice {
        assert_eq!(turns_included, 0);
        assert_eq!(turns_omitted, 0);
        HandoffContent::Fallback { notice }
    } else {
        assert_eq!(turns_included + turns_omitted, recent_turns.len());
        HandoffContent::Transcript {
            turns_included,
            turns_omitted,
        }
    };
    HandoffBundle {
        markdown,
        estimated_tokens,
        findings_included,
        content,
    }
}

fn fallback_tail(findings: &[HandoffFinding]) -> &'static str {
    if findings.is_empty() {
        "starting with worktree metadata only."
    } else {
        "starting with worktree metadata and open review findings."
    }
}

fn find_handoff_transcript(
    folders: &Folders,
    runs_in: &RunsIn,
    reader: TranscriptHarness,
    id: &SessionId,
    cwd: &Dir,
) -> io::Result<Option<PathBuf>> {
    if reader == TranscriptHarness::Claude
        && runs_in.claude_cwds(id).is_empty()
        && let Some(root) = folders.folder(TranscriptHarness::Claude)
        && let Some(found) =
            find_in_expected_dir(&root.join("projects"), &Cwd::Folder(cwd.clone()), id)
    {
        return Ok(Some(found));
    }
    folders.find(reader, id, runs_in)
}

#[must_use]
pub fn build_session_handoff(
    folders: &Folders,
    runs_in: &RunsIn,
    source_harness: Option<Harness>,
    session_id: Option<&SessionId>,
    cwd: &Dir,
    findings: &[HandoffFinding],
    budget: HandoffBudget,
) -> HandoffBundle {
    let tail = fallback_tail(findings);
    let Some(harness) = source_harness else {
        let notice = format!("Source agent has no readable transcript harness; {tail}");
        return build_handoff_bundle(
            None,
            session_id,
            cwd,
            HandoffSource::Fallback(&notice),
            findings,
            budget,
        );
    };
    let Some(reader) = TranscriptHarness::of(harness) else {
        let notice = format!(
            "Source harness {} does not expose a transcript reader; {tail}",
            harness.program()
        );
        return build_handoff_bundle(
            Some(harness),
            session_id,
            cwd,
            HandoffSource::Fallback(&notice),
            findings,
            budget,
        );
    };
    let Some(id) = session_id else {
        let notice = format!(
            "Source {} agent has no recorded session id yet; {tail}",
            harness.program()
        );
        return build_handoff_bundle(
            Some(harness),
            None,
            cwd,
            HandoffSource::Fallback(&notice),
            findings,
            budget,
        );
    };
    match find_handoff_transcript(folders, runs_in, reader, id, cwd) {
        Ok(Some(path)) => match extract_transcript(&path, reader) {
            Ok(extracted) if extracted.original_prompt.is_some() || !extracted.turns.is_empty() => {
                build_handoff_bundle(
                    Some(harness),
                    Some(id),
                    cwd,
                    HandoffSource::Transcript(&extracted),
                    findings,
                    budget,
                )
            }
            Ok(_) => {
                let notice = format!(
                    "Transcript for {} session {} had no readable turns yet; {tail}",
                    harness.program(),
                    id.as_str()
                );
                build_handoff_bundle(
                    Some(harness),
                    Some(id),
                    cwd,
                    HandoffSource::Fallback(&notice),
                    findings,
                    budget,
                )
            }
            Err(error) => {
                let notice = format!(
                    "Could not read transcript for {} session {} ({error}); {tail}",
                    harness.program(),
                    id.as_str()
                );
                build_handoff_bundle(
                    Some(harness),
                    Some(id),
                    cwd,
                    HandoffSource::Fallback(&notice),
                    findings,
                    budget,
                )
            }
        },
        Ok(None) => {
            let notice = format!(
                "No transcript file found for {} session {}; {tail}",
                harness.program(),
                id.as_str()
            );
            build_handoff_bundle(
                Some(harness),
                Some(id),
                cwd,
                HandoffSource::Fallback(&notice),
                findings,
                budget,
            )
        }
        Err(error) => {
            let notice = format!(
                "Could not locate transcript for {} session {} ({error}); {tail}",
                harness.program(),
                id.as_str()
            );
            build_handoff_bundle(
                Some(harness),
                Some(id),
                cwd,
                HandoffSource::Fallback(&notice),
                findings,
                budget,
            )
        }
    }
}

pub fn write_handoff_bundle(
    runtime: &Path,
    bundle: HandoffBundle,
    now: SystemTime,
) -> Result<KeptHandoff, String> {
    assert!(runtime.is_absolute(), "runtime folder must be absolute");
    assert_ne!(bundle.markdown, "", "handoff bundle is non-empty");
    assert!(!bundle.markdown.as_bytes().contains(&0));
    let mut draft = keeps::Draft::new(runtime, HANDOFF_KEPT_KIND, "md", now)?;
    let bytes = bundle.markdown.as_bytes();
    draft.make_room(bytes.len() as u64, HANDOFF_FOLDER_BYTES_MAX);
    draft.write(bytes)?;
    let path = draft.keep()?;
    assert!(path.starts_with('/'), "kept handoff path is absolute");
    Ok(KeptHandoff { path, bundle })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_transcript_s_id_is_a_uuid_s_digits_and_dashes() {
        assert!(SessionId::parse("0b7c5e1a-2f3d-4c6b-9a8e-1d2c3b4a5f60").is_some());
        assert!(SessionId::parse(&"a".repeat(SESSION_ID_BYTES_MAX)).is_some());
        assert_eq!(
            SessionId::parse(&"a".repeat(SESSION_ID_BYTES_MAX + 1)),
            None
        );
        for id in ["", "../0b7c5e1a", "0b7c5e1a/x", "id-1", "-0b7c5e1a", "--"] {
            assert_eq!(SessionId::parse(id), None, "{id}");
        }
    }

    fn digest_with(end: &str, harness: TranscriptHarness, steps: usize) -> Digest {
        let lines = TailLines::new(end.to_owned()).unwrap();
        let steps_max = StepsMax::new(steps).unwrap();
        fold(notes(&lines, harness.note_fn()), steps_max)
    }

    fn digest(end: &str, steps: usize) -> Digest {
        digest_with(end, TranscriptHarness::Claude, steps)
    }

    fn asked(records: &[serde_json::Value]) -> Option<String> {
        let end: Vec<String> = records.iter().map(ToString::to_string).collect();
        digest(&end.join("\n"), 1)
            .asked
            .as_ref()
            .map(ToString::to_string)
    }

    fn typed(text: &str) -> serde_json::Value {
        json!({"type": "user", "message": {"content": text}})
    }

    fn last(text: &str) -> serde_json::Value {
        json!({"type": "last-prompt", "lastPrompt": text})
    }

    #[test]
    fn a_prompt_claude_code_cut_short_is_the_one_you_typed() {
        let long = format!("{}and the rest", "fold ".repeat(50));
        let cut = format!("{}…", &long[..199]);
        let spaced = "fold  the\n\nsessions";
        assert_eq!(asked(&[typed(&long), last(&cut)]), Some(long));
        let one = "fold the sessions";
        assert_eq!(asked(&[typed(spaced), last(one)]).unwrap(), one);
        assert_eq!(
            asked(&[typed("fold them"), last("/review this")]).unwrap(),
            "/review this"
        );
        assert_eq!(
            asked(&[last("fold them"), typed("now the tabs")]).unwrap(),
            "now the tabs"
        );
        assert_eq!(asked(&[last(&cut)]), Some(cut));
    }

    #[test]
    fn a_prompt_with_a_paste_is_the_one_claude_code_recorded() {
        let paste = "<pasted_content id=\"c6de\">\n- the first\n- the second\n</pasted_content>";
        let after_words = format!("file these:\n{paste}\n");
        let one = "file these: - the first - the second";
        assert_eq!(asked(&[typed(&after_words)]).unwrap(), one);
        assert_eq!(asked(&[typed(&after_words), last(one)]).unwrap(), one);
        assert_eq!(asked(&[typed(paste)]).unwrap(), "- the first - the second");
    }

    #[test]
    fn a_compacted_session_s_summary_is_not_what_you_asked() {
        let summary = json!({"type": "user", "isCompactSummary": true, "message": {
            "content": "This session is being continued from a previous conversation"}});
        assert_eq!(
            asked(&[typed("fold them"), summary.clone()]).unwrap(),
            "fold them"
        );
        assert_eq!(asked(&[summary]), None);
    }

    #[test]
    fn a_blank_record_of_a_prompt_is_not_what_you_asked() {
        assert_eq!(
            asked(&[typed("fold them"), last(" \n ")]).unwrap(),
            "fold them"
        );
        assert_eq!(asked(&[last("")]), None);
    }

    #[test]
    fn a_prompt_is_the_same_where_only_a_cut_tells_it_apart() {
        let whole = |text: &str| Asked::Whole(text.to_owned());
        let cut = |text: &str| Asked::Cut(text.to_owned());
        assert!(whole("fold them").same(&whole("fold them")));
        assert!(cut("fold").same(&whole("fold them")));
        assert!(whole("fold them").same(&cut("fold")));
        assert!(cut("fold").same(&cut("fold the")));
        assert!(!whole("fold").same(&whole("fold them")));
        assert!(!whole("fold them").same(&whole("fold")));
        assert!(!cut("fold").same(&whole("sort them")));
    }

    #[test]
    fn a_prompt_you_ended_in_an_ellipsis_is_not_cut_short() {
        assert_eq!(
            Asked::recorded("fold…"),
            Some(Asked::Whole("fold…".to_owned()))
        );
        assert!(
            !Asked::recorded("fold…")
                .unwrap()
                .same(&Asked::typed("fold them"))
        );
        assert_eq!(
            asked(&[typed("fold them"), last("fold…")]).unwrap(),
            "fold…"
        );
        let start = "fold ".repeat(CUT_CHARS / 5);
        assert_eq!(
            Asked::recorded(&format!("{start}…")),
            Some(Asked::Cut(start))
        );
    }

    #[test]
    fn a_long_prompt_you_typed_is_cut_at_its_most() {
        let most = "é".repeat(ASKED_CHARS);
        assert_eq!(Asked::typed(&most), Asked::Whole(most.clone()));
        let over = Asked::typed(&format!("{most}é"));
        assert_eq!(over, Asked::Cut("é".repeat(ASKED_CHARS - 1)));
        assert_eq!(over.to_string(), one_line(&format!("{most}é"), ASKED_CHARS));
    }

    #[test]
    fn a_reading_is_of_a_few_transcripts_by_their_ids() {
        let ids = |count: usize| -> Vec<String> {
            (0..count)
                .map(|n| format!("{n:08x}-0000-4000-8000-000000000000"))
                .collect()
        };
        let share = |count| u32::try_from(TAILS_BYTES / count).unwrap();
        let most = Reading::of(&ids(IDS_MAX), share(IDS_MAX)).unwrap();
        let asked = most.asked(None);
        assert_eq!(Reading::of(&asked.ids, asked.share), Ok(most));
        assert!(
            Reading::of(&ids(IDS_MAX + 1), 1)
                .unwrap_err()
                .starts_with("ids: 33 transcripts")
        );
        let long = Reading::of(&ids(2), share(1)).unwrap_err();
        assert!(
            long.starts_with("share: 524288 bytes of each of 2"),
            "{long}"
        );
        assert_eq!(
            Reading::of(&ids(1), 0),
            Err("share: no bytes of each transcript".to_owned())
        );
        let named = Reading::of(&["../x".to_owned()], 1).unwrap_err();
        assert_eq!(named, r#"ids: "../x" names no session"#);
    }

    #[test]
    fn shared_readings_keep_no_more_than_one_reading_does() {
        let ids = |from: usize, count: usize| -> Vec<SessionId> {
            let id = |n: usize| format!("{n:08x}-0000-4000-8000-000000000000");
            (from..from + count)
                .map(|n| SessionId::parse(&id(n)).unwrap())
                .collect()
        };
        let shared = Reading::shared(vec![("here", ids(0, 3)), ("there", ids(3, 1))]).unwrap();
        let share = TAILS_BYTES / 4;
        let here = Reading {
            ids: ids(0, 3),
            share,
        };
        assert_eq!(
            shared,
            [
                ("here", here),
                (
                    "there",
                    Reading {
                        ids: ids(3, 1),
                        share
                    }
                )
            ]
        );
        for (_, reading) in shared {
            let asked = reading.asked(None);
            assert_eq!(Reading::of(&asked.ids, asked.share), Ok(reading));
        }
        let many = Reading::shared(vec![(1, ids(0, IDS_MAX)), (2, ids(IDS_MAX, 1))]);
        assert_eq!(
            many,
            Err("ids: 33 transcripts, of 32 at the most".to_owned())
        );
    }

    #[test]
    fn the_last_thing_said_is_the_last_text_of_the_main_line() {
        let said = |text: &str, sidechain: bool| {
            let content = serde_json::json!([{ "type": "text", "text": text }, { "type": "tool_use", "name": "Bash", "input": {} }]);
            serde_json::json!({ "type": "assistant", "isSidechain": sidechain, "message": { "content": content } }).to_string()
        };
        let user =
            serde_json::json!({ "type": "user", "message": { "content": "go" } }).to_string();
        let end = [
            said("first", false),
            said("  last  ", false),
            said("a subagent", true),
            user,
        ]
        .join("\n");
        assert_eq!(last_said_in(&end, 100), Some("last".to_owned()));
        assert_eq!(last_said_in(&end, 2), Some("la…".to_owned()));
        assert_eq!(last_said_in("", 100), None);
    }

    #[test]
    fn what_was_said_after_an_offset_leaves_out_an_earlier_turn() {
        let said = |text: &str| {
            let content = serde_json::json!([{ "type": "text", "text": text }]);
            serde_json::json!({ "type": "assistant", "message": { "content": content } })
                .to_string()
        };
        let asked = |text: &str| {
            serde_json::json!({ "type": "user", "message": { "content": text } }).to_string()
        };
        let scratch = tempfile::tempdir().unwrap();
        let path = scratch.path().join("session.jsonl");
        let earlier = format!("{}\n{}\n", asked("first"), said("an earlier answer"));
        fs::write(&path, &earlier).unwrap();
        let from = earlier.len() as u64;
        assert_eq!(said_after(&path, from, 100).unwrap(), None);
        let tool = serde_json::json!({ "type": "assistant", "message": { "content": [{ "type": "tool_use", "name": "Bash", "input": {} }] } });
        let later = format!("{earlier}{}\n{tool}\n", asked("again"));
        fs::write(&path, &later).unwrap();
        assert_eq!(said_after(&path, from, 100).unwrap(), None);
        assert!(!claude_turn_ended_after(&path, from).unwrap());
        let answered = format!("{later}{}\n", said("the answer"));
        fs::write(&path, &answered).unwrap();
        assert!(!claude_turn_ended_after(&path, from).unwrap());
        let ended = r#"{"type":"system","subtype":"turn_duration","durationMs":744}"#;
        fs::write(&path, format!("{answered}{ended}\n")).unwrap();
        assert!(claude_turn_ended_after(&path, from).unwrap());
        assert_eq!(
            said_after(&path, from, 100).unwrap(),
            Some("the answer".to_owned())
        );
        assert_eq!(
            said_after(&path, 0, 100).unwrap(),
            Some("the answer".to_owned())
        );
    }

    #[test]
    fn the_last_turn_ends_answered_or_interrupted_or_is_still_open() {
        let said = |text: &str| {
            let content = serde_json::json!([{ "type": "text", "text": text }]);
            serde_json::json!({ "type": "assistant", "message": { "content": content } })
                .to_string()
        };
        let asked = |text: &str| {
            serde_json::json!({ "type": "user", "message": { "content": text } }).to_string()
        };
        let stopped = serde_json::json!({ "type": "user", "message": { "content": [{ "type": "text", "text": "[Request interrupted by user]" }] } }).to_string();
        let ended = r#"{"type":"system","subtype":"turn_duration","durationMs":744}"#;
        let turn = |lines: &[&str]| last_turn_in(&lines.join("\n"), 100);
        let first = asked("first");
        let earlier = said("an earlier answer");
        let again = asked("again");
        let working = said("let me look");
        let answer = said("the answer");
        assert_eq!(turn(&[]), LastTurn::Unasked);
        assert_eq!(
            turn(&[&first, &earlier, ended]),
            LastTurn::Ended(Some("an earlier answer".to_owned()))
        );
        assert_eq!(
            turn(&[&first, &earlier, ended, &again, &working]),
            LastTurn::Open
        );
        assert_eq!(
            turn(&[&first, &earlier, ended, &again, &working, &stopped]),
            LastTurn::Interrupted
        );
        assert_eq!(
            turn(&[&first, &earlier, ended, &again, &working, &answer, ended]),
            LastTurn::Ended(Some("the answer".to_owned()))
        );
        assert_eq!(
            turn(&[&first, &earlier, ended, &again, ended]),
            LastTurn::Ended(None)
        );
        assert_eq!(
            turn(&[
                &first,
                &earlier,
                ended,
                &again,
                &stopped,
                &asked("third"),
                &answer,
                ended
            ]),
            LastTurn::Ended(Some("the answer".to_owned()))
        );
        let tagged = asked("<task>look again</task>");
        assert_eq!(
            turn(&[&first, &earlier, ended, &tagged, &working]),
            LastTurn::Open
        );
        assert_eq!(
            turn(&[&first, &earlier, ended, &tagged, &answer, ended]),
            LastTurn::Ended(Some("the answer".to_owned()))
        );
        let compact = asked("<command-name>/compact</command-name>");
        let summary = serde_json::json!({ "type": "user", "isCompactSummary": true, "message": { "content": "This session is being continued from a previous conversation" } }).to_string();
        assert_eq!(
            turn(&[&first, &earlier, ended, &compact, &summary]),
            LastTurn::Ended(Some("an earlier answer".to_owned()))
        );
        let notified = asked("<task-notification>a shell ended</task-notification>");
        assert_eq!(
            turn(&[&first, &earlier, ended, &notified, &answer, ended]),
            LastTurn::Ended(Some("the answer".to_owned()))
        );
    }

    #[test]
    fn an_antigravity_transcript_digests_user_requests_and_planner_steps() {
        let user = json!({
            "step_index": 0,
            "source": "USER_EXPLICIT",
            "type": "USER_INPUT",
            "content": "<USER_REQUEST>\nfix the sidebar\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nnow\n</ADDITIONAL_METADATA>"
        });
        let tool = json!({
            "step_index": 1,
            "source": "MODEL",
            "type": "PLANNER_RESPONSE",
            "tool_calls": [
                {
                    "name": "run_command",
                    "args": {
                        "CommandLine": "\"cargo test\"",
                        "toolSummary": "\"Run tests\""
                    }
                },
                {
                    "name": "ask_question",
                    "args": {
                        "questions": "[{\"question\":\"Keep or drop?\"}]"
                    }
                }
            ]
        });
        let reply = json!({
            "step_index": 2,
            "source": "MODEL",
            "type": "PLANNER_RESPONSE",
            "content": "  Fixed the sidebar.  "
        });
        let end = [user, tool, reply].map(|v| v.to_string()).join("\n");
        let parsed = digest_with(&end, TranscriptHarness::Antigravity, 4);
        assert_eq!(
            parsed.asked,
            Some(Asked::Whole("fix the sidebar".to_owned()))
        );
        assert_eq!(
            parsed.steps,
            [
                "ran run_command: Run tests",
                "ran ask_question: Keep or drop?",
                "said: Fixed the sidebar.",
            ]
        );
        assert_eq!(
            last_said_in(&end, 100),
            Some("Fixed the sidebar.".to_owned())
        );
    }

    #[test]
    fn a_reading_finds_antigravity_transcripts_beside_claude_s() {
        let scratch = tempfile::tempdir().unwrap();
        let agy = scratch.path().join("agy");
        let id = SessionId::parse("9c696c75-660f-4097-934f-e1cc290e4bd1").unwrap();
        let path = agy
            .join("brain")
            .join(id.as_str())
            .join(".system_generated/logs/transcript.jsonl");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let line = json!({"type": "USER_INPUT", "source": "USER_EXPLICIT", "content": "<USER_REQUEST>\nhi\n</USER_REQUEST>"});
        let generic = json!({"type": "GENERIC", "content": "big output"});
        fs::write(&path, format!("{line}\n{generic}\n")).unwrap();

        let reading = Reading::new(vec![id.clone()], 4096).unwrap();
        let folders = Folders {
            claude: None,
            agy: Folder::parse(agy),
            pi: None,
            codex: None,
        };
        let ends = reading.ends(&folders, &RunsIn::default());
        let expected = TranscriptEnd::Antigravity(TailLines::new(line.to_string()).unwrap());
        assert_eq!(ends.get(&id), Some(&Ok(expected)));
    }

    #[test]
    fn a_tail_and_last_said_read_antigravity_transcript_files_and_ignore_non_summary_args() {
        let scratch = tempfile::tempdir().unwrap();
        let path = scratch.path().join("transcript.jsonl");
        let user = json!({
            "type": "USER_INPUT",
            "source": "USER_EXPLICIT",
            "content": "<USER_REQUEST>\naudit this\n</USER_REQUEST>"
        });
        let tool = json!({
            "type": "PLANNER_RESPONSE",
            "tool_calls": [{
                "name": "write_file",
                "args": {
                    "Path": "\"/w/a.rs\"",
                    "Content": "\"huge body that is not parsed\""
                }
            }]
        });
        let reply = json!({
            "type": "PLANNER_RESPONSE",
            "content": "Done auditing."
        });
        fs::write(&path, format!("{user}\n{tool}\n{reply}\n")).unwrap();

        let limits = TailLimits::new(ShareBytes::constant::<8192>(), StepsMax::constant::<4>());
        let summary = Tail::new(path.clone(), TranscriptHarness::Antigravity, limits)
            .unwrap()
            .grown()
            .unwrap()
            .unwrap();
        assert_eq!(summary.asked, Some(Asked::Whole("audit this".to_owned())));
        assert_eq!(
            summary.steps,
            ["ran write_file: /w/a.rs", "said: Done auditing."]
        );
        assert_eq!(
            last_said(&path, 100).unwrap(),
            Some("Done auditing.".to_owned())
        );
        assert_eq!(
            digest_with(&format!("{reply}\n"), TranscriptHarness::Antigravity, 0).steps,
            Vec::<String>::new()
        );

        let decoded = agy_args(&tool["tool_calls"][0]["args"]);
        assert_eq!(decoded["Path"], json!("/w/a.rs"));
        assert!(decoded.get("Content").is_none());

        let literal_args = agy_args(&json!({"Query": "true", "Description": "123"}));
        assert_eq!(on_what(&literal_args).as_deref(), Some("123"));
        assert_eq!(literal_args["Query"], json!("true"));
    }

    #[test]
    fn pi_last_said_reads_latest_non_empty_assistant_text_block() {
        let scratch = tempfile::tempdir().unwrap();
        let path = scratch.path().join("20261229_pi.jsonl");
        let lines = [
            json!({
                "type": "session",
                "version": 3,
                "id": "pi-session-1",
                "cwd": "/state/lune/Talk"
            }),
            pi_message(
                "m1",
                None,
                &json!({
                    "role": "user",
                    "content": "brief me"
                }),
            ),
            pi_message(
                "m2",
                Some("m1"),
                &json!({
                    "role": "assistant",
                    "content": [
                        {"type": "text", "text": "Earlier update."},
                        {"type": "toolCall", "id": "t1", "name": "bash", "arguments": {"command": "lune needs"}}
                    ]
                }),
            ),
            pi_message(
                "m3",
                Some("m2"),
                &json!({
                    "role": "assistant",
                    "content": [
                        {"type": "thinking", "thinking": "checking"},
                        {"type": "text", "text": "  Morning brief ready.  "}
                    ]
                }),
            ),
        ];
        let body = lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        fs::write(&path, body).unwrap();

        assert_eq!(
            pi_last_said(&path, 100).unwrap(),
            Some("Morning brief ready.".to_owned())
        );
        assert_eq!(pi_last_said(&path, 7).unwrap(), Some("Morning…".to_owned()));
        assert_eq!(pi_last_said_in("", 100), None);
    }

    fn pi_message(
        id: &str,
        parent: Option<&str>,
        message: &serde_json::Value,
    ) -> serde_json::Value {
        json!({
            "type": "message",
            "id": id,
            "parentId": parent,
            "timestamp": "2026-11-29T10:00:00.000Z",
            "message": message
        })
    }

    #[test]
    fn a_pi_transcript_digests_what_you_typed_and_what_it_said_and_ran() {
        let header = json!({"type": "session", "version": 3, "id": "s", "cwd": "/w"});
        let system = pi_message(
            "a1",
            None,
            &json!({"role": "system", "content": "", "sections": {"preamble": "be terse"}}),
        );
        let typed = pi_message(
            "a2",
            Some("a1"),
            &json!({"role": "user", "content": [{"type": "text", "text": "  fix\nthe fold "}]}),
        );
        let did = pi_message(
            "a3",
            Some("a2"),
            &json!({"role": "assistant", "content": [
                {"type": "thinking", "thinking": "Where is the fold?"},
                {"type": "text", "text": "Reading the sidebar."},
                {"type": "toolCall", "id": "c1", "name": "read", "arguments": {"path": "/w/sidebar.rs"}},
                {"type": "toolCall", "id": "c2", "name": "bash", "arguments": {"command": "cargo test"}}
            ]}),
        );
        let result = pi_message(
            "a4",
            Some("a3"),
            &json!({"role": "toolResult", "toolCallId": "c1", "toolName": "read",
                    "content": [{"type": "text", "text": "fn fold() {}"}]}),
        );
        let custom = json!({"type": "custom", "id": "a5", "parentId": "a4",
                            "customType": "lune-gate", "data": {"role": "user"}});
        let end = [header, system, typed, did, result, custom]
            .map(|record| record.to_string())
            .join("\n");
        let digest = digest_with(&end, TranscriptHarness::Pi, 4);
        assert_eq!(digest.title, None);
        assert_eq!(digest.asked, Some(Asked::Whole("fix the fold".to_owned())));
        assert_eq!(
            digest.steps,
            [
                "said: Reading the sidebar.",
                "ran read: /w/sidebar.rs",
                "ran bash: cargo test"
            ]
        );
        let turn = Turn::of(&TranscriptEnd::Pi(TailLines::new(end).unwrap()));
        assert_eq!(
            turn.tool,
            Some(ToolCall::new(
                Trimmed::parse("bash").unwrap(),
                Trimmed::parse("cargo test"),
            ))
        );
        assert_eq!(turn.said.as_deref(), Some("Reading the sidebar."));
    }

    #[test]
    fn a_pi_skill_is_asked_as_you_typed_it_and_pi_s_other_markup_is_not() {
        let skill =
            "<skill name=\"fold-check\" location=\"/s/SKILL.md\">\nRead the fold.\n</skill>";
        assert_eq!(
            pi_typed(&json!(format!("{skill}\n\nin the sidebar"))),
            Some("/skill:fold-check in the sidebar".to_owned())
        );
        assert_eq!(
            pi_typed(&json!(skill)),
            Some("/skill:fold-check".to_owned())
        );
        assert_eq!(pi_typed(&json!("<skill name=\"open")), None);
        assert_eq!(pi_typed(&json!("<skill name=\"</skill>\">x</skill>")), None);
        assert_eq!(
            pi_typed(&json!("<context>from an extension</context>")),
            None
        );
        assert_eq!(pi_typed(&json!("   ")), None);
        assert_eq!(
            pi_typed(
                &json!([{"type": "image", "data": "", "mimeType": "image/png"},
                             {"type": "text", "text": "this screenshot"}])
            ),
            Some("this screenshot".to_owned())
        );
        let user = |content| pi_message("a1", None, &json!({"role": "user", "content": content}));
        assert_eq!(note_pi(&user(json!("<context>x</context>"))), Note::Silent);
        let bash = pi_message(
            "a2",
            None,
            &json!({"role": "bashExecution", "command": "ls"}),
        );
        assert_eq!(note_pi(&bash), Note::Silent);
    }

    #[test]
    fn a_pi_turn_holds_no_tool_once_it_was_answered_or_you_spoke() {
        let call = pi_message(
            "a1",
            None,
            &json!({"role": "assistant", "content": [
                {"type": "toolCall", "id": "c1", "name": "bash", "arguments": {"command": "ls"}}
            ]}),
        );
        let answered = pi_message(
            "a2",
            Some("a1"),
            &json!({"role": "toolResult", "toolCallId": "c1", "toolName": "bash"}),
        );
        let spoke = pi_message(
            "a2",
            Some("a1"),
            &json!({"role": "user", "content": "stop"}),
        );
        let turn = |records: &[&serde_json::Value]| {
            let lines = records.iter().map(ToString::to_string).collect::<Vec<_>>();
            Turn::of(&TranscriptEnd::Pi(
                TailLines::new(lines.join("\n")).unwrap(),
            ))
        };
        assert!(turn(&[&call]).tool.is_some());
        assert_eq!(turn(&[&call, &answered]), Turn::default());
        assert_eq!(turn(&[&call, &spoke]), Turn::default());
    }

    #[test]
    fn a_reading_finds_a_pi_transcript_by_the_id_its_name_ends_in() {
        let scratch = tempfile::tempdir().unwrap();
        let pi = scratch.path().join("pi");
        let id = SessionId::parse("01a2215a-a12d-70e9-af3a-ec1a4e09cb88").unwrap();
        let other = SessionId::parse("01a2215a-a12d-70e9-af3a-ec1a4e09cb89").unwrap();
        let sessions = pi.join("sessions");
        let (here, there) = (sessions.join("--w-a--"), sessions.join("--w-b--"));
        fs::create_dir_all(&here).unwrap();
        fs::create_dir_all(&there).unwrap();
        let line = pi_message("a1", None, &json!({"role": "user", "content": "hi"}));
        let model = json!({"type": "model_change", "id": "a2", "parentId": "a1", "modelId": "m"});
        let path = there.join(format!("2026-11-29T10-00-00-000Z_{}.jsonl", id.as_str()));
        fs::write(&path, format!("{line}\n{model}\n")).unwrap();
        fs::write(here.join(format!("_{}.jsonl", id.as_str())), "").unwrap();
        fs::write(here.join(format!("x_{}.jsonl.bak", id.as_str())), "").unwrap();
        fs::write(sessions.join(format!("x_{}.jsonl", id.as_str())), "").unwrap();

        let folders = Folders {
            claude: None,
            agy: None,
            pi: Folder::parse(pi),
            codex: None,
        };
        assert_eq!(
            folders
                .find(TranscriptHarness::Pi, &id, &RunsIn::default())
                .unwrap(),
            Some(path.clone())
        );
        assert_eq!(
            folders
                .find(TranscriptHarness::Pi, &other, &RunsIn::default())
                .unwrap(),
            None
        );
        let asked = [id.clone()];
        let Lookup::Partial { found, why } = pi_sessions(folders.pi.as_deref().unwrap(), &asked, 5)
        else {
            panic!("a lookup over its bound is partial");
        };
        assert!(found.is_empty());
        assert!(why.contains("over 5 entries"), "{why}");
        assert_eq!(
            pi_sessions(folders.pi.as_deref().unwrap(), &asked, 6),
            Lookup::Resolved(HashMap::from([(id.clone(), Ok(path))]))
        );
        let reading = Reading::new(vec![id.clone(), other], 4096).unwrap();
        let ends = reading.ends(&folders, &RunsIn::default());
        let expected = TranscriptEnd::Pi(TailLines::new(line.to_string()).unwrap());
        assert_eq!(ends, HashMap::from([(id, Ok(expected.clone()))]));
        assert_eq!(TranscriptEnd::of_api(expected.to_api()), Ok(expected));
    }

    #[test]
    fn a_pi_folder_luned_cannot_read_is_said_and_loses_no_other_session() {
        use std::os::unix::fs::PermissionsExt as _;
        let scratch = tempfile::tempdir().unwrap();
        let pi = scratch.path().join("pi");
        let id = SessionId::parse("01a2215a-a12d-70e9-af3a-ec1a4e09cb88").unwrap();
        let other = SessionId::parse("01a2215a-a12d-70e9-af3a-ec1a4e09cb89").unwrap();
        let sessions = pi.join("sessions");
        let (shut, open) = (sessions.join("--w-a--"), sessions.join("--w-b--"));
        fs::create_dir_all(&shut).unwrap();
        fs::create_dir_all(&open).unwrap();
        let line = pi_message("a1", None, &json!({"role": "user", "content": "hi"}));
        let path = open.join(format!("2026-11-29T10-00-00-000Z_{}.jsonl", id.as_str()));
        fs::write(&path, format!("{line}\n")).unwrap();
        fs::set_permissions(&shut, fs::Permissions::from_mode(0o000)).unwrap();

        let folders = Folders {
            claude: None,
            agy: None,
            pi: Folder::parse(pi),
            codex: None,
        };
        assert_eq!(
            folders
                .find(TranscriptHarness::Pi, &id, &RunsIn::default())
                .unwrap(),
            Some(path)
        );
        let unread = folders
            .find(TranscriptHarness::Pi, &other, &RunsIn::default())
            .unwrap_err();
        assert!(unread.to_string().contains("--w-a--"), "{unread}");
        let ends = Reading::new(vec![id.clone(), other.clone()], 4096)
            .unwrap()
            .ends(&folders, &RunsIn::default());
        let expected = TranscriptEnd::Pi(TailLines::new(line.to_string()).unwrap());
        assert_eq!(ends.get(&id), Some(&Ok(expected.clone())));
        let why = ends[&other].as_ref().unwrap_err();
        assert!(why.starts_with("it was not found, and "), "{why}");
        assert!(why.contains("--w-a--"), "{why}");

        let claude = SessionId::parse("0b7c5e1a-2f3d-4c6b-9a8e-1d2c3b4a5f60").unwrap();
        let claude_dir = scratch.path().join("claude");
        fs::create_dir_all(claude_dir.join("projects")).unwrap();
        let folders = Folders {
            claude: Folder::parse(claude_dir),
            ..folders
        };
        let runs_in = RunsIn::of(&[
            agent(&claude, Harness::ClaudeCode, None),
            agent(&other, Harness::Pi, None),
        ]);
        let ends = Reading::new(vec![id.clone(), other.clone(), claude], 4096)
            .unwrap()
            .ends(&folders, &runs_in);
        assert_eq!(ends.len(), 2, "{ends:?}");
        assert_eq!(ends.get(&id), Some(&Ok(expected)));
        assert!(ends[&other].as_ref().unwrap_err().contains("--w-a--"));
        let pi_alone = Reading::new(vec![other.clone()], 4096)
            .unwrap()
            .ends(&folders, &runs_in);
        assert!(pi_alone[&other].as_ref().unwrap_err().contains("--w-a--"));
        fs::set_permissions(&shut, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn pi_sessions_picks_smallest_path_exits_early_and_enforces_entry_bound() {
        use std::os::unix::fs::PermissionsExt as _;
        let scratch = tempfile::tempdir().unwrap();
        let pi = scratch.path().join("pi");
        let sessions = pi.join("sessions");
        let first = sessions.join("--w-a--");
        let second = sessions.join("--w-b--");
        fs::create_dir_all(&first).unwrap();
        fs::create_dir_all(&second).unwrap();

        let id_a = SessionId::parse("01a2215a-a12d-70e9-af3a-ec1a4e09cb81").unwrap();
        let id_b = SessionId::parse("01a2215a-a12d-70e9-af3a-ec1a4e09cb82").unwrap();
        let dir_named = first.join(format!("2026-11-29T08-00-00-000Z_{}.jsonl", id_a.as_str()));
        fs::create_dir(&dir_named).unwrap();
        let earlier = first.join(format!("2026-11-29T09-00-00-000Z_{}.jsonl", id_a.as_str()));
        let later = first.join(format!("2026-11-29T10-00-00-000Z_{}.jsonl", id_a.as_str()));
        fs::write(&later, "").unwrap();
        fs::write(&earlier, "").unwrap();

        let in_second = second.join(format!("2026-11-29T11-00-00-000Z_{}.jsonl", id_b.as_str()));
        fs::write(&in_second, "").unwrap();
        fs::write(second.join("2026-11-29T11-00-01-000Z_noise.jsonl"), "").unwrap();

        fs::set_permissions(&second, fs::Permissions::from_mode(0o000)).unwrap();
        let early = pi_sessions(&pi, std::slice::from_ref(&id_a), 5);
        assert_eq!(
            early,
            Lookup::Resolved(HashMap::from([(id_a.clone(), Ok(earlier.clone()))]))
        );
        fs::set_permissions(&second, fs::Permissions::from_mode(0o755)).unwrap();

        let asked = [id_a.clone(), id_b.clone()];
        let Lookup::Partial { found, why } = pi_sessions(&pi, &asked, 6) else {
            panic!("overflowing mid-second-folder must return partial lookup");
        };
        assert_eq!(found, HashMap::from([(id_a.clone(), earlier.clone())]));
        assert!(why.contains("over 6 entries"), "{why}");

        assert_eq!(
            pi_sessions(&pi, &asked, 7),
            Lookup::Resolved(HashMap::from([(id_a, Ok(earlier)), (id_b, Ok(in_second))]))
        );
    }

    #[test]
    fn folders_find_many_batches_above_ids_max_and_reports_unreadable_folders() {
        use std::os::unix::fs::PermissionsExt as _;
        let scratch = tempfile::tempdir().unwrap();
        let claude_root = scratch.path().join("claude");
        let codex_root = scratch.path().join("codex");
        let pi_root = scratch.path().join("pi");
        let claude_dir = claude_root.join("projects/-w");
        let codex_dir = codex_root.join("sessions/2025/11/24");
        let pi_shut = pi_root.join("sessions/--w-a--");
        let pi_open = pi_root.join("sessions/--w-b--");
        fs::create_dir_all(&claude_dir).unwrap();
        fs::create_dir_all(&codex_dir).unwrap();
        fs::create_dir_all(&pi_shut).unwrap();
        fs::create_dir_all(&pi_open).unwrap();

        let count = IDS_MAX + 4;
        let mut claude_ids = Vec::with_capacity(count);
        let mut codex_ids = Vec::with_capacity(count);
        let mut pi_ids = Vec::with_capacity(count);
        let mut agents = Vec::new();
        for index in 0..count {
            let claude_id =
                SessionId::parse(&format!("10000000-0000-4000-8000-{index:012x}")).unwrap();
            fs::write(claude_dir.join(format!("{}.jsonl", claude_id.as_str())), "").unwrap();
            agents.push(agent(&claude_id, Harness::ClaudeCode, None));
            claude_ids.push(claude_id);

            let codex_id =
                SessionId::parse(&format!("019ab560-0000-7000-8000-{index:012x}")).unwrap();
            fs::write(
                codex_dir.join(format!(
                    "rollout-2025-11-24T10-00-00-{}.jsonl",
                    codex_id.as_str()
                )),
                "",
            )
            .unwrap();
            agents.push(agent(&codex_id, Harness::Codex, None));
            codex_ids.push(codex_id);

            let pi_id = SessionId::parse(&format!("20000000-0000-4000-8000-{index:012x}")).unwrap();
            fs::write(
                pi_open.join(format!("2026-11-29T10-00-00-000Z_{}.jsonl", pi_id.as_str())),
                "",
            )
            .unwrap();
            agents.push(agent(&pi_id, Harness::Pi, None));
            pi_ids.push(pi_id);
        }
        let missing_pi = SessionId::parse("20000000-0000-4000-8000-ffffffffffff").unwrap();
        let named_pi = SessionId::parse("20000000-0000-4000-8000-eeeeeeeeeeee").unwrap();
        let named_path = scratch.path().join("elsewhere.jsonl");
        fs::write(&named_path, "").unwrap();
        agents.push(agent(&named_pi, Harness::Pi, Some(&named_path)));

        fs::set_permissions(&pi_shut, fs::Permissions::from_mode(0o000)).unwrap();

        let folders = Folders {
            claude: Folder::parse(claude_root),
            agy: None,
            pi: Folder::parse(pi_root),
            codex: Folder::parse(codex_root),
        };
        let runs_in = RunsIn::of(&agents);

        let claude_found = folders.find_many(TranscriptHarness::Claude, &claude_ids, &runs_in);
        assert_eq!(claude_found.len(), count);
        for id in &claude_ids {
            assert!(claude_found[id].as_ref().unwrap().is_some());
        }

        let codex_found = folders.find_many(TranscriptHarness::Codex, &codex_ids, &runs_in);
        assert_eq!(codex_found.len(), count);
        for id in &codex_ids {
            assert!(codex_found[id].as_ref().unwrap().is_some());
        }

        let mut pi_asked = pi_ids.clone();
        pi_asked.push(pi_ids[0].clone());
        pi_asked.push(missing_pi.clone());
        pi_asked.push(named_pi.clone());
        let pi_found = folders.find_many(TranscriptHarness::Pi, &pi_asked, &runs_in);
        assert_eq!(pi_found.len(), count + 2);
        for id in &pi_ids {
            assert!(pi_found[id].as_ref().unwrap().is_some());
        }
        assert_eq!(
            pi_found[&named_pi].as_ref().unwrap().as_deref(),
            Some(named_path.as_path())
        );
        let err = pi_found[&missing_pi].as_ref().unwrap_err();
        assert!(err.to_string().contains("--w-a--"), "{err}");

        fs::set_permissions(&pi_shut, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn agent(id: &SessionId, harness: Harness, transcript: Option<&Path>) -> Agent {
        let pid = crate::process::AgentPid::new(2).unwrap();
        let start = crate::process::Start::spelled("1".to_owned()).unwrap();
        Agent {
            pid,
            harness,
            session_id: Said::new(id.as_str().to_owned()),
            cwd: lune_domain::projects::Cwd::parse("/w").unwrap(),
            status: crate::statuses::Statuses::default()
                .decide(&crate::process::AgentId::new(pid, start)),
            started_at: None,
            name: None,
            entrypoint: None,
            terminal: None,
            transcript: transcript
                .map(|path| TranscriptFile::parse(path.to_str().unwrap()).unwrap()),
        }
    }

    #[test]
    fn a_reading_reads_the_pi_transcript_its_agent_names_wherever_it_is() {
        let scratch = tempfile::tempdir().unwrap();
        let pi = scratch.path().join("pi");
        let id = SessionId::parse("01a2215a-a12d-70e9-af3a-ec1a4e09cb88").unwrap();
        let other = SessionId::parse("01a2215a-a12d-70e9-af3a-ec1a4e09cb89").unwrap();
        let elsewhere = scratch.path().join("numes/sessions/--w--");
        let in_folder = pi.join("sessions/--w--");
        fs::create_dir_all(&elsewhere).unwrap();
        fs::create_dir_all(&in_folder).unwrap();
        let named = pi_message("a1", None, &json!({"role": "user", "content": "named"}));
        let found = pi_message("a1", None, &json!({"role": "user", "content": "found"}));
        let path = elsewhere.join(format!("2026-11-29T10-00-00-000Z_{}.jsonl", id.as_str()));
        fs::write(&path, format!("{named}\n")).unwrap();
        let name = |id: &SessionId| format!("2026-11-29T10-00-00-000Z_{}.jsonl", id.as_str());
        fs::write(in_folder.join(name(&id)), format!("{found}\n")).unwrap();
        fs::write(in_folder.join(name(&other)), format!("{found}\n")).unwrap();
        let folders = Folders {
            claude: None,
            agy: None,
            pi: Folder::parse(pi),
            codex: None,
        };
        let end_of =
            |line: &Value| Ok(TranscriptEnd::Pi(TailLines::new(line.to_string()).unwrap()));
        let reading = Reading::new(vec![id.clone(), other.clone()], 4096).unwrap();

        let runs_in = RunsIn::of(&[
            agent(&id, Harness::Pi, Some(&path)),
            agent(&other, Harness::Pi, Some(&elsewhere)),
        ]);
        let ends = reading.ends(&folders, &runs_in);
        assert_eq!(ends.get(&id), Some(&end_of(&named)));
        assert_eq!(
            ends.get(&other),
            Some(&end_of(&found)),
            "a named folder is no file, so the session is looked for"
        );
        assert_eq!(
            folders.find(TranscriptHarness::Pi, &id, &runs_in).unwrap(),
            Some(path.clone())
        );
        assert_eq!(
            folders
                .find(TranscriptHarness::Pi, &id, &RunsIn::default())
                .unwrap(),
            Some(in_folder.join(name(&id)))
        );

        let greater = elsewhere.join("later.jsonl");
        assert!(path < greater);
        for agents in [
            [
                agent(&id, Harness::Pi, None),
                agent(&id, Harness::Pi, Some(&path)),
            ],
            [
                agent(&id, Harness::Pi, Some(&path)),
                agent(&id, Harness::Pi, None),
            ],
            [
                agent(&id, Harness::Pi, Some(&path)),
                agent(&id, Harness::Pi, Some(&greater)),
            ],
            [
                agent(&id, Harness::Pi, Some(&greater)),
                agent(&id, Harness::Pi, Some(&path)),
            ],
        ] {
            assert_eq!(
                RunsIn::of(&agents).transcript(TranscriptHarness::Pi, &id),
                TranscriptFile::parse(path.to_str().unwrap()).ok().as_ref(),
                "a session keeps the least file its agents name, whatever their order"
            );
        }

        let no_folders = Folders::default();
        let ends = reading.ends(&no_folders, &runs_in);
        assert_eq!(ends, HashMap::from([(id.clone(), end_of(&named))]));
    }

    #[test]
    fn a_named_transcript_luned_cannot_reach_is_said_not_looked_past() {
        use std::os::unix::fs::PermissionsExt as _;
        let scratch = tempfile::tempdir().unwrap();
        let pi = scratch.path().join("pi");
        let id = SessionId::parse("01a2215a-a12d-70e9-af3a-ec1a4e09cb88").unwrap();
        let name = format!("2026-11-29T10-00-00-000Z_{}.jsonl", id.as_str());
        let shut = scratch.path().join("numes/--w--");
        let in_folder = pi.join("sessions/--w--");
        fs::create_dir_all(&shut).unwrap();
        fs::create_dir_all(&in_folder).unwrap();
        let line = pi_message("a1", None, &json!({"role": "user", "content": "found"}));
        fs::write(shut.join(&name), format!("{line}\n")).unwrap();
        fs::write(in_folder.join(&name), format!("{line}\n")).unwrap();
        fs::set_permissions(&shut, fs::Permissions::from_mode(0o000)).unwrap();
        let folders = Folders {
            claude: None,
            agy: None,
            pi: Folder::parse(pi),
            codex: None,
        };

        let runs_in = RunsIn::of(&[agent(&id, Harness::Pi, Some(&shut.join(&name)))]);
        let unread = folders
            .find(TranscriptHarness::Pi, &id, &runs_in)
            .unwrap_err();
        assert_eq!(unread.kind(), io::ErrorKind::PermissionDenied, "{unread}");
        assert!(unread.to_string().contains("numes/--w--"), "{unread}");
        let ends = Reading::new(vec![id.clone()], 4096)
            .unwrap()
            .ends(&folders, &runs_in);
        let why = ends[&id].as_ref().unwrap_err();
        assert!(why.contains("numes/--w--"), "{why}");
        fs::set_permissions(&shut, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn codex_item(payload: &serde_json::Value) -> serde_json::Value {
        json!({
            "timestamp": "2026-11-28T20:38:45.194Z",
            "type": "response_item",
            "payload": payload,
        })
    }

    fn codex_user(text: &str) -> serde_json::Value {
        codex_item(&json!({
            "type": "message",
            "role": "user",
            "content": [{"type": "input_text", "text": text}],
        }))
    }

    fn codex_assistant(phase: Option<&str>, text: &str) -> serde_json::Value {
        codex_item(&json!({
            "type": "message",
            "role": "assistant",
            "phase": phase,
            "content": [{"type": "output_text", "text": text}],
        }))
    }

    #[test]
    fn a_codex_rollout_digests_what_you_typed_and_what_it_said_and_ran() {
        let meta = json!({"type": "session_meta", "payload": {"id": "t", "cwd": "/w"}});
        let developer = codex_item(&json!({
            "type": "message",
            "role": "developer",
            "content": [{"type": "input_text", "text": "system instructions"}],
        }));
        let agents_md = codex_user("# AGENTS.md instructions for /w\nbe concise");
        let env_ctx = codex_user("<environment_context>\n<cwd>/w</cwd>\n</environment_context>");
        let skill = codex_user("<skill>\n<name>review</name>\n</skill>");
        let prompt = codex_user("  fix\nthe fold ");
        let reasoning = codex_item(&json!({
            "type": "reasoning",
            "encrypted_content": "opaque",
        }));
        let commentary = codex_assistant(Some("commentary"), "Reading the sidebar.");
        let exec_cmd = codex_item(&json!({
            "type": "function_call",
            "name": "exec_command",
            "arguments": r#"{"cmd":"cargo test","workdir":"/w"}"#,
            "call_id": "call_1",
        }));
        let exec_out = codex_item(&json!({
            "type": "function_call_output",
            "call_id": "call_1",
            "output": "ok",
        }));
        let patch = codex_item(&json!({
            "type": "custom_tool_call",
            "name": "apply_patch",
            "input": "*** Begin Patch\n*** Update File: /w/sidebar.rs\n@@\n-old\n+new\n*** End Patch",
            "call_id": "call_2",
        }));
        let patch_out = codex_item(&json!({
            "type": "custom_tool_call_output",
            "call_id": "call_2",
            "output": "patched",
        }));
        let exec_js = codex_item(&json!({
            "type": "custom_tool_call",
            "name": "exec",
            "input": "const r = 1;",
            "call_id": "call_3",
        }));
        let reply = codex_assistant(Some("final_answer"), "Fold fixed.");
        let done = json!({
            "type": "event_msg",
            "payload": {
                "type": "task_complete",
                "last_agent_message": "Fold fixed.",
            },
        });
        let end = [
            meta, developer, agents_md, env_ctx, skill, prompt, reasoning, commentary, exec_cmd,
            exec_out, patch, patch_out, exec_js, reply, done,
        ]
        .map(|record| record.to_string())
        .join("\n");

        let digest = digest_with(&end, TranscriptHarness::Codex, 8);
        assert_eq!(digest.title, None);
        assert_eq!(digest.asked, Some(Asked::Whole("fix the fold".to_owned())));
        assert_eq!(
            digest.steps,
            [
                "said: Reading the sidebar.",
                "ran exec_command: cargo test",
                "ran apply_patch: /w/sidebar.rs",
                "ran exec: const r = 1;",
                "said: Fold fixed.",
            ]
        );
    }

    #[test]
    fn a_codex_turn_clears_answered_calls_and_falls_back_to_task_complete() {
        let ask = codex_item(&json!({
            "type": "function_call",
            "name": "request_user_input",
            "arguments": r#"{"questions":[{"question":"Keep or drop?"}]}"#,
            "call_id": "c1",
        }));
        let ask_done = codex_item(&json!({
            "type": "function_call_output",
            "call_id": "c1",
            "output": "Keep",
        }));
        let patch = codex_item(&json!({
            "type": "custom_tool_call",
            "name": "apply_patch",
            "input": "*** Begin Patch\n*** Add File: /w/new.rs\n*** End Patch",
            "call_id": "c2",
        }));
        let patch_done = codex_item(&json!({
            "type": "custom_tool_call_output",
            "call_id": "c2",
            "output": "ok",
        }));
        let subagent = codex_user("<subagent_notification>done</subagent_notification>");
        let spoke = codex_user("stop");
        let aborted = json!({"type": "event_msg", "payload": {"type": "turn_aborted"}});
        let complete = json!({
            "type": "event_msg",
            "payload": {"type": "task_complete", "last_agent_message": "All done."},
        });
        let unphased = codex_assistant(None, "Plain reply.");
        let other_phase = codex_assistant(Some("internal"), "Hidden.");
        let turn = |records: &[&serde_json::Value]| {
            let lines = records.iter().map(ToString::to_string).collect::<Vec<_>>();
            Turn::of(&TranscriptEnd::Codex(
                TailLines::new(lines.join("\n")).unwrap(),
            ))
        };

        let tool_call = |name: &str, what: Option<&str>| {
            ToolCall::new(Trimmed::parse(name).unwrap(), what.and_then(Trimmed::parse))
        };

        assert_eq!(
            turn(&[&ask, &subagent]).tool,
            Some(tool_call("request_user_input", Some("Keep or drop?")))
        );
        assert_eq!(turn(&[&ask, &ask_done]), Turn::default());
        assert_eq!(
            turn(&[&patch]).tool,
            Some(tool_call("apply_patch", Some("/w/new.rs")))
        );
        assert_eq!(turn(&[&patch, &patch_done]), Turn::default());
        assert_eq!(turn(&[&patch, &spoke]), Turn::default());
        assert_eq!(turn(&[&patch, &aborted]), Turn::default());
        assert_eq!(
            turn(&[&patch, &complete]),
            Turn {
                tool: None,
                said: Trimmed::parse("All done."),
            }
        );
        assert_eq!(
            turn(&[&unphased, &other_phase]),
            Turn {
                tool: None,
                said: Trimmed::parse("Plain reply."),
            }
        );

        let blank_call = codex_item(&json!({
            "type": "function_call",
            "name": "   ",
            "arguments": "{}",
            "call_id": "c_blank",
        }));
        let blank_custom = codex_item(&json!({
            "type": "custom_tool_call",
            "name": "",
            "input": "x",
            "call_id": "c_blank_custom",
        }));
        let non_object_args = codex_item(&json!({
            "type": "function_call",
            "name": "exec_command",
            "arguments": "42",
            "call_id": "c_num",
        }));
        let string_args = codex_item(&json!({
            "type": "function_call",
            "name": "exec_command",
            "arguments": "\"hello\"",
            "call_id": "c_str",
        }));
        assert_eq!(turn(&[&blank_call, &blank_custom]), Turn::default());
        assert_eq!(
            turn(&[&non_object_args]).tool,
            Some(tool_call("exec_command", None))
        );
        assert_eq!(
            turn(&[&string_args]).tool,
            Some(tool_call("exec_command", None))
        );
        assert_eq!(
            digest_with(&blank_call.to_string(), TranscriptHarness::Codex, 4).steps,
            Vec::<String>::new()
        );
        assert_eq!(
            on_what(&json!({"description": "   ", "cmd": "cargo test"})).as_deref(),
            Some("cargo test")
        );
        assert_eq!(on_what(&json!({"cmd": "   "})), None);
        assert_eq!(on_what(&json!("raw string")), None);

        assert_eq!(Trimmed::parse(""), None);
        assert_eq!(Trimmed::parse(" \t\n "), None);
        assert_eq!(Trimmed::parse("  hi  ").as_deref(), Some("hi"));
        assert_eq!(Folder::parse(PathBuf::new()), None);
        assert_eq!(Folder::parse(PathBuf::from("relative/path")), None);
        assert!(Folder::parse(PathBuf::from("/abs/path")).is_some());

        let deep_patch = format!(
            "{}*** Update File: /w/late.rs\n",
            "ignored\n".repeat(PATCH_LINES_MAX)
        );
        assert_eq!(codex_patch_target(&deep_patch), None);

        let many: Vec<String> = (0..=TURN_CALLS_MAX)
            .map(|index| {
                codex_item(&json!({
                    "type": "function_call",
                    "name": format!("tool_{index}"),
                    "arguments": "{}",
                    "call_id": format!("id_{index}"),
                }))
                .to_string()
            })
            .collect();
        let latest = Turn::of(&TranscriptEnd::Codex(
            TailLines::new(many.join("\n")).unwrap(),
        ));
        assert_eq!(
            latest.tool,
            Some(tool_call(&format!("tool_{TURN_CALLS_MAX}"), None))
        );
    }

    #[test]
    fn a_reading_finds_a_codex_rollout_by_date_and_says_why_one_is_unread() {
        use std::os::unix::fs::PermissionsExt as _;

        let scratch = tempfile::tempdir().unwrap();
        let codex = scratch.path().join("codex");
        let id = SessionId::parse("01a223e1-1914-7891-893b-a1ce5b19251a").unwrap();
        let prev_day = SessionId::parse("01a223e1-2f28-7b50-b2bb-9f2fa007c110").unwrap();
        let shut_id = SessionId::parse("01a20000-0000-7000-8000-000000000001").unwrap();
        let clean_missing = SessionId::parse("01a10000-0000-7000-8000-000000000002").unwrap();
        let v4_id = SessionId::parse("0b7c5e1a-2f3d-4c6b-9a8e-1d2c3b4a5f60").unwrap();

        let day = codex.join("sessions/2026/11/28");
        let before = codex.join("sessions/2026/11/27");
        let shut_day = codex.join("sessions/2026/11/21");
        fs::create_dir_all(&day).unwrap();
        fs::create_dir_all(&before).unwrap();
        fs::create_dir_all(&shut_day).unwrap();

        let prompt = codex_user("hi codex");
        let reasoning = codex_item(&json!({"type": "reasoning", "encrypted_content": "big"}));
        let developer = codex_item(&json!({
            "type": "message",
            "role": "developer",
            "content": [{"type": "input_text", "text": "rules"}],
        }));
        let path = day.join(format!("rollout-2026-11-28T17-38-04-{}.jsonl", id.as_str()));
        fs::write(&path, format!("{developer}\n{prompt}\n{reasoning}\n")).unwrap();
        let before_path = before.join(format!(
            "rollout-2026-11-27T23-59-59-{}.jsonl",
            prev_day.as_str()
        ));
        fs::write(&before_path, format!("{prompt}\n")).unwrap();
        fs::set_permissions(&shut_day, fs::Permissions::from_mode(0o000)).unwrap();

        let folders = Folders {
            claude: None,
            agy: None,
            pi: None,
            codex: Folder::parse(codex.clone()),
        };
        assert_eq!(
            folders
                .find(TranscriptHarness::Codex, &id, &RunsIn::default())
                .unwrap(),
            Some(path.clone())
        );
        assert_eq!(
            folders
                .find(TranscriptHarness::Codex, &prev_day, &RunsIn::default())
                .unwrap(),
            Some(before_path)
        );
        assert_eq!(
            folders
                .find(TranscriptHarness::Codex, &clean_missing, &RunsIn::default())
                .unwrap(),
            None
        );
        assert_eq!(
            folders
                .find(TranscriptHarness::Codex, &v4_id, &RunsIn::default())
                .unwrap(),
            None
        );
        let unread_dir = folders
            .find(TranscriptHarness::Codex, &shut_id, &RunsIn::default())
            .unwrap_err();
        assert!(
            unread_dir.to_string().contains("2026/11/21"),
            "{unread_dir}"
        );

        let reading = Reading::new(
            vec![id.clone(), shut_id.clone(), clean_missing.clone()],
            4096,
        )
        .unwrap();
        let ends = reading.ends(&folders, &RunsIn::default());
        let expected = TranscriptEnd::Codex(TailLines::new(prompt.to_string()).unwrap());
        assert_eq!(ends.get(&id), Some(&Ok(expected.clone())));
        assert_eq!(TranscriptEnd::of_api(expected.to_api()), Ok(expected));
        assert_eq!(ends.get(&clean_missing), None);
        let why = ends[&shut_id].as_ref().unwrap_err();
        assert!(why.starts_with("it was not found, and "), "{why}");
        assert!(why.contains("2026/11/21"), "{why}");

        fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
        let unreadable_file = Reading::new(vec![id.clone()], 4096)
            .unwrap()
            .ends(&folders, &RunsIn::default());
        let file_why = unreadable_file[&id].as_ref().unwrap_err();
        assert!(file_why.contains(&path.display().to_string()), "{file_why}");

        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        fs::set_permissions(&shut_day, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn a_named_transcript_is_an_absolute_bounded_path_of_plain_characters() {
        assert!(TranscriptFile::parse("/s/a.jsonl").is_ok());
        assert_eq!(TranscriptFile::parse("s/a.jsonl"), Err("is not absolute"));
        assert_eq!(TranscriptFile::parse(""), Err("is not absolute"));
        assert_eq!(TranscriptFile::parse("/"), Err("is the root folder"));
        let control = Err("has a control character");
        assert_eq!(TranscriptFile::parse("/s/a\n.jsonl"), control);
        assert_eq!(TranscriptFile::parse("/s/a\u{1b}.jsonl"), control);
        let longest = format!("/{}", "a".repeat(PATH_BYTES_MAX - 1));
        assert!(TranscriptFile::parse(&longest).is_ok());
        assert_eq!(
            TranscriptFile::parse(&format!("{longest}a")),
            Err("is longer than PATH_BYTES_MAX bytes")
        );
    }

    #[test]
    fn a_rollout_names_its_session_by_the_uuid_it_ends_in() {
        let id = "019a0000-0000-7000-8000-000000000001";
        assert_eq!(
            codex_rollout_session_id(&format!("rollout-2026-12-19T22-23-44-{id}.jsonl")),
            SessionId::parse(id)
        );
        for name in [
            "rollout-abc.jsonl".to_owned(),
            format!("rollout-{id}-copy.jsonl"),
            format!("rollout-é{}.jsonl", &id[1..]),
            format!("{id}.jsonl"),
        ] {
            assert_eq!(codex_rollout_session_id(&name), None, "{name}");
        }
    }

    const TEST_LIMITS: TailLimits =
        TailLimits::new(ShareBytes::constant::<8192>(), StepsMax::constant::<4>());

    fn claude_tail(path: PathBuf, limits: TailLimits) -> Tail {
        Tail::new(path, TranscriptHarness::Claude, limits).unwrap()
    }

    fn said(text: &str) -> String {
        let content = json!([{"type": "text", "text": text}]);
        format!(
            "{}\n",
            json!({"type": "assistant", "message": {"content": content}})
        )
    }

    fn unsaid(bytes: usize) -> String {
        let bare = json!({"type": "progress", "data": ""}).to_string().len() + 1;
        let data = "x".repeat(bytes - bare);
        format!("{}\n", json!({"type": "progress", "data": data}))
    }

    fn added(path: &Path, text: &str) {
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap();
        io::Write::write_all(&mut file, text.as_bytes()).unwrap();
    }

    fn steps(tail: &mut Tail) -> Vec<String> {
        tail.grown().unwrap().expect("the transcript grew").steps
    }

    #[test]
    fn a_tail_reads_only_what_was_added_since_its_last_look() {
        let scratch = tempfile::tempdir().unwrap();
        let path = scratch.path().join("transcript.jsonl");
        let mut tail = claude_tail(path.clone(), TEST_LIMITS);
        added(&path, &said("first"));
        assert_eq!(steps(&mut tail), ["said: first"]);
        assert_eq!(tail.grown().unwrap(), None);

        let length = usize::try_from(fs::metadata(&path).unwrap().len()).unwrap();
        fs::write(&path, format!("{}\n", " ".repeat(length - 1))).unwrap();
        assert_eq!(tail.grown().unwrap(), None);
        added(&path, &said("second"));
        assert_eq!(steps(&mut tail), ["said: first", "said: second"]);
    }

    #[test]
    fn a_record_half_written_waits_for_its_end() {
        let scratch = tempfile::tempdir().unwrap();
        let path = scratch.path().join("transcript.jsonl");
        let mut tail = claude_tail(path.clone(), TEST_LIMITS);
        let first = said("first");
        let (start, end) = first.split_at(first.len() / 2);
        added(&path, start);
        assert_eq!(steps(&mut tail), Vec::<String>::new());
        added(&path, end);
        assert_eq!(steps(&mut tail), ["said: first"]);
    }

    #[test]
    fn a_tail_tells_what_a_whole_read_tells() {
        let scratch = tempfile::tempdir().unwrap();
        let path = scratch.path().join("transcript.jsonl");
        let limits = TailLimits::new(ShareBytes::constant::<700>(), StepsMax::constant::<3>());
        let mut tail = claude_tail(path.clone(), limits);
        let aside = json!({"type": "user", "isSidechain": true, "message": {"content": "aside"}});
        let records = |n: usize| match n % 5 {
            0 => format!("{}\n", typed(&format!("prompt {n}"))),
            1 => said(&format!("step {n}")),
            2 => unsaid(100 + n),
            3 => format!(
                "{}\n",
                json!({"type": "ai-title", "aiTitle": format!("title {n}")})
            ),
            _ => format!("{aside}\n"),
        };
        for n in 0..40 {
            added(&path, &records(n));
            let whole = fold(
                notes(
                    &end(&path, limits.share_bytes_max().get(), &KINDS).unwrap(),
                    note_claude,
                ),
                limits.steps_max(),
            );
            assert_eq!(tail.grown().unwrap(), Some(whole), "after record {n}");
        }
    }

    #[test]
    fn a_tail_forgets_what_falls_out_of_its_window() {
        let scratch = tempfile::tempdir().unwrap();
        let path = scratch.path().join("transcript.jsonl");
        let window = usize::try_from(WINDOW_BYTES).unwrap();
        let mut looked_between = claude_tail(path.clone(), TEST_LIMITS);
        let mut looked_after = claude_tail(path.clone(), TEST_LIMITS);
        added(&path, &said("old"));
        assert_eq!(steps(&mut looked_between), ["said: old"]);
        assert_eq!(steps(&mut looked_after), ["said: old"]);

        added(&path, &unsaid(window - 10));
        assert_eq!(steps(&mut looked_between), Vec::<String>::new());
        added(&path, &said("new"));
        assert_eq!(steps(&mut looked_between), ["said: new"]);
        assert_eq!(steps(&mut looked_after), ["said: new"]);
        let mut fresh = claude_tail(path.clone(), TEST_LIMITS);
        assert_eq!(steps(&mut fresh), ["said: new"]);
    }

    #[test]
    fn a_transcript_written_anew_is_read_anew() {
        let scratch = tempfile::tempdir().unwrap();
        let path = scratch.path().join("transcript.jsonl");
        let mut tail = claude_tail(path.clone(), TEST_LIMITS);
        added(&path, &format!("{}{}", said("first"), said("second")));
        assert_eq!(steps(&mut tail), ["said: first", "said: second"]);
        fs::write(&path, said("other")).unwrap();
        assert_eq!(steps(&mut tail), ["said: other"]);
    }

    #[test]
    fn a_transcript_replaced_atomically_is_read_anew_at_equal_or_larger_length() {
        let scratch = tempfile::tempdir().unwrap();
        let path = scratch.path().join("transcript.jsonl");
        let temp = scratch.path().join("transcript.jsonl.tmp");
        let mut tail = claude_tail(path.clone(), TEST_LIMITS);
        added(&path, &said("first"));
        assert_eq!(steps(&mut tail), ["said: first"]);

        let same_len = said("other");
        assert_eq!(same_len.len(), said("first").len());
        fs::write(&temp, &same_len).unwrap();
        fs::rename(&temp, &path).unwrap();
        assert_eq!(steps(&mut tail), ["said: other"]);

        let longer = format!("{}{}", said("fresh one"), said("fresh two"));
        fs::write(&temp, &longer).unwrap();
        fs::rename(&temp, &path).unwrap();
        assert_eq!(steps(&mut tail), ["said: fresh one", "said: fresh two"]);
    }

    #[test]
    fn a_transcript_that_shrank_with_a_half_written_record_is_read_anew() {
        let scratch = tempfile::tempdir().unwrap();
        let path = scratch.path().join("transcript.jsonl");
        let mut tail = claude_tail(path.clone(), TEST_LIMITS);
        let first = said("first");
        let trailing = " ".repeat(200);
        added(&path, &format!("{first}{trailing}"));
        assert_eq!(steps(&mut tail), ["said: first"]);

        let replaced = said("replaced and longer than first");
        assert!(replaced.len() > first.len());
        assert!(replaced.len() < first.len() + trailing.len());
        fs::write(&path, &replaced).unwrap();
        assert_eq!(steps(&mut tail), ["said: replaced and longer than first"]);
    }

    #[test]
    fn a_record_over_the_share_clears_earlier_records_without_keeping_it() {
        let scratch = tempfile::tempdir().unwrap();
        let path = scratch.path().join("transcript.jsonl");
        let limits = TailLimits::new(ShareBytes::constant::<200>(), StepsMax::constant::<4>());
        let mut tail = claude_tail(path.clone(), limits);
        added(&path, &said("before"));
        assert_eq!(steps(&mut tail), ["said: before"]);

        let oversized = said(&"x".repeat(300));
        assert!(oversized.len() > limits.share_bytes_max().get());
        added(&path, &oversized);
        let whole = fold(
            notes(
                &end(&path, limits.share_bytes_max().get(), &KINDS).unwrap(),
                note_claude,
            ),
            limits.steps_max(),
        );
        assert_eq!(tail.grown().unwrap(), Some(whole));
        let TailState::Aligned { kept, .. } = &tail.state else {
            panic!("expected aligned tail, got {:?}", tail.state);
        };
        assert_eq!(kept.records.len(), 0);
        assert_eq!(kept.bytes, 0);

        added(&path, &said("after"));
        assert_eq!(steps(&mut tail), ["said: after"]);
    }

    #[test]
    fn a_failed_read_leaves_a_tail_unchanged() {
        use std::os::unix::fs::PermissionsExt as _;

        let scratch = tempfile::tempdir().unwrap();
        let path = scratch.path().join("transcript.jsonl");
        let mut tail = claude_tail(path.clone(), TEST_LIMITS);
        added(&path, &said("first"));
        assert_eq!(steps(&mut tail), ["said: first"]);

        let stamp_before = tail.state.seen_stamp();
        let offset_before = match &tail.state {
            TailState::Aligned { read_offset, .. } => *read_offset,
            other => panic!("expected aligned tail, got {other:?}"),
        };
        added(&path, &said("second"));
        fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
        assert!(tail.grown().is_err());
        assert_eq!(tail.state.seen_stamp(), stamp_before);
        let TailState::Aligned {
            read_offset, kept, ..
        } = &tail.state
        else {
            panic!("expected aligned tail, got {:?}", tail.state);
        };
        assert_eq!(*read_offset, offset_before);
        assert_eq!(kept.records.len(), 1);

        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(steps(&mut tail), ["said: first", "said: second"]);
    }

    #[test]
    fn a_transcript_end_over_the_tail_share_is_refused() {
        let oversized = api::transcript_ends_response::TranscriptEnd {
            harness: api::Harness::ClaudeCode.into(),
            lines: "x".repeat(TAILS_BYTES + 1),
        };
        let refused = TranscriptEnd::of_api(oversized).unwrap_err();
        assert!(refused.contains(&TAILS_BYTES.to_string()), "{refused}");
        assert!(TailLines::new("x".repeat(TAILS_BYTES + 1)).is_err());
    }

    #[test]
    fn invalid_tail_limits_and_empty_paths_are_rejected_without_panicking() {
        assert!(ShareBytes::new(0).is_err());
        assert!(ShareBytes::new(WINDOW_BYTES as usize + 1).is_err());
        assert!(ShareBytes::new(WINDOW_BYTES as usize).is_ok());
        assert!(StepsMax::new(STEPS_MAX + 1).is_err());
        assert!(StepsMax::new(STEPS_MAX).is_ok());
        assert!(Tail::new(PathBuf::new(), TranscriptHarness::Claude, TEST_LIMITS).is_err());
        assert!(Reading::new(Vec::new(), TAILS_BYTES + 1).is_err());
    }

    #[test]
    fn blank_titles_and_empty_step_records_are_silent_and_harnesses_stay_separate() {
        let blank_title = json!({"type": "ai-title", "aiTitle": "   "});
        let thinking = json!({"type": "assistant", "message": {"content": [{"type": "thinking", "thinking": "hmm"}]}});
        let empty_agy = json!({"type": "PLANNER_RESPONSE", "content": "  ", "tool_calls": []});
        assert_eq!(note_claude(&blank_title), Note::Silent);
        assert_eq!(note_claude(&thinking), Note::Silent);
        assert_eq!(note_agy(&empty_agy), Note::Silent);
        assert_eq!(digest(&format!("{blank_title}\n{thinking}"), 4).title, None);

        let scratch = tempfile::tempdir().unwrap();
        let path = scratch.path().join("transcript.jsonl");
        let limits = TailLimits::new(ShareBytes::constant::<200>(), StepsMax::constant::<4>());
        let mut tail = claude_tail(path.clone(), limits);
        added(&path, &said("before"));
        assert_eq!(steps(&mut tail), ["said: before"]);

        let agy_marker_in_progress = json!({
            "type": "progress",
            "data": format!(r#""type":"USER_INPUT" {}"#, "x".repeat(300))
        });
        added(&path, &format!("{agy_marker_in_progress}\n"));
        assert_eq!(steps(&mut tail), ["said: before"]);
    }

    #[test]
    fn a_torn_tail_advances_incrementally_until_the_torn_line_ends() {
        let scratch = tempfile::tempdir().unwrap();
        let path = scratch.path().join("transcript.jsonl");
        let window = usize::try_from(WINDOW_BYTES).unwrap();
        let mut tail = claude_tail(path.clone(), TEST_LIMITS);

        let initial_len = window + 10;
        fs::write(&path, "x".repeat(initial_len)).unwrap();
        assert_eq!(steps(&mut tail), Vec::<String>::new());
        assert!(
            matches!(tail.state, TailState::Torn { read_offset, .. } if read_offset == initial_len as u64)
        );
        assert_eq!(tail.grown().unwrap(), None);

        let hidden = format!("\n{}", said("hidden"));
        fs::write(
            &path,
            format!("{}{}", "x".repeat(initial_len - hidden.len()), hidden),
        )
        .unwrap();
        added(&path, &"y".repeat(50));
        assert_eq!(steps(&mut tail), Vec::<String>::new());
        assert!(matches!(
            tail.state,
            TailState::Torn { read_offset, .. } if read_offset == (initial_len + 50) as u64
        ));

        added(&path, &format!("\n{}", said("after")));
        assert_eq!(steps(&mut tail), ["said: after"]);
        assert!(matches!(tail.state, TailState::Aligned { .. }));
    }

    #[test]
    fn codex_last_turn_tracks_latest_terminator_order() {
        let prompt = json!({
            "type": "response_item",
            "payload": {
                "type": "message",
                "role": "user",
                "content": [{"type": "input_text", "text": "check status"}],
            },
        });
        let done = json!({
            "type": "event_msg",
            "payload": {"type": "task_complete", "last_agent_message": "all good"},
        });
        let aborted = json!({
            "type": "event_msg",
            "payload": {"type": "turn_aborted"},
        });

        let ended_then_aborted = format!("{prompt}\n{done}\n{aborted}\n");
        assert_eq!(
            codex_last_turn_in(&ended_then_aborted, 80),
            LastTurn::Interrupted
        );

        let aborted_then_ended = format!("{prompt}\n{aborted}\n{done}\n");
        assert_eq!(
            codex_last_turn_in(&aborted_then_ended, 80),
            LastTurn::Ended(Some("all good".to_owned()))
        );

        let still_open = format!("{prompt}\n");
        assert_eq!(codex_last_turn_in(&still_open, 80), LastTurn::Open);
    }

    #[test]
    fn enumerate_sessions_selects_exact_top_files_and_respects_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let claude = dir.path().join("claude");
        let agy = dir.path().join("agy");
        let pi = dir.path().join("pi");
        let codex = dir.path().join("codex");
        fs::create_dir_all(claude.join("projects/p")).unwrap();
        fs::create_dir_all(agy.join("brain")).unwrap();
        fs::create_dir_all(pi.join("sessions/p")).unwrap();
        fs::create_dir_all(codex.join("sessions/2026/12/20")).unwrap();

        let claude_a = claude.join("projects/p/11111111-1111-4111-8111-111111111111.jsonl");
        let claude_b = claude.join("projects/p/22222222-2222-4222-8222-222222222222.jsonl");
        let pi_file = pi.join("sessions/p/20261220_33333333-3333-4333-8333-333333333333.jsonl");
        let codex_file = codex.join(
            "sessions/2026/12/20/rollout-2026-12-20-019a0000-0000-7000-8000-000000000004.jsonl",
        );
        let agy_file = agy.join(
            "brain/55555555-5555-4555-8555-555555555555/.system_generated/logs/transcript.jsonl",
        );
        fs::create_dir_all(agy_file.parent().unwrap()).unwrap();

        let base = UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let write_timed = |path: &Path, offset_secs: u64| {
            fs::write(path, "{}\n").unwrap();
            let file = File::options().write(true).open(path).unwrap();
            file.set_modified(base + std::time::Duration::from_secs(offset_secs))
                .unwrap();
        };

        write_timed(&claude_a, 100);
        write_timed(&claude_b, 200);
        write_timed(&pi_file, 200);
        write_timed(&codex_file, 300);
        write_timed(&agy_file, 400);

        #[cfg(unix)]
        {
            let target = dir.path().join("linked.jsonl");
            write_timed(&target, 350);
            let link = claude.join("projects/p/66666666-6666-4666-8666-666666666666.jsonl");
            std::os::unix::fs::symlink(&target, &link).unwrap();
        }

        let folders = Folders {
            claude: Folder::parse(claude),
            agy: Folder::parse(agy),
            pi: Folder::parse(pi),
            codex: Folder::parse(codex),
        };

        let far = Instant::now() + std::time::Duration::from_secs(3600);
        let (all_files, all_truncated) = folders.enumerate_sessions(None, 32, far);
        let expected_total = if cfg!(unix) { 6 } else { 5 };
        assert_eq!(all_files.len(), expected_total);
        assert!(!all_truncated);

        let mut expected = all_files.clone();
        expected.sort_by(compare_session_files);
        assert_eq!(all_files, expected);

        let (top_three, top_truncated) = folders.enumerate_sessions(None, 3, far);
        assert!(top_truncated);
        assert_eq!(top_three, expected[..3]);

        let (exact_fit, exact_truncated) = folders.enumerate_sessions(None, expected_total, far);
        assert!(!exact_truncated);
        assert_eq!(exact_fit, expected);

        let (stopped, deadline_truncated) = folders.enumerate_sessions(None, 32, Instant::now());
        assert!(deadline_truncated);
        assert_eq!(stopped, []);
    }

    #[test]
    fn scan_session_files_distinguishes_exact_fit_overflow_and_missing_dir() {
        let dir = tempfile::tempdir().unwrap();
        let far = Instant::now() + std::time::Duration::from_secs(3600);

        let mut missing_out = Vec::new();
        assert!(!scan_session_files(
            &dir.path().join("missing"),
            TranscriptHarness::Claude,
            2,
            far,
            &mut missing_out,
            |name| name.strip_suffix(".jsonl").and_then(SessionId::parse),
        ));
        assert_eq!(missing_out, []);

        let first = dir
            .path()
            .join("11111111-1111-4111-8111-111111111111.jsonl");
        let second = dir
            .path()
            .join("22222222-2222-4222-8222-222222222222.jsonl");
        fs::write(&first, "{}\n").unwrap();
        fs::write(&second, "{}\n").unwrap();

        let mut exact_out = Vec::new();
        assert!(!scan_session_files(
            dir.path(),
            TranscriptHarness::Claude,
            2,
            far,
            &mut exact_out,
            |name| name.strip_suffix(".jsonl").and_then(SessionId::parse),
        ));
        assert_eq!(exact_out.len(), 2);

        let mut overflow_out = Vec::new();
        assert!(scan_session_files(
            dir.path(),
            TranscriptHarness::Claude,
            1,
            far,
            &mut overflow_out,
            |name| name.strip_suffix(".jsonl").and_then(SessionId::parse),
        ));
        assert_eq!(overflow_out.len(), 1);
    }

    #[test]
    fn enumerate_harnesses_respect_max_len_exact_fit_and_overflow() {
        let dir = tempfile::tempdir().unwrap();
        let far = Instant::now() + std::time::Duration::from_secs(3600);

        let claude = dir.path().join("claude");
        fs::create_dir_all(claude.join("projects/p1")).unwrap();
        fs::create_dir_all(claude.join("projects/p2")).unwrap();
        fs::write(
            claude.join("projects/p1/11111111-1111-4111-8111-111111111111.jsonl"),
            "{}\n",
        )
        .unwrap();
        fs::write(
            claude.join("projects/p2/22222222-2222-4222-8222-222222222222.jsonl"),
            "{}\n",
        )
        .unwrap();

        let mut claude_exact = Vec::new();
        assert!(!enumerate_claude_sessions(
            &claude,
            2,
            far,
            &mut claude_exact
        ));
        assert_eq!(claude_exact.len(), 2);

        let mut claude_overflow = Vec::new();
        assert!(enumerate_claude_sessions(
            &claude,
            1,
            far,
            &mut claude_overflow
        ));
        assert_eq!(claude_overflow.len(), 1);

        let agy = dir.path().join("agy");
        let agy_a = agy.join(
            "brain/33333333-3333-4333-8333-333333333333/.system_generated/logs/transcript.jsonl",
        );
        let agy_b = agy.join(
            "brain/44444444-4444-4444-8444-444444444444/.system_generated/logs/transcript.jsonl",
        );
        fs::create_dir_all(agy_a.parent().unwrap()).unwrap();
        fs::create_dir_all(agy_b.parent().unwrap()).unwrap();
        fs::write(&agy_a, "{}\n").unwrap();
        fs::write(&agy_b, "{}\n").unwrap();

        let mut agy_exact = Vec::new();
        assert!(!enumerate_agy_sessions(&agy, 2, far, &mut agy_exact));
        assert_eq!(agy_exact.len(), 2);

        let mut agy_overflow = Vec::new();
        assert!(enumerate_agy_sessions(&agy, 1, far, &mut agy_overflow));
        assert_eq!(agy_overflow.len(), 1);

        let pi = dir.path().join("pi");
        fs::create_dir_all(pi.join("sessions/p")).unwrap();
        fs::write(
            pi.join("sessions/p/20261220_55555555-5555-4555-8555-555555555555.jsonl"),
            "{}\n",
        )
        .unwrap();
        fs::write(
            pi.join("sessions/p/20261220_66666666-6666-4666-8666-666666666666.jsonl"),
            "{}\n",
        )
        .unwrap();

        let mut pi_exact = Vec::new();
        assert!(!enumerate_pi_sessions(&pi, 2, far, &mut pi_exact));
        assert_eq!(pi_exact.len(), 2);

        let mut pi_overflow = Vec::new();
        assert!(enumerate_pi_sessions(&pi, 1, far, &mut pi_overflow));
        assert_eq!(pi_overflow.len(), 1);

        let codex = dir.path().join("codex");
        fs::create_dir_all(codex.join("sessions/2026/12/20")).unwrap();
        fs::write(
            codex.join(
                "sessions/2026/12/20/rollout-2026-12-20-019a0000-0000-7000-8000-000000000001.jsonl",
            ),
            "{}\n",
        )
        .unwrap();
        fs::write(
            codex.join(
                "sessions/2026/12/20/rollout-2026-12-20-019a0000-0000-7000-8000-000000000002.jsonl",
            ),
            "{}\n",
        )
        .unwrap();

        let mut codex_exact = Vec::new();
        assert!(!enumerate_codex_sessions(&codex, 2, far, &mut codex_exact));
        assert_eq!(codex_exact.len(), 2);

        let mut codex_overflow = Vec::new();
        assert!(enumerate_codex_sessions(
            &codex,
            1,
            far,
            &mut codex_overflow
        ));
        assert_eq!(codex_overflow.len(), 1);
    }

    #[test]
    fn runs_in_records_and_deduplicates_claude_cwds() {
        let id = SessionId::parse("11111111-1111-4111-8111-111111111111").unwrap();
        let pi_id = SessionId::parse("22222222-2222-4222-8222-222222222222").unwrap();
        let unknown = SessionId::parse("33333333-3333-4333-8333-333333333333").unwrap();
        let first_cwd = Cwd::parse("/work/alpha").unwrap();
        let second_cwd = Cwd::parse("/work/beta").unwrap();

        let mut first = agent(&id, Harness::ClaudeCode, None);
        first.cwd = first_cwd.clone();
        let mut duplicate = agent(&id, Harness::ClaudeCode, None);
        duplicate.cwd = first_cwd.clone();
        let mut second = agent(&id, Harness::ClaudeCode, None);
        second.cwd = second_cwd.clone();
        let pi = agent(&pi_id, Harness::Pi, None);

        let runs_in = RunsIn::of(&[first.clone(), duplicate.clone(), second.clone(), pi.clone()]);
        let reversed = RunsIn::of(&[second, duplicate, first, pi]);
        let expected_cwds = BTreeSet::from([first_cwd.clone(), second_cwd.clone()]);
        assert_eq!(runs_in.claude_cwds(&id), &expected_cwds);
        assert_eq!(
            runs_in.claude_cwds(&id).iter().cloned().collect::<Vec<_>>(),
            vec![first_cwd.clone(), second_cwd.clone()]
        );
        assert_eq!(
            reversed
                .claude_cwds(&id)
                .iter()
                .cloned()
                .collect::<Vec<_>>(),
            vec![first_cwd, second_cwd]
        );
        assert!(runs_in.claude_cwds(&pi_id).is_empty());
        assert!(runs_in.claude_cwds(&unknown).is_empty());
    }

    #[test]
    fn claude_lookup_prefers_canonical_cwd_independent_of_agent_order() {
        let scratch = tempfile::tempdir().unwrap();
        let claude = scratch.path().join("claude");
        let projects = claude.join("projects");
        let id = SessionId::parse("11111111-1111-4111-8111-111111111111").unwrap();
        let alpha_cwd = Cwd::parse("/work/alpha").unwrap();
        let beta_cwd = Cwd::parse("/work/beta").unwrap();

        let alpha_dir = projects.join(claude_project_dir_name(&alpha_cwd));
        let beta_dir = projects.join(claude_project_dir_name(&beta_cwd));
        fs::create_dir_all(&alpha_dir).unwrap();
        fs::create_dir_all(&beta_dir).unwrap();

        let alpha_path = alpha_dir.join(format!("{}.jsonl", id.as_str()));
        let beta_path = beta_dir.join(format!("{}.jsonl", id.as_str()));
        fs::write(&alpha_path, "{}\n").unwrap();
        fs::write(&beta_path, "{}\n").unwrap();

        let folders = Folders {
            claude: Folder::parse(claude),
            ..Folders::default()
        };
        let mut alpha = agent(&id, Harness::ClaudeCode, None);
        alpha.cwd = alpha_cwd;
        let mut beta = agent(&id, Harness::ClaudeCode, None);
        beta.cwd = beta_cwd;

        for agents in [[alpha.clone(), beta.clone()], [beta, alpha]] {
            let runs_in = RunsIn::of(&agents);
            assert_eq!(
                folders
                    .find(TranscriptHarness::Claude, &id, &runs_in)
                    .unwrap(),
                Some(alpha_path.clone())
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn claude_lookup_probes_expected_dir_without_scanning_projects() {
        use std::os::unix::fs::PermissionsExt as _;

        let scratch = tempfile::tempdir().unwrap();
        let claude = scratch.path().join("claude");
        let projects = claude.join("projects");
        let id_a = SessionId::parse("11111111-1111-4111-8111-111111111111").unwrap();
        let id_b = SessionId::parse("22222222-2222-4222-8222-222222222222").unwrap();
        let cwd_a = Cwd::parse("/work/repo-a").unwrap();
        let cwd_b_miss = Cwd::parse("/work/repo-b-old").unwrap();
        let cwd_b_hit = Cwd::parse("/work/repo-b-new").unwrap();

        let dir_a = projects.join(claude_project_dir_name(&cwd_a));
        let dir_b = projects.join(claude_project_dir_name(&cwd_b_hit));
        fs::create_dir_all(&dir_a).unwrap();
        fs::create_dir_all(&dir_b).unwrap();

        let line_a = json!({"type": "user", "message": {"role": "user", "content": "from a"}});
        let line_b = json!({"type": "user", "message": {"role": "user", "content": "from b"}});
        let path_a = dir_a.join(format!("{}.jsonl", id_a.as_str()));
        let path_b = dir_b.join(format!("{}.jsonl", id_b.as_str()));
        fs::write(&path_a, format!("{line_a}\n")).unwrap();
        fs::write(&path_b, format!("{line_b}\n")).unwrap();

        fs::set_permissions(&projects, fs::Permissions::from_mode(0o111)).unwrap();

        let folders = Folders {
            claude: Folder::parse(claude),
            ..Folders::default()
        };
        let mut agent_a = agent(&id_a, Harness::ClaudeCode, None);
        agent_a.cwd = cwd_a;
        let mut agent_b_miss = agent(&id_b, Harness::ClaudeCode, None);
        agent_b_miss.cwd = cwd_b_miss;
        let mut agent_b_hit = agent(&id_b, Harness::ClaudeCode, None);
        agent_b_hit.cwd = cwd_b_hit;
        let runs_in = RunsIn::of(&[agent_a, agent_b_miss, agent_b_hit]);

        assert_eq!(
            folders
                .find(TranscriptHarness::Claude, &id_a, &runs_in)
                .unwrap(),
            Some(path_a)
        );
        assert_eq!(
            folders
                .find(TranscriptHarness::Claude, &id_b, &runs_in)
                .unwrap(),
            Some(path_b)
        );
        assert_eq!(
            folders
                .find(TranscriptHarness::Claude, &id_a, &RunsIn::default())
                .unwrap(),
            None
        );

        let ends = Reading::new(vec![id_a.clone(), id_b.clone()], 4096)
            .unwrap()
            .ends(&folders, &runs_in);
        assert_eq!(
            ends.get(&id_a),
            Some(&Ok(TranscriptEnd::Claude(
                TailLines::new(line_a.to_string()).unwrap()
            )))
        );
        assert_eq!(
            ends.get(&id_b),
            Some(&Ok(TranscriptEnd::Claude(
                TailLines::new(line_b.to_string()).unwrap()
            )))
        );

        fs::set_permissions(&projects, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn claude_lookup_falls_back_to_project_scan_on_cwd_miss_and_mixed_batches() {
        let scratch = tempfile::tempdir().unwrap();
        let claude = scratch.path().join("claude");
        let projects = claude.join("projects");

        let hit_id = SessionId::parse("11111111-1111-4111-8111-111111111111").unwrap();
        let moved_id = SessionId::parse("22222222-2222-4222-8222-222222222222").unwrap();
        let historical_id = SessionId::parse("33333333-3333-4333-8333-333333333333").unwrap();
        let missing_id = SessionId::parse("44444444-4444-4444-8444-444444444444").unwrap();

        let hit_cwd = Cwd::parse("/work/hit").unwrap();
        let moved_actual_cwd = Cwd::parse("/work/moved-origin").unwrap();
        let moved_running_cwd = Cwd::parse("/work/moved-resumed").unwrap();
        let historical_cwd = Cwd::parse("/work/historical").unwrap();

        let hit_dir = projects.join(claude_project_dir_name(&hit_cwd));
        let moved_dir = projects.join(claude_project_dir_name(&moved_actual_cwd));
        let historical_dir = projects.join(claude_project_dir_name(&historical_cwd));
        fs::create_dir_all(&hit_dir).unwrap();
        fs::create_dir_all(&moved_dir).unwrap();
        fs::create_dir_all(&historical_dir).unwrap();

        let hit_line = json!({"type": "user", "message": {"role": "user", "content": "hit"}});
        let moved_line = json!({"type": "user", "message": {"role": "user", "content": "moved"}});
        let historical_line =
            json!({"type": "user", "message": {"role": "user", "content": "historical"}});

        let hit_path = hit_dir.join(format!("{}.jsonl", hit_id.as_str()));
        let moved_path = moved_dir.join(format!("{}.jsonl", moved_id.as_str()));
        let historical_path = historical_dir.join(format!("{}.jsonl", historical_id.as_str()));
        fs::write(&hit_path, format!("{hit_line}\n")).unwrap();
        fs::write(&moved_path, format!("{moved_line}\n")).unwrap();
        fs::write(&historical_path, format!("{historical_line}\n")).unwrap();

        let folders = Folders {
            claude: Folder::parse(claude),
            ..Folders::default()
        };
        let mut hit_agent = agent(&hit_id, Harness::ClaudeCode, None);
        hit_agent.cwd = hit_cwd;
        let mut moved_agent = agent(&moved_id, Harness::ClaudeCode, None);
        moved_agent.cwd = moved_running_cwd;
        let runs_in = RunsIn::of(&[hit_agent, moved_agent]);

        assert_eq!(
            folders
                .find(TranscriptHarness::Claude, &hit_id, &runs_in)
                .unwrap(),
            Some(hit_path)
        );
        assert_eq!(
            folders
                .find(TranscriptHarness::Claude, &moved_id, &runs_in)
                .unwrap(),
            Some(moved_path)
        );
        assert_eq!(
            folders
                .find(TranscriptHarness::Claude, &historical_id, &runs_in)
                .unwrap(),
            Some(historical_path.clone())
        );
        assert_eq!(
            folders
                .find(
                    TranscriptHarness::Claude,
                    &historical_id,
                    &RunsIn::default()
                )
                .unwrap(),
            Some(historical_path)
        );
        assert_eq!(
            folders
                .find(TranscriptHarness::Claude, &missing_id, &runs_in)
                .unwrap(),
            None
        );

        let ends = Reading::new(
            vec![
                hit_id.clone(),
                moved_id.clone(),
                historical_id.clone(),
                missing_id.clone(),
            ],
            4096,
        )
        .unwrap()
        .ends(&folders, &runs_in);
        assert_eq!(ends.len(), 3);
        assert_eq!(
            ends.get(&hit_id),
            Some(&Ok(TranscriptEnd::Claude(
                TailLines::new(hit_line.to_string()).unwrap()
            )))
        );
        assert_eq!(
            ends.get(&moved_id),
            Some(&Ok(TranscriptEnd::Claude(
                TailLines::new(moved_line.to_string()).unwrap()
            )))
        );
        assert_eq!(
            ends.get(&historical_id),
            Some(&Ok(TranscriptEnd::Claude(
                TailLines::new(historical_line.to_string()).unwrap()
            )))
        );
        assert!(!ends.contains_key(&missing_id));
    }

    fn claude_assistant_line(text: &str) -> String {
        serde_json::json!({
            "type": "assistant",
            "message": {
                "content": [
                    { "type": "text", "text": text }
                ]
            }
        })
        .to_string()
    }

    fn suggested_strings(end: &TranscriptEnd) -> Vec<String> {
        suggested_commands(end)
            .into_iter()
            .map(SuggestedCommand::into_string)
            .collect()
    }

    #[test]
    fn suggested_commands_extracts_fenced_shell_blocks_newest_first_and_deduplicates() {
        let older = claude_assistant_line(
            "Try this:\n```bash\n$ cargo fmt --all\n```\nAnd ignore Rust:\n```rust\nfn main() {}\n```\nOr:\n```\ngit status\n```",
        );
        let newer = claude_assistant_line(
            "Now run:\n```sh\n$ cargo test -p lune \\\n  --lib\n```\nRepeat:\n```zsh\ncargo fmt --all\n```",
        );
        let end = TranscriptEnd::Claude(TailLines::new(format!("{older}\n{newer}\n")).unwrap());
        assert_eq!(
            suggested_strings(&end),
            vec![
                "cargo fmt --all".to_owned(),
                "cargo test -p lune \\\n  --lib".to_owned(),
                "git status".to_owned(),
            ]
        );
    }

    #[test]
    fn suggested_commands_supports_console_fish_shell_and_strips_prompts() {
        let msg = claude_assistant_line(
            "```console\n$ git fetch origin\n$ git rebase origin/main\n```\n```fish\nset -gx RUST_LOG debug\n```\n```shell\necho ok\n```",
        );
        let end = TranscriptEnd::Claude(TailLines::new(format!("{msg}\n")).unwrap());
        assert_eq!(
            suggested_strings(&end),
            vec![
                "echo ok".to_owned(),
                "set -gx RUST_LOG debug".to_owned(),
                "git fetch origin\ngit rebase origin/main".to_owned(),
            ]
        );
    }

    #[test]
    fn suggested_commands_falls_back_to_standalone_dollar_lines() {
        let msg = claude_assistant_line(
            "Run these commands:\n$ cargo check\nThen run:\n  $ cargo test --workspace\nDone.",
        );
        let end = TranscriptEnd::Claude(TailLines::new(format!("{msg}\n")).unwrap());
        assert_eq!(
            suggested_strings(&end),
            vec![
                "cargo test --workspace".to_owned(),
                "cargo check".to_owned(),
            ]
        );
    }

    #[test]
    fn suggested_commands_fallback_ignores_dollar_lines_inside_non_shell_fences() {
        let msg = claude_assistant_line(
            "Example:\n```rust\nlet sample = \"\n$ rm -rf /tmp/fake\n\";\n```\nReal:\n$ cargo check\n",
        );
        let end = TranscriptEnd::Claude(TailLines::new(format!("{msg}\n")).unwrap());
        assert_eq!(suggested_strings(&end), vec!["cargo check".to_owned()]);
    }

    #[test]
    fn suggested_commands_handles_codex_pi_antigravity_and_empty_transcripts() {
        let codex_line = serde_json::json!({
            "type": "response_item",
            "payload": {
                "type": "message",
                "role": "assistant",
                "content": [
                    { "type": "output_text", "text": "```sh\ncargo clippy\n```" }
                ]
            }
        })
        .to_string();
        let codex_sidechain = serde_json::json!({
            "type": "response_item",
            "isSidechain": true,
            "payload": {
                "type": "message",
                "role": "assistant",
                "content": [
                    { "type": "output_text", "text": "```sh\necho sidechain\n```" }
                ]
            }
        })
        .to_string();
        let codex = TranscriptEnd::Codex(
            TailLines::new(format!("{codex_line}\n{codex_sidechain}\n")).unwrap(),
        );
        assert_eq!(suggested_strings(&codex), vec!["cargo clippy".to_owned()]);

        let pi_line = serde_json::json!({
            "type": "message",
            "message": {
                "role": "assistant",
                "content": [
                    { "type": "text", "text": "```bash\nnix flake check\n```" }
                ]
            }
        })
        .to_string();
        let pi = TranscriptEnd::Pi(TailLines::new(format!("{pi_line}\n")).unwrap());
        assert_eq!(suggested_strings(&pi), vec!["nix flake check".to_owned()]);

        let agy_line = serde_json::json!({
            "type": "PLANNER_RESPONSE",
            "content": "Run:\n$ ls -la\n"
        })
        .to_string();
        let agy = TranscriptEnd::Antigravity(TailLines::new(format!("{agy_line}\n")).unwrap());
        assert_eq!(suggested_strings(&agy), vec!["ls -la".to_owned()]);

        let empty = TranscriptEnd::Claude(TailLines::new(String::new()).unwrap());
        assert_eq!(suggested_strings(&empty), Vec::<String>::new());
    }

    #[test]
    fn suggested_commands_sanitizes_control_and_bidi_characters_and_caps_count() {
        use std::fmt::Write as _;

        let mut text = String::new();
        for idx in 0..(SUGGESTED_COMMANDS_MAX + 5) {
            let _ = writeln!(text, "```sh\necho \x07\u{202E}item-{idx}\n```");
        }
        let line = claude_assistant_line(&text);
        let end = TranscriptEnd::Claude(TailLines::new(format!("{line}\n")).unwrap());
        let commands = suggested_commands(&end);
        assert_eq!(commands.len(), SUGGESTED_COMMANDS_MAX);
        assert_eq!(
            commands[0].as_str(),
            format!("echo item-{}", SUGGESTED_COMMANDS_MAX + 4)
        );
        assert!(commands.iter().all(|cmd| {
            !cmd.chars()
                .any(|ch| (ch.is_control() && ch != '\n' && ch != '\t') || is_bidi_control(ch))
        }));
    }

    #[test]
    fn suggested_commands_ranks_newer_dollar_line_ahead_of_older_fences_across_turns() {
        let older_explicit = claude_assistant_line("Run first:\n```bash\ncargo fmt --all\n```");
        let older_untagged = claude_assistant_line("Tree:\n```\nsrc/\n  main.rs\n```");
        let newer_dollar = claude_assistant_line("Now run:\n$ cargo test -p luned --lib\n");
        let end = TranscriptEnd::Claude(
            TailLines::new(format!(
                "{older_explicit}\n{older_untagged}\n{newer_dollar}\n"
            ))
            .unwrap(),
        );
        assert_eq!(
            suggested_strings(&end),
            vec![
                "cargo test -p luned --lib".to_owned(),
                "cargo fmt --all".to_owned(),
                "src/\n  main.rs".to_owned(),
            ]
        );
    }

    #[test]
    fn suggested_commands_interleaves_explicit_fences_and_dollar_lines_in_reverse_order() {
        let msg = claude_assistant_line(
            "Step 1:\n```sh\ngit fetch origin\n```\nStep 2:\n$ git rebase origin/main\nStep 3:\n```bash\ncargo check\n```\nStep 4:\n  $ cargo test\n",
        );
        let end = TranscriptEnd::Claude(TailLines::new(format!("{msg}\n")).unwrap());
        assert_eq!(
            suggested_strings(&end),
            vec![
                "cargo test".to_owned(),
                "cargo check".to_owned(),
                "git rebase origin/main".to_owned(),
                "git fetch origin".to_owned(),
            ]
        );
    }

    #[test]
    fn suggested_commands_deprioritizes_untagged_fences_below_primary_candidates() {
        let msg =
            claude_assistant_line("Run:\n$ cargo check\nLayout:\n```\ncrates/\n  luned/\n```\n");
        let end = TranscriptEnd::Claude(TailLines::new(format!("{msg}\n")).unwrap());
        assert_eq!(
            suggested_strings(&end),
            vec!["cargo check".to_owned(), "crates/\n  luned/".to_owned(),]
        );

        let untagged_only = claude_assistant_line("Try:\n```\ngit log --oneline -n 5\n```\n");
        let only_end = TranscriptEnd::Claude(TailLines::new(format!("{untagged_only}\n")).unwrap());
        assert_eq!(
            suggested_strings(&only_end),
            vec!["git log --oneline -n 5".to_owned()]
        );

        let duplicate =
            claude_assistant_line("Primary:\n$ git status\nRepeated:\n```\ngit status\n```\n");
        let dup_end = TranscriptEnd::Claude(TailLines::new(format!("{duplicate}\n")).unwrap());
        assert_eq!(suggested_strings(&dup_end), vec!["git status".to_owned()]);
    }

    #[test]
    fn suggested_commands_flushes_unclosed_explicit_shell_fence_at_eof_only() {
        let unclosed_shell =
            claude_assistant_line("Streaming:\n```bash\n$ cargo clippy --all-targets");
        let shell_end =
            TranscriptEnd::Claude(TailLines::new(format!("{unclosed_shell}\n")).unwrap());
        assert_eq!(
            suggested_strings(&shell_end),
            vec!["cargo clippy --all-targets".to_owned()]
        );

        let empty_unclosed_shell = claude_assistant_line("Streaming:\n```sh\n   \n");
        let empty_end =
            TranscriptEnd::Claude(TailLines::new(format!("{empty_unclosed_shell}\n")).unwrap());
        assert_eq!(suggested_strings(&empty_end), Vec::<String>::new());

        let unclosed_untagged = claude_assistant_line("Streaming:\n```\ngit status");
        let untagged_end =
            TranscriptEnd::Claude(TailLines::new(format!("{unclosed_untagged}\n")).unwrap());
        assert_eq!(suggested_strings(&untagged_end), Vec::<String>::new());

        let prompt_only_unclosed = claude_assistant_line("Streaming:\n~~~BASH\n$ \n\x07\u{202E}");
        let prompt_only_end =
            TranscriptEnd::Claude(TailLines::new(format!("{prompt_only_unclosed}\n")).unwrap());
        assert_eq!(suggested_strings(&prompt_only_end), Vec::<String>::new());
    }

    #[test]
    fn suggested_commands_strips_standalone_dollar_prompt_only_once() {
        let msg = claude_assistant_line(
            "Outside:\n$ $ echo hi\nFenced:\n```bash\n$ $ echo fenced\n```\n",
        );
        let end = TranscriptEnd::Claude(TailLines::new(format!("{msg}\n")).unwrap());
        assert_eq!(
            suggested_strings(&end),
            vec!["$ echo fenced".to_owned(), "$ echo hi".to_owned()]
        );
    }

    #[test]
    fn suggested_commands_skips_untagged_fallback_when_primary_reaches_cap() {
        use std::fmt::Write as _;

        let older_untagged = claude_assistant_line("Fallback:\n```\nshould-not-appear\n```");
        let mut primary_text = String::new();
        for idx in 0..SUGGESTED_COMMANDS_MAX {
            let _ = writeln!(primary_text, "$ echo primary-{idx}");
        }
        let newer_primary = claude_assistant_line(&primary_text);
        let end = TranscriptEnd::Claude(
            TailLines::new(format!("{older_untagged}\n{newer_primary}\n")).unwrap(),
        );
        let commands = suggested_strings(&end);
        assert_eq!(commands.len(), SUGGESTED_COMMANDS_MAX);
        assert_eq!(
            commands[0],
            format!("echo primary-{}", SUGGESTED_COMMANDS_MAX - 1)
        );
        assert!(!commands.iter().any(|cmd| cmd == "should-not-appear"));
    }

    #[test]
    fn handoff_extracts_prompt_turns_and_tool_summaries_across_harnesses() {
        let claude_root = tempfile::tempdir().unwrap();
        let pi_root = tempfile::tempdir().unwrap();
        let antigravity_root = tempfile::tempdir().unwrap();
        let codex_root = tempfile::tempdir().unwrap();
        let cwd = Dir::parse("/tmp/handoff-repo").unwrap();

        let claude_id = SessionId::parse("11111111-1111-1111-1111-111111111111").unwrap();
        let claude_dir = claude_root
            .path()
            .join("projects")
            .join("-tmp-handoff-repo");
        fs::create_dir_all(&claude_dir).unwrap();
        let claude_file = claude_dir.join(format!("{}.jsonl", claude_id.as_str()));
        fs::write(
            &claude_file,
            concat!(
                r#"{"type":"user","message":{"role":"user","content":"Implement daemon handoff builder"}}"#,
                "\n",
                r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Inspecting transcripts.rs now."},{"type":"tool_use","name":"Read","input":{"file_path":"crates/luned/src/transcripts.rs"}}]}}"#,
                "\n",
                r#"{"type":"user","message":{"role":"user","content":"Also enforce the token budget"}}"#,
                "\n",
                r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Added budget enforcement and tests."}]}}"#,
                "\n"
            ),
        )
        .unwrap();

        let pi_id = SessionId::parse("22222222-2222-2222-2222-222222222222").unwrap();
        let pi_dir = pi_root.path().join("sessions").join("project");
        fs::create_dir_all(&pi_dir).unwrap();
        fs::write(
            pi_dir.join(format!("2026-04-01_{}.jsonl", pi_id.as_str())),
            concat!(
                r#"{"type":"message","message":{"role":"user","content":"Fix the sidebar layout"}}"#,
                "\n",
                r#"{"type":"message","message":{"role":"assistant","content":[{"type":"text","text":"Checking sidebar.rs"},{"type":"toolCall","name":"Bash","arguments":{"command":"cargo test"}}]}}"#,
                "\n"
            ),
        )
        .unwrap();

        let anti_id = SessionId::parse("33333333-3333-3333-3333-333333333333").unwrap();
        let anti_dir = antigravity_root
            .path()
            .join("brain")
            .join(anti_id.as_str())
            .join(".system_generated/logs");
        fs::create_dir_all(&anti_dir).unwrap();
        fs::write(
            anti_dir.join("transcript.jsonl"),
            concat!(
                r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"<USER_REQUEST>\nRefactor retry loop\n</USER_REQUEST>"}"#,
                "\n",
                r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","content":"Updated retry backoff.","tool_calls":[{"name":"run_command","args":{"CommandLine":"\"cargo check\""}}]}"#,
                "\n"
            ),
        )
        .unwrap();

        let codex_id = SessionId::parse("01a223e1-1914-7891-893b-a1ce5b19251a").unwrap();
        let codex_dir = codex_root.path().join("sessions/2026/11/28");
        fs::create_dir_all(&codex_dir).unwrap();
        fs::write(
            codex_dir.join(format!(
                "rollout-2026-11-28T17-38-04-{}.jsonl",
                codex_id.as_str()
            )),
            format!(
                "{}\n{}\n{}\n",
                codex_user("Add KeepHandoff RPC"),
                r#"{"type":"response_item","payload":{"type":"function_call","name":"exec_command","arguments":"{\"cmd\":\"cargo test -p luned\"}"}}"#,
                codex_assistant(None, "Wired KeepHandoff in daemon.rs."),
            ),
        )
        .unwrap();

        let folders = Folders {
            claude: Folder::parse(claude_root.path().to_path_buf()),
            pi: Folder::parse(pi_root.path().to_path_buf()),
            agy: Folder::parse(antigravity_root.path().to_path_buf()),
            codex: Folder::parse(codex_root.path().to_path_buf()),
        };
        let runs_in = RunsIn::default();

        let claude = build_session_handoff(
            &folders,
            &runs_in,
            Some(Harness::ClaudeCode),
            Some(&claude_id),
            &cwd,
            &[],
            HandoffBudget::DEFAULT,
        );
        assert!(claude.has_transcript());
        assert!(claude.markdown.contains("Implement daemon handoff builder"));
        assert!(
            claude
                .markdown
                .contains("Added budget enforcement and tests.")
        );
        assert!(claude.markdown.contains("Read"));
        assert_eq!(claude.turns_omitted(), 0);

        let pi = build_session_handoff(
            &folders,
            &runs_in,
            Some(Harness::Pi),
            Some(&pi_id),
            &cwd,
            &[],
            HandoffBudget::DEFAULT,
        );
        assert!(pi.has_transcript());
        assert!(pi.markdown.contains("Fix the sidebar layout"));
        assert!(pi.markdown.contains("Checking sidebar.rs"));
        assert!(pi.markdown.contains("Bash"));

        let anti = build_session_handoff(
            &folders,
            &runs_in,
            Some(Harness::Antigravity),
            Some(&anti_id),
            &cwd,
            &[],
            HandoffBudget::DEFAULT,
        );
        assert!(anti.has_transcript());
        assert!(anti.markdown.contains("Refactor retry loop"));
        assert!(anti.markdown.contains("Updated retry backoff."));
        assert!(anti.markdown.contains("run_command"));

        let codex = build_session_handoff(
            &folders,
            &runs_in,
            Some(Harness::Codex),
            Some(&codex_id),
            &cwd,
            &[],
            HandoffBudget::DEFAULT,
        );
        assert!(codex.has_transcript());
        assert!(codex.markdown.contains("Add KeepHandoff RPC"));
        assert!(codex.markdown.contains("Wired KeepHandoff in daemon.rs."));
        assert!(codex.markdown.contains("exec_command"));
    }

    #[test]
    fn handoff_enforces_token_budget_keeping_original_request_findings_and_newest_turns() {
        let cwd = Dir::parse("/tmp/budget-repo").unwrap();
        let extracted = ExtractedTranscript {
            original_prompt: Some("Original request: migrate storage safely".to_owned()),
            turns: vec![
                HandoffTurn {
                    role: HandoffRole::User,
                    text: format!("oldest-turn-marker {}", "x".repeat(400)),
                    tools: Vec::new(),
                },
                HandoffTurn {
                    role: HandoffRole::Assistant,
                    text: format!("middle-turn-marker {}", "y".repeat(400)),
                    tools: Vec::new(),
                },
                HandoffTurn {
                    role: HandoffRole::Assistant,
                    text: "newest-turn-marker final status".to_owned(),
                    tools: vec!["Bash: cargo test".to_owned()],
                },
            ],
        };
        let findings = vec![HandoffFinding {
            id: "f1".to_owned(),
            path: "crates/luned/src/daemon.rs".to_owned(),
            lines: "42".to_owned(),
            tag: "fix".to_owned(),
            summary: "Validate token budget bounds".to_owned(),
            body: None,
        }];
        let budget = HandoffBudget::parse(180).unwrap();

        let bundle = build_handoff_bundle(
            Some(Harness::ClaudeCode),
            None,
            &cwd,
            HandoffSource::Transcript(&extracted),
            &findings,
            budget,
        );
        assert!(bundle.has_transcript());
        assert!(bundle.estimated_tokens <= budget.tokens());
        assert!(
            bundle
                .markdown
                .contains("Original request: migrate storage safely")
        );
        assert!(bundle.markdown.contains("Validate token budget bounds"));
        assert!(bundle.markdown.contains("newest-turn-marker final status"));
        assert!(!bundle.markdown.contains("oldest-turn-marker"));
        assert!(bundle.turns_omitted() >= 1);
        assert_eq!(bundle.findings_included, 1);
    }

    #[test]
    fn handoff_falls_back_cleanly_for_missing_transcript_and_custom_harness() {
        let cwd = Dir::parse("/tmp/fallback-repo").unwrap();
        let folders = Folders::default();
        let runs_in = RunsIn::default();

        let custom = build_session_handoff(
            &folders,
            &runs_in,
            None,
            None,
            &cwd,
            &[],
            HandoffBudget::DEFAULT,
        );
        assert!(!custom.has_transcript());
        assert!(custom.notice().is_some());
        assert!(custom.markdown.contains("/tmp/fallback-repo"));

        let missing_id = SessionId::parse("55555555-5555-5555-5555-555555555555").unwrap();
        let missing = build_session_handoff(
            &folders,
            &runs_in,
            Some(Harness::ClaudeCode),
            Some(&missing_id),
            &cwd,
            &[],
            HandoffBudget::DEFAULT,
        );
        assert!(!missing.has_transcript());
        assert!(missing.notice().is_some());
        assert!(
            missing
                .markdown
                .contains("55555555-5555-5555-5555-555555555555")
        );
    }

    #[test]
    fn write_handoff_bundle_creates_0600_file_in_runtime_handoffs_dir() {
        use std::os::unix::fs::PermissionsExt as _;

        let runtime = tempfile::tempdir().unwrap();
        fs::set_permissions(runtime.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let cwd = Dir::parse("/tmp/kept-repo").unwrap();
        let bundle = build_handoff_bundle(
            Some(Harness::Codex),
            None,
            &cwd,
            HandoffSource::Fallback("fallback test notice"),
            &[],
            HandoffBudget::DEFAULT,
        );
        let expected_markdown = bundle.markdown.clone();
        let kept = write_handoff_bundle(runtime.path(), bundle, SystemTime::UNIX_EPOCH).unwrap();
        let kept_path = Path::new(&kept.path);
        let expected_dir = fs::canonicalize(runtime.path().join(HANDOFF_KEPT_KIND)).unwrap();
        assert!(kept_path.starts_with(&expected_dir));
        assert_eq!(
            kept_path.extension().and_then(|ext| ext.to_str()),
            Some("md")
        );
        let mode = fs::metadata(kept_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let body = fs::read_to_string(kept_path).unwrap();
        assert_eq!(body, expected_markdown);
    }

    #[test]
    fn handoff_deduplicates_codex_task_complete_strips_nul_and_truncates_oversized_newest_turn() {
        let lines = format!(
            "{}\n{}\n{}\n{}\n",
            codex_user("Fix auth\0bug"),
            codex_assistant(Some("commentary"), "Checking auth.rs"),
            codex_assistant(Some("final_answer"), "Done fixing auth."),
            r#"{"type":"event_msg","payload":{"type":"task_complete","last_agent_message":"Done fixing auth."}}"#,
        );
        let extracted = extract_turns_from_lines(TranscriptHarness::Codex, &lines);
        assert_eq!(extracted.original_prompt.as_deref(), Some("Fix authbug"));
        assert_eq!(extracted.turns.len(), 2);
        assert_eq!(
            extracted.turns[1].text.matches("Done fixing auth.").count(),
            1
        );

        let cwd = Dir::parse("/tmp/oversized-turn-repo").unwrap();
        let huge = ExtractedTranscript {
            original_prompt: Some("p".repeat(4000)),
            turns: vec![HandoffTurn {
                role: HandoffRole::Assistant,
                text: format!("latest-progress {}", "z".repeat(4000)),
                tools: (0..(HANDOFF_TOOLS_PER_TURN_MAX + 5))
                    .map(|idx| format!("ran tool-{idx}"))
                    .collect(),
            }],
        };
        let budget = HandoffBudget::parse(200).unwrap();
        let bundle = build_handoff_bundle(
            Some(Harness::Codex),
            None,
            &cwd,
            HandoffSource::Transcript(&huge),
            &[],
            budget,
        );
        assert!(bundle.has_transcript());
        assert_eq!(bundle.turns_included(), 1);
        assert!(bundle.markdown.contains("latest-progress"));
        assert!(bundle.estimated_tokens <= budget.tokens());
        assert!(!bundle.markdown.as_bytes().contains(&0));
        assert!(HandoffBudget::parse(HANDOFF_TOKENS_MIN - 1).is_err());
        assert!(HandoffBudget::parse(HANDOFF_TOKENS_MAX + 1).is_err());
    }
}

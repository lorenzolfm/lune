use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use lune_domain::agent::Harness;
use prost_types::Timestamp;

use crate::api;
use crate::transcripts::{
    Folders, SessionFile, SessionId, TITLE_CHARS, TranscriptHarness, extract_line, one_line,
};

pub const SESSIONS_LIMIT_DEFAULT: usize = 50;
pub const SESSIONS_LIMIT_MAX: usize = 200;
pub const SESSIONS_SCAN_MAX: usize = 1024;
pub const SESSION_CACHE_MAX: usize = 2048;
pub const METADATA_HEAD_BYTES: usize = 128 * 1024;
pub const METADATA_TAIL_BYTES: usize = 128 * 1024;
pub const SEARCH_FILE_BYTES_MAX: usize = 1024 * 1024;
pub const SEARCH_TOTAL_BYTES_MAX: usize = 16 * 1024 * 1024;
pub const SEARCH_TIME_BUDGET: Duration = Duration::from_millis(1500);
pub const SNIPPET_CHARS_MAX: usize = 180;
pub const PROMPT_CHARS_MAX: usize = 240;
pub const REPLY_CHARS_MAX: usize = 240;
pub const QUERY_BYTES_MAX: usize = 512;

const _: () = assert!(SESSIONS_LIMIT_DEFAULT > 0);
const _: () = assert!(SESSIONS_LIMIT_DEFAULT <= SESSIONS_LIMIT_MAX);
const _: () = assert!(SESSIONS_SCAN_MAX >= SESSIONS_LIMIT_MAX);
const _: () = assert!(SESSION_CACHE_MAX >= SESSIONS_SCAN_MAX);
const _: () = assert!(METADATA_HEAD_BYTES > 0);
const _: () = assert!(METADATA_TAIL_BYTES > 0);
const _: () = assert!(SEARCH_FILE_BYTES_MAX > 0);
const _: () = assert!(SEARCH_TOTAL_BYTES_MAX >= SEARCH_FILE_BYTES_MAX);
const _: () = assert!(SNIPPET_CHARS_MAX > 16);
const _: () = assert!(QUERY_BYTES_MAX > 0);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SessionScope {
    Workspace,
    Project,
    #[default]
    All,
}

impl SessionScope {
    #[must_use]
    pub const fn to_api(self) -> api::SessionScope {
        match self {
            SessionScope::Workspace => api::SessionScope::Workspace,
            SessionScope::Project => api::SessionScope::Project,
            SessionScope::All => api::SessionScope::All,
        }
    }

    pub fn of_api(raw: i32) -> Result<SessionScope, String> {
        match api::SessionScope::try_from(raw) {
            Ok(api::SessionScope::Unspecified | api::SessionScope::All) => Ok(SessionScope::All),
            Ok(api::SessionScope::Workspace) => Ok(SessionScope::Workspace),
            Ok(api::SessionScope::Project) => Ok(SessionScope::Project),
            Err(_) => Err(format!("unknown session scope {raw}")),
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            SessionScope::Workspace => "Workspace",
            SessionScope::Project => "Project",
            SessionScope::All => "All",
        }
    }

    #[must_use]
    pub const fn next(self) -> SessionScope {
        match self {
            SessionScope::Workspace => SessionScope::Project,
            SessionScope::Project => SessionScope::All,
            SessionScope::All => SessionScope::Workspace,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QueryTerm {
    Keyword(String),
    Phrase(String),
}

impl QueryTerm {
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            QueryTerm::Keyword(text) | QueryTerm::Phrase(text) => text.as_str(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Query {
    terms: Vec<QueryTerm>,
}

impl Query {
    pub fn parse(raw: &str) -> Result<Query, String> {
        if raw.len() > QUERY_BYTES_MAX {
            return Err(format!("query exceeds {QUERY_BYTES_MAX} bytes"));
        }
        let mut terms = Vec::new();
        let mut chars = raw.chars().peekable();
        while let Some(&ch) = chars.peek() {
            if ch.is_whitespace() {
                chars.next();
                continue;
            }
            if ch == '"' {
                chars.next();
                let mut phrase = String::new();
                for next in chars.by_ref() {
                    if next == '"' {
                        break;
                    }
                    phrase.push(next);
                }
                let normalized = phrase.trim().to_lowercase();
                if !normalized.is_empty() {
                    terms.push(QueryTerm::Phrase(normalized));
                }
            } else {
                let mut word = String::new();
                while let Some(&next) = chars.peek() {
                    if next.is_whitespace() || next == '"' {
                        break;
                    }
                    word.push(next);
                    chars.next();
                }
                let normalized = word.trim().to_lowercase();
                if !normalized.is_empty() {
                    terms.push(QueryTerm::Keyword(normalized));
                }
            }
        }
        Ok(Query { terms })
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.terms.is_empty()
    }

    #[must_use]
    pub fn terms(&self) -> &[QueryTerm] {
        &self.terms
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorktreeInfo {
    pub id: u64,
    pub name: String,
    pub dir: String,
    pub project_id: u64,
    pub project_name: String,
    pub project_dir: String,
}

#[derive(Clone, Debug, Default)]
pub struct ProjectContext {
    pub worktrees: Vec<WorktreeInfo>,
    pub live: HashSet<(Harness, String)>,
}

impl ProjectContext {
    fn match_worktree(&self, cwd: &str) -> Option<&WorktreeInfo> {
        if cwd.is_empty() {
            return None;
        }
        let mut best: Option<&WorktreeInfo> = None;
        for wt in &self.worktrees {
            if path_within(cwd, &wt.dir)
                && best.is_none_or(|current| wt.dir.len() > current.dir.len())
            {
                best = Some(wt);
            }
        }
        best
    }

    fn project_dirs_for(
        &self,
        workspace_dir: Option<&str>,
        project_dir: Option<&str>,
    ) -> Vec<String> {
        let mut dirs = Vec::new();
        let target_project_id = project_dir
            .and_then(|dir| {
                self.worktrees
                    .iter()
                    .find(|wt| path_within(dir, &wt.project_dir) || path_within(dir, &wt.dir))
                    .map(|wt| wt.project_id)
            })
            .or_else(|| {
                workspace_dir.and_then(|dir| self.match_worktree(dir).map(|wt| wt.project_id))
            });
        if let Some(project_id) = target_project_id {
            for wt in &self.worktrees {
                if wt.project_id == project_id {
                    dirs.push(wt.dir.clone());
                    if !dirs.contains(&wt.project_dir) {
                        dirs.push(wt.project_dir.clone());
                    }
                }
            }
        }
        if let Some(dir) = project_dir
            && !dir.is_empty()
            && !dirs.iter().any(|existing| existing == dir)
        {
            dirs.push(dir.to_owned());
        }
        if dirs.is_empty()
            && let Some(dir) = workspace_dir
            && !dir.is_empty()
        {
            dirs.push(dir.to_owned());
        }
        dirs
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionSummary {
    pub session_id: SessionId,
    pub harness: Harness,
    pub cwd: String,
    pub title: Option<String>,
    pub first_prompt: Option<String>,
    pub latest_reply: Option<String>,
    pub snippet: Option<String>,
    pub last_activity: SystemTime,
    pub match_count: u32,
    pub worktree_id: Option<u64>,
    pub worktree_name: Option<String>,
    pub project_id: Option<u64>,
    pub project_name: Option<String>,
    pub live: bool,
}

impl SessionSummary {
    #[must_use]
    pub fn to_api(&self) -> api::SessionSummary {
        api::SessionSummary {
            session_id: self.session_id.as_str().to_owned(),
            harness: self.harness.to_api().into(),
            cwd: self.cwd.clone(),
            title: self.title.clone(),
            first_prompt: self.first_prompt.clone(),
            latest_reply: self.latest_reply.clone(),
            snippet: self.snippet.clone(),
            last_activity: Some(Timestamp::from(self.last_activity)),
            match_count: self.match_count,
            worktree_id: self.worktree_id,
            worktree_name: self.worktree_name.clone(),
            project_id: self.project_id,
            project_name: self.project_name.clone(),
            live: self.live,
        }
    }

    pub fn of_api(raw: api::SessionSummary) -> Result<SessionSummary, String> {
        let session_id = SessionId::parse(&raw.session_id)
            .ok_or_else(|| format!("invalid session id {:?}", raw.session_id))?;
        let harness = Harness::said(Some(raw.harness))?;
        let last_activity = raw
            .last_activity
            .and_then(|ts| SystemTime::try_from(ts).ok())
            .unwrap_or(UNIX_EPOCH);
        Ok(SessionSummary {
            session_id,
            harness,
            cwd: raw.cwd,
            title: raw.title,
            first_prompt: raw.first_prompt,
            latest_reply: raw.latest_reply,
            snippet: raw.snippet,
            last_activity,
            match_count: raw.match_count,
            worktree_id: raw.worktree_id,
            worktree_name: raw.worktree_name,
            project_id: raw.project_id,
            project_name: raw.project_name,
            live: raw.live,
        })
    }

    #[must_use]
    pub fn display_title(&self) -> &str {
        self.title
            .as_deref()
            .or(self.first_prompt.as_deref())
            .filter(|text| !text.is_empty())
            .unwrap_or_else(|| self.session_id.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListRequest {
    pub scope: SessionScope,
    pub workspace_dir: Option<String>,
    pub project_dir: Option<String>,
    pub harness: Option<Harness>,
    pub limit: usize,
}

impl ListRequest {
    pub fn of_api(raw: &api::ListSessionsRequest) -> Result<ListRequest, String> {
        let scope = SessionScope::of_api(raw.scope)?;
        let harness = parse_optional_harness(raw.harness)?;
        let limit = bounded_limit(raw.limit);
        Ok(ListRequest {
            scope,
            workspace_dir: normalize_optional_dir(raw.workspace_dir.as_deref()),
            project_dir: normalize_optional_dir(raw.project_dir.as_deref()),
            harness,
            limit,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchRequest {
    pub query: Query,
    pub scope: SessionScope,
    pub workspace_dir: Option<String>,
    pub project_dir: Option<String>,
    pub harness: Option<Harness>,
    pub limit: usize,
}

impl SearchRequest {
    pub fn of_api(raw: &api::SearchSessionsRequest) -> Result<SearchRequest, String> {
        let query = Query::parse(&raw.query)?;
        let scope = SessionScope::of_api(raw.scope)?;
        let harness = parse_optional_harness(raw.harness)?;
        let limit = bounded_limit(raw.limit);
        Ok(SearchRequest {
            query,
            scope,
            workspace_dir: normalize_optional_dir(raw.workspace_dir.as_deref()),
            project_dir: normalize_optional_dir(raw.project_dir.as_deref()),
            harness,
            limit,
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionsPage {
    pub sessions: Vec<SessionSummary>,
    pub truncated: bool,
}

#[derive(Clone, Debug)]
struct CachedSession {
    session_id: SessionId,
    harness: Harness,
    cwd: String,
    title: Option<String>,
    first_prompt: Option<String>,
    latest_reply: Option<String>,
    last_activity: SystemTime,
}

#[derive(Clone, Debug)]
struct CacheEntry {
    size: u64,
    modified: SystemTime,
    meta: CachedSession,
}

#[derive(Debug, Default)]
pub struct SessionIndex {
    entries: HashMap<PathBuf, CacheEntry>,
}

impl SessionIndex {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn cached_len(&self) -> usize {
        self.entries.len()
    }

    pub fn list_sessions(
        &mut self,
        folders: &Folders,
        ctx: &ProjectContext,
        req: &ListRequest,
    ) -> SessionsPage {
        let harness_filter = req.harness.and_then(TranscriptHarness::of);
        let (files, mut truncated) = folders.enumerate_sessions(harness_filter, SESSIONS_SCAN_MAX);
        let project_dirs = if req.scope == SessionScope::Project {
            ctx.project_dirs_for(req.workspace_dir.as_deref(), req.project_dir.as_deref())
        } else {
            Vec::new()
        };
        let mut sessions = Vec::new();
        for file in &files {
            let Some(meta) = self.load_metadata(file) else {
                continue;
            };
            if !matches_scope(
                &meta.cwd,
                req.scope,
                req.workspace_dir.as_deref(),
                &project_dirs,
            ) {
                continue;
            }
            if sessions.len() >= req.limit {
                truncated = true;
                break;
            }
            sessions.push(build_summary(&meta, ctx, None, 0));
        }
        self.evict_if_needed();
        SessionsPage {
            sessions,
            truncated,
        }
    }

    pub fn search_sessions(
        &mut self,
        folders: &Folders,
        ctx: &ProjectContext,
        req: &SearchRequest,
    ) -> SessionsPage {
        if req.query.is_empty() {
            return self.list_sessions(
                folders,
                ctx,
                &ListRequest {
                    scope: req.scope,
                    workspace_dir: req.workspace_dir.clone(),
                    project_dir: req.project_dir.clone(),
                    harness: req.harness,
                    limit: req.limit,
                },
            );
        }
        let started = Instant::now();
        let harness_filter = req.harness.and_then(TranscriptHarness::of);
        let (files, mut truncated) = folders.enumerate_sessions(harness_filter, SESSIONS_SCAN_MAX);
        let project_dirs = if req.scope == SessionScope::Project {
            ctx.project_dirs_for(req.workspace_dir.as_deref(), req.project_dir.as_deref())
        } else {
            Vec::new()
        };
        let mut total_bytes_read: usize = 0;
        let mut hits: Vec<SessionSummary> = Vec::new();
        for file in &files {
            if total_bytes_read >= SEARCH_TOTAL_BYTES_MAX
                || Instant::now().saturating_duration_since(started) >= SEARCH_TIME_BUDGET
            {
                truncated = true;
                break;
            }
            let Some(meta) = self.load_metadata(file) else {
                continue;
            };
            if !matches_scope(
                &meta.cwd,
                req.scope,
                req.workspace_dir.as_deref(),
                &project_dirs,
            ) {
                continue;
            }
            let remaining = SEARCH_TOTAL_BYTES_MAX.saturating_sub(total_bytes_read);
            let file_budget = remaining.min(SEARCH_FILE_BYTES_MAX);
            let (matched, bytes_used) = search_file(file, &meta, &req.query, file_budget);
            total_bytes_read = total_bytes_read.saturating_add(bytes_used);
            if let Some((match_count, snippet)) = matched {
                hits.push(build_summary(&meta, ctx, snippet, match_count));
            }
        }
        hits.sort_by(|left, right| {
            right
                .match_count
                .cmp(&left.match_count)
                .then_with(|| right.last_activity.cmp(&left.last_activity))
                .then_with(|| left.session_id.as_str().cmp(right.session_id.as_str()))
        });
        if hits.len() > req.limit {
            hits.truncate(req.limit);
            truncated = true;
        }
        self.evict_if_needed();
        SessionsPage {
            sessions: hits,
            truncated,
        }
    }

    fn load_metadata(&mut self, file: &SessionFile) -> Option<CachedSession> {
        let key = fs::canonicalize(&file.path).unwrap_or_else(|_| file.path.clone());
        if let Some(entry) = self.entries.get(&key)
            && entry.size == file.size
            && entry.modified == file.modified
        {
            return Some(entry.meta.clone());
        }
        let meta = extract_file_metadata(file)?;
        self.entries.insert(
            key,
            CacheEntry {
                size: file.size,
                modified: file.modified,
                meta: meta.clone(),
            },
        );
        Some(meta)
    }

    fn evict_if_needed(&mut self) {
        if self.entries.len() <= SESSION_CACHE_MAX {
            return;
        }
        let mut by_age: Vec<(PathBuf, SystemTime)> = self
            .entries
            .iter()
            .map(|(path, entry)| (path.clone(), entry.modified))
            .collect();
        by_age.sort_by_key(|entry| entry.1);
        let remove_count = self.entries.len().saturating_sub(SESSION_CACHE_MAX);
        for (path, _) in by_age.into_iter().take(remove_count) {
            self.entries.remove(&path);
        }
    }
}

fn parse_optional_harness(raw: Option<i32>) -> Result<Option<Harness>, String> {
    match raw {
        None => Ok(None),
        Some(value) => match api::Harness::try_from(value) {
            Ok(api::Harness::Unspecified) => Ok(None),
            _ => Harness::said(Some(value)).map(Some),
        },
    }
}

fn bounded_limit(raw: u32) -> usize {
    if raw == 0 {
        return SESSIONS_LIMIT_DEFAULT;
    }
    usize::try_from(raw)
        .unwrap_or(SESSIONS_LIMIT_MAX)
        .clamp(1, SESSIONS_LIMIT_MAX)
}

fn normalize_optional_dir(dir: Option<&str>) -> Option<String> {
    let trimmed = dir?.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    Some(trimmed.to_owned())
}

fn path_within(candidate: &str, base: &str) -> bool {
    let candidate = candidate.trim_end_matches('/');
    let base = base.trim_end_matches('/');
    if base.is_empty() || candidate.is_empty() {
        return false;
    }
    if candidate == base {
        return true;
    }
    candidate
        .strip_prefix(base)
        .is_some_and(|rest| rest.starts_with('/'))
}

fn matches_scope(
    cwd: &str,
    scope: SessionScope,
    workspace_dir: Option<&str>,
    project_dirs: &[String],
) -> bool {
    match scope {
        SessionScope::All => true,
        SessionScope::Workspace => workspace_dir.is_none_or(|dir| path_within(cwd, dir)),
        SessionScope::Project => {
            project_dirs.is_empty() || project_dirs.iter().any(|dir| path_within(cwd, dir))
        }
    }
}

fn build_summary(
    meta: &CachedSession,
    ctx: &ProjectContext,
    snippet: Option<String>,
    match_count: u32,
) -> SessionSummary {
    let matched_wt = ctx.match_worktree(&meta.cwd);
    let live = ctx
        .live
        .contains(&(meta.harness, meta.session_id.as_str().to_owned()));
    SessionSummary {
        session_id: meta.session_id.clone(),
        harness: meta.harness,
        cwd: meta.cwd.clone(),
        title: meta.title.clone(),
        first_prompt: meta.first_prompt.clone(),
        latest_reply: meta.latest_reply.clone(),
        snippet,
        last_activity: meta.last_activity,
        match_count,
        worktree_id: matched_wt.map(|wt| wt.id),
        worktree_name: matched_wt.map(|wt| wt.name.clone()),
        project_id: matched_wt.map(|wt| wt.project_id),
        project_name: matched_wt.map(|wt| wt.project_name.clone()),
        live,
    }
}

fn read_head_and_tail(path: &Path) -> io::Result<(String, Option<String>)> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    let head_len = usize::try_from(len)
        .unwrap_or(METADATA_HEAD_BYTES)
        .min(METADATA_HEAD_BYTES);
    let mut head_buf = Vec::with_capacity(head_len);
    file.by_ref()
        .take(u64::try_from(METADATA_HEAD_BYTES).unwrap_or(u64::MAX))
        .read_to_end(&mut head_buf)?;
    let head = String::from_utf8_lossy(&head_buf).into_owned();
    let head_bytes = u64::try_from(METADATA_HEAD_BYTES).unwrap_or(u64::MAX);
    let tail_bytes = u64::try_from(METADATA_TAIL_BYTES).unwrap_or(u64::MAX);
    if len <= head_bytes {
        return Ok((head, None));
    }
    let tail_start = len.saturating_sub(tail_bytes).max(head_bytes);
    file.seek(SeekFrom::Start(tail_start))?;
    let mut tail_buf = Vec::new();
    file.take(tail_bytes).read_to_end(&mut tail_buf)?;
    let mut tail_slice = tail_buf.as_slice();
    if tail_start > head_bytes
        && let Some(pos) = tail_slice.iter().position(|&byte| byte == b'\n')
    {
        tail_slice = &tail_slice[pos + 1..];
    }
    let tail = String::from_utf8_lossy(tail_slice).into_owned();
    Ok((head, Some(tail)))
}

fn extract_file_metadata(file: &SessionFile) -> Option<CachedSession> {
    let (head, tail) = read_head_and_tail(&file.path).ok()?;
    let mut cwd: Option<String> = None;
    let mut title: Option<String> = None;
    let mut first_prompt: Option<String> = None;
    let mut latest_reply: Option<String> = None;

    for line in head.lines() {
        let extracted = extract_line(file.harness, line);
        if cwd.is_none()
            && let Some(found_cwd) = extracted.cwd
        {
            cwd = Some(found_cwd);
        }
        if let Some(found_title) = extracted.title {
            title = Some(found_title);
        }
        if first_prompt.is_none()
            && let Some(prompt) = extracted.user_text
        {
            let compact = one_line(&prompt, PROMPT_CHARS_MAX);
            if !compact.is_empty() {
                first_prompt = Some(compact);
            }
        }
        if let Some(reply) = extracted.assistant_text {
            let compact = one_line(&reply, REPLY_CHARS_MAX);
            if !compact.is_empty() {
                latest_reply = Some(compact);
            }
        }
    }

    if let Some(tail_text) = tail {
        for line in tail_text.lines() {
            let extracted = extract_line(file.harness, line);
            if cwd.is_none()
                && let Some(found_cwd) = extracted.cwd
            {
                cwd = Some(found_cwd);
            }
            if let Some(found_title) = extracted.title {
                title = Some(found_title);
            }
            if let Some(reply) = extracted.assistant_text {
                let compact = one_line(&reply, REPLY_CHARS_MAX);
                if !compact.is_empty() {
                    latest_reply = Some(compact);
                }
            }
        }
    }

    if title.is_none()
        && let Some(prompt) = &first_prompt
    {
        let derived = one_line(prompt, TITLE_CHARS);
        if !derived.is_empty() {
            title = Some(derived);
        }
    }

    Some(CachedSession {
        session_id: file.session_id.clone(),
        harness: file.harness.harness(),
        cwd: cwd.unwrap_or_default(),
        title,
        first_prompt,
        latest_reply,
        last_activity: file.modified,
    })
}

fn read_bounded_search_window(path: &Path, max_bytes: usize) -> io::Result<(String, usize)> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    let max_u64 = u64::try_from(max_bytes).unwrap_or(u64::MAX);
    let start = len.saturating_sub(max_u64);
    if start > 0 {
        file.seek(SeekFrom::Start(start))?;
    }
    let mut buf = Vec::new();
    file.take(max_u64).read_to_end(&mut buf)?;
    let bytes_read = buf.len();
    let mut slice = buf.as_slice();
    if start > 0
        && let Some(pos) = slice.iter().position(|&byte| byte == b'\n')
    {
        slice = &slice[pos + 1..];
    }
    Ok((String::from_utf8_lossy(slice).into_owned(), bytes_read))
}

fn search_file(
    file: &SessionFile,
    meta: &CachedSession,
    query: &Query,
    max_bytes: usize,
) -> (Option<(u32, Option<String>)>, usize) {
    let Ok((window, bytes_read)) = read_bounded_search_window(&file.path, max_bytes) else {
        return (None, 0);
    };
    let terms = query.terms();
    let mut seen_terms = vec![false; terms.len()];
    let mut match_count: u32 = 0;
    let mut best_snippet: Option<String> = None;

    let mut check_text = |text: &str| {
        if text.is_empty() {
            return;
        }
        let lower = text.to_lowercase();
        let mut first_pos: Option<usize> = None;
        for (idx, term) in terms.iter().enumerate() {
            let needle = term.as_str();
            let mut offset = 0;
            let mut found_here = false;
            while let Some(pos) = lower[offset..].find(needle) {
                let abs_pos = offset + pos;
                if first_pos.is_none_or(|prev| abs_pos < prev) {
                    first_pos = Some(abs_pos);
                }
                match_count = match_count.saturating_add(1);
                found_here = true;
                offset = abs_pos + needle.len();
                if offset >= lower.len() {
                    break;
                }
            }
            if found_here {
                seen_terms[idx] = true;
            }
        }
        if best_snippet.is_none()
            && let Some(pos) = first_pos
        {
            best_snippet = Some(make_snippet(text, pos, SNIPPET_CHARS_MAX));
        }
    };

    if let Some(title) = &meta.title {
        check_text(title);
    }
    if !meta.cwd.is_empty() {
        check_text(&meta.cwd);
    }

    for line in window.lines() {
        let extracted = extract_line(file.harness, line);
        if let Some(user_text) = &extracted.user_text {
            check_text(user_text);
        }
        if let Some(assistant_text) = &extracted.assistant_text {
            check_text(assistant_text);
        }
    }

    if seen_terms.iter().all(|&found| found) && match_count > 0 {
        (Some((match_count, best_snippet)), bytes_read)
    } else {
        (None, bytes_read)
    }
}

fn make_snippet(text: &str, match_byte_offset: usize, max_chars: usize) -> String {
    let cleaned = one_line(text, text.chars().count().max(1));
    let total_chars = cleaned.chars().count();
    if total_chars <= max_chars {
        return cleaned;
    }
    let prefix_chars = text
        .get(..match_byte_offset.min(text.len()))
        .map_or(0, |prefix| {
            prefix
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .count()
        });
    let half = max_chars / 2;
    let start_char = prefix_chars.saturating_sub(half);
    let end_char = (start_char + max_chars).min(total_chars);
    let adjusted_start = end_char.saturating_sub(max_chars);
    let core: String = cleaned
        .chars()
        .skip(adjusted_start)
        .take(end_char.saturating_sub(adjusted_start))
        .collect();
    let mut out = String::new();
    if adjusted_start > 0 {
        out.push('…');
    }
    out.push_str(core.trim());
    if end_char < total_chars {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use std::fs;

    use serde_json::json;

    use super::*;
    use crate::transcripts::Folder;

    fn write_lines(path: &Path, lines: &[String]) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, format!("{}\n", lines.join("\n"))).unwrap();
    }

    fn temp_folders() -> (tempfile::TempDir, Folders) {
        let dir = tempfile::tempdir().unwrap();
        let claude = dir.path().join("claude");
        let agy = dir.path().join("agy");
        let pi = dir.path().join("pi");
        let codex = dir.path().join("codex");
        fs::create_dir_all(&claude).unwrap();
        fs::create_dir_all(&agy).unwrap();
        fs::create_dir_all(&pi).unwrap();
        fs::create_dir_all(&codex).unwrap();
        let folders = Folders {
            claude: Folder::parse(claude),
            agy: Folder::parse(agy),
            pi: Folder::parse(pi),
            codex: Folder::parse(codex),
        };
        (dir, folders)
    }

    #[test]
    fn query_parses_keywords_and_quoted_exact_phrases() {
        let query = Query::parse(r#"  "connection refused"  TLS   "exit code 5" "#).unwrap();
        assert_eq!(
            query.terms(),
            &[
                QueryTerm::Phrase("connection refused".to_owned()),
                QueryTerm::Keyword("tls".to_owned()),
                QueryTerm::Phrase("exit code 5".to_owned()),
            ]
        );
        assert!(Query::parse("   \"\"  ").unwrap().is_empty());
        assert!(Query::parse(&"a".repeat(QUERY_BYTES_MAX + 1)).is_err());
    }

    #[test]
    fn list_and_search_cover_all_four_harness_formats_and_scopes() {
        let (dir, folders) = temp_folders();
        let wt_a = "/repo/worktrees/alpha";
        let wt_b = "/repo/worktrees/beta";
        let wt_other = "/other/project";

        let claude_id = "11111111-1111-4111-8111-111111111111";
        write_lines(
            &dir.path()
                .join("claude/projects/-repo-worktrees-alpha")
                .join(format!("{claude_id}.jsonl")),
            &[
                "not valid json {{{".to_owned(),
                json!({
                    "type": "ai-title",
                    "aiTitle": "Fix gRPC timeout"
                })
                .to_string(),
                json!({
                    "type": "user",
                    "cwd": wt_a,
                    "message": {"content": "Investigate deadline exceeded error in daemon"}
                })
                .to_string(),
                json!({
                    "type": "assistant",
                    "message": {"content": [{"type": "text", "text": "Found a slow lock in transport."}]}
                })
                .to_string(),
            ],
        );

        let codex_id = "019a0000-0000-7000-8000-000000000002";
        write_lines(
            &dir.path()
                .join("codex/sessions/2026/12/19")
                .join(format!("rollout-2026-12-19-{codex_id}.jsonl")),
            &[
                json!({
                    "type": "session_meta",
                    "payload": {"id": codex_id, "cwd": wt_b}
                })
                .to_string(),
                json!({
                    "type": "response_item",
                    "payload": {
                        "type": "message",
                        "role": "user",
                        "content": [{"type": "input_text", "text": "Refactor picker preview rendering"}]
                    }
                })
                .to_string(),
                json!({
                    "type": "response_item",
                    "payload": {
                        "type": "message",
                        "role": "assistant",
                        "phase": "final_answer",
                        "content": [{"type": "output_text", "text": "Updated preview layout with snippet support."}]
                    }
                })
                .to_string(),
            ],
        );

        let pi_id = "22222222-2222-4222-8222-222222222222";
        write_lines(
            &dir.path()
                .join("pi/sessions/proj")
                .join(format!("20261219_{pi_id}.jsonl")),
            &[
                json!({
                    "type": "session",
                    "version": 3,
                    "id": pi_id,
                    "cwd": wt_other
                })
                .to_string(),
                json!({
                    "type": "message",
                    "message": {
                        "role": "user",
                        "content": [{"type": "text", "text": "Add exact phrase matching for transcripts"}]
                    }
                })
                .to_string(),
                json!({
                    "type": "message",
                    "message": {
                        "role": "assistant",
                        "content": [{"type": "text", "text": "Implemented quoted phrase parsing."}]
                    }
                })
                .to_string(),
            ],
        );

        let agy_id = "33333333-3333-4333-8333-333333333333";
        write_lines(
            &dir.path()
                .join("agy/brain")
                .join(agy_id)
                .join(".system_generated/logs/transcript.jsonl"),
            &[
                json!({
                    "type": "USER_INPUT",
                    "source": "USER_EXPLICIT",
                    "cwd": wt_a,
                    "content": "<USER_REQUEST>\nCheck panic in terminal bridge\n</USER_REQUEST>"
                })
                .to_string(),
                json!({
                    "type": "PLANNER_RESPONSE",
                    "content": "Resolved the bridge panic on EOF."
                })
                .to_string(),
            ],
        );

        let mut live = HashSet::new();
        live.insert((Harness::ClaudeCode, claude_id.to_owned()));
        let ctx = ProjectContext {
            worktrees: vec![
                WorktreeInfo {
                    id: 10,
                    name: "alpha".to_owned(),
                    dir: wt_a.to_owned(),
                    project_id: 1,
                    project_name: "repo".to_owned(),
                    project_dir: "/repo".to_owned(),
                },
                WorktreeInfo {
                    id: 11,
                    name: "beta".to_owned(),
                    dir: wt_b.to_owned(),
                    project_id: 1,
                    project_name: "repo".to_owned(),
                    project_dir: "/repo".to_owned(),
                },
                WorktreeInfo {
                    id: 20,
                    name: "other".to_owned(),
                    dir: wt_other.to_owned(),
                    project_id: 2,
                    project_name: "other".to_owned(),
                    project_dir: wt_other.to_owned(),
                },
            ],
            live,
        };

        let mut index = SessionIndex::new();
        let all = index.list_sessions(
            &folders,
            &ctx,
            &ListRequest {
                scope: SessionScope::All,
                workspace_dir: None,
                project_dir: None,
                harness: None,
                limit: 50,
            },
        );
        assert_eq!(all.sessions.len(), 4);
        assert_eq!(index.cached_len(), 4);
        let claude = all
            .sessions
            .iter()
            .find(|s| s.harness == Harness::ClaudeCode)
            .unwrap();
        assert_eq!(claude.title.as_deref(), Some("Fix gRPC timeout"));
        assert_eq!(
            claude.first_prompt.as_deref(),
            Some("Investigate deadline exceeded error in daemon")
        );
        assert_eq!(
            claude.latest_reply.as_deref(),
            Some("Found a slow lock in transport.")
        );
        assert!(claude.live);
        assert_eq!(claude.worktree_id, Some(10));
        assert_eq!(claude.project_name.as_deref(), Some("repo"));

        let workspace = index.list_sessions(
            &folders,
            &ctx,
            &ListRequest {
                scope: SessionScope::Workspace,
                workspace_dir: Some(wt_a.to_owned()),
                project_dir: None,
                harness: None,
                limit: 50,
            },
        );
        assert_eq!(workspace.sessions.len(), 2);
        assert!(workspace.sessions.iter().all(|s| s.cwd == wt_a));

        let project = index.list_sessions(
            &folders,
            &ctx,
            &ListRequest {
                scope: SessionScope::Project,
                workspace_dir: Some(wt_a.to_owned()),
                project_dir: None,
                harness: None,
                limit: 50,
            },
        );
        assert_eq!(project.sessions.len(), 3);
        assert!(project.sessions.iter().all(|s| s.project_id == Some(1)));

        let phrase = index.search_sessions(
            &folders,
            &ctx,
            &SearchRequest {
                query: Query::parse(r#""deadline exceeded" daemon"#).unwrap(),
                scope: SessionScope::All,
                workspace_dir: None,
                project_dir: None,
                harness: None,
                limit: 50,
            },
        );
        assert_eq!(phrase.sessions.len(), 1);
        assert_eq!(phrase.sessions[0].session_id.as_str(), claude_id);
        assert!(phrase.sessions[0].match_count >= 2);
        assert!(
            phrase.sessions[0]
                .snippet
                .as_deref()
                .is_some_and(|s| s.contains("deadline exceeded"))
        );

        let no_phrase_match = index.search_sessions(
            &folders,
            &ctx,
            &SearchRequest {
                query: Query::parse(r#""exceeded deadline""#).unwrap(),
                scope: SessionScope::All,
                workspace_dir: None,
                project_dir: None,
                harness: None,
                limit: 50,
            },
        );
        assert_eq!(no_phrase_match.sessions, []);

        let pi_only = index.search_sessions(
            &folders,
            &ctx,
            &SearchRequest {
                query: Query::parse("quoted phrase").unwrap(),
                scope: SessionScope::All,
                workspace_dir: None,
                project_dir: None,
                harness: Some(Harness::Pi),
                limit: 50,
            },
        );
        assert_eq!(pi_only.sessions.len(), 1);
        assert_eq!(pi_only.sessions[0].harness, Harness::Pi);
    }

    #[test]
    fn cache_invalidates_when_transcript_file_changes() {
        let (dir, folders) = temp_folders();
        let id = "44444444-4444-4444-8444-444444444444";
        let path = dir
            .path()
            .join("claude/projects/p")
            .join(format!("{id}.jsonl"));
        write_lines(
            &path,
            &[json!({
                "type": "user",
                "cwd": "/w",
                "message": {"content": "first version prompt"}
            })
            .to_string()],
        );
        let mut index = SessionIndex::new();
        let req = ListRequest {
            scope: SessionScope::All,
            workspace_dir: None,
            project_dir: None,
            harness: None,
            limit: 10,
        };
        let before = index.list_sessions(&folders, &ProjectContext::default(), &req);
        assert_eq!(
            before.sessions[0].first_prompt.as_deref(),
            Some("first version prompt")
        );
        assert_eq!(before.sessions[0].latest_reply, None);

        write_lines(
            &path,
            &[
                json!({
                    "type": "user",
                    "cwd": "/w",
                    "message": {"content": "first version prompt"}
                })
                .to_string(),
                json!({
                    "type": "assistant",
                    "message": {"content": [{"type": "text", "text": "updated reply text"}]}
                })
                .to_string(),
            ],
        );
        let after = index.list_sessions(&folders, &ProjectContext::default(), &req);
        assert_eq!(
            after.sessions[0].latest_reply.as_deref(),
            Some("updated reply text")
        );
    }
}

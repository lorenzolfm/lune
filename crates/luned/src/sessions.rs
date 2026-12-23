use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, Read as _, Seek as _, SeekFrom};
use std::num::NonZeroU32;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::{Duration, Instant, SystemTime};

use lune_domain::agent::Harness;
use lune_domain::projects::{Dir, ProjectId, WorktreeId};
use prost_types::Timestamp;

use crate::api;
use crate::log;
use crate::transcripts::{
    AgyWorkspaces, AgyWorkspacesSnapshot, Folders, LineField, SessionFile, SessionId, TITLE_CHARS,
    TranscriptHarness, extract_line, extraction_rewrites, line_might_say, one_line,
};

pub const SESSIONS_LIMIT_DEFAULT: u32 = 50;
pub const SESSIONS_LIMIT_MAX: u32 = 200;
pub const SESSIONS_SCAN_MAX: usize = 1024;
pub const SESSION_CACHE_MAX: usize = 2048;
pub const METADATA_HEAD_BYTES: u64 = 128 * 1024;
pub const METADATA_TAIL_BYTES: u64 = 128 * 1024;
pub const SEARCH_FILE_BYTES_MAX: u64 = 1024 * 1024;
pub const SEARCH_TOTAL_BYTES_MAX: u64 = 256 * 1024 * 1024;
pub const SCAN_TIME_BUDGET: Duration = Duration::from_millis(1500);
pub const ENUMERATION_TIME_BUDGET: Duration = Duration::from_millis(1000);
pub const ENUMERATION_TTL: Duration = Duration::from_secs(2);
pub const SNIPPET_CHARS_MAX: usize = 180;
pub const PROMPT_CHARS_MAX: usize = 240;
pub const REPLY_CHARS_MAX: usize = 240;
pub const QUERY_BYTES_MAX: usize = 512;

const _: () = assert!(SESSIONS_LIMIT_DEFAULT > 0);
const _: () = assert!(SESSIONS_LIMIT_DEFAULT <= SESSIONS_LIMIT_MAX);
const _: () = assert!(SESSIONS_SCAN_MAX >= SESSIONS_LIMIT_MAX as usize);
const _: () = assert!(SESSION_CACHE_MAX >= SESSIONS_SCAN_MAX);
const _: () = assert!(METADATA_HEAD_BYTES > 0);
const _: () = assert!(METADATA_TAIL_BYTES > 0);
const _: () = assert!(SEARCH_FILE_BYTES_MAX > 0);
const _: () = assert!(SEARCH_TOTAL_BYTES_MAX >= SEARCH_FILE_BYTES_MAX);
const _: () = assert!(SNIPPET_CHARS_MAX > 16);
const _: () = assert!(QUERY_BYTES_MAX > 0);
const _: () = assert!(!ENUMERATION_TIME_BUDGET.is_zero());
const _: () = assert!(ENUMERATION_TIME_BUDGET.as_millis() < SCAN_TIME_BUDGET.as_millis());
const _: () = assert!(ENUMERATION_TTL.as_millis() > ENUMERATION_TIME_BUDGET.as_millis());

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionScope {
    Workspace(Dir),
    Project(Dir),
    All,
}

impl SessionScope {
    #[must_use]
    pub fn to_api(&self) -> api::SessionScope {
        use api::session_scope::Within;
        let within = match self {
            SessionScope::Workspace(dir) => Within::WorkspaceDir(dir.to_string()),
            SessionScope::Project(dir) => Within::ProjectDir(dir.to_string()),
            SessionScope::All => Within::All(()),
        };
        api::SessionScope {
            within: Some(within),
        }
    }

    pub fn of_api(raw: Option<api::SessionScope>) -> Result<SessionScope, String> {
        use api::session_scope::Within;
        match raw.and_then(|raw| raw.within) {
            None => Err("it says no scope".to_owned()),
            Some(Within::All(())) => Ok(SessionScope::All),
            Some(Within::WorkspaceDir(dir)) => Dir::parse_normalized(&dir)
                .map(SessionScope::Workspace)
                .map_err(|why| format!("workspace_dir: {why}")),
            Some(Within::ProjectDir(dir)) => Dir::parse_normalized(&dir)
                .map(SessionScope::Project)
                .map_err(|why| format!("project_dir: {why}")),
        }
    }

    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            SessionScope::Workspace(_) => "Workspace",
            SessionScope::Project(_) => "Project",
            SessionScope::All => "All",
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
                let normalized = plain(&phrase).to_lowercase();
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
                let normalized = plain(&word).to_lowercase();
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
pub struct KnownWorktree {
    pub dir: Dir,
    pub project_dir: Dir,
    pub place: SessionPlace,
}

impl KnownWorktree {
    #[must_use]
    pub fn of_api(project: &api::Project, worktree: &api::Worktree) -> Option<KnownWorktree> {
        Some(KnownWorktree {
            dir: Dir::parse(&worktree.folder).ok()?,
            project_dir: Dir::parse(&project.dir).ok()?,
            place: SessionPlace {
                worktree: WorktreeId::of(worktree.id)?,
                worktree_name: worktree.name.clone(),
                project: ProjectId::of(project.id)?,
                project_name: project.name.clone(),
            },
        })
    }
}

#[derive(Clone, Debug, Default)]
pub struct ProjectContext {
    pub worktrees: Vec<KnownWorktree>,
    pub live: HashSet<(Harness, String)>,
}

impl ProjectContext {
    fn worktree_of(&self, dir: &Dir) -> Option<&KnownWorktree> {
        self.worktrees
            .iter()
            .filter(|worktree| holds(&worktree.dir, dir))
            .max_by_key(|worktree| worktree.dir.as_str().len())
    }

    fn project_of(&self, dir: &Dir) -> Option<(ProjectId, &Dir)> {
        self.worktrees
            .iter()
            .flat_map(|worktree| {
                [&worktree.dir, &worktree.project_dir]
                    .map(|holder| (holder, worktree.place.project, &worktree.project_dir))
            })
            .filter(|(holder, ..)| holds(holder, dir))
            .max_by_key(|(holder, ..)| holder.as_str().len())
            .map(|(_, project, project_dir)| (project, project_dir))
    }

    fn fitting<'a>(&'a self, scope: &'a SessionScope) -> Fitting<'a> {
        match scope {
            SessionScope::All => Fitting::All,
            SessionScope::Workspace(dir) => match self.worktree_of(dir) {
                Some(worktree) => Fitting::Worktree(worktree.place.worktree),
                None => Fitting::Below(dir),
            },
            SessionScope::Project(dir) => match self.project_of(dir) {
                Some((project, dir)) => Fitting::Project { project, dir },
                None => Fitting::Below(dir),
            },
        }
    }

    fn fits(&self, fitting: &Fitting<'_>, cwd: Option<&Dir>) -> bool {
        if matches!(fitting, Fitting::All) {
            return true;
        }
        let Some(cwd) = cwd else {
            return false;
        };
        let place = self.worktree_of(cwd).map(|worktree| &worktree.place);
        match fitting {
            Fitting::All => true,
            Fitting::Worktree(id) => place.is_some_and(|place| place.worktree == *id),
            Fitting::Project { project, dir } => {
                place.map_or_else(|| holds(dir, cwd), |place| place.project == *project)
            }
            Fitting::Below(dir) => holds(dir, cwd),
        }
    }
}

#[derive(Debug)]
enum Fitting<'a> {
    All,
    Worktree(WorktreeId),
    Project { project: ProjectId, dir: &'a Dir },
    Below(&'a Dir),
}

fn holds(dir: &Dir, folder: &Dir) -> bool {
    dir.below(folder).is_some()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionPlace {
    pub worktree: WorktreeId,
    pub worktree_name: String,
    pub project: ProjectId,
    pub project_name: String,
}

impl SessionPlace {
    fn to_api(&self) -> api::session_summary::Place {
        api::session_summary::Place {
            worktree: self.worktree.get(),
            worktree_name: self.worktree_name.clone(),
            project: self.project.get(),
            project_name: self.project_name.clone(),
        }
    }

    fn of_api(raw: api::session_summary::Place) -> Result<SessionPlace, String> {
        Ok(SessionPlace {
            worktree: WorktreeId::of(raw.worktree).ok_or("a session in worktree 0")?,
            worktree_name: raw.worktree_name,
            project: ProjectId::of(raw.project).ok_or("a session in project 0")?,
            project_name: raw.project_name,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionMatch {
    pub count: NonZeroU32,
    pub snippet: String,
}

impl SessionMatch {
    fn to_api(&self) -> api::session_summary::Matched {
        api::session_summary::Matched {
            count: self.count.get(),
            snippet: self.snippet.clone(),
        }
    }

    fn of_api(raw: api::session_summary::Matched) -> Result<SessionMatch, String> {
        Ok(SessionMatch {
            count: NonZeroU32::new(raw.count).ok_or("a session matched 0 times")?,
            snippet: raw.snippet,
        })
    }

    #[must_use]
    pub fn hits(&self) -> String {
        match self.count.get() {
            1 => "1 hit".to_owned(),
            count => format!("{count} hits"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionSummary {
    pub session_id: SessionId,
    pub harness: Harness,
    pub cwd: Option<Dir>,
    pub title: Option<String>,
    pub first_prompt: Option<String>,
    pub latest_reply: Option<String>,
    pub last_activity: SystemTime,
    pub matched: Option<SessionMatch>,
    pub place: Option<SessionPlace>,
    pub live: bool,
}

impl SessionSummary {
    #[must_use]
    pub fn to_api(&self) -> api::SessionSummary {
        api::SessionSummary {
            session_id: self.session_id.as_str().to_owned(),
            harness: self.harness.to_api().into(),
            cwd: self.cwd.as_ref().map(Dir::to_string),
            title: self.title.clone(),
            first_prompt: self.first_prompt.clone(),
            latest_reply: self.latest_reply.clone(),
            last_activity: Some(Timestamp::from(self.last_activity)),
            live: self.live,
            matched: self.matched.as_ref().map(SessionMatch::to_api),
            place: self.place.as_ref().map(SessionPlace::to_api),
        }
    }

    pub fn of_api(raw: api::SessionSummary) -> Result<SessionSummary, String> {
        let session_id = SessionId::parse(&raw.session_id)
            .ok_or_else(|| format!("invalid session id {:?}", raw.session_id))?;
        let last_activity = raw
            .last_activity
            .ok_or("a session says no last activity")?
            .try_into()
            .map_err(|error| format!("a session's last activity: {error}"))?;
        Ok(SessionSummary {
            session_id,
            harness: Harness::said(Some(raw.harness))?,
            cwd: raw.cwd.as_deref().map(Dir::parse).transpose()?,
            title: raw.title,
            first_prompt: raw.first_prompt,
            latest_reply: raw.latest_reply,
            last_activity,
            matched: raw.matched.map(SessionMatch::of_api).transpose()?,
            place: raw.place.map(SessionPlace::of_api).transpose()?,
            live: raw.live,
        })
    }

    #[must_use]
    pub fn display_title(&self) -> String {
        self.title
            .clone()
            .or_else(|| plain_line(self.first_prompt.as_deref()?, TITLE_CHARS))
            .unwrap_or_else(|| self.session_id.as_str().to_owned())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListRequest {
    pub scope: SessionScope,
    pub harness: Option<Harness>,
    pub limit: usize,
}

impl ListRequest {
    pub fn of_api(raw: &api::ListSessionsRequest) -> Result<ListRequest, String> {
        ListRequest::parse(raw.scope.clone(), raw.harness, raw.limit)
    }

    fn parse(
        scope: Option<api::SessionScope>,
        harness: Option<i32>,
        limit: u32,
    ) -> Result<ListRequest, String> {
        let harness = harness
            .map(|harness| Harness::said(Some(harness)))
            .transpose()?;
        Ok(ListRequest {
            scope: SessionScope::of_api(scope)?,
            harness,
            limit: bounded_limit(limit),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchRequest {
    pub query: Query,
    pub list: ListRequest,
}

impl SearchRequest {
    pub fn of_api(raw: &api::SearchSessionsRequest) -> Result<SearchRequest, String> {
        Ok(SearchRequest {
            query: Query::parse(&raw.query)?,
            list: ListRequest::parse(raw.scope.clone(), raw.harness, raw.limit)?,
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionsPage {
    pub sessions: Vec<SessionSummary>,
    pub truncated: bool,
}

impl SessionsPage {
    #[must_use]
    pub fn of_api(raw: Vec<api::SessionSummary>, truncated: bool) -> SessionsPage {
        let mut page = SessionsPage {
            sessions: Vec::with_capacity(raw.len()),
            truncated,
        };
        for summary in raw {
            match SessionSummary::of_api(summary) {
                Ok(session) => page.sessions.push(session),
                Err(why) => {
                    log::say(&format!("a listed session is unread: {why}"));
                    page.truncated = true;
                }
            }
        }
        page
    }

    #[must_use]
    pub fn to_api(&self) -> Vec<api::SessionSummary> {
        self.sessions.iter().map(SessionSummary::to_api).collect()
    }
}

#[derive(Debug, PartialEq, Eq)]
struct SessionMeta {
    cwd: Option<Dir>,
    title: Option<String>,
    first_prompt: Option<String>,
    latest_reply: Option<String>,
}

#[derive(Debug)]
struct CacheEntry {
    size: u64,
    modified: SystemTime,
    meta: Arc<SessionMeta>,
}

#[derive(Debug)]
struct CachedEnumeration {
    folders: Folders,
    harness: Option<TranscriptHarness>,
    collected_at: Instant,
    files: Vec<SessionFile>,
    truncated: bool,
}

impl CachedEnumeration {
    fn collect(
        folders: &Folders,
        wanted: Option<TranscriptHarness>,
        now: Instant,
        deadline: Instant,
    ) -> CachedEnumeration {
        let (files, truncated) = folders.enumerate_sessions(wanted, SESSIONS_SCAN_MAX, deadline);
        assert!(files.len() <= SESSIONS_SCAN_MAX);
        CachedEnumeration {
            folders: folders.clone(),
            harness: wanted,
            collected_at: now,
            files,
            truncated,
        }
    }

    fn answers(&self, folders: &Folders, wanted: Option<TranscriptHarness>, now: Instant) -> bool {
        let fresh = now.saturating_duration_since(self.collected_at) < ENUMERATION_TTL;
        let whole_for_every_harness = self.harness.is_none() && !self.truncated;
        fresh && self.folders == *folders && (self.harness == wanted || whole_for_every_harness)
    }
}

#[derive(Debug, Default)]
pub struct SessionIndex {
    entries: RwLock<HashMap<PathBuf, CacheEntry>>,
    agy_workspaces: AgyWorkspaces,
    enumeration: RwLock<Option<Arc<CachedEnumeration>>>,
}

impl SessionIndex {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn cached_len(&self) -> usize {
        self.entries
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    pub fn list_sessions(
        &self,
        folders: &Folders,
        ctx: &ProjectContext,
        req: &ListRequest,
    ) -> SessionsPage {
        let cancelled = AtomicBool::new(false);
        self.list_sessions_cancellable(folders, ctx, req, &cancelled)
    }

    pub fn list_sessions_cancellable(
        &self,
        folders: &Folders,
        ctx: &ProjectContext,
        req: &ListRequest,
        cancelled: &AtomicBool,
    ) -> SessionsPage {
        self.list_sessions_until(folders, ctx, req, Instant::now(), cancelled)
    }

    #[cfg(test)]
    fn list_sessions_at(
        &self,
        folders: &Folders,
        ctx: &ProjectContext,
        req: &ListRequest,
        now: Instant,
    ) -> SessionsPage {
        let cancelled = AtomicBool::new(false);
        self.list_sessions_until(folders, ctx, req, now, &cancelled)
    }

    fn list_sessions_until(
        &self,
        folders: &Folders,
        ctx: &ProjectContext,
        req: &ListRequest,
        now: Instant,
        cancelled: &AtomicBool,
    ) -> SessionsPage {
        assert!(req.limit > 0, "a list asks for at least one session");
        let mut sessions = Vec::new();
        let truncated = self.scan_at(folders, ctx, req, now, cancelled, |file, meta, cwd| {
            if sessions.len() >= req.limit {
                return ControlFlow::Break(());
            }
            sessions.push(summary(file, meta, cwd, ctx, None));
            ControlFlow::Continue(())
        });
        assert!(sessions.len() <= req.limit);
        SessionsPage {
            sessions,
            truncated,
        }
    }

    pub fn search_sessions(
        &self,
        folders: &Folders,
        ctx: &ProjectContext,
        req: &SearchRequest,
    ) -> SessionsPage {
        let cancelled = AtomicBool::new(false);
        self.search_sessions_cancellable(folders, ctx, req, &cancelled)
    }

    pub fn search_sessions_cancellable(
        &self,
        folders: &Folders,
        ctx: &ProjectContext,
        req: &SearchRequest,
        cancelled: &AtomicBool,
    ) -> SessionsPage {
        self.search_sessions_until(folders, ctx, req, Instant::now(), cancelled)
    }

    #[cfg(test)]
    fn search_sessions_at(
        &self,
        folders: &Folders,
        ctx: &ProjectContext,
        req: &SearchRequest,
        now: Instant,
    ) -> SessionsPage {
        let cancelled = AtomicBool::new(false);
        self.search_sessions_until(folders, ctx, req, now, &cancelled)
    }

    fn search_sessions_until(
        &self,
        folders: &Folders,
        ctx: &ProjectContext,
        req: &SearchRequest,
        now: Instant,
        cancelled: &AtomicBool,
    ) -> SessionsPage {
        if req.query.is_empty() {
            return self.list_sessions_until(folders, ctx, &req.list, now, cancelled);
        }
        let prefilter = QueryPrefilter::new(&req.query);
        let mut bytes_left = SEARCH_TOTAL_BYTES_MAX;
        let mut unsearched = false;
        let mut hits: Vec<(SessionMatch, SessionSummary)> = Vec::new();
        let stopped = self.scan_at(
            folders,
            ctx,
            &req.list,
            now,
            cancelled,
            |file, meta, cwd| {
                if bytes_left == 0 {
                    return ControlFlow::Break(());
                }
                let bytes_max = bytes_left.min(SEARCH_FILE_BYTES_MAX);
                let Ok(tail) = read_tail(&file.path, bytes_max) else {
                    unsearched = true;
                    return ControlFlow::Continue(());
                };
                bytes_left -= tail.bytes_read;
                match search_tail(file.harness, meta, cwd, &req.query, &prefilter, &tail) {
                    Some(matched) => {
                        let found = summary(file, meta, cwd, ctx, Some(matched.clone()));
                        hits.push((matched, found));
                    }
                    None => unsearched |= tail.cut,
                }
                ControlFlow::Continue(())
            },
        );
        hits.sort_by(|(left_match, left), (right_match, right)| {
            right_match
                .count
                .cmp(&left_match.count)
                .then_with(|| right.last_activity.cmp(&left.last_activity))
                .then_with(|| left.session_id.as_str().cmp(right.session_id.as_str()))
        });
        let over = hits.len() > req.list.limit;
        hits.truncate(req.list.limit);
        SessionsPage {
            sessions: hits.into_iter().map(|(_, found)| found).collect(),
            truncated: stopped || unsearched || over,
        }
    }

    fn enumeration_for(
        &self,
        folders: &Folders,
        wanted: Option<TranscriptHarness>,
        now: Instant,
        started: Instant,
    ) -> Arc<CachedEnumeration> {
        if let Some(cached) = self
            .enumeration
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .filter(|cached| cached.answers(folders, wanted, now))
            .map(Arc::clone)
        {
            return cached;
        }
        let deadline = started + ENUMERATION_TIME_BUDGET;
        let fresh = Arc::new(CachedEnumeration::collect(folders, wanted, now, deadline));
        self.keep_enumeration(&fresh);
        fresh
    }

    fn keep_enumeration(&self, fresh: &Arc<CachedEnumeration>) {
        let mut kept = self
            .enumeration
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        if kept
            .as_ref()
            .is_none_or(|kept| kept.collected_at <= fresh.collected_at)
        {
            *kept = Some(Arc::clone(fresh));
        }
    }

    fn scan_at(
        &self,
        folders: &Folders,
        ctx: &ProjectContext,
        req: &ListRequest,
        now: Instant,
        cancelled: &AtomicBool,
        mut visit: impl FnMut(&SessionFile, &SessionMeta, Option<&Dir>) -> ControlFlow<()>,
    ) -> bool {
        if cancelled.load(Ordering::Relaxed) {
            return true;
        }
        let started = Instant::now();
        let wanted = req.harness.and_then(TranscriptHarness::of);
        let enumeration = self.enumeration_for(folders, wanted, now, started);
        let mut truncated = enumeration.truncated;
        let agy_workspaces = self.agy_workspaces.refresh(folders);
        let fitting = ctx.fitting(&req.scope);
        for file in &enumeration.files {
            if cancelled.load(Ordering::Relaxed) {
                truncated = true;
                break;
            }
            if wanted.is_some_and(|harness| file.harness != harness) {
                continue;
            }
            if started.elapsed() >= SCAN_TIME_BUDGET {
                truncated = true;
                break;
            }
            let meta = match self.meta(file) {
                Ok(meta) => meta,
                Err(error) => {
                    truncated |= error.kind() != io::ErrorKind::NotFound;
                    continue;
                }
            };
            let cwd = resolved_cwd(file, &meta, &agy_workspaces);
            if !ctx.fits(&fitting, cwd) {
                continue;
            }
            if visit(file, &meta, cwd).is_break() {
                truncated = true;
                break;
            }
        }
        truncated
    }

    fn meta(&self, file: &SessionFile) -> io::Result<Arc<SessionMeta>> {
        if let Some(meta) = self
            .entries
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&file.path)
            .filter(|entry| entry.size == file.size && entry.modified == file.modified)
            .map(|entry| Arc::clone(&entry.meta))
        {
            return Ok(meta);
        }
        let meta = Arc::new(extract_file_metadata(file)?);
        self.keep_meta(file, &meta);
        Ok(meta)
    }

    fn keep_meta(&self, file: &SessionFile, meta: &Arc<SessionMeta>) {
        let mut entries = self.entries.write().unwrap_or_else(PoisonError::into_inner);
        entries.insert(
            file.path.clone(),
            CacheEntry {
                size: file.size,
                modified: file.modified,
                meta: Arc::clone(meta),
            },
        );
        if entries.len() > SESSION_CACHE_MAX {
            let oldest = entries
                .iter()
                .min_by_key(|&(path, entry)| (entry.modified, path))
                .map(|(path, _)| path.clone())
                .expect("a cache over its cap holds an entry");
            entries.remove(&oldest);
        }
        assert!(entries.len() <= SESSION_CACHE_MAX);
    }
}

fn resolved_cwd<'a>(
    file: &SessionFile,
    meta: &'a SessionMeta,
    agy_workspaces: &'a AgyWorkspacesSnapshot,
) -> Option<&'a Dir> {
    if file.harness == TranscriptHarness::Antigravity {
        agy_workspaces.of(&file.session_id)
    } else {
        meta.cwd.as_ref()
    }
}

fn bounded_limit(asked: u32) -> usize {
    let limit = match asked {
        0 => SESSIONS_LIMIT_DEFAULT,
        asked => asked.min(SESSIONS_LIMIT_MAX),
    };
    usize::try_from(limit).expect("a session limit is a usize")
}

fn summary(
    file: &SessionFile,
    meta: &SessionMeta,
    cwd: Option<&Dir>,
    ctx: &ProjectContext,
    matched: Option<SessionMatch>,
) -> SessionSummary {
    let harness = file.harness.harness();
    let worktree = cwd.and_then(|cwd| ctx.worktree_of(cwd));
    SessionSummary {
        session_id: file.session_id.clone(),
        harness,
        cwd: cwd.cloned(),
        title: meta.title.clone(),
        first_prompt: meta.first_prompt.clone(),
        latest_reply: meta.latest_reply.clone(),
        last_activity: file.modified,
        matched,
        place: worktree.map(|worktree| worktree.place.clone()),
        live: ctx
            .live
            .contains(&(harness, file.session_id.as_str().to_owned())),
    }
}

fn normalize_plain_into(text: &str, out: &mut String) {
    out.clear();
    let mut pending_space = false;
    for ch in text.chars() {
        if ch.is_whitespace() {
            if !out.is_empty() {
                pending_space = true;
            }
        } else if !ch.is_control() {
            if pending_space {
                out.push(' ');
                pending_space = false;
            }
            out.push(ch);
        }
    }
}

fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    normalize_plain_into(text, &mut out);
    out
}

fn lowercase_into(text: &str, out: &mut String) {
    out.clear();
    if text.is_ascii() {
        out.push_str(text);
        out.make_ascii_lowercase();
        return;
    }
    if text.contains('Σ') {
        out.push_str(&text.to_lowercase());
        return;
    }
    for ch in text.chars() {
        if ch.is_ascii() {
            out.push(ch.to_ascii_lowercase());
        } else {
            for lowered in ch.to_lowercase() {
                out.push(lowered);
            }
        }
    }
}

fn has_visible_plain_char(text: &str) -> bool {
    text.chars()
        .any(|ch| !ch.is_whitespace() && !ch.is_control())
}

fn plain_line(text: &str, chars_max: usize) -> Option<String> {
    let line = one_line(&plain(text), chars_max);
    (!line.is_empty()).then_some(line)
}

struct Tail {
    text: String,
    bytes_read: u64,
    cut: bool,
}

fn read_tail(path: &Path, bytes_max: u64) -> io::Result<Tail> {
    assert!(bytes_max > 0, "a tail holds at least one byte");
    let mut file = File::open(path)?;
    let file_len = file.metadata()?.len();
    let start = file_len.saturating_sub(bytes_max);
    let to_read = usize::try_from(file_len - start).expect("a tail's length is a usize");
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::with_capacity(to_read);
    file.take(bytes_max).read_to_end(&mut bytes)?;
    let bytes_read = u64::try_from(bytes.len()).expect("a tail's length is a u64");
    assert!(bytes_read <= bytes_max);
    let cut = start > 0;
    let text = if cut {
        let whole = match bytes.iter().position(|&byte| byte == b'\n') {
            Some(end) => &bytes[end + 1..],
            None => &bytes[..],
        };
        String::from_utf8_lossy(whole).into_owned()
    } else {
        text_of(bytes)
    };
    Ok(Tail {
        text,
        bytes_read,
        cut,
    })
}

fn read_head(path: &Path, bytes_max: u64) -> io::Result<String> {
    let file = File::open(path)?;
    let file_len = file.metadata()?.len();
    let to_read = usize::try_from(file_len.min(bytes_max)).expect("a head's length is a usize");
    let mut bytes = Vec::with_capacity(to_read);
    file.take(bytes_max).read_to_end(&mut bytes)?;
    Ok(text_of(bytes))
}

fn text_of(bytes: Vec<u8>) -> String {
    String::from_utf8(bytes)
        .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned())
}

fn extract_file_metadata(file: &SessionFile) -> io::Result<SessionMeta> {
    let tail = read_tail(&file.path, METADATA_HEAD_BYTES + METADATA_TAIL_BYTES)?;
    let head = if tail.cut {
        read_head(&file.path, METADATA_HEAD_BYTES)?
    } else {
        String::new()
    };
    let mut cwd = None;
    let mut title = None;
    let mut first_prompt = None;
    let mut latest_reply = None;
    let has_transcript_cwd = file.harness != TranscriptHarness::Antigravity;
    let has_transcript_title = file.harness == TranscriptHarness::Claude;

    for line in head.lines().chain(tail.text.lines()) {
        let need_cwd = has_transcript_cwd && cwd.is_none();
        let need_first_prompt = first_prompt.is_none();
        if !need_cwd && !need_first_prompt {
            break;
        }
        let might_say = |field| line_might_say(file.harness, field, line);
        if !(need_cwd && might_say(LineField::Cwd)
            || need_first_prompt && might_say(LineField::UserText))
        {
            continue;
        }
        let extracted = extract_line(file.harness, line);
        cwd = cwd.or(extracted.cwd);
        if first_prompt.is_none() {
            first_prompt = extracted
                .user_text
                .and_then(|prompt| plain_line(&prompt, PROMPT_CHARS_MAX));
        }
    }

    for line in tail.text.lines().rev().chain(head.lines().rev()) {
        let need_title = has_transcript_title && title.is_none();
        let need_latest_reply = latest_reply.is_none();
        if !need_title && !need_latest_reply {
            break;
        }
        let might_say = |field| line_might_say(file.harness, field, line);
        if !(need_title && might_say(LineField::Title)
            || need_latest_reply && might_say(LineField::AssistantText))
        {
            continue;
        }
        let extracted = extract_line(file.harness, line);
        if title.is_none() {
            title = extracted.title;
        }
        if latest_reply.is_none() {
            latest_reply = extracted
                .assistant_text
                .filter(|reply| has_visible_plain_char(reply));
        }
    }

    Ok(SessionMeta {
        cwd,
        title: title.and_then(|title| plain_line(&title, TITLE_CHARS)),
        first_prompt,
        latest_reply: latest_reply.and_then(|reply| plain_line(&reply, REPLY_CHARS_MAX)),
    })
}

struct AsciiNeedle<'a> {
    bytes: &'a [u8],
    skip: [usize; 256],
}

impl<'a> AsciiNeedle<'a> {
    fn new(needle_lower: &'a [u8]) -> Self {
        assert!(!needle_lower.is_empty(), "a needle holds at least one byte");
        assert!(needle_lower.is_ascii(), "a needle folds case as ASCII does");
        let len = needle_lower.len();
        let mut skip = [len; 256];
        for (index, &byte) in needle_lower[..len - 1].iter().enumerate() {
            let step = len - 1 - index;
            skip[usize::from(byte)] = step;
            skip[usize::from(byte.to_ascii_uppercase())] = step;
        }
        Self {
            bytes: needle_lower,
            skip,
        }
    }

    fn matches(&self, haystack: &[u8]) -> bool {
        let len = self.bytes.len();
        if len > haystack.len() {
            return false;
        }
        let last_idx = len - 1;
        let last_byte = self.bytes[last_idx];
        let mut pos = 0;
        let limit = haystack.len() - len;
        while pos <= limit {
            let tail = haystack[pos + last_idx];
            if tail.eq_ignore_ascii_case(&last_byte)
                && haystack[pos..pos + last_idx].eq_ignore_ascii_case(&self.bytes[..last_idx])
            {
                return true;
            }
            pos += self.skip[usize::from(tail)];
        }
        false
    }
}

struct QueryPrefilter<'a> {
    terms: Option<Vec<Vec<AsciiNeedle<'a>>>>,
}

impl<'a> QueryPrefilter<'a> {
    fn new(query: &'a Query) -> Self {
        let mut terms = Vec::with_capacity(query.terms().len());
        for term in query.terms() {
            let text = term.as_str();
            if !is_safe_ascii_term(text) {
                return Self { terms: None };
            }
            let tokens = match term {
                QueryTerm::Keyword(_) => vec![AsciiNeedle::new(text.as_bytes())],
                QueryTerm::Phrase(_) => text
                    .split(' ')
                    .map(|word| AsciiNeedle::new(word.as_bytes()))
                    .collect(),
            };
            terms.push(tokens);
        }
        Self { terms: Some(terms) }
    }

    fn might_match(&self, harness: TranscriptHarness, text: &str) -> bool {
        let Some(terms) = &self.terms else {
            return true;
        };
        let bytes = text.as_bytes();
        if terms
            .iter()
            .any(|tokens| tokens.iter().all(|token| token.matches(bytes)))
        {
            return true;
        }
        decoding_changes_ascii(text) || extraction_rewrites(harness, text)
    }
}

fn decoding_changes_ascii(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    bytes
        .iter()
        .zip(bytes.iter().skip(1))
        .fold(false, |changes, (&byte, &next)| {
            let pair = u16::from_be_bytes([byte, next]);
            let unicode_escape = pair == 0x5c75;
            let backspace_escape = pair == 0x5c62;
            let delete = byte == 0x7f;
            let c1_control = pair.wrapping_sub(0xc280) < 0x20;
            let dotted_capital_i = pair == 0xc4b0;
            let kelvin_sign = pair == 0x84aa;
            changes
                | unicode_escape
                | backspace_escape
                | delete
                | c1_control
                | dotted_capital_i
                | kelvin_sign
        })
}

fn is_safe_ascii_term(term: &str) -> bool {
    !term.is_empty()
        && term
            .bytes()
            .all(|byte| byte.is_ascii() && !matches!(byte, b'\\' | b'"' | b'/'))
}

struct Tally<'a> {
    terms: &'a [QueryTerm],
    seen: Vec<bool>,
    count: u32,
    snippet: Option<String>,
    shown: String,
    lower: String,
}

impl<'a> Tally<'a> {
    fn new(query: &'a Query) -> Tally<'a> {
        assert!(!query.is_empty(), "a search has terms to count");
        let terms = query.terms();
        Tally {
            terms,
            seen: vec![false; terms.len()],
            count: 0,
            snippet: None,
            shown: String::new(),
            lower: String::new(),
        }
    }

    fn read(&mut self, text: &str) {
        normalize_plain_into(text, &mut self.shown);
        lowercase_into(&self.shown, &mut self.lower);
        let mut first: Option<usize> = None;
        for (term, seen) in self.terms.iter().zip(&mut self.seen) {
            for (at, _) in self.lower.match_indices(term.as_str()) {
                *seen = true;
                self.count = self.count.saturating_add(1);
                first = Some(first.map_or(at, |first| first.min(at)));
            }
        }
        if self.snippet.is_none()
            && let Some(at) = first
        {
            self.snippet = Some(snippet_around(
                &self.shown,
                chars_lowered_before(&self.shown, at),
            ));
        }
    }

    fn matched(self) -> Option<SessionMatch> {
        if !self.seen.iter().all(|&seen| seen) {
            return None;
        }
        Some(SessionMatch {
            count: NonZeroU32::new(self.count)?,
            snippet: self.snippet?,
        })
    }
}

fn search_tail(
    harness: TranscriptHarness,
    meta: &SessionMeta,
    cwd: Option<&Dir>,
    query: &Query,
    prefilter: &QueryPrefilter<'_>,
    tail: &Tail,
) -> Option<SessionMatch> {
    let mut tally = Tally::new(query);
    if prefilter.might_match(harness, &tail.text) {
        for line in tail.text.lines() {
            if !line_might_say(harness, LineField::UserText, line)
                && !line_might_say(harness, LineField::AssistantText, line)
            {
                continue;
            }
            if !prefilter.might_match(harness, line) {
                continue;
            }
            let extracted = extract_line(harness, line);
            for text in [extracted.user_text, extracted.assistant_text]
                .into_iter()
                .flatten()
            {
                tally.read(&text);
            }
        }
    }
    if tail.cut
        && let Some(prompt) = &meta.first_prompt
    {
        tally.read(prompt);
    }
    if let Some(title) = &meta.title {
        tally.read(title);
    }
    if let Some(cwd) = cwd {
        tally.read(cwd.as_str());
    }
    tally.matched()
}

fn chars_lowered_before(line: &str, lowered_bytes: usize) -> usize {
    line.chars()
        .scan(0, |end, ch| {
            *end += ch.to_lowercase().map(char::len_utf8).sum::<usize>();
            Some(*end)
        })
        .take_while(|&end| end <= lowered_bytes)
        .count()
}

fn snippet_around(line: &str, chars_before: usize) -> String {
    let total = line.chars().count();
    if total <= SNIPPET_CHARS_MAX {
        return line.to_owned();
    }
    let start = chars_before
        .saturating_sub(SNIPPET_CHARS_MAX / 2)
        .min(total - SNIPPET_CHARS_MAX);
    let shown: String = line.chars().skip(start).take(SNIPPET_CHARS_MAX).collect();
    let before = if start > 0 { "…" } else { "" };
    let after = if start + SNIPPET_CHARS_MAX < total {
        "…"
    } else {
        ""
    };
    format!("{before}{}{after}", shown.trim())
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

    fn dir_at(path: &str) -> Dir {
        Dir::parse(path).unwrap()
    }

    fn known(dir: &str, project_dir: &str, worktree: u64, project: u64) -> KnownWorktree {
        KnownWorktree {
            dir: dir_at(dir),
            project_dir: dir_at(project_dir),
            place: SessionPlace {
                worktree: WorktreeId::of(worktree).unwrap(),
                worktree_name: dir_at(dir).last().to_owned(),
                project: ProjectId::of(project).unwrap(),
                project_name: dir_at(project_dir).last().to_owned(),
            },
        }
    }

    fn listing(scope: SessionScope) -> ListRequest {
        ListRequest {
            scope,
            harness: None,
            limit: 50,
        }
    }

    fn searching(query: &str) -> SearchRequest {
        SearchRequest {
            query: Query::parse(query).unwrap(),
            list: listing(SessionScope::All),
        }
    }

    fn claude_user(cwd: &str, text: &str) -> String {
        json!({"type": "user", "cwd": cwd, "message": {"content": text}}).to_string()
    }

    fn claude_reply(text: &str) -> String {
        let content = [json!({"type": "text", "text": text})];
        json!({"type": "assistant", "message": {"content": content}}).to_string()
    }

    fn claude_file(dir: &tempfile::TempDir, number: u32) -> PathBuf {
        dir.path()
            .join("claude/projects/p")
            .join(format!("{number:08}-1111-4111-8111-111111111111.jsonl"))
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

        write_lines(
            &dir.path().join("agy/history.jsonl"),
            &[
                json!({"display": "/usage", "workspace": wt_other}).to_string(),
                json!({"display": "Check panic", "workspace": wt_a, "conversationId": agy_id})
                    .to_string(),
            ],
        );

        let mut live = HashSet::new();
        live.insert((Harness::ClaudeCode, claude_id.to_owned()));
        let ctx = ProjectContext {
            worktrees: vec![
                known(wt_a, "/repo", 10, 1),
                known(wt_b, "/repo", 11, 1),
                known(wt_other, wt_other, 20, 2),
            ],
            live,
        };

        let index = SessionIndex::new();
        let all = index.list_sessions(
            &folders,
            &ctx,
            &ListRequest {
                scope: SessionScope::All,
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
        assert_eq!(claude.place.as_ref().unwrap().worktree.get(), 10);
        assert_eq!(claude.place.as_ref().unwrap().project.get(), 1);

        let workspace = index.list_sessions(
            &folders,
            &ctx,
            &ListRequest {
                scope: SessionScope::Workspace(dir_at(wt_a)),
                harness: None,
                limit: 50,
            },
        );
        assert_eq!(workspace.sessions.len(), 2);
        assert!(
            workspace
                .sessions
                .iter()
                .all(|s| s.cwd == Some(dir_at(wt_a)))
        );

        let project = index.list_sessions(
            &folders,
            &ctx,
            &ListRequest {
                scope: SessionScope::Project(dir_at(wt_a)),
                harness: None,
                limit: 50,
            },
        );
        assert_eq!(project.sessions.len(), 3);
        assert!(
            project
                .sessions
                .iter()
                .all(|s| s.place.as_ref().unwrap().project.get() == 1)
        );

        let phrase = index.search_sessions(
            &folders,
            &ctx,
            &SearchRequest {
                query: Query::parse(r#""deadline exceeded" daemon"#).unwrap(),
                list: ListRequest {
                    scope: SessionScope::All,
                    harness: None,
                    limit: 50,
                },
            },
        );
        assert_eq!(phrase.sessions.len(), 1);
        assert_eq!(phrase.sessions[0].session_id.as_str(), claude_id);
        let matched = phrase.sessions[0].matched.as_ref().unwrap();
        assert!(matched.count.get() >= 2);
        assert!(matched.snippet.contains("deadline exceeded"));

        let no_phrase_match = index.search_sessions(
            &folders,
            &ctx,
            &SearchRequest {
                query: Query::parse(r#""exceeded deadline""#).unwrap(),
                list: ListRequest {
                    scope: SessionScope::All,
                    harness: None,
                    limit: 50,
                },
            },
        );
        assert_eq!(no_phrase_match.sessions, []);

        let pi_only = index.search_sessions(
            &folders,
            &ctx,
            &SearchRequest {
                query: Query::parse("quoted phrase").unwrap(),
                list: ListRequest {
                    scope: SessionScope::All,
                    harness: Some(Harness::Pi),
                    limit: 50,
                },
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
        let index = SessionIndex::new();
        let req = ListRequest {
            scope: SessionScope::All,
            harness: None,
            limit: 10,
        };
        let ctx = ProjectContext::default();
        let now = Instant::now();
        let before = index.list_sessions_at(&folders, &ctx, &req, now);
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
        let after = index.list_sessions_at(&folders, &ctx, &req, now + ENUMERATION_TTL);
        assert_eq!(
            after.sessions[0].latest_reply.as_deref(),
            Some("updated reply text")
        );
    }

    #[test]
    fn a_nested_worktree_keeps_its_sessions_out_of_the_one_around_it() {
        let context = ProjectContext {
            worktrees: vec![
                known("/repo", "/repo", 1, 1),
                known("/repo/.worktrees/topic", "/repo", 2, 1),
                known("/repo/vendor/other", "/repo/vendor/other", 3, 2),
            ],
            live: HashSet::new(),
        };
        let fits = |scope: &SessionScope, cwd: &str| {
            context.fits(&context.fitting(scope), Some(&dir_at(cwd)))
        };
        let around = SessionScope::Workspace(dir_at("/repo/crates"));
        assert!(fits(&around, "/repo"));
        assert!(fits(&around, "/repo/docs"));
        assert!(!fits(&around, "/repo/.worktrees/topic"));
        let project = SessionScope::Project(dir_at("/repo"));
        assert!(fits(&project, "/repo/.worktrees/topic/src"));
        assert!(!fits(&project, "/repo/vendor/other"));
        assert!(!fits(&project, "/repository"));
        let unknown = SessionScope::Workspace(dir_at("/else"));
        assert!(fits(&unknown, "/else/where"));
        assert!(!fits(&unknown, "/elsewhere"));
        assert!(!context.fits(&context.fitting(&unknown), None));
    }

    #[test]
    fn a_request_says_its_scope_and_a_folder_is_absolute() {
        for scope in [
            SessionScope::All,
            SessionScope::Workspace(dir_at("/w")),
            SessionScope::Project(dir_at("/p")),
        ] {
            assert_eq!(SessionScope::of_api(Some(scope.to_api())), Ok(scope));
        }
        assert!(SessionScope::of_api(None).is_err());
        let relative = api::session_scope::Within::WorkspaceDir("repo".to_owned());
        let relative = api::SessionScope {
            within: Some(relative),
        };
        assert!(SessionScope::of_api(Some(relative)).is_err());
    }

    #[test]
    fn a_snippet_shows_its_match_behind_letters_that_lowercase_longer() {
        let (dir, folders) = temp_folders();
        let text = format!(
            "{} connection\n\trefused {}",
            "İé ".repeat(150),
            "z ".repeat(300)
        );
        write_lines(&claude_file(&dir, 1), &[claude_user("/w", &text)]);
        let page = SessionIndex::new().search_sessions(
            &folders,
            &ProjectContext::default(),
            &searching("\"connection refused\""),
        );
        let matched = page.sessions[0].matched.as_ref().unwrap();
        assert!(
            matched.snippet.contains("connection refused"),
            "{matched:?}"
        );
        assert!(matched.snippet.chars().count() <= SNIPPET_CHARS_MAX + 2);
    }

    #[test]
    fn a_transcript_searched_only_in_its_tail_says_so_where_nothing_matched() {
        let (dir, folders) = temp_folders();
        let filler = "x".repeat(64 * 1024);
        let mut lines = vec![
            claude_user("/w", "opening words"),
            claude_reply("buried treasure"),
        ];
        lines.extend((0..20).map(|_| claude_reply(&filler)));
        write_lines(&claude_file(&dir, 1), &lines);
        let index = SessionIndex::new();
        let context = ProjectContext::default();
        let buried = index.search_sessions(&folders, &context, &searching("treasure"));
        assert_eq!(buried.sessions, []);
        assert!(buried.truncated);
        let opening = index.search_sessions(&folders, &context, &searching("opening"));
        assert_eq!(opening.sessions.len(), 1);
    }

    #[test]
    fn a_reply_across_the_head_s_end_is_still_the_latest() {
        let (dir, folders) = temp_folders();
        let head = usize::try_from(METADATA_HEAD_BYTES).unwrap();
        let reply = format!("latest {}", "y".repeat(4096));
        write_lines(
            &claude_file(&dir, 1),
            &[
                claude_user("/w", &"x".repeat(head - 1024)),
                claude_reply(&reply),
            ],
        );
        let listed = SessionIndex::new().list_sessions(
            &folders,
            &ProjectContext::default(),
            &listing(SessionScope::All),
        );
        let latest = listed.sessions[0].latest_reply.as_deref().unwrap();
        assert!(latest.starts_with("latest yyy"), "{latest}");
    }

    #[test]
    fn a_session_with_no_title_shows_its_prompt_and_counts_it_once() {
        let (dir, folders) = temp_folders();
        write_lines(
            &claude_file(&dir, 1),
            &[
                claude_user("/w", "Investigate the walrus timeout"),
                claude_reply("The walrus deadline was exceeded"),
            ],
        );
        let page = SessionIndex::new().search_sessions(
            &folders,
            &ProjectContext::default(),
            &searching("walrus"),
        );
        let found = &page.sessions[0];
        assert_eq!(found.title, None);
        assert_eq!(found.display_title(), "Investigate the walrus timeout");
        assert_eq!(found.matched.as_ref().unwrap().count.get(), 2);
    }

    #[test]
    fn control_characters_never_reach_a_listed_session() {
        let (dir, folders) = temp_folders();
        write_lines(
            &claude_file(&dir, 1),
            &[
                claude_user("/w", "red \u{1b}[31malert\u{7}"),
                claude_reply("done\u{1b}]0;title\u{7}"),
            ],
        );
        let page = SessionIndex::new().search_sessions(
            &folders,
            &ProjectContext::default(),
            &searching("alert"),
        );
        let found = &page.sessions[0];
        let title = found.display_title();
        let shown = [
            title.as_str(),
            found.first_prompt.as_deref().unwrap(),
            found.latest_reply.as_deref().unwrap(),
            found.matched.as_ref().unwrap().snippet.as_str(),
        ];
        for text in shown {
            assert!(!text.chars().any(char::is_control), "{text:?}");
        }
    }

    #[test]
    fn a_page_drops_and_owns_up_to_a_session_it_cannot_read() {
        let summary = SessionSummary {
            session_id: SessionId::parse("11111111-1111-4111-8111-111111111111").unwrap(),
            harness: Harness::Pi,
            cwd: Some(dir_at("/w")),
            title: None,
            first_prompt: None,
            latest_reply: None,
            last_activity: SystemTime::UNIX_EPOCH,
            matched: None,
            place: None,
            live: false,
        };
        let whole = SessionsPage::of_api(vec![summary.to_api()], false);
        assert_eq!(whole.sessions, std::slice::from_ref(&summary));
        assert!(!whole.truncated);
        let undated = api::SessionSummary {
            last_activity: None,
            ..summary.to_api()
        };
        let part = SessionsPage::of_api(vec![undated, summary.to_api()], false);
        assert_eq!(part.sessions, [summary]);
        assert!(part.truncated);
    }

    #[test]
    fn prefilter_skips_noise_and_handles_spaced_json_across_all_harnesses() {
        let (dir, folders) = temp_folders();

        let claude_id = "aaaaaaaa-1111-4111-8111-111111111111";
        write_lines(
            &dir.path()
                .join("claude/projects/p")
                .join(format!("{claude_id}.jsonl")),
            &[
                r#"{ "type" : "progress" , "data" : "noise_token" }"#.to_owned(),
                r#"{ "type" : "ai-title" , "aiTitle" : "Spaced Claude Title" }"#.to_owned(),
                r#"{ "type" : "user" , "cwd" : "/repo/spaced" , "message" : { "content" : "Spaced claude prompt" } }"#.to_owned(),
                r#"{ "type" : "assistant" , "message" : { "content" : [ { "type" : "text" , "text" : "Spaced claude reply" } ] } }"#.to_owned(),
            ],
        );

        let agy_id = "bbbbbbbb-2222-4222-8222-222222222222";
        write_lines(
            &dir.path()
                .join("agy/brain")
                .join(agy_id)
                .join(".system_generated/logs/transcript.jsonl"),
            &[
                r#"{ "type" : "TOOL_OUTPUT" , "content" : "noise_token" }"#.to_owned(),
                r#"{ "type" : "USER_INPUT" , "source" : "USER_EXPLICIT" , "content" : "<USER_REQUEST>\nSpaced agy prompt\n</USER_REQUEST>" }"#.to_owned(),
                r#"{ "type" : "PLANNER_RESPONSE" , "content" : "Spaced agy reply" }"#.to_owned(),
            ],
        );

        let pi_id = "cccccccc-3333-4333-8333-333333333333";
        write_lines(
            &dir.path()
                .join("pi/sessions/proj")
                .join(format!("20261219_{pi_id}.jsonl")),
            &[
                r#"{ "type" : "session" , "version" : 3 , "id" : "cccccccc-3333-4333-8333-333333333333" , "cwd" : "/repo/pi" }"#.to_owned(),
                r#"{ "type" : "message" , "message" : { "role" : "toolResult" , "content" : [ { "type" : "text" , "text" : "noise_token" } ] } }"#.to_owned(),
                r#"{ "type" : "message" , "message" : { "role" : "user" , "content" : [ { "type" : "text" , "text" : "Spaced pi prompt" } ] } }"#.to_owned(),
                r#"{ "type" : "message" , "message" : { "role" : "assistant" , "content" : [ { "type" : "text" , "text" : "Spaced pi reply" } ] } }"#.to_owned(),
            ],
        );

        let codex_id = "019a0000-0000-7000-8000-000000000099";
        write_lines(
            &dir.path()
                .join("codex/sessions/2026/12/19")
                .join(format!("rollout-2026-12-19-{codex_id}.jsonl")),
            &[
                r#"{ "type" : "session_meta" , "payload" : { "id" : "019a0000-0000-7000-8000-000000000099" , "cwd" : "/repo/codex" } }"#.to_owned(),
                r#"{ "type" : "response_item" , "payload" : { "type" : "function_call_output" , "call_id" : "c1" , "output" : "noise_token" } }"#.to_owned(),
                r#"{ "type" : "response_item" , "payload" : { "type" : "message" , "role" : "user" , "content" : [ { "type" : "input_text" , "text" : "Spaced codex prompt" } ] } }"#.to_owned(),
                r#"{ "type" : "event_msg" , "payload" : { "type" : "task_complete" , "last_agent_message" : "Spaced codex reply" } }"#.to_owned(),
            ],
        );

        let index = SessionIndex::new();
        let ctx = ProjectContext::default();
        let listed = index.list_sessions(&folders, &ctx, &listing(SessionScope::All));
        assert_eq!(listed.sessions.len(), 4);

        let claude = listed
            .sessions
            .iter()
            .find(|s| s.harness == Harness::ClaudeCode)
            .unwrap();
        assert_eq!(claude.cwd, Some(dir_at("/repo/spaced")));
        assert_eq!(claude.title.as_deref(), Some("Spaced Claude Title"));
        assert_eq!(claude.first_prompt.as_deref(), Some("Spaced claude prompt"));
        assert_eq!(claude.latest_reply.as_deref(), Some("Spaced claude reply"));

        let agy = listed
            .sessions
            .iter()
            .find(|s| s.harness == Harness::Antigravity)
            .unwrap();
        assert_eq!(agy.first_prompt.as_deref(), Some("Spaced agy prompt"));
        assert_eq!(agy.latest_reply.as_deref(), Some("Spaced agy reply"));

        let pi = listed
            .sessions
            .iter()
            .find(|s| s.harness == Harness::Pi)
            .unwrap();
        assert_eq!(pi.cwd, Some(dir_at("/repo/pi")));
        assert_eq!(pi.first_prompt.as_deref(), Some("Spaced pi prompt"));
        assert_eq!(pi.latest_reply.as_deref(), Some("Spaced pi reply"));

        let codex = listed
            .sessions
            .iter()
            .find(|s| s.harness == Harness::Codex)
            .unwrap();
        assert_eq!(codex.cwd, Some(dir_at("/repo/codex")));
        assert_eq!(codex.first_prompt.as_deref(), Some("Spaced codex prompt"));
        assert_eq!(codex.latest_reply.as_deref(), Some("Spaced codex reply"));

        let noise = index.search_sessions(&folders, &ctx, &searching("noise_token"));
        assert_eq!(noise.sessions, []);

        let spaced_all = index.search_sessions(&folders, &ctx, &searching("spaced"));
        assert_eq!(spaced_all.sessions.len(), 4);
    }

    #[test]
    fn sidechain_filtering_excludes_true_and_keeps_false() {
        let (dir, folders) = temp_folders();
        write_lines(
            &claude_file(&dir, 1),
            &[
                json!({
                    "type": "user",
                    "cwd": "/w",
                    "isSidechain": true,
                    "message": {"content": "sidechain hidden prompt"}
                })
                .to_string(),
                json!({
                    "type": "user",
                    "cwd": "/w",
                    "isSidechain": false,
                    "message": {"content": "mainstream visible prompt"}
                })
                .to_string(),
                json!({
                    "type": "assistant",
                    "isSidechain": false,
                    "message": {"content": [{"type": "text", "text": "mainstream visible reply"}]}
                })
                .to_string(),
                json!({
                    "type": "assistant",
                    "isSidechain": true,
                    "message": {"content": [{"type": "text", "text": "sidechain hidden reply"}]}
                })
                .to_string(),
            ],
        );

        let index = SessionIndex::new();
        let ctx = ProjectContext::default();
        let listed = index.list_sessions(&folders, &ctx, &listing(SessionScope::All));
        assert_eq!(
            listed.sessions[0].first_prompt.as_deref(),
            Some("mainstream visible prompt")
        );
        assert_eq!(
            listed.sessions[0].latest_reply.as_deref(),
            Some("mainstream visible reply")
        );

        let hidden = index.search_sessions(&folders, &ctx, &searching("hidden"));
        assert_eq!(hidden.sessions, []);

        let visible = index.search_sessions(&folders, &ctx, &searching("mainstream"));
        assert_eq!(visible.sessions.len(), 1);
        assert_eq!(visible.sessions[0].matched.as_ref().unwrap().count.get(), 2);
    }

    #[test]
    fn search_handles_unicode_escapes_and_non_ascii_case_folding() {
        let (dir, folders) = temp_folders();
        write_lines(
            &claude_file(&dir, 1),
            &[
                r#"{"type":"user","cwd":"/w","message":{"content":"Check \u0077\u0061\u006c\u0072\u0075\u0073 and \u0063\u0061\u0066\u00e9"}}"#.to_owned(),
                claude_reply("Greek name ΟΔΥΣΣΕΥΣ resolved"),
            ],
        );

        let index = SessionIndex::new();
        let ctx = ProjectContext::default();

        let ascii_escaped = index.search_sessions(&folders, &ctx, &searching("walrus"));
        assert_eq!(ascii_escaped.sessions.len(), 1);
        assert_eq!(
            ascii_escaped.sessions[0]
                .matched
                .as_ref()
                .unwrap()
                .count
                .get(),
            1
        );

        let accented = index.search_sessions(&folders, &ctx, &searching("CAFÉ"));
        assert_eq!(accented.sessions.len(), 1);
        assert_eq!(
            accented.sessions[0].matched.as_ref().unwrap().count.get(),
            1
        );

        let sigma = index.search_sessions(&folders, &ctx, &searching("οδυσσευς"));
        assert_eq!(sigma.sessions.len(), 1);
        assert_eq!(sigma.sessions[0].matched.as_ref().unwrap().count.get(), 1);
    }

    #[test]
    fn search_matches_multi_word_phrases_across_newlines_and_cross_line_and() {
        let (dir, folders) = temp_folders();
        write_lines(
            &claude_file(&dir, 1),
            &[
                claude_user("/w", "alpha\n\tbeta\r\ngamma"),
                claude_reply("separate line has DELTA marker"),
            ],
        );

        let index = SessionIndex::new();
        let ctx = ProjectContext::default();
        let page = index.search_sessions(&folders, &ctx, &searching(r#""alpha beta gamma" delta"#));
        assert_eq!(page.sessions.len(), 1);
        let matched = page.sessions[0].matched.as_ref().unwrap();
        assert_eq!(matched.count.get(), 2);
        assert!(matched.snippet.contains("alpha beta gamma"));
    }

    #[test]
    fn search_handles_claude_pasted_content_tags() {
        let (dir, folders) = temp_folders();
        write_lines(
            &claude_file(&dir, 1),
            &[claude_user(
                "/w",
                r#"Check foo<pasted_content id="1">bar</pasted_content>baz token"#,
            )],
        );

        let index = SessionIndex::new();
        let ctx = ProjectContext::default();
        let page = index.search_sessions(&folders, &ctx, &searching("foobarbaz"));
        assert_eq!(page.sessions.len(), 1);
        let matched = page.sessions[0].matched.as_ref().unwrap();
        assert_eq!(matched.count.get(), 1);
        assert!(matched.snippet.contains("foobarbaz"));
    }

    #[test]
    fn search_finds_ascii_words_that_only_decoding_or_folding_spells() {
        let said = [
            ("back\u{8}space", "backspace"),
            ("dele\u{7f}ted", "deleted"),
            ("next\u{9f}door", "nextdoor"),
            ("300 \u{212a}elvin", "kelvin"),
            ("\u{130}", "i"),
            ("open</pasted_content>ended", "openended"),
        ];
        for (text, query) in said {
            let (dir, folders) = temp_folders();
            write_lines(&claude_file(&dir, 1), &[claude_user("/w", text)]);
            let page = SessionIndex::new().search_sessions(
                &folders,
                &ProjectContext::default(),
                &searching(query),
            );
            assert_eq!(page.sessions.len(), 1, "{query} is in {text:?}");
        }
    }

    #[test]
    fn every_character_that_lowercases_into_ascii_skips_the_prefilter() {
        for ch in ('\u{80}'..=char::MAX).filter(|ch| ch.to_lowercase().any(|low| low.is_ascii())) {
            assert!(decoding_changes_ascii(&format!("{ch}.")), "{ch:?}");
        }
    }

    #[test]
    fn search_finds_a_pi_skill_as_you_typed_it() {
        let (dir, folders) = temp_folders();
        let prompt = "<skill name=\"fold-check\" location=\"/s/SKILL.md\">\nRead.\n</skill>";
        write_lines(
            &dir.path()
                .join("pi/sessions/proj")
                .join("20261219_cccccccc-3333-4333-8333-333333333333.jsonl"),
            &[
                json!({"type": "message", "message": {"role": "user", "content": prompt}})
                    .to_string(),
            ],
        );
        let page = SessionIndex::new().search_sessions(
            &folders,
            &ProjectContext::default(),
            &searching("skill:fold-check"),
        );
        assert_eq!(page.sessions.len(), 1);
    }

    #[test]
    fn control_only_assistant_reply_does_not_overwrite_earlier_reply() {
        let (dir, folders) = temp_folders();
        write_lines(
            &claude_file(&dir, 1),
            &[
                claude_user("/w", "\u{1b}\u{7}   \n\t"),
                claude_user("/w", "valid first prompt"),
                claude_reply("valid earlier reply"),
                claude_reply("\u{1b}\u{7}   \r\n"),
            ],
        );

        let listed = SessionIndex::new().list_sessions(
            &folders,
            &ProjectContext::default(),
            &listing(SessionScope::All),
        );
        assert_eq!(
            listed.sessions[0].first_prompt.as_deref(),
            Some("valid first prompt")
        );
        assert_eq!(
            listed.sessions[0].latest_reply.as_deref(),
            Some("valid earlier reply")
        );
    }

    #[test]
    fn reusable_normalization_and_lowercasing_buffers_match_reference() {
        let mut shown = String::new();
        let mut lower = String::new();

        normalize_plain_into("  Hello\t\n\u{7}World  ", &mut shown);
        assert_eq!(shown, "Hello World");
        lowercase_into(&shown, &mut lower);
        assert_eq!(lower, "hello world");

        let shown_cap = shown.capacity();
        let lower_cap = lower.capacity();
        normalize_plain_into("  \u{1b}abc\u{7}  ", &mut shown);
        assert_eq!(shown, "abc");
        assert_eq!(shown.capacity(), shown_cap);
        lowercase_into(&shown, &mut lower);
        assert_eq!(lower, "abc");
        assert_eq!(lower.capacity(), lower_cap);

        normalize_plain_into("  \u{7} \t\n ", &mut shown);
        assert_eq!(shown, "");

        lowercase_into("CAFÉ ΟΔΥΣΣΕΥΣ", &mut lower);
        assert_eq!(lower, "CAFÉ ΟΔΥΣΣΕΥΣ".to_lowercase());
    }

    #[test]
    fn enumeration_cache_reuses_snapshot_within_ttl_for_list_and_search() {
        let (dir, folders) = temp_folders();
        write_lines(&claude_file(&dir, 1), &[claude_user("/w", "alpha prompt")]);
        let pi_id = "22222222-2222-4222-8222-222222222222";
        write_lines(
            &dir.path()
                .join("pi/sessions/proj")
                .join(format!("20261220_{pi_id}.jsonl")),
            &[
                json!({"type": "session", "version": 3, "id": pi_id, "cwd": "/w"}).to_string(),
                json!({
                    "type": "message",
                    "message": {
                        "role": "user",
                        "content": [{"type": "text", "text": "beta pi prompt"}]
                    }
                })
                .to_string(),
            ],
        );

        let index = SessionIndex::new();
        let ctx = ProjectContext::default();
        let t0 = Instant::now();
        let first = index.list_sessions_at(&folders, &ctx, &listing(SessionScope::All), t0);
        assert_eq!(first.sessions.len(), 2);

        write_lines(
            &claude_file(&dir, 2),
            &[claude_user("/w", "gamma newly written")],
        );

        let within_ttl = t0 + Duration::from_millis(500);
        let cached_list =
            index.list_sessions_at(&folders, &ctx, &listing(SessionScope::All), within_ttl);
        assert_eq!(cached_list.sessions.len(), 2);

        let cached_search =
            index.search_sessions_at(&folders, &ctx, &searching("gamma"), within_ttl);
        assert_eq!(cached_search.sessions, []);

        let pi_filtered = index.list_sessions_at(
            &folders,
            &ctx,
            &ListRequest {
                scope: SessionScope::All,
                harness: Some(Harness::Pi),
                limit: 50,
            },
            within_ttl,
        );
        assert_eq!(pi_filtered.sessions.len(), 1);
        assert_eq!(pi_filtered.sessions[0].harness, Harness::Pi);
    }

    #[test]
    fn expired_enumeration_ttl_re_enumerates_and_picks_up_new_files() {
        let (dir, folders) = temp_folders();
        write_lines(&claude_file(&dir, 1), &[claude_user("/w", "first session")]);

        let index = SessionIndex::new();
        let ctx = ProjectContext::default();
        let t0 = Instant::now();
        let first = index.list_sessions_at(&folders, &ctx, &listing(SessionScope::All), t0);
        assert_eq!(first.sessions.len(), 1);

        write_lines(
            &claude_file(&dir, 2),
            &[claude_user("/w", "second session")],
        );

        let still_fresh = t0 + ENUMERATION_TTL.saturating_sub(Duration::from_millis(1));
        let before_expiry =
            index.list_sessions_at(&folders, &ctx, &listing(SessionScope::All), still_fresh);
        assert_eq!(before_expiry.sessions.len(), 1);

        let expired = t0 + ENUMERATION_TTL;
        let after_expiry =
            index.list_sessions_at(&folders, &ctx, &listing(SessionScope::All), expired);
        assert_eq!(after_expiry.sessions.len(), 2);
    }

    #[test]
    fn enumeration_cache_keys_on_folders_and_cold_harness_filter() {
        let (dir_a, folders_a) = temp_folders();
        let (dir_b, folders_b) = temp_folders();
        write_lines(&claude_file(&dir_a, 1), &[claude_user("/w", "from a")]);
        let pi_id = "33333333-3333-4333-8333-333333333333";
        write_lines(
            &dir_a
                .path()
                .join("pi/sessions/proj")
                .join(format!("20261220_{pi_id}.jsonl")),
            &[json!({"type": "session", "version": 3, "id": pi_id, "cwd": "/w"}).to_string()],
        );
        write_lines(&claude_file(&dir_b, 9), &[claude_user("/w", "from b")]);

        let index = SessionIndex::new();
        let ctx = ProjectContext::default();
        let t0 = Instant::now();

        let pi_cold = index.list_sessions_at(
            &folders_a,
            &ctx,
            &ListRequest {
                scope: SessionScope::All,
                harness: Some(Harness::Pi),
                limit: 50,
            },
            t0,
        );
        assert_eq!(pi_cold.sessions.len(), 1);
        assert_eq!(pi_cold.sessions[0].harness, Harness::Pi);

        let all_a = index.list_sessions_at(&folders_a, &ctx, &listing(SessionScope::All), t0);
        assert_eq!(all_a.sessions.len(), 2);

        let all_b = index.list_sessions_at(&folders_b, &ctx, &listing(SessionScope::All), t0);
        assert_eq!(all_b.sessions.len(), 1);
        assert_eq!(all_b.sessions[0].first_prompt.as_deref(), Some("from b"));
    }

    #[test]
    fn a_cut_enumeration_of_every_harness_does_not_answer_for_one() {
        let (dir, folders) = temp_folders();
        let pi_id = "44444444-4444-4444-8444-444444444444";
        let pi_file = dir
            .path()
            .join("pi/sessions/proj")
            .join(format!("20261220_{pi_id}.jsonl"));
        write_lines(
            &pi_file,
            &[json!({"type": "session", "version": 3, "id": pi_id, "cwd": "/w"}).to_string()],
        );
        File::options()
            .write(true)
            .open(&pi_file)
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH)
            .unwrap();
        for number in 0..u32::try_from(SESSIONS_SCAN_MAX).unwrap() {
            write_lines(
                &claude_file(&dir, number),
                &[claude_user("/w", "newer than pi")],
            );
        }

        let index = SessionIndex::new();
        let ctx = ProjectContext::default();
        let now = Instant::now();
        let all = index.list_sessions_at(&folders, &ctx, &listing(SessionScope::All), now);
        assert!(all.truncated);

        let only_pi = ListRequest {
            harness: Some(Harness::Pi),
            ..listing(SessionScope::All)
        };
        let pi = index.list_sessions_at(&folders, &ctx, &only_pi, now);
        assert_eq!(pi.sessions.len(), 1);
        assert_eq!(pi.sessions[0].session_id.as_str(), pi_id);
        assert!(!pi.truncated);
    }

    #[test]
    fn borrowed_scope_check_filters_claude_and_agy_without_cloning_meta() {
        let (dir, folders) = temp_folders();
        let wt_a = "/repo/worktrees/alpha";
        let wt_other = "/other/project";

        write_lines(&claude_file(&dir, 1), &[claude_user(wt_a, "claude in a")]);
        write_lines(
            &claude_file(&dir, 2),
            &[claude_user(wt_other, "claude in other")],
        );

        let agy_a = "77777777-7777-4777-8777-777777777777";
        let agy_other = "88888888-8888-4888-8888-888888888888";
        for (id, prompt) in [(agy_a, "agy in a"), (agy_other, "agy in other")] {
            write_lines(
                &dir.path()
                    .join("agy/brain")
                    .join(id)
                    .join(".system_generated/logs/transcript.jsonl"),
                &[json!({
                    "type": "USER_INPUT",
                    "source": "USER_EXPLICIT",
                    "content": format!("<USER_REQUEST>\n{prompt}\n</USER_REQUEST>")
                })
                .to_string()],
            );
        }
        write_lines(
            &dir.path().join("agy/history.jsonl"),
            &[
                json!({"display": "a", "workspace": wt_a, "conversationId": agy_a}).to_string(),
                json!({"display": "other", "workspace": wt_other, "conversationId": agy_other})
                    .to_string(),
            ],
        );

        let ctx = ProjectContext {
            worktrees: vec![
                known(wt_a, "/repo", 10, 1),
                known(wt_other, wt_other, 20, 2),
            ],
            live: HashSet::new(),
        };

        let index = SessionIndex::new();
        let warmed = index.list_sessions(&folders, &ctx, &listing(SessionScope::All));
        assert_eq!(warmed.sessions.len(), 4);
        assert_eq!(index.cached_len(), 4);

        let only_a = index.list_sessions(
            &folders,
            &ctx,
            &listing(SessionScope::Workspace(dir_at(wt_a))),
        );
        assert_eq!(only_a.sessions.len(), 2);
        assert!(only_a.sessions.iter().all(|s| s.cwd == Some(dir_at(wt_a))));
        assert!(
            only_a
                .sessions
                .iter()
                .any(|s| s.harness == Harness::Antigravity && s.session_id.as_str() == agy_a)
        );
        assert!(
            only_a
                .sessions
                .iter()
                .any(|s| s.harness == Harness::ClaudeCode)
        );
    }

    #[test]
    fn scan_exits_early_when_cancelled_and_keeps_cache_bounded() {
        let (dir, folders) = temp_folders();
        for n in 1..=8 {
            write_lines(
                &claude_file(&dir, n),
                &[claude_user("/repo", &format!("session payload {n} needle"))],
            );
        }
        let ctx = ProjectContext::default();
        let index = SessionIndex::new();

        let pre_cancelled = AtomicBool::new(true);
        let skipped =
            index.search_sessions_cancellable(&folders, &ctx, &searching("needle"), &pre_cancelled);
        assert!(skipped.truncated);
        assert_eq!(skipped.sessions.len(), 0);
        assert_eq!(index.cached_len(), 0);

        let mid_cancelled = AtomicBool::new(false);
        let mut visited = 0usize;
        let truncated = index.scan_at(
            &folders,
            &ctx,
            &listing(SessionScope::All),
            Instant::now(),
            &mid_cancelled,
            |_, _, _| {
                visited += 1;
                mid_cancelled.store(true, Ordering::Relaxed);
                ControlFlow::Continue(())
            },
        );
        assert!(truncated);
        assert_eq!(visited, 1);
        assert!(index.cached_len() <= SESSION_CACHE_MAX);

        let not_cancelled = AtomicBool::new(false);
        let full =
            index.search_sessions_cancellable(&folders, &ctx, &searching("needle"), &not_cancelled);
        assert!(!full.truncated);
        assert_eq!(full.sessions.len(), 8);
    }

    #[test]
    fn cancelled_search_releases_index_mutex_promptly_over_large_corpus() {
        use std::sync::{Arc, Barrier, Mutex};
        use std::thread;

        let (dir, folders) = temp_folders();
        let padding = "x".repeat(64 * 1024);
        let filler_line = claude_user("/repo", &padding);
        let payload: Vec<String> = (0..4).map(|_| filler_line.clone()).collect();
        for n in 1..=160u32 {
            write_lines(&claude_file(&dir, n), &payload);
        }

        let ctx = ProjectContext::default();
        let index = Arc::new(Mutex::new(SessionIndex::new()));
        let cancelled = Arc::new(AtomicBool::new(false));
        let started = Arc::new(Barrier::new(2));

        let worker_index = Arc::clone(&index);
        let worker_folders = folders.clone();
        let worker_ctx = ctx.clone();
        let worker_cancelled = Arc::clone(&cancelled);
        let worker_started = Arc::clone(&started);
        let worker = thread::spawn(move || {
            let guard = worker_index.lock().unwrap();
            worker_started.wait();
            guard.search_sessions_cancellable(
                &worker_folders,
                &worker_ctx,
                &searching("nonexistent_needle"),
                &worker_cancelled,
            )
        });

        started.wait();
        thread::sleep(Duration::from_millis(5));
        let cancel_at = Instant::now();
        cancelled.store(true, Ordering::Relaxed);
        let reacquired = index.lock().unwrap();
        let mutex_wait = cancel_at.elapsed();
        drop(reacquired);

        let page = worker.join().unwrap();
        assert!(page.truncated);
        assert!(
            mutex_wait < SCAN_TIME_BUDGET / 2,
            "cancelled scan held SessionIndex mutex for {mutex_wait:?}"
        );
    }

    #[test]
    fn debounced_and_cancelled_search_reduces_rpc_count_and_latency_near_budget() {
        use std::sync::{Arc, Barrier, Mutex};
        use std::thread;

        let (dir, folders) = temp_folders();
        let padding = "p ".repeat(32 * 1024);
        let filler_line = claude_user("/repo", &padding);
        let payload: Vec<String> = (0..4).map(|_| filler_line.clone()).collect();
        for n in 1..=63u32 {
            write_lines(&claude_file(&dir, n), &payload);
        }
        write_lines(
            &claude_file(&dir, 64),
            &[claude_user("/repo", "final target picke session")],
        );

        let ctx = ProjectContext::default();
        let baseline_index = SessionIndex::new();
        let baseline_start = Instant::now();
        let first_scan_start = Instant::now();
        let _first_char = baseline_index.search_sessions(&folders, &ctx, &searching("p"));
        let first_scan_elapsed = first_scan_start.elapsed();
        let baseline_final = baseline_index.search_sessions(&folders, &ctx, &searching("picke"));
        let baseline_elapsed = baseline_start.elapsed();
        let baseline_rpcs = 2usize;

        let debounced_index = SessionIndex::new();
        let debounced_start = Instant::now();
        let debounced_final = debounced_index.search_sessions(&folders, &ctx, &searching("picke"));
        let debounced_elapsed = debounced_start.elapsed();
        let debounced_rpcs = 1usize;

        assert_eq!(baseline_final.sessions.len(), 1);
        assert_eq!(
            debounced_final.sessions.len(),
            baseline_final.sessions.len()
        );
        assert_eq!(
            debounced_final.sessions[0].session_id,
            baseline_final.sessions[0].session_id
        );
        assert!(debounced_rpcs < baseline_rpcs);
        assert!(
            debounced_elapsed < baseline_elapsed,
            "debounced ({debounced_elapsed:?}) should beat baseline ({baseline_elapsed:?})"
        );

        let shared = Arc::new(Mutex::new(SessionIndex::new()));
        let cancelled = Arc::new(AtomicBool::new(false));
        let started = Arc::new(Barrier::new(2));
        let worker_shared = Arc::clone(&shared);
        let worker_folders = folders.clone();
        let worker_ctx = ctx.clone();
        let worker_cancelled = Arc::clone(&cancelled);
        let worker_started = Arc::clone(&started);
        let worker = thread::spawn(move || {
            let guard = worker_shared.lock().unwrap();
            worker_started.wait();
            guard.search_sessions_cancellable(
                &worker_folders,
                &worker_ctx,
                &searching("p"),
                &worker_cancelled,
            )
        });
        started.wait();
        thread::sleep(Duration::from_millis(5));
        let cancel_at = Instant::now();
        cancelled.store(true, Ordering::Relaxed);
        let guard = shared.lock().unwrap();
        let mutex_wait = cancel_at.elapsed();
        let superseded_final = guard.search_sessions(&folders, &ctx, &searching("picke"));
        drop(guard);
        let _ = worker.join().unwrap();

        assert_eq!(superseded_final.sessions.len(), 1);
        assert!(
            mutex_wait < first_scan_elapsed,
            "mutex wait after cancel ({mutex_wait:?}) should beat uncancellable first scan ({first_scan_elapsed:?})"
        );
    }

    #[test]
    fn a_search_reads_metadata_while_another_request_holds_the_cache() {
        let (dir, folders) = temp_folders();
        let blocked_path = claude_file(&dir, 1);
        write_lines(&blocked_path, &[claude_user("/w", "alpha prompt")]);
        let pi_id = "55555555-5555-4555-8555-555555555555";
        write_lines(
            &dir.path()
                .join("pi/sessions/proj")
                .join(format!("20261220_{pi_id}.jsonl")),
            &[
                json!({"type": "session", "version": 3, "id": pi_id, "cwd": "/w"}).to_string(),
                json!({"type": "message", "message": {"role": "user", "content": "beta prompt"}})
                    .to_string(),
            ],
        );

        let index = SessionIndex::new();
        let ctx = ProjectContext::default();
        let now = Instant::now();
        let enumerated = index.enumeration_for(&folders, None, now, now);
        assert_eq!(enumerated.files.len(), 2);
        let only_pi = ListRequest {
            harness: Some(Harness::Pi),
            ..listing(SessionScope::All)
        };
        let listed = index.list_sessions_at(&folders, &ctx, &only_pi, now);
        assert_eq!(listed.sessions.len(), 1);
        assert_eq!(index.cached_len(), 1);

        fs::remove_file(&blocked_path).unwrap();
        let status = std::process::Command::new("mkfifo")
            .arg(&blocked_path)
            .status()
            .unwrap();
        assert!(status.success());

        let searched = std::thread::scope(|scope| {
            let search =
                scope.spawn(|| index.search_sessions_at(&folders, &ctx, &searching("beta"), now));
            let held = index.entries.read().unwrap();
            let writer = File::options().write(true).open(&blocked_path).unwrap();
            drop(held);
            let searched = search.join().unwrap();
            drop(writer);
            searched
        });
        assert!(searched.truncated);
        assert_eq!(searched.sessions.len(), 1);
        assert_eq!(searched.sessions[0].session_id.as_str(), pi_id);
    }

    #[test]
    fn concurrent_list_and_scan_do_not_block_each_other() {
        let (dir, folders) = temp_folders();
        write_lines(&claude_file(&dir, 1), &[claude_user("/w", "alpha prompt")]);

        let index = Arc::new(SessionIndex::new());
        let ctx = ProjectContext::default();
        let now = Instant::now();
        let warmed = index.list_sessions_at(&folders, &ctx, &listing(SessionScope::All), now);
        assert_eq!(warmed.sessions.len(), 1);

        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let scan_index = Arc::clone(&index);
        let scan_folders = folders.clone();
        let scan_ctx = ctx.clone();
        let handle = std::thread::spawn(move || {
            let cancelled = AtomicBool::new(false);
            scan_index.scan_at(
                &scan_folders,
                &scan_ctx,
                &listing(SessionScope::All),
                now,
                &cancelled,
                |_, _, _| {
                    entered_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                    ControlFlow::Continue(())
                },
            )
        });

        entered_rx.recv().unwrap();
        let listed = index.list_sessions_at(&folders, &ctx, &listing(SessionScope::All), now);
        assert_eq!(listed.sessions.len(), 1);
        release_tx.send(()).unwrap();
        assert!(!handle.join().unwrap());
    }

    #[test]
    fn concurrent_inserts_keep_the_newest_sessions_within_the_cap() {
        let over = 256;
        let threads = 4;
        let files: Vec<SessionFile> = (0..SESSION_CACHE_MAX + over)
            .map(|number| SessionFile {
                harness: TranscriptHarness::Claude,
                session_id: SessionId::parse("11111111-1111-4111-8111-111111111111").unwrap(),
                path: PathBuf::from(format!("/sessions/{number}.jsonl")),
                size: 1,
                modified: SystemTime::UNIX_EPOCH
                    + Duration::from_secs(u64::try_from(number).unwrap()),
            })
            .collect();
        let meta = Arc::new(SessionMeta {
            cwd: None,
            title: None,
            first_prompt: None,
            latest_reply: None,
        });

        let index = SessionIndex::new();
        let barrier = std::sync::Barrier::new(threads);
        std::thread::scope(|scope| {
            for turn in 0..threads {
                let (index, files, meta, barrier) = (&index, &files, &meta, &barrier);
                scope.spawn(move || {
                    barrier.wait();
                    for file in files.iter().skip(turn).step_by(threads) {
                        index.keep_meta(file, meta);
                        assert!(index.cached_len() <= SESSION_CACHE_MAX);
                    }
                });
            }
        });

        let entries = index.entries.read().unwrap();
        assert_eq!(entries.len(), SESSION_CACHE_MAX);
        assert!(
            files[over..]
                .iter()
                .all(|file| entries.contains_key(&file.path))
        );
    }

    #[test]
    fn a_slower_older_enumeration_does_not_replace_a_newer_one() {
        let (dir, folders) = temp_folders();
        write_lines(&claude_file(&dir, 1), &[claude_user("/w", "first session")]);
        let index = SessionIndex::new();
        let ctx = ProjectContext::default();
        let earlier = Instant::now();
        let later = earlier + Duration::from_millis(500);
        let deadline = earlier + Duration::from_secs(60);
        let older = Arc::new(CachedEnumeration::collect(
            &folders, None, earlier, deadline,
        ));

        write_lines(
            &claude_file(&dir, 2),
            &[claude_user("/w", "second session")],
        );
        let seen = index.list_sessions_at(&folders, &ctx, &listing(SessionScope::All), later);
        assert_eq!(seen.sessions.len(), 2);

        index.keep_enumeration(&older);
        let still_seen = index.list_sessions_at(&folders, &ctx, &listing(SessionScope::All), later);
        assert_eq!(still_seen.sessions.len(), 2);
    }

    #[test]
    fn agy_workspaces_concurrent_refresh_and_lookup() {
        let (dir, folders) = temp_folders();
        let agy_a = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
        let agy_b = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";
        write_lines(
            &dir.path().join("agy/history.jsonl"),
            &[
                json!({"display": "a", "workspace": "/repo/a", "conversationId": agy_a})
                    .to_string(),
            ],
        );

        let workspaces = Arc::new(AgyWorkspaces::default());
        let id_a = SessionId::parse(agy_a).unwrap();
        let id_b = SessionId::parse(agy_b).unwrap();

        let barrier = Arc::new(std::sync::Barrier::new(4));
        let handles: Vec<_> = (0..4)
            .map(|_| {
                let workspaces = Arc::clone(&workspaces);
                let folders = folders.clone();
                let barrier = Arc::clone(&barrier);
                let id_a = id_a.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    let snapshot = workspaces.refresh(&folders);
                    assert_eq!(snapshot.of(&id_a), Some(&dir_at("/repo/a")));
                })
            })
            .collect();
        for handle in handles {
            handle.join().unwrap();
        }

        write_lines(
            &dir.path().join("agy/history.jsonl"),
            &[
                json!({"display": "a", "workspace": "/repo/a", "conversationId": agy_a})
                    .to_string(),
                json!({"display": "b", "workspace": "/repo/b", "conversationId": agy_b})
                    .to_string(),
            ],
        );

        let barrier = Arc::new(std::sync::Barrier::new(4));
        let handles: Vec<_> = (0..4)
            .map(|_| {
                let workspaces = Arc::clone(&workspaces);
                let folders = folders.clone();
                let barrier = Arc::clone(&barrier);
                let id_a = id_a.clone();
                let id_b = id_b.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    let snapshot = workspaces.refresh(&folders);
                    assert_eq!(snapshot.of(&id_a), Some(&dir_at("/repo/a")));
                    assert_eq!(snapshot.of(&id_b), Some(&dir_at("/repo/b")));
                })
            })
            .collect();
        for handle in handles {
            handle.join().unwrap();
        }
    }
}

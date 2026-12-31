use std::collections::{BTreeMap, HashSet};
use std::env;
use std::fs::{self, File};
use std::io::{self, ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use lune_domain::agent::Harness;
use lune_domain::projects::Dir;
use serde::Deserialize;

use crate::{log, program};

const LIMIT: Duration = Duration::from_secs(15);

const CLAUDE_PLUGIN_DEPTH: usize = 6;

const CLAUDE_PLUGINS_MAX: usize = 256;

const CLAUDE_PLUGIN_KEEPS_MAX: usize = 64;

const CLAUDE_PLUGIN_DIRS_MAX: usize = 512;

const CLAUDE_DIR_ENTRIES_MAX: usize = 4096;

const CLAUDE_SKILL_FILES_MAX: usize = 2048;

const WORKFLOW_LINES: usize = 64;

const CLAUDE_CACHE_TTL: Duration = Duration::from_secs(30);

const CLAUDE_CACHE_ENTRIES_MAX: usize = 64;

const CLAUDE_CACHE_WAITS_MAX: usize = 64;

const _: () = assert!(CLAUDE_PLUGIN_DEPTH > 0);
const _: () = assert!(CLAUDE_PLUGINS_MAX > 0);
const _: () = assert!(CLAUDE_PLUGIN_KEEPS_MAX > 0);
const _: () = assert!(CLAUDE_PLUGIN_DIRS_MAX > 0);
const _: () = assert!(CLAUDE_DIR_ENTRIES_MAX > 0);
const _: () = assert!(CLAUDE_SKILL_FILES_MAX > 0);
const _: () = assert!(!CLAUDE_CACHE_TTL.is_zero());
const _: () = assert!(CLAUDE_CACHE_ENTRIES_MAX > 0);
const _: () = assert!(CLAUDE_CACHE_WAITS_MAX > 0);

const MANIFEST: &str = ".claude-plugin/plugin.json";

pub const DESCRIPTION_CHARS: usize = 500;

#[must_use]
pub fn clean_description(description: &str) -> String {
    let shown = |c: char| if c.is_control() { ' ' } else { c };
    description
        .chars()
        .map(shown)
        .take(DESCRIPTION_CHARS)
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Skill {
    pub name: Name,
    pub description: String,
    pub runs: Runs,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Runs {
    ForAnyone,
    OnlyForYou,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Name(String);

impl Name {
    #[must_use]
    pub fn new(name: String) -> Option<Self> {
        let spaced = |c: char| c.is_whitespace() || c.is_control();
        (!name.is_empty() && !name.contains(spaced)).then_some(Name(name))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    #[must_use]
    pub fn as_name(&self) -> NameRef<'_> {
        NameRef(&self.0)
    }
}

impl std::fmt::Display for Name {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NameRef<'a>(&'a str);

impl<'a> NameRef<'a> {
    #[must_use]
    pub fn new(name: &'a str) -> Option<Self> {
        let spaced = |c: char| c.is_whitespace() || c.is_control();
        (!name.is_empty() && !name.contains(spaced)).then_some(NameRef(name))
    }

    #[must_use]
    pub const fn from_static(name: &'static str) -> NameRef<'static> {
        let bytes = name.as_bytes();
        assert!(!bytes.is_empty(), "a static skill name is non-empty");
        let mut at = 0;
        while at < bytes.len() {
            let byte = bytes[at];
            assert!(
                byte >= b'!' && byte <= b'~',
                "a static skill name is printable ASCII without whitespace"
            );
            at += 1;
        }
        NameRef(name)
    }

    #[must_use]
    pub const fn as_str(self) -> &'a str {
        self.0
    }
}

impl std::fmt::Display for NameRef<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

fn env_dir(name: &str) -> Option<PathBuf> {
    env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

pub(crate) fn found_in(cwd: &Dir, harness: Harness) -> Vec<Skill> {
    match harness {
        Harness::ClaudeCode => claude_found_at(cwd.as_path()),
        Harness::Pi => {
            let home = env_dir("HOME");
            let agent =
                env_dir("PI_CODING_AGENT_DIR").or_else(|| Some(home.as_ref()?.join(PI_AGENT)));
            pi_found(cwd.as_path(), home.as_deref(), agent.as_deref())
        }
        Harness::Antigravity => {
            let home = env_dir("HOME");
            agy_found(cwd.as_path(), home.as_deref())
        }
        Harness::Codex => {
            let home = env_dir("HOME");
            let codex = crate::codex::folder();
            codex_found(cwd.as_path(), home.as_deref(), codex.as_deref())
        }
    }
}

fn claude_config_dir(config: Option<PathBuf>, home: Option<PathBuf>) -> Option<PathBuf> {
    config.or_else(|| home.map(|home| home.join(".claude")))
}

fn claude_plugins(dir: &Path) -> String {
    claude_plugins_with("claude", dir)
}

fn claude_plugins_with(program: &str, dir: &Path) -> String {
    let mut command = Command::new(program);
    command.args(["plugin", "list", "--json"]).current_dir(dir);
    let Ok(ran) = program::run_alone(&mut command, LIMIT) else {
        return String::new();
    };
    let Ok(stdout) = ran.answer() else {
        return String::new();
    };
    String::from_utf8_lossy(&stdout).into_owned()
}

fn canonical_dir(path: &Path) -> Option<PathBuf> {
    let dir = fs::canonicalize(path).ok()?;
    dir.is_dir().then_some(dir)
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct ClaudeCacheKey {
    dir: PathBuf,
    config: Option<PathBuf>,
}

impl ClaudeCacheKey {
    fn new(dir: PathBuf, config: Option<PathBuf>) -> Self {
        assert!(dir.is_absolute(), "a cache key dir is absolute");
        if let Some(config) = &config {
            assert!(config.is_absolute(), "a cache key config is absolute");
        }
        Self { dir, config }
    }
}

struct ClaudeCacheEntry {
    skills: Arc<[Skill]>,
    fetched_at: Instant,
}

enum FlightState {
    Loading,
    Loaded(Arc<[Skill]>),
    Aborted,
}

struct ClaudeFlight {
    state: Mutex<FlightState>,
    ready: Condvar,
}

impl ClaudeFlight {
    fn new() -> Self {
        Self {
            state: Mutex::new(FlightState::Loading),
            ready: Condvar::new(),
        }
    }

    fn wait(&self) -> Option<Arc<[Skill]>> {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let state = self
            .ready
            .wait_while(state, |flight| matches!(flight, FlightState::Loading))
            .unwrap_or_else(PoisonError::into_inner);
        match &*state {
            FlightState::Loaded(skills) => Some(Arc::clone(skills)),
            FlightState::Aborted => None,
            FlightState::Loading => unreachable!("wait_while exits only once flight resolves"),
        }
    }

    fn resolve(&self, next: FlightState) {
        assert!(
            !matches!(next, FlightState::Loading),
            "a flight resolves to a terminal state"
        );
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        assert!(
            matches!(*state, FlightState::Loading),
            "a flight resolves once"
        );
        *state = next;
        self.ready.notify_all();
    }
}

struct ClaudeCacheState {
    entries: BTreeMap<ClaudeCacheKey, ClaudeCacheEntry>,
    in_flight: BTreeMap<ClaudeCacheKey, Arc<ClaudeFlight>>,
}

struct ClaudeCache {
    ttl: Duration,
    max_entries: usize,
    state: Mutex<ClaudeCacheState>,
}

enum LookupOutcome {
    Hit(Arc<[Skill]>),
    Join(Arc<ClaudeFlight>),
    Load(Arc<ClaudeFlight>),
}

struct PendingFlight {
    key: ClaudeCacheKey,
    flight: Arc<ClaudeFlight>,
}

struct FlightGuard<'a> {
    cache: &'a ClaudeCache,
    pending: Option<PendingFlight>,
}

impl FlightGuard<'_> {
    fn complete(mut self, skills: Arc<[Skill]>, completed_at: Instant) {
        let pending = self.pending.take().expect("a flight guard completes once");
        self.cache
            .finish_flight(&pending.key, &pending.flight, &skills, completed_at);
        pending.flight.resolve(FlightState::Loaded(skills));
    }
}

impl Drop for FlightGuard<'_> {
    fn drop(&mut self) {
        let Some(pending) = self.pending.take() else {
            return;
        };
        self.cache.abort_flight(&pending.key, &pending.flight);
        pending.flight.resolve(FlightState::Aborted);
    }
}

impl ClaudeCache {
    const fn new(ttl: Duration, max_entries: usize) -> Self {
        assert!(!ttl.is_zero(), "a cache ttl is non-zero");
        assert!(max_entries > 0, "a cache holds at least one entry");
        Self {
            ttl,
            max_entries,
            state: Mutex::new(ClaudeCacheState {
                entries: BTreeMap::new(),
                in_flight: BTreeMap::new(),
            }),
        }
    }

    fn is_fresh(&self, fetched_at: Instant, now: Instant) -> bool {
        now.saturating_duration_since(fetched_at) < self.ttl
    }

    fn lookup_or_join(&self, key: &ClaudeCacheKey, now: Instant) -> LookupOutcome {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        assert!(state.entries.len() <= self.max_entries);
        if let Some(entry) = state.entries.get(key)
            && self.is_fresh(entry.fetched_at, now)
        {
            return LookupOutcome::Hit(Arc::clone(&entry.skills));
        }
        if let Some(flight) = state.in_flight.get(key) {
            return LookupOutcome::Join(Arc::clone(flight));
        }
        let flight = Arc::new(ClaudeFlight::new());
        let previous = state.in_flight.insert(key.clone(), Arc::clone(&flight));
        assert!(
            previous.is_none(),
            "a new flight does not replace an active one"
        );
        LookupOutcome::Load(flight)
    }

    fn finish_flight(
        &self,
        key: &ClaudeCacheKey,
        flight: &Arc<ClaudeFlight>,
        skills: &Arc<[Skill]>,
        completed_at: Instant,
    ) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        assert!(state.entries.len() <= self.max_entries);
        if !state.entries.contains_key(key) && state.entries.len() >= self.max_entries {
            state
                .entries
                .retain(|_, entry| self.is_fresh(entry.fetched_at, completed_at));
            if state.entries.len() >= self.max_entries
                && let Some(oldest_key) = state
                    .entries
                    .iter()
                    .min_by_key(|(_, entry)| entry.fetched_at)
                    .map(|(entry_key, _)| entry_key.clone())
            {
                let evicted = state.entries.remove(&oldest_key);
                assert!(evicted.is_some(), "the selected oldest entry exists");
            }
            assert!(state.entries.len() < self.max_entries);
        }
        state.entries.insert(
            key.clone(),
            ClaudeCacheEntry {
                skills: Arc::clone(skills),
                fetched_at: completed_at,
            },
        );
        assert!(state.entries.len() <= self.max_entries);
        let removed = state.in_flight.remove(key);
        assert!(
            removed.is_some_and(|existing| Arc::ptr_eq(&existing, flight)),
            "finishing flight matches the registered in-flight slot"
        );
    }

    fn abort_flight(&self, key: &ClaudeCacheKey, flight: &Arc<ClaudeFlight>) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let removed = state.in_flight.remove(key);
        assert!(
            removed.is_some_and(|existing| Arc::ptr_eq(&existing, flight)),
            "aborting flight matches the registered in-flight slot"
        );
    }

    fn get_or_load(
        &self,
        key: ClaudeCacheKey,
        now: impl Fn() -> Instant,
        load: impl FnOnce() -> Vec<Skill>,
    ) -> Vec<Skill> {
        for _ in 0..CLAUDE_CACHE_WAITS_MAX {
            match self.lookup_or_join(&key, now()) {
                LookupOutcome::Hit(skills) => return skills.to_vec(),
                LookupOutcome::Join(flight) => {
                    if let Some(skills) = flight.wait() {
                        return skills.to_vec();
                    }
                }
                LookupOutcome::Load(flight) => {
                    let guard = FlightGuard {
                        cache: self,
                        pending: Some(PendingFlight { key, flight }),
                    };
                    let skills: Arc<[Skill]> = Arc::from(load());
                    guard.complete(Arc::clone(&skills), now());
                    return skills.to_vec();
                }
            }
        }
        load()
    }
}

static CLAUDE_CACHE: ClaudeCache = ClaudeCache::new(CLAUDE_CACHE_TTL, CLAUDE_CACHE_ENTRIES_MAX);

fn claude_found_at(cwd: &Path) -> Vec<Skill> {
    let Some(dir) = canonical_dir(cwd) else {
        return Vec::new();
    };
    let config = claude_config_dir(env_dir("CLAUDE_CONFIG_DIR"), env_dir("HOME"));
    let key = ClaudeCacheKey::new(dir.clone(), config.clone());
    CLAUDE_CACHE.get_or_load(key, Instant::now, || {
        let plugins = claude_plugins(&dir);
        claude_found_in_dir(&dir, config.as_deref(), &plugins)
    })
}

fn claude_found_in_dir(dir: &Path, config: Option<&Path>, plugins_json: &str) -> Vec<Skill> {
    let mut found = Vec::new();
    let mut bases = Vec::new();
    let mut seen_bases = HashSet::new();
    let top = dir
        .ancestors()
        .find(|ancestor| ancestor.join(".git").exists());
    for ancestor in dir.ancestors() {
        push_unique_path(&mut bases, &mut seen_bases, ancestor.join(".claude"));
        if Some(ancestor) == top {
            break;
        }
    }
    if let Some(config) = config {
        let config_key = fs::canonicalize(config).unwrap_or_else(|_| config.to_path_buf());
        if seen_bases.insert(config_key) {
            bases.push(config.to_path_buf());
        }
    }
    for base in &bases {
        claude_under(base, &mut found);
    }
    for (root, mut plugin) in plugins_on(plugins_json)
        .into_iter()
        .take(CLAUDE_PLUGINS_MAX)
    {
        let manifest_path = root.join(MANIFEST);
        if manifest_path.is_file()
            && let Ok(manifest) = read_bounded_lossy(&manifest_path)
        {
            plugin.keeps(&manifest);
        }
        let mut skill_paths = Vec::new();
        if root.is_dir()
            && let Ok(real_root) = fs::canonicalize(&root)
        {
            let mut walk = PluginWalk {
                plugin: &plugin,
                visited: HashSet::from([real_root]),
                dirs_visited: 0,
                files: &mut skill_paths,
            };
            claude_plugin_skills(&root, "", 0, &mut walk);
        }
        for file in skill_paths {
            let Ok(rel) = file.strip_prefix(&root) else {
                continue;
            };
            let Some(rel) = rel.to_str() else {
                continue;
            };
            if let Some(name) = plugin.skill_name(rel)
                && let Some(front) = claude_front(&file)
            {
                found.push((name, front));
            }
        }
        for (name, path) in sorted_non_dot_entries(&root.join("commands")) {
            if let Some(stem) = name.strip_suffix(".md")
                && path.is_file()
                && let Some(front) = claude_front(&path)
            {
                found.push((plugin.command_name(stem), front));
            }
        }
    }
    listed(found.into_iter().filter(|(_, front)| front.invocable))
}

fn claude_under(base: &Path, found: &mut Vec<(String, Front)>) {
    for (name, path) in sorted_non_dot_entries(&base.join("skills")) {
        let skill = path.join("SKILL.md");
        if skill.is_file()
            && let Some(front) = claude_front(&skill)
        {
            found.push((name, front));
        }
    }
    for (name, path) in sorted_non_dot_entries(&base.join("commands")) {
        if let Some(stem) = name.strip_suffix(".md")
            && path.is_file()
            && let Some(front) = claude_front(&path)
        {
            found.push((stem.to_owned(), front));
        }
    }
    for (name, path) in sorted_non_dot_entries(&base.join("workflows")) {
        if let Some(stem) = name.strip_suffix(".js")
            && path.is_file()
            && let Some(entry) = claude_workflow(stem, &path)
        {
            found.push(entry);
        }
    }
}

fn sorted_non_dot_entries(dir: &Path) -> Vec<(String, PathBuf)> {
    let Ok(listed) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut entries: Vec<(String, PathBuf)> = listed
        .take(CLAUDE_DIR_ENTRIES_MAX)
        .filter_map(Result::ok)
        .filter_map(|entry| Some((entry.file_name().into_string().ok()?, entry.path())))
        .filter(|(name, _)| !name.starts_with('.'))
        .collect();
    entries.sort();
    entries
}

struct PluginWalk<'a> {
    plugin: &'a Plugin,
    visited: HashSet<PathBuf>,
    dirs_visited: usize,
    files: &'a mut Vec<PathBuf>,
}

fn claude_plugin_skills(dir: &Path, rel: &str, depth: usize, walk: &mut PluginWalk<'_>) {
    if depth >= CLAUDE_PLUGIN_DEPTH || walk.files.len() >= CLAUDE_SKILL_FILES_MAX {
        return;
    }
    let Ok(listed) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<(String, PathBuf)> = listed
        .take(CLAUDE_DIR_ENTRIES_MAX)
        .filter_map(Result::ok)
        .filter_map(|entry| Some((entry.file_name().into_string().ok()?, entry.path())))
        .collect();
    entries.sort();
    for (name, path) in entries {
        if walk.files.len() >= CLAUDE_SKILL_FILES_MAX {
            break;
        }
        if name == "node_modules" || name == ".git" {
            continue;
        }
        if name == "SKILL.md" && depth > 0 && path.is_file() {
            walk.files.push(path);
        } else if depth + 1 < CLAUDE_PLUGIN_DEPTH && walk.dirs_visited < CLAUDE_PLUGIN_DIRS_MAX {
            let child_rel = if rel.is_empty() {
                name
            } else {
                format!("{rel}/{name}")
            };
            if walk.plugin.may_contain_kept(rel, &child_rel)
                && path.is_dir()
                && let Ok(real) = fs::canonicalize(&path)
                && walk.visited.insert(real.clone())
            {
                walk.dirs_visited += 1;
                claude_plugin_skills(&path, &child_rel, depth + 1, walk);
                walk.visited.remove(&real);
            }
        }
    }
}

fn read_bounded_bytes(file: &Path) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(file)?
        .take(FRONT_BYTES)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn read_bounded_lossy(file: &Path) -> io::Result<String> {
    let bytes = read_bounded_bytes(file)?;
    let truncated = u64::try_from(bytes.len()).is_ok_and(|len| len == FRONT_BYTES);
    let valid = match std::str::from_utf8(&bytes) {
        Err(error) if truncated && error.error_len().is_none() => &bytes[..error.valid_up_to()],
        Ok(_) | Err(_) => &bytes[..],
    };
    Ok(String::from_utf8_lossy(valid).into_owned())
}

fn claude_front(file: &Path) -> Option<Front> {
    let text = read_bounded_lossy(file).ok()?;
    Some(match frontmatter_lines(&text) {
        Some(front) => Front::read(&front),
        None => Front::default(),
    })
}

fn claude_workflow(stem: &str, file: &Path) -> Option<(String, Front)> {
    let text = read_bounded_lossy(file).ok()?;
    let mut lines = Vec::new();
    for line in text.lines().take(WORKFLOW_LINES) {
        lines.push(line);
        if line.starts_with('}') {
            break;
        }
    }
    let head = lines.join("\n");
    let name = meta(&head, "name").unwrap_or_else(|| stem.to_owned());
    let description = meta(&head, "description").unwrap_or_default();
    Some((
        name,
        Front {
            name: None,
            description,
            invocable: true,
            runs: Runs::ForAnyone,
        },
    ))
}

fn listed(found: impl Iterator<Item = (String, Front)>) -> Vec<Skill> {
    let mut seen = HashSet::new();
    let mut skills = Vec::new();
    for (name, front) in found {
        let Some(name) = Name::new(name) else {
            continue;
        };
        if seen.insert(name.clone()) {
            skills.push(Skill {
                name,
                description: clean_description(&front.description),
                runs: front.runs,
            });
        }
    }
    skills.sort_by(|a, b| a.name.cmp(&b.name));
    skills
}

const PI_AGENT: &str = ".pi/agent";

const PI_DEPTH: usize = 6;

const FRONT_BYTES: u64 = 64 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kept {
    Pi,
    Agents,
}

fn pi_found(cwd: &Path, home: Option<&Path>, agent: Option<&Path>) -> Vec<Skill> {
    let ours = home.map(|home| home.join(".agents").join("skills"));
    let mut places = vec![(cwd.join(".pi").join("skills"), Kept::Pi)];
    let top = cwd.ancestors().find(|dir| dir.join(".git").exists());
    for dir in cwd.ancestors() {
        let skills = dir.join(".agents").join("skills");
        if Some(&skills) != ours.as_ref() {
            places.push((skills, Kept::Agents));
        }
        if Some(dir) == top {
            break;
        }
    }
    places.extend(agent.map(|agent| (agent.join("skills"), Kept::Pi)));
    places.extend(ours.map(|ours| (ours, Kept::Agents)));
    let mut files = Vec::new();
    for (root, kept) in &places {
        skill_files(root, root, *kept, 0, &mut files);
    }
    described(files)
}

fn described(files: Vec<PathBuf>) -> Vec<Skill> {
    let found = files.into_iter().filter_map(|file| {
        let mut front = Front::read(&frontmatter(&file).ok().flatten()?);
        if front.description.trim().is_empty() {
            return None;
        }
        let folder = file.parent()?.file_name()?.to_str()?;
        let name = front.name.take().filter(|name| !name.is_empty());
        Some((name.unwrap_or_else(|| folder.to_owned()), front))
    });
    listed(found)
}

const CODEX_ROOTS: [&str; 2] = [".agents", ".codex"];

fn codex_found(cwd: &Path, home: Option<&Path>, codex: Option<&Path>) -> Vec<Skill> {
    assert!(cwd.is_absolute());
    let mut roots: Vec<PathBuf> = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let top = cwd.ancestors().find(|dir| dir.join(".git").exists());
    for dir in cwd.ancestors() {
        for name in CODEX_ROOTS {
            push_unique_path(&mut roots, &mut seen, dir.join(name).join("skills"));
        }
        if top.is_none() || Some(dir) == top {
            break;
        }
    }
    if let Some(codex) = codex {
        push_unique_path(&mut roots, &mut seen, codex.join("skills"));
    }
    if let Some(home) = home {
        push_unique_path(&mut roots, &mut seen, home.join(".agents").join("skills"));
    }
    let mut files = Vec::new();
    for root in &roots {
        skill_files(root, root, Kept::Agents, 0, &mut files);
    }
    described(files)
}

const AGY_ROOTS: [&str; 4] = [".agents", ".agent", "_agents", "_agent"];

const AGY_PLUGINS_MAX: usize = 256;

const AGY_SKILLS_PER_ROOT_MAX: usize = 512;

const AGY_SKILL_FILES_MAX: usize = 2048;

const AGY_DIR_ENTRIES_MAX: usize = 4096;

const _: () = assert!(AGY_PLUGINS_MAX > 0);
const _: () = assert!(AGY_SKILLS_PER_ROOT_MAX > 0);
const _: () = assert!(AGY_SKILLS_PER_ROOT_MAX <= AGY_SKILL_FILES_MAX);
const _: () = assert!(AGY_SKILLS_PER_ROOT_MAX <= AGY_DIR_ENTRIES_MAX);
const _: () = assert!(AGY_PLUGINS_MAX <= AGY_DIR_ENTRIES_MAX);

fn push_unique_path(paths: &mut Vec<PathBuf>, seen: &mut HashSet<PathBuf>, path: PathBuf) {
    if seen.insert(path.clone()) {
        paths.push(path);
    }
}

fn sorted_dir_entries(
    dir: &Path,
    limit: usize,
    keep: impl Fn(&str, &Path) -> bool,
) -> Vec<(String, PathBuf)> {
    assert!(limit > 0);
    let listed = match fs::read_dir(dir) {
        Ok(listed) => listed,
        Err(error) if error.kind() == ErrorKind::NotFound => return Vec::new(),
        Err(error) => {
            log::say(&format!("skills in {}: {error}", dir.display()));
            return Vec::new();
        }
    };
    let mut entries = Vec::new();
    for (seen, entry) in listed.enumerate() {
        if seen >= AGY_DIR_ENTRIES_MAX {
            log::say(&format!(
                "skills in {}: more than {AGY_DIR_ENTRIES_MAX} directory entries",
                dir.display()
            ));
            break;
        }
        match entry {
            Ok(entry) => {
                if let Ok(name) = entry.file_name().into_string() {
                    let path = entry.path();
                    if keep(&name, &path) {
                        entries.push((name, path));
                    }
                }
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => log::say(&format!("skills in {}: {error}", dir.display())),
        }
    }
    entries.sort();
    entries.truncate(limit);
    assert!(entries.len() <= limit);
    entries
}

fn agy_found(cwd: &Path, home: Option<&Path>) -> Vec<Skill> {
    assert!(cwd.is_absolute());
    let mut roots: Vec<PathBuf> = Vec::new();
    let mut seen_roots: HashSet<PathBuf> = HashSet::new();
    let mut plugin_roots: Vec<PathBuf> = Vec::new();
    let mut seen_plugins: HashSet<PathBuf> = HashSet::new();
    if let Some(home) = home {
        push_unique_path(
            &mut roots,
            &mut seen_roots,
            home.join(".gemini/antigravity-cli/skills"),
        );
        push_unique_path(&mut roots, &mut seen_roots, home.join(".gemini/skills"));
    }
    let top = cwd.ancestors().find(|dir| dir.join(".git").exists());
    for dir in cwd.ancestors() {
        for name in AGY_ROOTS {
            let base = dir.join(name);
            push_unique_path(&mut roots, &mut seen_roots, base.join("skills"));
            push_unique_path(&mut plugin_roots, &mut seen_plugins, base.join("plugins"));
        }
        if top.is_none() || Some(dir) == top {
            break;
        }
    }
    if let Some(home) = home {
        push_unique_path(
            &mut roots,
            &mut seen_roots,
            home.join(".gemini/config/skills"),
        );
        push_unique_path(&mut roots, &mut seen_roots, home.join(".agents/skills"));
        push_unique_path(
            &mut plugin_roots,
            &mut seen_plugins,
            home.join(".gemini/config/plugins"),
        );
    }
    for plugins in &plugin_roots {
        for skills in agy_plugin_skills(plugins) {
            push_unique_path(&mut roots, &mut seen_roots, skills);
        }
    }
    let mut files = Vec::new();
    for root in &roots {
        let remaining = AGY_SKILL_FILES_MAX - files.len();
        if remaining == 0 {
            break;
        }
        files.extend(agy_skill_files(
            root,
            remaining.min(AGY_SKILLS_PER_ROOT_MAX),
        ));
    }
    assert!(files.len() <= AGY_SKILL_FILES_MAX);
    let found = files.into_iter().filter_map(|file| {
        let mut front = match frontmatter(&file) {
            Ok(Some(text)) => Front::read(&text),
            Ok(None) => Front::default(),
            Err(error) => {
                if error.kind() != ErrorKind::NotFound {
                    log::say(&format!("skills in {}: {error}", file.display()));
                }
                return None;
            }
        };
        let folder = file.parent()?.file_name()?.to_str()?;
        let name = front.name.take().filter(|name| !name.is_empty());
        Some((name.unwrap_or_else(|| folder.to_owned()), front))
    });
    listed(found.filter(|(_, front)| front.invocable))
}

fn agy_plugin_skills(plugins_dir: &Path) -> Vec<PathBuf> {
    let entries = sorted_dir_entries(plugins_dir, AGY_PLUGINS_MAX, |name, path| {
        !name.starts_with('.') && path.is_dir() && path.join("skills").is_dir()
    });
    let roots: Vec<PathBuf> = entries
        .into_iter()
        .map(|(_, path)| path.join("skills"))
        .collect();
    assert!(roots.len() <= AGY_PLUGINS_MAX);
    roots
}

fn agy_skill_files(dir: &Path, limit: usize) -> Vec<PathBuf> {
    assert!(limit > 0);
    let entries = sorted_dir_entries(dir, limit, |name, path| {
        !name.starts_with('.')
            && name != "node_modules"
            && path.is_dir()
            && path.join("SKILL.md").is_file()
    });
    let files: Vec<PathBuf> = entries
        .into_iter()
        .map(|(_, path)| path.join("SKILL.md"))
        .collect();
    assert!(files.len() <= limit);
    files
}

fn skill_files(dir: &Path, root: &Path, kept: Kept, depth: usize, files: &mut Vec<PathBuf>) {
    let Ok(listed) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<(String, PathBuf)> = listed
        .filter_map(Result::ok)
        .filter_map(|entry| Some((entry.file_name().into_string().ok()?, entry.path())))
        .collect();
    entries.sort();
    let skill = dir.join("SKILL.md");
    if skill.is_file() {
        files.push(skill);
        return;
    }
    let top = dir == root;
    for (name, path) in entries {
        if name.starts_with('.') || name == "node_modules" {
            continue;
        }
        let md = (kept == Kept::Pi) == top;
        if md && path.extension().is_some_and(|extension| extension == "md") && path.is_file() {
            files.push(path);
        } else if depth < PI_DEPTH && path.is_dir() {
            skill_files(&path, root, kept, depth + 1, files);
        }
    }
}

fn frontmatter(file: &Path) -> io::Result<Option<String>> {
    let bytes = read_bounded_bytes(file)?;
    let truncated = u64::try_from(bytes.len()).is_ok_and(|len| len == FRONT_BYTES);
    let text = match std::str::from_utf8(&bytes) {
        Ok(text) => text,
        Err(error) if truncated && error.error_len().is_none() => {
            std::str::from_utf8(&bytes[..error.valid_up_to()])
                .map_err(|utf8| io::Error::new(ErrorKind::InvalidData, utf8))?
        }
        Err(error) => return Err(io::Error::new(ErrorKind::InvalidData, error)),
    };
    Ok(frontmatter_lines(text))
}

fn frontmatter_lines(text: &str) -> Option<String> {
    let mut lines = text.lines();
    if lines.next().is_none_or(|line| line.trim_end() != "---") {
        return None;
    }
    let front: Vec<&str> = lines
        .take(64)
        .take_while(|line| line.trim_end() != "---")
        .collect();
    Some(front.join("\n"))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Installed {
    id: String,
    enabled: bool,
    install_path: String,
}

struct Plugin {
    name: String,
    keeps: Vec<String>,
}

fn plugins_on(listed: &str) -> BTreeMap<PathBuf, Plugin> {
    let Ok(installed) = serde_json::from_str::<Vec<Installed>>(listed) else {
        return BTreeMap::new();
    };
    installed
        .into_iter()
        .filter(|plugin| plugin.enabled)
        .filter_map(|plugin| {
            let install_path = PathBuf::from(plugin.install_path);
            let name = plugin.id.split('@').next().unwrap_or_default().to_owned();
            if !install_path.is_absolute() || name.is_empty() {
                return None;
            }
            Some((
                install_path,
                Plugin {
                    name,
                    keeps: vec!["skills".to_owned()],
                },
            ))
        })
        .collect()
}

impl Plugin {
    fn keeps(&mut self, manifest: &str) {
        let Ok(manifest) = serde_json::from_str::<serde_json::Value>(manifest) else {
            return;
        };
        let paths = match manifest.get("skills") {
            Some(serde_json::Value::String(path)) => vec![path.as_str()],
            Some(serde_json::Value::Array(paths)) => {
                paths.iter().filter_map(serde_json::Value::as_str).collect()
            }
            _ => Vec::new(),
        };
        for path in paths {
            if self.keeps.len() >= CLAUDE_PLUGIN_KEEPS_MAX {
                break;
            }
            let kept = bare(path);
            if !self.keeps.iter().any(|existing| existing == kept) {
                self.keeps.push(kept.to_owned());
            }
        }
    }

    fn may_contain_kept(&self, parent_rel: &str, child_rel: &str) -> bool {
        self.keeps.iter().any(|kept| {
            kept == parent_rel
                || kept == child_rel
                || kept
                    .strip_prefix(child_rel)
                    .is_some_and(|rest| rest.starts_with('/'))
        })
    }

    fn skill_name(&self, path: &str) -> Option<String> {
        let dir = path.strip_suffix("/SKILL.md")?;
        let (holder, skill) = dir.rsplit_once('/').unwrap_or(("", dir));
        let kept = self.keeps.iter().any(|kept| kept == dir || kept == holder);
        kept.then(|| format!("{}:{skill}", self.name))
    }

    fn command_name(&self, stem: &str) -> String {
        format!("{}:{stem}", self.name)
    }
}

fn bare(path: &str) -> &str {
    let mut path = path.trim_end_matches('/');
    while let Some(rest) = path.strip_prefix("./") {
        path = rest;
    }
    path
}

struct Front {
    name: Option<String>,
    description: String,
    invocable: bool,
    runs: Runs,
}

impl Default for Front {
    fn default() -> Self {
        Front {
            name: None,
            description: String::new(),
            invocable: true,
            runs: Runs::ForAnyone,
        }
    }
}

impl Front {
    fn read(front: &str) -> Self {
        let mut read = Front::default();
        let mut user_invocable: Option<bool> = None;
        let mut disable_slash = false;
        let mut lines = front.lines().peekable();
        while let Some(line) = lines.next() {
            let Some((key, value)) = line.split_once(':') else {
                continue;
            };
            let value = value.trim();
            let block = value.starts_with('>') || value.starts_with('|');
            let mut parts: Vec<&str> = Vec::new();
            if !block && !value.is_empty() {
                parts.push(value);
            }
            let under = |next: &&str| next.starts_with([' ', '\t']) || next.trim().is_empty();
            while let Some(next) = lines.next_if(under) {
                parts.extend(Some(next.trim()).filter(|part| !part.is_empty()));
            }
            match key {
                "name" => read.name = Some(unquote(&parts.join(" "))),
                "description" => read.description = unquote(&parts.join(" ")),
                "user-invocable" => {
                    user_invocable = Some(!unquote(&parts.join(" ")).eq_ignore_ascii_case("false"));
                }
                "disable-slash-command" if truthy(&unquote(&parts.join(" "))) => {
                    disable_slash = true;
                }
                "disable-model-invocation" if truthy(&unquote(&parts.join(" "))) => {
                    read.runs = Runs::OnlyForYou;
                }
                _ => {}
            }
        }
        read.invocable = !disable_slash && user_invocable.unwrap_or(true);
        read
    }
}

fn truthy(value: &str) -> bool {
    ["1", "true", "yes", "on"].contains(&value.to_ascii_lowercase().as_str())
}

fn meta(meta: &str, key: &str) -> Option<String> {
    meta.lines().find_map(|line| {
        let value = line
            .trim_start()
            .strip_prefix(key)?
            .trim_start()
            .strip_prefix(':')?;
        literal(value.trim_start())
    })
}

fn literal(text: &str) -> Option<String> {
    let mut chars = text.chars();
    let quote = chars
        .next()
        .filter(|quote| matches!(quote, '\'' | '"' | '`'))?;
    let mut read = String::new();
    while let Some(c) = chars.next() {
        match c {
            '\\' => read.push(match chars.next()? {
                'n' | 'r' | 't' => ' ',
                escaped => escaped,
            }),
            c if c == quote => return Some(read),
            c => read.push(c),
        }
    }
    None
}

fn unquote(value: &str) -> String {
    let quoted =
        |quote: char| value.len() >= 2 && value.starts_with(quote) && value.ends_with(quote);
    if quoted('"') {
        return value[1..value.len() - 1]
            .replace("\\\"", "\"")
            .replace("\\\\", "\\");
    }
    if quoted('\'') {
        return value[1..value.len() - 1].replace("''", "'");
    }
    value.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claude_found(cwd: &Path, config: Option<&Path>, plugins_json: &str) -> Vec<Skill> {
        let Some(dir) = canonical_dir(cwd) else {
            return Vec::new();
        };
        claude_found_in_dir(&dir, config, plugins_json)
    }

    fn skill(name: &str, description: &str) -> Skill {
        let name = Name::new(name.to_owned()).expect("a name");
        Skill {
            name,
            description: description.to_owned(),
            runs: Runs::ForAnyone,
        }
    }

    fn plugins_json(entries: &[(&str, bool, &Path)]) -> String {
        let items: Vec<serde_json::Value> = entries
            .iter()
            .map(|(id, enabled, path)| {
                serde_json::json!({
                    "id": id,
                    "scope": "user",
                    "enabled": enabled,
                    "installPath": path.to_str().expect("utf8 path"),
                })
            })
            .collect();
        serde_json::to_string(&items).expect("plugins json")
    }

    fn md_front(body: &str) -> String {
        if body.is_empty() {
            String::new()
        } else {
            format!("---\n{body}\n---\n")
        }
    }

    #[test]
    fn the_finder_names_each_skill_as_a_slash_command_runs_it() {
        let scratch = tempfile::tempdir().expect("scratch dir");
        let root = scratch.path();
        let cwd = root.join("repo");
        put(&cwd, ".git/HEAD", "");
        put(
            &cwd,
            ".claude/skills/tigerstyle/SKILL.md",
            &md_front("name: tiger\ndescription: Apply TigerStyle."),
        );
        put(
            &cwd,
            ".claude/skills/handoff/SKILL.md",
            &md_front("description: here"),
        );
        put(
            &cwd,
            ".claude/commands/handoff.md",
            &md_front("description: yours"),
        );
        put(
            &cwd,
            ".claude/skills/background/SKILL.md",
            &md_front("user-invocable: false"),
        );
        put(&cwd, ".claude/commands/investigate.md", "");
        let review = root.join("plugins/review/1.0.0");
        put(
            &review,
            "skills/deep/SKILL.md",
            &md_front("description: Review deeply."),
        );
        put(
            &review,
            "commands/quick.md",
            &md_front("description: Review quickly."),
        );
        let off = root.join("plugins/off/1.0.0");
        put(&off, "skills/gone/SKILL.md", &md_front("description: Off."));
        let plugins = plugins_json(&[
            ("review@market", true, &review),
            ("off@market", false, &off),
        ]);
        assert_eq!(
            claude_found(&cwd, None, &plugins),
            [
                skill("handoff", "here"),
                skill("investigate", ""),
                skill("review:deep", "Review deeply."),
                skill("review:quick", "Review quickly."),
                skill("tigerstyle", "Apply TigerStyle."),
            ]
        );

        let local = root.join("local");
        put(&local, ".git/HEAD", "");
        put(&local, ".claude/skills/tdd/SKILL.md", "");
        assert_eq!(claude_found(&local, None, ""), [skill("tdd", "")]);
    }

    #[test]
    fn a_skill_no_slash_command_runs_is_left_out() {
        let scratch = tempfile::tempdir().expect("scratch dir");
        let cwd = scratch.path().join("repo");
        put(&cwd, ".git/HEAD", "");
        put(
            &cwd,
            ".claude/workflows/empty.js",
            "export const meta = {\n  name: '',\n}",
        );
        put(
            &cwd,
            ".claude/workflows/spaced.js",
            "export const meta = {\n  name: 'review pr',\n}",
        );
        put(
            &cwd,
            ".claude/workflows/tabbed.js",
            "export const meta = {\n  name: 'a\tb',\n}",
        );
        put(&cwd, ".claude/skills/two words/SKILL.md", "");
        put(&cwd, ".claude/commands/one-word.md", "");
        assert_eq!(claude_found(&cwd, None, "[]"), [skill("one-word", "")]);
    }

    #[test]
    fn a_plugin_s_skills_are_where_its_manifest_says() {
        let scratch = tempfile::tempdir().expect("scratch dir");
        let root = scratch.path();
        let cwd = root.join("repo");
        put(&cwd, ".git/HEAD", "");
        let review = root.join("plugins/review/1.0.0");
        put(
            &review,
            MANIFEST,
            r#"{"name": "review", "skills": ["./extra/own", "./many/"]}"#,
        );
        put(&review, "skills/deep/SKILL.md", "");
        put(&review, "extra/own/SKILL.md", "");
        put(&review, "many/one/SKILL.md", "");
        put(&review, "extra/other/SKILL.md", "");
        put(&review, "docs/skills/example/SKILL.md", "");
        put(&review, "SKILL.md", "");
        let plugins = plugins_json(&[("review@market", true, &review)]);
        let names: Vec<String> = claude_found(&cwd, None, &plugins)
            .iter()
            .map(|skill| skill.name.to_string())
            .collect();
        assert_eq!(names, ["review:deep", "review:one", "review:own"]);

        let review_str = root.join("plugins/review-str/1.0.0");
        put(&review_str, "extra/own/SKILL.md", "");
        put(&review_str, MANIFEST, r#"{"skills": "extra"}"#);
        let plugins = plugins_json(&[("review@market", true, &review_str)]);
        assert_eq!(
            claude_found(&cwd, None, &plugins),
            [skill("review:own", "")]
        );
    }

    #[test]
    fn a_description_is_read_as_yaml_writes_it() {
        for (front, description) in [
            ("description: plain", "plain"),
            (
                "description: \"double \\\"quoted\\\"\"",
                "double \"quoted\"",
            ),
            ("description: 'it''s single'", "it's single"),
            (
                "description: >\n  folded over\n  two lines\nname: x",
                "folded over two lines",
            ),
            ("description: |-\n  kept\n\n  apart", "kept apart"),
            ("description: runs\n  on\nname: x", "runs on"),
            ("description: a: colon", "a: colon"),
            ("name: x\r\ndescription: crlf\r\n", "crlf"),
            ("name: x", ""),
        ] {
            assert_eq!(Front::read(front).description, description, "{front:?}");
        }
        assert!(Front::read("user-invocable: true").invocable);
        assert!(!Front::read("user-invocable: false").invocable);
        for front in [
            "disable-model-invocation: true",
            "disable-model-invocation: \"Yes\"",
        ] {
            assert_eq!(Front::read(front).runs, Runs::OnlyForYou, "{front:?}");
        }
        for front in ["disable-model-invocation: false", "name: x"] {
            assert_eq!(Front::read(front).runs, Runs::ForAnyone, "{front:?}");
        }
        let scratch = tempfile::tempdir().expect("scratch dir");
        let long_cwd = scratch.path().join("long");
        put(&long_cwd, ".git/HEAD", "");
        let long = format!("description: {}", "é".repeat(DESCRIPTION_CHARS * 2));
        put(&long_cwd, ".claude/skills/long/SKILL.md", &md_front(&long));
        let skills = claude_found(&long_cwd, None, "[]");
        let description = skills
            .first()
            .map(|skill| skill.description.chars().count());
        assert_eq!(description, Some(DESCRIPTION_CHARS));
        let tab_cwd = scratch.path().join("tab");
        put(&tab_cwd, ".git/HEAD", "");
        put(
            &tab_cwd,
            ".claude/skills/t/SKILL.md",
            &md_front("description: a\tb"),
        );
        let tabbed = claude_found(&tab_cwd, None, "[]");
        assert_eq!(tabbed, [skill("t", "a b")]);
    }

    #[test]
    fn a_workflow_goes_by_the_name_its_meta_gives_it() {
        let scratch = tempfile::tempdir().expect("scratch dir");
        let cwd = scratch.path().join("repo");
        put(&cwd, ".git/HEAD", "");
        let meta = r#"export const meta = {
  name: 'from-meta',
  description: "Builds \"it\",\nthen ships",
  phases: [{ title: 'Plan' }],
}"#;
        put(&cwd, ".claude/workflows/from-file.js", meta);
        put(
            &cwd,
            ".claude/workflows/nameless.js",
            "export const meta = {\n  description: `Tests`,\n}",
        );
        put(
            &cwd,
            ".claude/workflows/broken.js",
            "export const meta = {\n  name: 'unclosed,\n}",
        );
        assert_eq!(
            claude_found(&cwd, None, "[]"),
            [
                skill("broken", ""),
                skill("from-meta", "Builds \"it\", then ships"),
                skill("nameless", "Tests"),
            ]
        );
    }

    fn put(root: &Path, file: &str, text: &str) {
        let path = root.join(file);
        let made = path.parent().map_or(Ok(()), std::fs::create_dir_all);
        assert!(
            made.and_then(|()| std::fs::write(&path, text)).is_ok(),
            "{file}"
        );
    }

    fn only_you(name: &str, description: &str) -> Skill {
        Skill {
            runs: Runs::OnlyForYou,
            ..skill(name, description)
        }
    }

    #[test]
    fn the_finder_finds_what_pi_runs_where_pi_finds_it() {
        let Ok(scratch) = tempfile::tempdir() else {
            panic!("no scratch directory");
        };
        let root = scratch.path();
        let (home, agent) = (root.join("home"), root.join("home/.pi/agent"));
        let front = |description: &str| format!("---\ndescription: {description}\n---\nDo it.\n");
        put(
            root,
            "outside/.agents/skills/far/SKILL.md",
            &front("Above the repository."),
        );
        put(root, "outside/repo/.git/HEAD", "");
        put(
            root,
            "outside/repo/.agents/skills/top/SKILL.md",
            &front("At the top."),
        );
        put(
            root,
            "outside/repo/.agents/skills/group/nested.md",
            &front("Below the top."),
        );
        put(
            root,
            "outside/repo/.agents/skills/flat.md",
            &front("At the top of Agent Skills."),
        );
        put(
            root,
            "outside/repo/inner/.pi/skills/near/SKILL.md",
            &front("Near."),
        );
        put(
            root,
            "outside/repo/inner/.pi/skills/near/more/SKILL.md",
            &front("Held by near."),
        );
        put(
            root,
            "outside/repo/inner/.pi/skills/loose.md",
            &front("At the top of pi's."),
        );
        put(
            root,
            "outside/repo/inner/.agents/skills/near/SKILL.md",
            &front("Farther."),
        );
        let named = "---\nname: renamed\ndescription: Named.\n---\n";
        put(root, "home/.pi/agent/skills/named/SKILL.md", named);
        let mine = "---\ndescription: Mine.\ndisable-model-invocation: true\n---\n";
        put(root, "home/.pi/agent/skills/mine/SKILL.md", mine);
        put(
            root,
            "home/.pi/agent/skills/mute/SKILL.md",
            "---\nname: mute\n---\n",
        );
        put(
            root,
            "home/.pi/agent/skills/bare/SKILL.md",
            "No frontmatter.\n",
        );
        put(
            root,
            "home/.pi/agent/skills/.hidden/SKILL.md",
            &front("Hidden."),
        );
        put(
            root,
            "home/.pi/agent/skills/node_modules/dep/SKILL.md",
            &front("A dependency."),
        );
        put(
            root,
            "home/.agents/skills/shared/SKILL.md",
            &front("Shared."),
        );
        let cwd = root.join("outside/repo/inner");
        assert_eq!(
            pi_found(&cwd, Some(&home), Some(&agent)),
            [
                skill("group", "Below the top."),
                only_you("mine", "Mine."),
                skill("near", "Near."),
                skill("renamed", "Named."),
                skill("shared", "Shared."),
                skill("skills", "At the top of pi's."),
                skill("top", "At the top."),
            ]
        );
    }

    #[test]
    fn outside_a_repository_pi_s_skills_are_found_up_to_the_root() {
        let Ok(scratch) = tempfile::tempdir() else {
            panic!("no scratch directory");
        };
        let root = scratch.path();
        put(
            root,
            "a/.agents/skills/up/SKILL.md",
            "---\ndescription: Up.\n---\n",
        );
        let found = pi_found(&root.join("a/b/c"), None, None);
        assert!(found.contains(&skill("up", "Up.")), "{found:?}");
    }

    #[test]
    fn the_finder_finds_what_codex_runs_where_codex_lists_it() {
        let Ok(scratch) = tempfile::tempdir() else {
            panic!("no scratch directory");
        };
        let root = scratch.path();
        let home = root.join("home");
        let codex = home.join(".codex");
        let front = |description: &str| format!("---\ndescription: {description}\n---\nDo it.\n");
        put(
            root,
            "outside/.agents/skills/far/SKILL.md",
            &front("Above the repository."),
        );
        put(root, "outside/repo/.git/HEAD", "");
        put(
            root,
            "outside/repo/.agents/skills/top/SKILL.md",
            &front("At the top."),
        );
        put(
            root,
            "outside/repo/.codex/skills/kept/SKILL.md",
            &front("In the repository's Codex folder."),
        );
        put(
            root,
            "outside/repo/inner/.agents/skills/near/SKILL.md",
            &front("Near."),
        );
        put(
            root,
            "outside/repo/.agents/skills/near/SKILL.md",
            &front("Farther."),
        );
        put(
            root,
            "home/.codex/skills/own/SKILL.md",
            &front("In Codex's home."),
        );
        put(
            root,
            "home/.codex/skills/.system/installer/SKILL.md",
            &front("Codex's own."),
        );
        put(
            root,
            "home/.agents/skills/synced/held/SKILL.md",
            "---\nname: shared\ndescription: Shared.\n---\n",
        );
        put(
            root,
            "home/.agents/skills/mute/SKILL.md",
            "---\nname: mute\n---\n",
        );
        let cwd = root.join("outside/repo/inner");
        assert_eq!(
            codex_found(&cwd, Some(&home), Some(&codex)),
            [
                skill("kept", "In the repository's Codex folder."),
                skill("near", "Near."),
                skill("own", "In Codex's home."),
                skill("shared", "Shared."),
                skill("top", "At the top."),
            ]
        );
        assert_eq!(
            codex_found(&root.join("outside"), None, None),
            [skill("far", "Above the repository.")],
            "outside a repository Codex reads the folder it runs in alone"
        );
    }

    #[test]
    fn the_finder_finds_what_antigravity_runs_where_it_finds_it() {
        let Ok(scratch) = tempfile::tempdir() else {
            panic!("no scratch directory");
        };
        let root = scratch.path();
        let home = root.join("home");
        let front = |description: &str| format!("---\ndescription: {description}\n---\nDo it.\n");
        put(
            root,
            "outside/.agents/skills/far/SKILL.md",
            &front("Above the repository."),
        );
        put(root, "outside/repo/.git/HEAD", "");
        put(
            root,
            "outside/repo/.agents/skills/top/SKILL.md",
            &front("At the top."),
        );
        put(
            root,
            "outside/repo/.agents/skills/deep/nested/SKILL.md",
            &front("Too deep."),
        );
        put(
            root,
            "outside/repo/inner/.agent/skills/near/SKILL.md",
            &front("Near."),
        );
        put(
            root,
            "outside/repo/inner/.agents/skills/hidden-cmd/SKILL.md",
            "---\ndescription: Hidden.\ndisable-slash-command: true\n---\n",
        );
        put(
            root,
            "home/.gemini/antigravity-cli/skills/near/SKILL.md",
            &front("CLI wins."),
        );
        put(
            root,
            "home/.gemini/skills/shared/SKILL.md",
            &front("Shared."),
        );
        put(
            root,
            "home/.gemini/config/skills/global/SKILL.md",
            &front("Global."),
        );
        put(
            root,
            "home/.agents/skills/user-agent/SKILL.md",
            &front("Home agents."),
        );
        put(
            root,
            "home/.gemini/config/plugins/review/skills/deep-review/SKILL.md",
            "---\nname: deep-review\ndescription: Plugin review.\n---\n",
        );
        let cwd = root.join("outside/repo/inner");
        assert_eq!(
            agy_found(&cwd, Some(&home)),
            [
                skill("deep-review", "Plugin review."),
                skill("global", "Global."),
                skill("near", "CLI wins."),
                skill("shared", "Shared."),
                skill("top", "At the top."),
                skill("user-agent", "Home agents."),
            ]
        );
        put(
            root,
            "plain/parent/.agents/skills/above/SKILL.md",
            &front("Above."),
        );
        put(
            root,
            "plain/parent/child/.agents/skills/here/SKILL.md",
            &front("Here."),
        );
        assert_eq!(
            agy_found(&root.join("plain/parent/child"), None),
            [skill("here", "Here.")]
        );

        put(root, "home/.git/HEAD", "");
        assert_eq!(
            agy_found(&home, Some(&home)),
            [
                skill("deep-review", "Plugin review."),
                skill("global", "Global."),
                skill("near", "CLI wins."),
                skill("shared", "Shared."),
                skill("user-agent", "Home agents."),
            ]
        );

        let invalid_dir = root.join("plain/parent/child/.agents/skills/corrupt");
        fs::create_dir_all(&invalid_dir).unwrap();
        fs::write(invalid_dir.join("SKILL.md"), [0xff, 0xfe, 0x00]).unwrap();
        put(
            root,
            "plain/parent/child/.agents/skills/bare/SKILL.md",
            "No frontmatter.\n",
        );
        let header = "---\ndescription: Long UTF-8.\n---\n";
        let pad = usize::try_from(FRONT_BYTES).unwrap() - header.len() - 1;
        let long_utf8 = format!("{header}{}é\n", "a".repeat(pad));
        put(
            root,
            "plain/parent/child/.agents/skills/long/SKILL.md",
            &long_utf8,
        );
        assert_eq!(
            agy_found(&root.join("plain/parent/child"), None),
            [
                skill("bare", ""),
                skill("here", "Here."),
                skill("long", "Long UTF-8."),
            ]
        );
        let filtered = root.join("filtered");
        put(&filtered, ".DS_Store", "");
        put(&filtered, ".hidden/SKILL.md", &front("Hidden."));
        fs::create_dir_all(filtered.join("aaa-empty")).unwrap();
        put(&filtered, "node_modules/dep/SKILL.md", &front("Dep."));
        put(&filtered, "real/SKILL.md", &front("Real."));
        assert_eq!(
            agy_skill_files(&filtered, 1),
            [filtered.join("real/SKILL.md")]
        );
        assert!(!Front::read("disable-slash-command: true\nuser-invocable: true").invocable);
        assert!(!Front::read("user-invocable: False").invocable);
    }

    #[test]
    fn the_finder_finds_the_skills_of_a_directory_and_those_above_it() {
        let Ok(scratch) = tempfile::tempdir() else {
            panic!("no scratch directory");
        };
        let root = scratch.path();
        let inner = root.join("repo").join("inner");
        let skill_dir = root
            .join("repo")
            .join(".claude")
            .join("skills")
            .join("near");
        let made = [
            std::fs::create_dir_all(&inner),
            std::fs::create_dir_all(&skill_dir),
        ];
        assert!(made.iter().all(Result::is_ok));
        let wrote = std::fs::write(skill_dir.join("SKILL.md"), "---\ndescription: Near.\n---\n");
        assert!(wrote.is_ok());
        let missing = root.join("none");
        assert_eq!(
            claude_found(&inner, Some(&missing), ""),
            [skill("near", "Near.")]
        );
    }

    #[test]
    fn claude_discovery_honors_ancestor_precedence_git_root_and_config_fallback() {
        let scratch = tempfile::tempdir().expect("scratch dir");
        let root = scratch.path();
        let config = root.join("config");
        put(
            root,
            "outside/.claude/skills/far/SKILL.md",
            &md_front("description: Above git root."),
        );
        put(root, "outside/repo/.git/HEAD", "");
        put(
            root,
            "outside/repo/.claude/skills/shared/SKILL.md",
            &md_front("description: From repo root."),
        );
        put(
            root,
            "outside/repo/.claude/skills/repo-only/SKILL.md",
            &md_front("description: Repo only."),
        );
        put(
            root,
            "outside/repo/inner/.claude/skills/shared/SKILL.md",
            &md_front("description: From inner."),
        );
        put(
            root,
            "outside/repo/inner/.claude/skills/.hidden/SKILL.md",
            &md_front("description: Hidden."),
        );
        put(
            root,
            "outside/repo/inner/.claude/commands/shared.md",
            &md_front("description: Command loses to skill."),
        );
        put(
            root,
            "outside/repo/inner/.claude/workflows/shared.js",
            "export const meta = {\n  name: 'shared',\n  description: 'Workflow loses.',\n}\n",
        );
        put(
            root,
            "outside/repo/inner/.claude/skills/mine/SKILL.md",
            &md_front("description: Only you.\ndisable-model-invocation: true"),
        );
        put(
            root,
            "outside/repo/inner/.claude/skills/muted/SKILL.md",
            &md_front("description: Muted.\ndisable-slash-command: true"),
        );
        put(
            &config,
            "skills/shared/SKILL.md",
            &md_front("description: From config."),
        );
        put(
            &config,
            "skills/global/SKILL.md",
            &md_front("description: Global."),
        );
        let inner = root.join("outside/repo/inner");
        assert_eq!(
            claude_found(&inner, Some(&config), "[]"),
            [
                skill("global", "Global."),
                only_you("mine", "Only you."),
                skill("repo-only", "Repo only."),
                skill("shared", "From inner."),
            ]
        );
        assert_eq!(
            claude_config_dir(
                Some(PathBuf::from("/custom/claude")),
                Some(PathBuf::from("/home/user"))
            ),
            Some(PathBuf::from("/custom/claude"))
        );
        assert_eq!(
            claude_config_dir(None, Some(PathBuf::from("/home/user"))),
            Some(PathBuf::from("/home/user/.claude"))
        );
        assert_eq!(claude_config_dir(None, None), None);
        assert_eq!(claude_found(&root.join("does-not-exist"), None, "[]"), []);
        let file = root.join("not-a-dir");
        fs::write(&file, "hello").unwrap();
        assert_eq!(claude_found(&file, None, "[]"), []);
    }

    #[test]
    fn claude_plugin_walk_handles_symlink_cycles_pruning_and_depth_limit() {
        let scratch = tempfile::tempdir().expect("scratch dir");
        let root = scratch.path();
        let cwd = root.join("repo");
        put(&cwd, ".git/HEAD", "");
        let plugin = root.join("plugins/cyclic");
        put(
            &plugin,
            MANIFEST,
            r#"{"skills": ["./skills", "./linked", "./a/b/c/d", "./a/b/c/d/e/f"]}"#,
        );
        put(
            &plugin,
            "skills/good/SKILL.md",
            &md_front("description: Good."),
        );
        put(
            &plugin,
            "node_modules/skills/dep/SKILL.md",
            &md_front("description: Pruned dep."),
        );
        put(
            &plugin,
            ".git/skills/internal/SKILL.md",
            &md_front("description: Pruned git."),
        );
        put(
            &plugin,
            "a/b/c/d/at-six/SKILL.md",
            &md_front("description: At maxdepth 6."),
        );
        put(
            &plugin,
            "a/b/c/d/e/f/too-deep/SKILL.md",
            &md_front("description: Beyond maxdepth 6."),
        );
        let target = root.join("external-skill");
        put(&target, "SKILL.md", &md_front("description: Linked."));
        std::os::unix::fs::symlink(&target, plugin.join("linked")).unwrap();
        std::os::unix::fs::symlink(&plugin, plugin.join("skills/loop")).unwrap();
        std::os::unix::fs::symlink(root, plugin.join("unkept-escape")).unwrap();
        let plugins = plugins_json(&[("cyclic@market", true, &plugin)]);
        assert_eq!(
            claude_found(&cwd, None, &plugins),
            [
                skill("cyclic:at-six", "At maxdepth 6."),
                skill("cyclic:good", "Good."),
                skill("cyclic:linked", "Linked."),
            ]
        );
        let rejected = serde_json::json!([
            {
                "id": "rel@market",
                "scope": "user",
                "enabled": true,
                "installPath": "relative/plugin"
            },
            {
                "id": "@market",
                "scope": "user",
                "enabled": true,
                "installPath": plugin.to_str().expect("utf8 path")
            },
            {
                "id": "",
                "scope": "user",
                "enabled": true,
                "installPath": plugin.to_str().expect("utf8 path")
            }
        ])
        .to_string();
        assert_eq!(claude_found(&cwd, None, &rejected), []);
    }

    #[test]
    fn claude_discovery_handles_workflow_bounds_invalid_utf8_and_missing_claude() {
        let scratch = tempfile::tempdir().expect("scratch dir");
        let root = scratch.path();
        let cwd = root.join("repo");
        put(&cwd, ".git/HEAD", "");
        put(
            &cwd,
            ".claude/workflows/capped.js",
            "export const meta = {\n  name: 'early',\n}\nexport const later = {\n  description: 'Ignored after brace.',\n}\n",
        );
        let padding = "  ignored: true,\n".repeat(70);
        put(
            &cwd,
            ".claude/workflows/long.js",
            &format!("export const meta = {{\n{padding}  name: 'past-64',\n}}\n"),
        );
        let corrupt_dir = cwd.join(".claude/skills/corrupt");
        fs::create_dir_all(&corrupt_dir).unwrap();
        fs::write(
            corrupt_dir.join("SKILL.md"),
            [b'-', b'-', b'-', b'\n', 0xff, 0xfe, b'\n', b'-', b'-', b'-'],
        )
        .unwrap();
        put(
            &cwd,
            ".claude/skills/valid/SKILL.md",
            &md_front("description: Valid."),
        );
        let missing_plugins = claude_plugins_with("lune-no-such-claude-binary", &cwd);
        assert_eq!(missing_plugins, "");
        let failed_plugins = claude_plugins_with("false", &cwd);
        assert_eq!(failed_plugins, "");
        assert_eq!(
            claude_found(&cwd, None, &missing_plugins),
            [
                skill("corrupt", ""),
                skill("early", ""),
                skill("long", ""),
                skill("valid", "Valid."),
            ]
        );
    }

    #[test]
    fn claude_discovery_handles_fifty_files_across_five_plugins() {
        let scratch = tempfile::tempdir().expect("scratch dir");
        let root = scratch.path();
        let cwd = root.join("repo");
        put(&cwd, ".git/HEAD", "");
        for i in 0..5 {
            put(
                &cwd,
                &format!(".claude/skills/local-{i}/SKILL.md"),
                &md_front(&format!("description: Local skill {i}.")),
            );
        }
        for i in 0..3 {
            put(
                &cwd,
                &format!(".claude/commands/cmd-{i}.md"),
                &md_front(&format!("description: Cmd {i}.")),
            );
        }
        for i in 0..2 {
            put(
                &cwd,
                &format!(".claude/workflows/wf-{i}.js"),
                &format!(
                    "export const meta = {{\n  name: 'wf-{i}',\n  description: 'Workflow {i}.',\n}}\n"
                ),
            );
        }
        let mut plugin_dirs = Vec::new();
        for p in 0..5 {
            let pdir = root.join(format!("plugins/plug-{p}"));
            put(&pdir, MANIFEST, r#"{"skills": ["./skills"]}"#);
            for s in 0..6 {
                put(
                    &pdir,
                    &format!("skills/sk-{s}/SKILL.md"),
                    &md_front(&format!("description: Plugin {p} skill {s}.")),
                );
            }
            for c in 0..2 {
                put(
                    &pdir,
                    &format!("commands/pc-{c}.md"),
                    &md_front(&format!("description: Plugin {p} cmd {c}.")),
                );
            }
            plugin_dirs.push((format!("plug-{p}@market"), pdir));
        }
        let entries: Vec<(&str, bool, &Path)> = plugin_dirs
            .iter()
            .map(|(id, path)| (id.as_str(), true, path.as_path()))
            .collect();
        let plugins = plugins_json(&entries);
        let found = claude_found(&cwd, None, &plugins);
        assert_eq!(found.len(), 50);
    }

    #[test]
    fn claude_cache_reuses_fresh_entry_and_refreshes_at_ttl() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let cache = ClaudeCache::new(CLAUDE_CACHE_TTL, CLAUDE_CACHE_ENTRIES_MAX);
        let key = ClaudeCacheKey::new(PathBuf::from("/proj/a"), Some(PathBuf::from("/cfg/a")));
        let now = Instant::now();
        let calls = AtomicUsize::new(0);

        let first = cache.get_or_load(
            key.clone(),
            || now,
            || {
                calls.fetch_add(1, Ordering::SeqCst);
                vec![skill("alpha", "First.")]
            },
        );
        assert_eq!(first, [skill("alpha", "First.")]);
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let before_expiry = now + CLAUDE_CACHE_TTL.saturating_sub(Duration::from_secs(1));
        let hit = cache.get_or_load(
            key.clone(),
            || before_expiry,
            || {
                calls.fetch_add(1, Ordering::SeqCst);
                vec![skill("beta", "Should not load.")]
            },
        );
        assert_eq!(hit, [skill("alpha", "First.")]);
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let at_expiry = now + CLAUDE_CACHE_TTL;
        let refreshed = cache.get_or_load(
            key,
            || at_expiry,
            || {
                calls.fetch_add(1, Ordering::SeqCst);
                vec![skill("beta", "Refreshed.")]
            },
        );
        assert_eq!(refreshed, [skill("beta", "Refreshed.")]);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn claude_cache_separates_entries_by_dir_and_config() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let cache = ClaudeCache::new(CLAUDE_CACHE_TTL, CLAUDE_CACHE_ENTRIES_MAX);
        let now = Instant::now();
        let calls = AtomicUsize::new(0);

        let alpha_none = ClaudeCacheKey::new(PathBuf::from("/proj/a"), None);
        let alpha_first =
            ClaudeCacheKey::new(PathBuf::from("/proj/a"), Some(PathBuf::from("/cfg/one")));
        let alpha_second =
            ClaudeCacheKey::new(PathBuf::from("/proj/a"), Some(PathBuf::from("/cfg/two")));
        let beta_first =
            ClaudeCacheKey::new(PathBuf::from("/proj/b"), Some(PathBuf::from("/cfg/one")));

        let load_named = |name: &str| {
            let calls = &calls;
            let name = name.to_owned();
            move || {
                calls.fetch_add(1, Ordering::SeqCst);
                vec![skill(&name, "")]
            }
        };

        assert_eq!(
            cache.get_or_load(alpha_none.clone(), || now, load_named("a-none")),
            [skill("a-none", "")]
        );
        assert_eq!(
            cache.get_or_load(alpha_first.clone(), || now, load_named("a-cfg1")),
            [skill("a-cfg1", "")]
        );
        assert_eq!(
            cache.get_or_load(alpha_second.clone(), || now, load_named("a-cfg2")),
            [skill("a-cfg2", "")]
        );
        assert_eq!(
            cache.get_or_load(beta_first.clone(), || now, load_named("b-cfg1")),
            [skill("b-cfg1", "")]
        );
        assert_eq!(calls.load(Ordering::SeqCst), 4);

        assert_eq!(
            cache.get_or_load(alpha_none, || now, load_named("miss")),
            [skill("a-none", "")]
        );
        assert_eq!(
            cache.get_or_load(alpha_first, || now, load_named("miss")),
            [skill("a-cfg1", "")]
        );
        assert_eq!(
            cache.get_or_load(alpha_second, || now, load_named("miss")),
            [skill("a-cfg2", "")]
        );
        assert_eq!(
            cache.get_or_load(beta_first, || now, load_named("miss")),
            [skill("b-cfg1", "")]
        );
        assert_eq!(calls.load(Ordering::SeqCst), 4);
    }

    #[test]
    fn claude_cache_evicts_expired_before_oldest_at_capacity() {
        let base = Instant::now();
        let ttl = Duration::from_secs(100);
        let cache = ClaudeCache::new(ttl, CLAUDE_CACHE_ENTRIES_MAX);

        let expired_key = ClaudeCacheKey::new(PathBuf::from("/proj/expired"), None);
        cache.get_or_load(expired_key.clone(), || base, || vec![skill("expired", "")]);

        let fresh_start = base + Duration::from_secs(50);
        for i in 1..CLAUDE_CACHE_ENTRIES_MAX {
            let key = ClaudeCacheKey::new(PathBuf::from(format!("/proj/p-{i}")), None);
            let at = fresh_start + Duration::from_millis(u64::try_from(i).expect("index fits u64"));
            cache.get_or_load(key, || at, || vec![skill(&format!("s-{i}"), "")]);
        }

        let insert_at = base + ttl;
        let extra_key = ClaudeCacheKey::new(PathBuf::from("/proj/extra"), None);
        cache.get_or_load(extra_key.clone(), || insert_at, || vec![skill("extra", "")]);

        let first_fresh_key = ClaudeCacheKey::new(PathBuf::from("/proj/p-1"), None);
        let second_fresh_key = ClaudeCacheKey::new(PathBuf::from("/proj/p-2"), None);
        {
            let state = cache.state.lock().unwrap_or_else(PoisonError::into_inner);
            assert_eq!(state.entries.len(), CLAUDE_CACHE_ENTRIES_MAX);
            assert!(!state.entries.contains_key(&expired_key));
            assert!(state.entries.contains_key(&first_fresh_key));
            assert!(state.entries.contains_key(&extra_key));
            assert!(state.in_flight.is_empty());
        }

        let overflow_key = ClaudeCacheKey::new(PathBuf::from("/proj/overflow"), None);
        let overflow_at = insert_at + Duration::from_secs(1);
        cache.get_or_load(
            overflow_key.clone(),
            || overflow_at,
            || vec![skill("overflow", "")],
        );

        let state = cache.state.lock().unwrap_or_else(PoisonError::into_inner);
        assert_eq!(state.entries.len(), CLAUDE_CACHE_ENTRIES_MAX);
        assert!(!state.entries.contains_key(&first_fresh_key));
        assert!(state.entries.contains_key(&second_fresh_key));
        assert!(state.entries.contains_key(&overflow_key));
        assert!(state.in_flight.is_empty());
    }

    #[test]
    fn claude_cache_records_completion_time_and_evicts_expired_at_completion() {
        use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

        let base = Instant::now();
        let ttl = Duration::from_secs(30);
        let cache = ClaudeCache::new(ttl, 3);
        let elapsed_secs = AtomicU64::new(0);
        let now = || base + Duration::from_secs(elapsed_secs.load(Ordering::SeqCst));
        let calls = AtomicUsize::new(0);

        let expired_one = ClaudeCacheKey::new(PathBuf::from("/proj/e1"), None);
        let expired_two = ClaudeCacheKey::new(PathBuf::from("/proj/e2"), None);
        let fresh = ClaudeCacheKey::new(PathBuf::from("/proj/fresh"), None);
        let slow = ClaudeCacheKey::new(PathBuf::from("/proj/slow"), None);

        cache.get_or_load(expired_one.clone(), now, || vec![skill("e1", "")]);
        elapsed_secs.store(5, Ordering::SeqCst);
        cache.get_or_load(expired_two.clone(), now, || vec![skill("e2", "")]);
        elapsed_secs.store(15, Ordering::SeqCst);
        cache.get_or_load(fresh.clone(), now, || vec![skill("fresh", "")]);

        elapsed_secs.store(20, Ordering::SeqCst);
        let loaded = cache.get_or_load(slow.clone(), now, || {
            calls.fetch_add(1, Ordering::SeqCst);
            elapsed_secs.store(40, Ordering::SeqCst);
            vec![skill("slow", "Finished at 40s.")]
        });
        assert_eq!(loaded, [skill("slow", "Finished at 40s.")]);

        {
            let state = cache.state.lock().unwrap_or_else(PoisonError::into_inner);
            assert_eq!(state.entries.len(), 2);
            assert!(!state.entries.contains_key(&expired_one));
            assert!(!state.entries.contains_key(&expired_two));
            assert!(state.entries.contains_key(&fresh));
            assert!(state.entries.contains_key(&slow));
            assert!(state.in_flight.is_empty());
        }

        elapsed_secs.store(69, Ordering::SeqCst);
        let hit = cache.get_or_load(slow.clone(), now, || {
            calls.fetch_add(1, Ordering::SeqCst);
            vec![skill("unexpected", "Should still be fresh.")]
        });
        assert_eq!(hit, [skill("slow", "Finished at 40s.")]);
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        elapsed_secs.store(70, Ordering::SeqCst);
        let refreshed = cache.get_or_load(slow, now, || {
            calls.fetch_add(1, Ordering::SeqCst);
            vec![skill("slow", "Refreshed at 70s.")]
        });
        assert_eq!(refreshed, [skill("slow", "Refreshed at 70s.")]);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn claude_cache_waiter_reuses_slow_flight_exceeding_ttl_without_reloading() {
        use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
        use std::sync::{Barrier, mpsc};
        use std::thread;

        let base = Instant::now();
        let ttl = Duration::from_secs(30);
        let cache = Arc::new(ClaudeCache::new(ttl, 1));
        let elapsed_secs = Arc::new(AtomicU64::new(0));
        let calls = Arc::new(AtomicUsize::new(0));
        let key = ClaudeCacheKey::new(PathBuf::from("/proj/slow-shared"), None);

        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();

        let leader = {
            let cache = Arc::clone(&cache);
            let elapsed_secs = Arc::clone(&elapsed_secs);
            let calls = Arc::clone(&calls);
            let key = key.clone();
            thread::spawn(move || {
                let now = || base + Duration::from_secs(elapsed_secs.load(Ordering::SeqCst));
                cache.get_or_load(key, now, || {
                    calls.fetch_add(1, Ordering::SeqCst);
                    started_tx.send(()).expect("signal leader started");
                    release_rx.recv().expect("wait for release");
                    vec![skill("shared", "Slow load.")]
                })
            })
        };

        let () = lune_waits::Patience::begun().heard("leader started loading", &started_rx);

        elapsed_secs.store(35, Ordering::SeqCst);
        let ready = Arc::new(Barrier::new(2));
        let waiter = {
            let cache = Arc::clone(&cache);
            let elapsed_secs = Arc::clone(&elapsed_secs);
            let calls = Arc::clone(&calls);
            let key = key.clone();
            let ready = Arc::clone(&ready);
            thread::spawn(move || {
                let now = || base + Duration::from_secs(elapsed_secs.load(Ordering::SeqCst));
                ready.wait();
                cache.get_or_load(key, now, || {
                    calls.fetch_add(1, Ordering::SeqCst);
                    vec![skill("unexpected", "Duplicate load.")]
                })
            })
        };

        ready.wait();
        elapsed_secs.store(40, Ordering::SeqCst);
        release_tx.send(()).expect("release leader");

        let expected = [skill("shared", "Slow load.")];
        assert_eq!(leader.join().expect("leader thread"), expected);
        assert_eq!(waiter.join().expect("waiter thread"), expected);
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let state = cache.state.lock().unwrap_or_else(PoisonError::into_inner);
        assert!(state.in_flight.is_empty());
        assert_eq!(state.entries.len(), 1);
    }

    #[test]
    fn claude_cache_deduplicates_concurrent_loads_for_same_key() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::{Barrier, mpsc};
        use std::thread;

        let cache = Arc::new(ClaudeCache::new(CLAUDE_CACHE_TTL, CLAUDE_CACHE_ENTRIES_MAX));
        let calls = Arc::new(AtomicUsize::new(0));
        let key = ClaudeCacheKey::new(PathBuf::from("/proj/shared"), None);
        let now = Instant::now();

        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();

        let leader = {
            let cache = Arc::clone(&cache);
            let calls = Arc::clone(&calls);
            let key = key.clone();
            thread::spawn(move || {
                cache.get_or_load(
                    key,
                    || now,
                    || {
                        calls.fetch_add(1, Ordering::SeqCst);
                        started_tx.send(()).expect("signal leader started");
                        release_rx.recv().expect("wait for release");
                        vec![skill("shared", "Loaded once.")]
                    },
                )
            })
        };

        let () = lune_waits::Patience::begun().heard("leader started loading", &started_rx);

        let workers = 4;
        let ready = Arc::new(Barrier::new(workers + 1));
        let mut handles = Vec::with_capacity(workers);
        for _ in 0..workers {
            let cache = Arc::clone(&cache);
            let calls = Arc::clone(&calls);
            let key = key.clone();
            let ready = Arc::clone(&ready);
            handles.push(thread::spawn(move || {
                ready.wait();
                cache.get_or_load(
                    key,
                    || now,
                    || {
                        calls.fetch_add(1, Ordering::SeqCst);
                        vec![skill("unexpected", "Duplicate load.")]
                    },
                )
            }));
        }

        ready.wait();
        release_tx.send(()).expect("release leader");

        let expected = [skill("shared", "Loaded once.")];
        assert_eq!(leader.join().expect("leader thread"), expected);
        for handle in handles {
            assert_eq!(handle.join().expect("worker thread"), expected);
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn claude_cache_recovers_after_loader_panic() {
        use std::sync::{Barrier, mpsc};
        use std::thread;

        let cache = Arc::new(ClaudeCache::new(CLAUDE_CACHE_TTL, CLAUDE_CACHE_ENTRIES_MAX));
        let key = ClaudeCacheKey::new(PathBuf::from("/proj/panic"), None);
        let now = Instant::now();

        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();

        let panicker = {
            let cache = Arc::clone(&cache);
            let key = key.clone();
            thread::spawn(move || {
                cache.get_or_load(
                    key,
                    || now,
                    || {
                        started_tx.send(()).expect("signal panicker started");
                        release_rx.recv().expect("wait to panic");
                        panic!("loader failed");
                    },
                )
            })
        };

        let () = lune_waits::Patience::begun().heard("panicker started loading", &started_rx);

        let ready = Arc::new(Barrier::new(2));
        let waiter = {
            let cache = Arc::clone(&cache);
            let key = key.clone();
            let ready = Arc::clone(&ready);
            thread::spawn(move || {
                ready.wait();
                cache.get_or_load(key, || now, || vec![skill("recovered", "After panic.")])
            })
        };

        ready.wait();
        release_tx.send(()).expect("release panicker");

        assert!(panicker.join().is_err());
        assert_eq!(
            waiter.join().expect("waiter recovered"),
            [skill("recovered", "After panic.")]
        );
        assert_eq!(
            cache.get_or_load(
                key,
                || now,
                || { vec![skill("stale", "Should hit cache.")] }
            ),
            [skill("recovered", "After panic.")]
        );
        let state = cache.state.lock().unwrap_or_else(PoisonError::into_inner);
        assert!(state.in_flight.is_empty());
    }

    #[test]
    fn claude_discovery_caches_fixture_within_ttl_and_refreshes_after_expiry() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let scratch = tempfile::tempdir().expect("scratch dir");
        let root = scratch.path();
        let cwd = root.join("repo");
        put(&cwd, ".git/HEAD", "");
        put(
            &cwd,
            ".claude/skills/initial/SKILL.md",
            &md_front("description: Initial."),
        );
        let plugin_dir = root.join("plugins/review");
        put(
            &plugin_dir,
            "skills/deep/SKILL.md",
            &md_front("description: Deep."),
        );
        let plugins = plugins_json(&[("review@market", true, &plugin_dir)]);
        let dir = canonical_dir(&cwd).expect("canonical dir");

        let cache = ClaudeCache::new(CLAUDE_CACHE_TTL, CLAUDE_CACHE_ENTRIES_MAX);
        let calls = AtomicUsize::new(0);
        let now = Instant::now();
        let key = ClaudeCacheKey::new(dir.clone(), None);

        let discover = |at: Instant| {
            cache.get_or_load(
                key.clone(),
                || at,
                || {
                    calls.fetch_add(1, Ordering::SeqCst);
                    claude_found_in_dir(&dir, None, &plugins)
                },
            )
        };

        let first = discover(now);
        assert_eq!(
            first,
            [skill("initial", "Initial."), skill("review:deep", "Deep."),]
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        put(
            &cwd,
            ".claude/skills/added/SKILL.md",
            &md_front("description: Added."),
        );

        let cached = discover(now + Duration::from_secs(1));
        assert_eq!(cached, first);
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let refreshed = discover(now + CLAUDE_CACHE_TTL);
        assert_eq!(
            refreshed,
            [
                skill("added", "Added."),
                skill("initial", "Initial."),
                skill("review:deep", "Deep."),
            ]
        );
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn claude_cache_avoids_repeated_plugin_cli_and_tree_walks_on_fifty_file_fixture() {
        use std::os::unix::fs::PermissionsExt as _;
        use std::thread;

        let scratch = tempfile::tempdir().expect("scratch dir");
        let root = scratch.path();
        let cwd = root.join("repo");
        put(&cwd, ".git/HEAD", "");
        for i in 0..5 {
            put(
                &cwd,
                &format!(".claude/skills/local-{i}/SKILL.md"),
                &md_front(&format!("description: Local skill {i}.")),
            );
        }
        for i in 0..3 {
            put(
                &cwd,
                &format!(".claude/commands/cmd-{i}.md"),
                &md_front(&format!("description: Cmd {i}.")),
            );
        }
        for i in 0..2 {
            put(
                &cwd,
                &format!(".claude/workflows/wf-{i}.js"),
                &format!(
                    "export const meta = {{\n  name: 'wf-{i}',\n  description: 'Workflow {i}.',\n}}\n"
                ),
            );
        }
        let mut plugin_dirs = Vec::new();
        for p in 0..5 {
            let pdir = root.join(format!("plugins/plug-{p}"));
            put(&pdir, MANIFEST, r#"{"skills": ["./skills"]}"#);
            for s in 0..6 {
                put(
                    &pdir,
                    &format!("skills/sk-{s}/SKILL.md"),
                    &md_front(&format!("description: Plugin {p} skill {s}.")),
                );
            }
            for c in 0..2 {
                put(
                    &pdir,
                    &format!("commands/pc-{c}.md"),
                    &md_front(&format!("description: Plugin {p} cmd {c}.")),
                );
            }
            plugin_dirs.push((format!("plug-{p}@market"), pdir));
        }
        let entries: Vec<(&str, bool, &Path)> = plugin_dirs
            .iter()
            .map(|(id, path)| (id.as_str(), true, path.as_path()))
            .collect();
        let plugins_payload = plugins_json(&entries);
        let payload_path = root.join("plugins.json");
        fs::write(&payload_path, &plugins_payload).expect("write plugins json");

        let count_path = root.join("invocations.log");
        let mock_cli = root.join("mock-claude");
        let escape_sh = |path: &Path| path.display().to_string().replace('\'', "'\\''");
        let script = format!(
            "#!/bin/sh\nprintf '1\\n' >> '{}'\nprintf '%s' \"$(cat '{}')\"\n",
            escape_sh(&count_path),
            escape_sh(&payload_path),
        );
        fs::write(&mock_cli, script).expect("write mock cli");
        fs::set_permissions(&mock_cli, fs::Permissions::from_mode(0o755)).expect("chmod mock cli");

        let dir = canonical_dir(&cwd).expect("canonical dir");
        let mock_program = mock_cli.to_str().expect("utf8 mock path").to_owned();

        let uncached_begin = lune_waits::Began::now();
        let uncached_plugins = claude_plugins_with(&mock_program, &dir);
        let uncached_found = claude_found_in_dir(&dir, None, &uncached_plugins);
        let uncached_lasted = uncached_begin.lasted();
        assert_eq!(uncached_found.len(), 50);

        fs::write(&count_path, "").expect("reset count log");

        let cache = Arc::new(ClaudeCache::new(CLAUDE_CACHE_TTL, CLAUDE_CACHE_ENTRIES_MAX));
        let now = Instant::now();
        let key = ClaudeCacheKey::new(dir.clone(), None);

        let cold_begin = lune_waits::Began::now();
        let cold_found = cache.get_or_load(
            key.clone(),
            || now,
            || {
                let plugins = claude_plugins_with(&mock_program, &dir);
                claude_found_in_dir(&dir, None, &plugins)
            },
        );
        let cold_lasted = cold_begin.lasted();
        assert_eq!(cold_found, uncached_found);

        let cached_begin = lune_waits::Began::now();
        let warm_at = now + Duration::from_secs(1);
        let cached_found = cache.get_or_load(
            key.clone(),
            || warm_at,
            || {
                let plugins = claude_plugins_with(&mock_program, &dir);
                claude_found_in_dir(&dir, None, &plugins)
            },
        );
        let cached_lasted = cached_begin.lasted();
        assert_eq!(cached_found, uncached_found);

        let concurrent_cache =
            Arc::new(ClaudeCache::new(CLAUDE_CACHE_TTL, CLAUDE_CACHE_ENTRIES_MAX));
        let concurrent_begin = lune_waits::Began::now();
        let mut handles = Vec::new();
        for _ in 0..4 {
            let cache = Arc::clone(&concurrent_cache);
            let key = key.clone();
            let dir = dir.clone();
            let mock_program = mock_program.clone();
            handles.push(thread::spawn(move || {
                cache.get_or_load(
                    key,
                    || now,
                    || {
                        let plugins = claude_plugins_with(&mock_program, &dir);
                        claude_found_in_dir(&dir, None, &plugins)
                    },
                )
            }));
        }
        for handle in handles {
            assert_eq!(handle.join().expect("concurrent caller"), uncached_found);
        }
        let concurrent_lasted = concurrent_begin.lasted();

        let invocations = fs::read_to_string(&count_path)
            .expect("read count log")
            .lines()
            .count();
        assert_eq!(invocations, 2);
        eprintln!(
            "skills cache bench (5 plugins, 50 files): uncached={uncached_lasted:?}, \
             cold_cached={cold_lasted:?}, warm_hit={cached_lasted:?}, \
             4x_concurrent={concurrent_lasted:?}, total_cli_calls={invocations} (1 sequential + 1 concurrent)"
        );
    }

    #[test]
    #[ignore = "starts `claude`: run it with `dev skills [dir]`"]
    fn the_finder_finds_what_claude_code_runs() {
        use std::collections::BTreeSet;
        use std::path::Path;
        use std::process::Stdio;

        fn commands(dir: &Path, args: &[&str]) -> BTreeSet<String> {
            let mut claude = Command::new("claude");
            for (key, _) in std::env::vars() {
                let session = key.starts_with("CLAUDE") && key != "CLAUDE_CONFIG_DIR";
                if session || key.starts_with("LUNE") {
                    claude.env_remove(key);
                }
            }
            let said = claude
                .current_dir(dir)
                .args(["-p", "x", "--output-format", "stream-json", "--verbose"])
                .args(["--model", "lune-no-such-model"])
                .args(args)
                .stdin(Stdio::null())
                .output()
                .expect("claude");
            let init = String::from_utf8_lossy(&said.stdout)
                .lines()
                .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
                .find(|event| event["subtype"] == "init")
                .expect("claude -p said its init");
            let names = init["slash_commands"].as_array().into_iter().flatten();
            names
                .filter_map(serde_json::Value::as_str)
                .map(str::to_owned)
                .collect()
        }

        let dir = std::env::var("LUNE_SKILLS_DIR").unwrap_or_else(|_| ".".to_owned());
        let lune: BTreeSet<String> = claude_found_at(Path::new(&dir))
            .iter()
            .map(|skill| skill.name.to_string())
            .collect();

        let none = tempfile::tempdir().expect("a directory");
        let own = commands(none.path(), &["--setting-sources", "local"]);

        let there = commands(Path::new(&dir), &[]);
        let synced = ["anthropic-skills:", "claude-ai:"];
        let brought =
            |name: &&String| own.contains(*name) || synced.iter().any(|at| name.starts_with(at));
        let finder_alone: Vec<&String> = lune.difference(&there).collect();
        let claude_alone: Vec<&String> = there
            .difference(&lune)
            .filter(|name| !brought(name))
            .collect();
        assert!(
            finder_alone.is_empty() && claude_alone.is_empty(),
            "in {dir}, the finder alone finds {finder_alone:?}, and Claude Code alone runs \
             {claude_alone:?}"
        );
    }
}

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use toml::Value;

use crate::config_file::{OwnerPolicy, read_config_file};
use crate::git::{self, OsDir};
use crate::prunes::name_of;

pub const DEFAULT_REBUILDABLE: &[&str] = &[
    ".DS_Store",
    ".astro/",
    ".build/",
    ".cache/",
    ".coverage",
    ".direnv/",
    ".eslintcache",
    ".gradle/",
    ".mypy_cache/",
    ".next/",
    ".nox/",
    ".nuxt/",
    ".output/",
    ".parcel-cache/",
    ".pnpm-store/",
    ".pytest_cache/",
    ".ruff_cache/",
    ".svelte-kit/",
    ".tox/",
    ".turbo/",
    ".venv/",
    ".vite/",
    ".wrangler/",
    ".zig-cache/",
    "DerivedData/",
    "__pycache__/",
    "build/",
    "coverage/",
    "dist/",
    "htmlcov/",
    "mutants.out/",
    "node_modules/",
    "out/",
    "storybook-static/",
    "target/",
    "venv/",
    "zig-out/",
    "*.egg-info/",
    "*.pb.go",
    "*.pyc",
    "*.pyo",
    "*.tsbuildinfo",
    "*_pb2.py",
    "*_pb2.pyi",
];

const PATTERNS_MAX: usize = 256;
const PATTERN_BYTES_MAX: usize = 256;
const PATTERN_SEGMENTS_MAX: usize = 32;
const PROJECTS_MAX: usize = 256;
const PROJECT_NAME_BYTES_MAX: usize = 128;
const WARNINGS_MAX: usize = 64;

const PRUNE_KEYS: [&str; 3] = ["rebuildable", "extra_rebuildable", "projects"];
const PROJECT_KEYS: [&str; 1] = ["rebuildable"];

const _: () = assert!(PATTERNS_MAX >= DEFAULT_REBUILDABLE.len());
const _: () = assert!(PATTERN_BYTES_MAX > 0);
const _: () = assert!(PATTERN_SEGMENTS_MAX > 0);
const _: () = assert!(PROJECTS_MAX > 0);
const _: () = assert!(PROJECT_NAME_BYTES_MAX > 0);
const _: () = assert!(WARNINGS_MAX > 0);

#[expect(clippy::assert_is_empty, reason = "assert_ne! is not const")]
const _: () = {
    let mut index = 0;
    while index < DEFAULT_REBUILDABLE.len() {
        let bytes = DEFAULT_REBUILDABLE[index].as_bytes();
        assert!(!bytes.is_empty());
        assert!(bytes.len() <= PATTERN_BYTES_MAX);
        assert!(bytes[0] != b'!');
        let mut byte = 0;
        while byte < bytes.len() {
            assert!(bytes[byte] != 0);
            byte += 1;
        }
        index += 1;
    }
};

#[derive(Clone, Debug, PartialEq, Eq)]
enum Segment {
    GlobStar,
    Glob(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RebuildablePattern {
    raw: String,
    anchored: bool,
    dir_only: bool,
    segments: Vec<Segment>,
}

impl RebuildablePattern {
    pub fn parse(raw: &str) -> Result<Self, String> {
        if raw.is_empty() {
            return Err("pattern must not be empty".to_owned());
        }
        if raw.len() > PATTERN_BYTES_MAX {
            return Err(format!("pattern exceeds {PATTERN_BYTES_MAX} bytes"));
        }
        if raw.trim() != raw {
            return Err("pattern must not have leading or trailing whitespace".to_owned());
        }
        if raw.chars().any(char::is_control) {
            return Err("pattern must not contain control characters".to_owned());
        }
        if raw.starts_with('!') {
            return Err("negation patterns are not supported".to_owned());
        }
        let (has_leading_slash, without_leading) = match raw.strip_prefix('/') {
            Some(rest) => (true, rest),
            None => (false, raw),
        };
        let (dir_only, body) = if let Some(rest) = without_leading.strip_suffix("/**") {
            (true, rest)
        } else if let Some(rest) = without_leading.strip_suffix('/') {
            (true, rest)
        } else {
            (false, without_leading)
        };
        if body.is_empty() {
            return Err("pattern must name a path".to_owned());
        }
        let mut segments = Vec::new();
        for part in body.split('/') {
            if part.is_empty() {
                return Err("pattern must not contain empty path segments".to_owned());
            }
            if part == "." || part == ".." {
                return Err(format!("pattern must not contain `{part}` segments"));
            }
            if segments.len() >= PATTERN_SEGMENTS_MAX {
                return Err(format!(
                    "pattern exceeds {PATTERN_SEGMENTS_MAX} path segments"
                ));
            }
            let segment = if part == "**" {
                Segment::GlobStar
            } else if part.contains("**") {
                return Err("use `**` only as a full path segment".to_owned());
            } else {
                Segment::Glob(part.to_owned())
            };
            if matches!(
                (segments.last(), &segment),
                (Some(Segment::GlobStar), Segment::GlobStar)
            ) {
                continue;
            }
            segments.push(segment);
        }
        assert_ne!(segments, [] as [Segment; 0]);
        assert!(segments.len() <= PATTERN_SEGMENTS_MAX);
        if segments
            .iter()
            .all(|segment| matches!(segment, Segment::GlobStar))
        {
            return Err("pattern must name a path, not only `**`".to_owned());
        }
        let anchored = has_leading_slash || segments.len() > 1;
        Ok(Self {
            raw: raw.to_owned(),
            anchored,
            dir_only,
            segments,
        })
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.raw
    }

    #[must_use]
    pub fn matches_dir(&self, components: &[&str]) -> bool {
        self.matches_path(components, true)
    }

    #[must_use]
    pub fn matches_entry(&self, components: &[&str], leaf_is_dir: bool) -> bool {
        if components.is_empty() {
            return false;
        }
        for prefix_len in 1..components.len() {
            if self.matches_path(&components[..prefix_len], true) {
                return true;
            }
        }
        self.matches_path(components, leaf_is_dir)
    }

    fn matches_path(&self, components: &[&str], is_dir: bool) -> bool {
        if components.is_empty() {
            return false;
        }
        if self.dir_only && !is_dir {
            return false;
        }
        if self.anchored {
            segments_match(&self.segments, components)
        } else {
            assert_eq!(self.segments.len(), 1);
            let Some(leaf) = components.last() else {
                return false;
            };
            match &self.segments[0] {
                Segment::GlobStar => true,
                Segment::Glob(glob) => glob_match(glob, leaf),
            }
        }
    }
}

fn glob_match(pattern: &str, value: &str) -> bool {
    let pattern_chars: Vec<char> = pattern.chars().collect();
    let value_chars: Vec<char> = value.chars().collect();
    let mut pi = 0;
    let mut vi = 0;
    let mut star: Option<(usize, usize)> = None;
    while vi < value_chars.len() {
        if let Some(&pch) = pattern_chars.get(pi) {
            if pch == '*' {
                star = Some((pi, vi));
                pi += 1;
                continue;
            }
            if pch == '?' || pch == value_chars[vi] {
                pi += 1;
                vi += 1;
                continue;
            }
        }
        if let Some((star_pi, star_vi)) = star {
            let next_vi = star_vi + 1;
            star = Some((star_pi, next_vi));
            pi = star_pi + 1;
            vi = next_vi;
        } else {
            return false;
        }
    }
    while pattern_chars.get(pi) == Some(&'*') {
        pi += 1;
    }
    pi == pattern_chars.len()
}

fn segments_match(pattern: &[Segment], path: &[&str]) -> bool {
    let mut pi = 0;
    let mut ti = 0;
    let mut star: Option<(usize, usize)> = None;
    while ti < path.len() {
        if let Some(segment) = pattern.get(pi) {
            match segment {
                Segment::GlobStar => {
                    star = Some((pi, ti));
                    pi += 1;
                    continue;
                }
                Segment::Glob(glob) if glob_match(glob, path[ti]) => {
                    pi += 1;
                    ti += 1;
                    continue;
                }
                Segment::Glob(_) => {}
            }
        }
        if let Some((star_pi, star_ti)) = star {
            let next_ti = star_ti + 1;
            star = Some((star_pi, next_ti));
            pi = star_pi + 1;
            ti = next_ti;
        } else {
            return false;
        }
    }
    while matches!(pattern.get(pi), Some(Segment::GlobStar)) {
        pi += 1;
    }
    pi == pattern.len()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RebuildableRules {
    patterns: Vec<RebuildablePattern>,
}

impl Default for RebuildableRules {
    fn default() -> Self {
        Self {
            patterns: default_patterns(),
        }
    }
}

impl RebuildableRules {
    #[must_use]
    pub fn from_patterns(patterns: Vec<RebuildablePattern>) -> Self {
        Self { patterns }
    }

    #[must_use]
    pub fn patterns(&self) -> &[RebuildablePattern] {
        &self.patterns
    }

    #[must_use]
    pub fn matches_dir(&self, components: &[&str]) -> bool {
        self.patterns
            .iter()
            .any(|pattern| pattern.matches_dir(components))
    }

    #[must_use]
    pub fn matches_entry(&self, components: &[&str], leaf_is_dir: bool) -> bool {
        self.patterns
            .iter()
            .any(|pattern| pattern.matches_entry(components, leaf_is_dir))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PruneConfig {
    pub rebuildable: Vec<RebuildablePattern>,
    pub projects: BTreeMap<String, Vec<RebuildablePattern>>,
}

impl Default for PruneConfig {
    fn default() -> Self {
        Self {
            rebuildable: default_patterns(),
            projects: BTreeMap::new(),
        }
    }
}

impl PruneConfig {
    #[must_use]
    pub fn rules_for_project(&self, project: Option<&str>) -> RebuildableRules {
        let extra = project.and_then(|name| self.projects.get(name));
        let capacity = self.rebuildable.len() + extra.map_or(0, Vec::len);
        let mut patterns = Vec::with_capacity(capacity);
        patterns.extend(self.rebuildable.iter().cloned());
        if let Some(extra) = extra {
            patterns.extend(extra.iter().cloned());
        }
        RebuildableRules { patterns }
    }

    #[must_use]
    pub fn rules_for_common(&self, common: &OsDir) -> RebuildableRules {
        let holder = git::holder(common.as_str());
        let project = holder.as_deref().map(name_of);
        self.rules_for_project(project)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoadedPrune {
    Resolved(PruneConfig),
    Fallback,
}

impl LoadedPrune {
    #[must_use]
    pub fn effective(&self) -> PruneConfig {
        match self {
            LoadedPrune::Resolved(config) => config.clone(),
            LoadedPrune::Fallback => PruneConfig::default(),
        }
    }

    #[must_use]
    pub fn or_keep(&self, previous: &PruneConfig) -> PruneConfig {
        match self {
            LoadedPrune::Resolved(config) => config.clone(),
            LoadedPrune::Fallback => previous.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedPrune {
    pub prune: LoadedPrune,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadedPruneFile {
    pub config: PruneConfig,
    pub warnings: Vec<String>,
}

#[must_use]
pub fn config_path() -> Option<PathBuf> {
    crate::config_file::config_path()
}

#[must_use]
pub fn load() -> LoadedPruneFile {
    let Some(path) = config_path() else {
        return LoadedPruneFile {
            config: PruneConfig::default(),
            warnings: Vec::new(),
        };
    };
    load_from(&path)
}

#[must_use]
pub fn load_from(path: &Path) -> LoadedPruneFile {
    match read_config_file(path, OwnerPolicy::CurrentUserOnly) {
        Ok(Some(content)) => parse_toml(&content),
        Ok(None) => LoadedPruneFile {
            config: PruneConfig::default(),
            warnings: Vec::new(),
        },
        Err(error) => LoadedPruneFile {
            config: PruneConfig::default(),
            warnings: vec![format!("{}: {}", path.display(), error.format_reason())],
        },
    }
}

#[must_use]
pub fn parse_toml(content: &str) -> LoadedPruneFile {
    let table: Value = match toml::from_str(content) {
        Ok(value) => value,
        Err(error) => {
            return LoadedPruneFile {
                config: PruneConfig::default(),
                warnings: vec![format!("config.toml did not parse: {error}")],
            };
        }
    };
    let parsed = parse_from_table(&table);
    LoadedPruneFile {
        config: parsed.prune.effective(),
        warnings: parsed.warnings,
    }
}

#[must_use]
pub fn parse_from_table(table: &Value) -> ParsedPrune {
    let Some(section) = table.get("prune") else {
        return ParsedPrune {
            prune: LoadedPrune::Resolved(PruneConfig::default()),
            warnings: Vec::new(),
        };
    };
    let Some(section) = section.as_table() else {
        return ParsedPrune {
            prune: LoadedPrune::Fallback,
            warnings: vec!["[prune] must be a table".to_owned()],
        };
    };
    if let Some(unknown) = section
        .keys()
        .find(|key| !PRUNE_KEYS.contains(&key.as_str()))
    {
        return ParsedPrune {
            prune: LoadedPrune::Fallback,
            warnings: vec![format!(
                "[prune] has unknown key {unknown:?}; expected rebuildable, extra_rebuildable, or projects"
            )],
        };
    }
    let mut warnings = Vec::new();
    let mut rebuildable = match section.get("rebuildable") {
        None => default_patterns(),
        Some(raw) => match parse_pattern_array(raw, "rebuildable") {
            Ok(patterns) => patterns,
            Err(why) => {
                return ParsedPrune {
                    prune: LoadedPrune::Fallback,
                    warnings: vec![format!("[prune] {why}")],
                };
            }
        },
    };
    if let Some(raw) = section.get("extra_rebuildable") {
        match parse_pattern_array(raw, "extra_rebuildable") {
            Ok(extra) => rebuildable.extend(extra),
            Err(why) => {
                return ParsedPrune {
                    prune: LoadedPrune::Fallback,
                    warnings: vec![format!("[prune] {why}")],
                };
            }
        }
    }
    let mut projects = BTreeMap::new();
    if let Some(raw_projects) = section.get("projects") {
        let Some(projects_table) = raw_projects.as_table() else {
            return ParsedPrune {
                prune: LoadedPrune::Fallback,
                warnings: vec!["[prune.projects] must be a table keyed by project name".to_owned()],
            };
        };
        if projects_table.len() > PROJECTS_MAX {
            return ParsedPrune {
                prune: LoadedPrune::Fallback,
                warnings: vec![format!(
                    "[prune.projects] has more than {PROJECTS_MAX} entries"
                )],
            };
        }
        for (raw_name, project_value) in projects_table {
            if let Err(why) = validate_project_name(raw_name) {
                push_warning(
                    &mut warnings,
                    format!("[prune.projects.{raw_name:?}] {why}"),
                );
                continue;
            }
            match parse_project_section(project_value) {
                Ok(patterns) => {
                    if !patterns.is_empty() {
                        projects.insert(raw_name.clone(), patterns);
                    }
                }
                Err(why) => {
                    push_warning(&mut warnings, format!("[prune.projects.{raw_name}] {why}"));
                }
            }
        }
    }
    assert!(projects.len() <= PROJECTS_MAX);
    assert!(warnings.len() <= WARNINGS_MAX);
    ParsedPrune {
        prune: LoadedPrune::Resolved(PruneConfig {
            rebuildable,
            projects,
        }),
        warnings,
    }
}

fn default_patterns() -> Vec<RebuildablePattern> {
    DEFAULT_REBUILDABLE
        .iter()
        .map(|raw| RebuildablePattern::parse(raw).expect("built-in default pattern is valid"))
        .collect()
}

fn validate_project_name(raw: &str) -> Result<(), String> {
    if raw.trim().is_empty() || raw.trim() != raw {
        return Err(
            "project name must be non-empty without leading or trailing whitespace".to_owned(),
        );
    }
    if raw.len() > PROJECT_NAME_BYTES_MAX {
        return Err(format!(
            "project name exceeds {PROJECT_NAME_BYTES_MAX} bytes"
        ));
    }
    if raw.chars().any(char::is_control) {
        return Err("project name must not contain control characters".to_owned());
    }
    Ok(())
}

fn parse_project_section(value: &Value) -> Result<Vec<RebuildablePattern>, String> {
    let table = value
        .as_table()
        .ok_or_else(|| "must be a table".to_owned())?;
    if let Some(unknown) = table
        .keys()
        .find(|key| !PROJECT_KEYS.contains(&key.as_str()))
    {
        return Err(format!("has unknown key {unknown:?}; expected rebuildable"));
    }
    match table.get("rebuildable") {
        None => Ok(Vec::new()),
        Some(raw) => parse_pattern_array(raw, "rebuildable"),
    }
}

fn parse_pattern_array(value: &Value, key: &str) -> Result<Vec<RebuildablePattern>, String> {
    let items = value
        .as_array()
        .ok_or_else(|| format!("{key} must be an array of pattern strings"))?;
    if items.len() > PATTERNS_MAX {
        return Err(format!(
            "{key} lists {} patterns, exceeding limit of {PATTERNS_MAX}",
            items.len()
        ));
    }
    let mut patterns = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let raw = item
            .as_str()
            .ok_or_else(|| format!("{key}[{index}] must be a string"))?;
        let parsed = RebuildablePattern::parse(raw)
            .map_err(|why| format!("{key}[{index}] ({raw:?}): {why}"))?;
        patterns.push(parsed);
    }
    assert!(patterns.len() <= PATTERNS_MAX);
    Ok(patterns)
}

fn push_warning(warnings: &mut Vec<String>, message: String) {
    if warnings.len() < WARNINGS_MAX {
        warnings.push(message);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_patterns_parse_and_match_common_build_and_cache_paths() {
        let rules = RebuildableRules::default();
        assert_ne!(rules.patterns(), []);

        for (path, is_dir) in [
            (&["target"][..], true),
            (&["crates", "app", "target"][..], true),
            (&["target", "debug", "app"][..], false),
            (&[".ruff_cache", ".gitignore"][..], false),
            (&[".ruff_cache", "0.17.8"][..], true),
            (&[".ruff_cache", "CACHEDIR.TAG"][..], false),
            (&["web", "build"][..], true),
            (&["web", "build", "bundle.js"][..], false),
            (&["mutants.out"][..], true),
            (&["mutants.out", "outcomes.json"][..], false),
            (&["node_modules"][..], true),
            (&["web", "node_modules", "pkg", "index.js"][..], false),
            (&["pkg", "mod.pyc"][..], false),
            (&["proto", "api.pb.go"][..], false),
            (&[".DS_Store"][..], false),
        ] {
            assert!(
                rules.matches_entry(path, is_dir),
                "expected default rules to match {path:?} (dir={is_dir})"
            );
        }

        for (path, is_dir) in [
            (&[".env"][..], false),
            (&[".env.local"][..], false),
            (&["secrets", "prod.env"][..], false),
            (&["test.db"][..], false),
            (&[".pre-commit-config.yaml"][..], false),
            (&["target"][..], false),
            (&["node_modules"][..], false),
            (&[".direnv"][..], false),
            (&["notes.txt"][..], false),
        ] {
            assert!(
                !rules.matches_entry(path, is_dir),
                "expected default rules NOT to match {path:?} (dir={is_dir})"
            );
        }
    }

    #[test]
    fn anchored_unanchored_globstar_and_dir_only_patterns_behave_like_gitignore() {
        let root_build = RebuildablePattern::parse("/build/").unwrap();
        assert!(root_build.matches_entry(&["build"], true));
        assert!(root_build.matches_entry(&["build", "out.js"], false));
        assert!(!root_build.matches_entry(&["web", "build"], true));
        assert!(!root_build.matches_entry(&["build"], false));

        let web_build = RebuildablePattern::parse("web/build/").unwrap();
        assert!(web_build.matches_entry(&["web", "build"], true));
        assert!(web_build.matches_entry(&["web", "build", "index.html"], false));
        assert!(!web_build.matches_entry(&["other", "web", "build"], true));
        assert!(!web_build.matches_entry(&["web", "build"], false));

        let web_build_globstar = RebuildablePattern::parse("web/build/**").unwrap();
        assert!(web_build_globstar.matches_entry(&["web", "build"], true));
        assert!(web_build_globstar.matches_entry(&["web", "build", "a", "b"], false));
        assert!(!web_build_globstar.matches_entry(&["web", "build"], false));

        let deep_gen = RebuildablePattern::parse("src/**/*.gen.rs").unwrap();
        assert!(deep_gen.matches_entry(&["src", "api.gen.rs"], false));
        assert!(deep_gen.matches_entry(&["src", "a", "b", "api.gen.rs"], false));
        assert!(!deep_gen.matches_entry(&["other", "api.gen.rs"], false));
        assert!(!deep_gen.matches_entry(&["src", "api.rs"], false));

        let file_or_dir = RebuildablePattern::parse("tmp-data").unwrap();
        assert!(file_or_dir.matches_entry(&["tmp-data"], false));
        assert!(file_or_dir.matches_entry(&["tmp-data"], true));
        assert!(file_or_dir.matches_entry(&["tmp-data", "x"], false));
        assert!(file_or_dir.matches_entry(&["sub", "tmp-data"], false));

        let single_char = RebuildablePattern::parse("test-?.sqlite").unwrap();
        assert!(single_char.matches_entry(&["test-1.sqlite"], false));
        assert!(!single_char.matches_entry(&["test-12.sqlite"], false));
    }

    #[test]
    fn rejects_invalid_patterns() {
        for bad in [
            "",
            "/",
            "/**",
            " target/",
            "target/ ",
            "!target/",
            "a//b",
            "./build",
            "../outside",
            "a/../b",
            "a**b",
            "bad\nname",
        ] {
            assert!(
                RebuildablePattern::parse(bad).is_err(),
                "expected invalid pattern {bad:?} to be rejected"
            );
        }
    }

    #[test]
    fn parses_global_extra_and_per_project_prune_config() {
        let loaded = parse_toml(
            r#"
[prune]
extra_rebuildable = [".pre-commit-config.yaml"]

[prune.projects.myapp]
rebuildable = ["test.db", "web/generated/"]
"#,
        );
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        let default_rules = loaded.config.rules_for_project(None);
        assert!(default_rules.matches_entry(&["target"], true));
        assert!(default_rules.matches_entry(&[".pre-commit-config.yaml"], false));
        assert!(!default_rules.matches_entry(&["test.db"], false));

        let app_rules = loaded.config.rules_for_project(Some("myapp"));
        assert!(app_rules.matches_entry(&["target"], true));
        assert!(app_rules.matches_entry(&[".pre-commit-config.yaml"], false));
        assert!(app_rules.matches_entry(&["test.db"], false));
        assert!(app_rules.matches_entry(&["web", "generated", "schema.ts"], false));

        let other_rules = loaded.config.rules_for_project(Some("other"));
        assert!(!other_rules.matches_entry(&["test.db"], false));
    }

    #[test]
    fn explicit_rebuildable_replaces_defaults_and_can_be_empty() {
        let loaded = parse_toml(
            r#"
[prune]
rebuildable = []

[prune.projects.myapp]
rebuildable = ["custom/"]
"#,
        );
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        let app_rules = loaded.config.rules_for_project(Some("myapp"));
        assert!(!app_rules.matches_entry(&["target"], true));
        assert!(app_rules.matches_entry(&["custom"], true));
    }

    #[test]
    fn invalid_prune_sections_warn_and_fall_back_safely() {
        for broken in [
            "prune = 1\n",
            "[prune]\nunknown = []\n",
            "[prune]\nrebuildable = \"target/\"\n",
            "[prune]\nrebuildable = [\"!keep\"]\n",
            "[prune]\nextra_rebuildable = [123]\n",
            "[prune]\nprojects = []\n",
        ] {
            let value: Value = toml::from_str(broken).unwrap();
            let parsed = parse_from_table(&value);
            assert_eq!(parsed.prune, LoadedPrune::Fallback, "{broken}");
            assert_eq!(parsed.warnings.len(), 1, "{broken}: {:?}", parsed.warnings);
        }

        let partial = parse_toml(
            r#"
[prune.projects.good]
rebuildable = ["good/"]

[prune.projects.bad]
rebuildable = ["../escape"]
"#,
        );
        assert_eq!(partial.warnings.len(), 1, "{:?}", partial.warnings);
        assert!(
            partial
                .config
                .rules_for_project(Some("good"))
                .matches_entry(&["good"], true)
        );
        assert!(
            !partial
                .config
                .rules_for_project(Some("bad"))
                .matches_entry(&["good"], true)
        );
    }
}

use std::env;
use std::fs::{self, File};
use std::io::{ErrorKind, Read as _};
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use lune_domain::projects::Dir;
use rustix::fs::{Mode, OFlags};
use toml::Value;

use crate::answers::ANSWER_BYTES_MAX;
use crate::state;

pub const PASS_SECS_DEFAULT: u64 = 600;

pub const PASS_SECS_MIN: u64 = 1;

pub const PASS_SECS_MAX: u64 = 86_400;

pub const ORCHESTRATORS_DIR: &str = "orchestrators";

pub const COMMON_FILE: &str = "common.md";

pub const MAIN_FILE: &str = "main.md";

pub const MAIN_STATE_FOLDER: &str = "Orchestrator";

pub const PASS_PROMPT: &str = "run one pass";

pub const SKILL: &str = include_str!("../../../../skills/lune-orchestrator/SKILL.md");

const SKILL_NAME: &str = "lune-orchestrator";

const CONFIG_BYTES_MAX: usize = 1024 * 1024;

const CONFIG_KEYS_MAX: usize = 64;

const CONFIG_WARNINGS_MAX: usize = 16;

const ORCHESTRATORS_KEYS: [&str; 1] = ["pass_secs"];

const _: () = assert!(PASS_SECS_MIN > 0);
const _: () = assert!(PASS_SECS_DEFAULT >= PASS_SECS_MIN);
const _: () = assert!(PASS_SECS_DEFAULT <= PASS_SECS_MAX);
const _: () = assert!(CONFIG_BYTES_MAX > 0);
const _: () = assert!(CONFIG_KEYS_MAX > 0);
const _: () = assert!(CONFIG_WARNINGS_MAX > 0);
const _: () = assert!(!PASS_PROMPT.is_empty() && PASS_PROMPT.len() < ANSWER_BYTES_MAX);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct PassSecs(u64);

impl PassSecs {
    pub const DEFAULT: PassSecs = PassSecs(PASS_SECS_DEFAULT);

    #[must_use]
    pub const fn from_secs(secs: u64) -> Option<PassSecs> {
        if secs < PASS_SECS_MIN || secs > PASS_SECS_MAX {
            return None;
        }
        Some(PassSecs(secs))
    }

    #[must_use]
    pub const fn as_secs(self) -> u64 {
        self.0
    }

    #[must_use]
    pub const fn as_duration(self) -> Duration {
        Duration::from_secs(self.0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OrchestratorConfig {
    pub pass_secs: PassSecs,
    pub warnings: Vec<String>,
}

impl Default for OrchestratorConfig {
    fn default() -> Self {
        OrchestratorConfig {
            pass_secs: PassSecs::DEFAULT,
            warnings: Vec::new(),
        }
    }
}

impl OrchestratorConfig {
    #[must_use]
    pub const fn pass_interval(&self) -> Duration {
        self.pass_secs.as_duration()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BriefTarget {
    Main,
    Project(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FileStamp {
    dev: u64,
    ino: u64,
    modified: Option<SystemTime>,
    len: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum StampState {
    #[default]
    Unchecked,
    Missing,
    Present(FileStamp),
}

#[derive(Default)]
pub struct CachedConfig {
    stamp: StampState,
    config: OrchestratorConfig,
}

impl CachedConfig {
    pub fn current(&mut self) -> &OrchestratorConfig {
        let Some(path) = config_path() else {
            self.stamp = StampState::Missing;
            self.config = OrchestratorConfig::default();
            return &self.config;
        };
        let next = match fs::metadata(&path) {
            Ok(meta) => StampState::Present(FileStamp {
                dev: meta.dev(),
                ino: meta.ino(),
                modified: meta.modified().ok(),
                len: meta.len(),
            }),
            Err(error) if error.kind() == ErrorKind::NotFound => StampState::Missing,
            Err(_) => {
                self.stamp = StampState::Unchecked;
                self.config = load_from(&path);
                return &self.config;
            }
        };
        if next != self.stamp {
            self.stamp = next;
            self.config = load_from(&path);
        }
        &self.config
    }
}

fn config_root() -> Option<PathBuf> {
    let abs = |name: &str| {
        env::var_os(name)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    let dir = abs("XDG_CONFIG_HOME").or_else(|| abs("HOME").map(|home| home.join(".config")))?;
    Some(dir.join("lune"))
}

#[must_use]
pub fn config_path() -> Option<PathBuf> {
    Some(config_root()?.join("config.toml"))
}

#[must_use]
pub fn orchestrators_dir() -> Option<PathBuf> {
    Some(config_root()?.join(ORCHESTRATORS_DIR))
}

pub fn main_folder() -> Result<Dir, String> {
    let folder = state::path(MAIN_STATE_FOLDER)
        .map_err(|unset| format!("lune has no main orchestrator folder: {unset}"))?;
    fs::create_dir_all(&folder)
        .map_err(|error| format!("main orchestrator folder {}: {error}", folder.display()))?;
    let real = fs::canonicalize(&folder)
        .map_err(|error| format!("main orchestrator folder {}: {error}", folder.display()))?;
    let utf8 = real
        .to_str()
        .ok_or_else(|| format!("main orchestrator folder {} is not UTF-8", real.display()))?;
    write_skills(&real)
        .map_err(|error| format!("main orchestrator folder {}: {error}", real.display()))?;
    Dir::parse(utf8)
}

#[must_use]
pub fn main_folder_found() -> Option<PathBuf> {
    let folder = state::path(MAIN_STATE_FOLDER).ok()?;
    fs::canonicalize(folder).ok()
}

fn skill_path(folder: &Path) -> PathBuf {
    folder
        .join(".claude")
        .join("skills")
        .join(SKILL_NAME)
        .join("SKILL.md")
}

fn write_skills(folder: &Path) -> std::io::Result<()> {
    let skills = folder.join(".claude").join("skills");
    for (name, text) in [(SKILL_NAME, SKILL), ("lune", crate::asks::SKILL)] {
        let path = skills.join(name).join("SKILL.md");
        if fs::read_to_string(&path).is_ok_and(|there| there == text) {
            continue;
        }
        fs::create_dir_all(skills.join(name))?;
        fs::write(&path, text)?;
    }
    Ok(())
}

#[must_use]
pub fn load() -> OrchestratorConfig {
    let Some(path) = config_path() else {
        return OrchestratorConfig::default();
    };
    load_from(&path)
}

#[must_use]
pub fn load_from(path: &Path) -> OrchestratorConfig {
    match read_owned_file(path, CONFIG_BYTES_MAX) {
        Ok(Some(text)) => parse_toml(&text),
        Ok(None) => OrchestratorConfig::default(),
        Err(why) => OrchestratorConfig {
            pass_secs: PassSecs::DEFAULT,
            warnings: vec![why],
        },
    }
}

#[must_use]
pub fn parse_toml(content: &str) -> OrchestratorConfig {
    let mut loaded = OrchestratorConfig::default();
    let table: Value = match toml::from_str(content) {
        Ok(value) => value,
        Err(error) => {
            push_warning(
                &mut loaded.warnings,
                format!("config.toml did not parse: {error}"),
            );
            return loaded;
        }
    };
    let Some(section) = table.get("orchestrators") else {
        return loaded;
    };
    let Some(section) = section.as_table() else {
        push_warning(
            &mut loaded.warnings,
            "[orchestrators] must be a table".to_owned(),
        );
        return loaded;
    };
    for (seen, (key, value)) in section.iter().enumerate() {
        if seen >= CONFIG_KEYS_MAX {
            push_warning(
                &mut loaded.warnings,
                format!("[orchestrators] has more than {CONFIG_KEYS_MAX} keys; remaining skipped"),
            );
            break;
        }
        if !ORCHESTRATORS_KEYS.contains(&key.as_str()) {
            push_warning(
                &mut loaded.warnings,
                format!("unknown setting orchestrators.{key}"),
            );
            continue;
        }
        match parse_pass_secs(value) {
            Ok(secs) => loaded.pass_secs = secs,
            Err(why) => push_warning(&mut loaded.warnings, why),
        }
    }
    assert!(loaded.pass_secs.as_secs() >= PASS_SECS_MIN);
    assert!(loaded.pass_secs.as_secs() <= PASS_SECS_MAX);
    assert!(loaded.warnings.len() <= CONFIG_WARNINGS_MAX);
    loaded
}

fn parse_pass_secs(value: &Value) -> Result<PassSecs, String> {
    let Some(raw) = value.as_integer() else {
        return Err("orchestrators.pass_secs must be an integer".to_owned());
    };
    let range =
        || format!("orchestrators.pass_secs must be between {PASS_SECS_MIN} and {PASS_SECS_MAX}");
    let secs = u64::try_from(raw).map_err(|_| range())?;
    PassSecs::from_secs(secs).ok_or_else(range)
}

fn push_warning(warnings: &mut Vec<String>, message: String) {
    if warnings.len() < CONFIG_WARNINGS_MAX {
        warnings.push(message);
    }
}

pub fn brief_for(target: &BriefTarget) -> Result<String, String> {
    let skill = main_folder().map(|main| skill_path(main.as_path()))?;
    assert!(skill.is_absolute());
    let Some(dir) = orchestrators_dir() else {
        return Ok(default_brief(target, &skill));
    };
    brief_in(&dir, target, &skill)
}

fn skilled(skill: &Path) -> String {
    format!(
        "the {SKILL_NAME} skill (read {}), and run one pass.",
        skill.display()
    )
}

pub fn brief_in(dir: &Path, target: &BriefTarget, skill: &Path) -> Result<String, String> {
    let target_file = match target {
        BriefTarget::Main => MAIN_FILE.to_owned(),
        BriefTarget::Project(name) => {
            if !safe_filename_stem(name) {
                return Err(format!(
                    "project name {name:?} is not a safe orchestrator brief filename"
                ));
            }
            format!("{name}.md")
        }
    };
    let common = read_brief_file(&dir.join(COMMON_FILE))?;
    let specific = read_brief_file(&dir.join(&target_file))?;
    let mut parts: Vec<&str> = Vec::with_capacity(3);
    if let Some(text) = common.as_deref() {
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            parts.push(trimmed);
        }
    }
    if let Some(text) = specific.as_deref() {
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            parts.push(trimmed);
        }
    }
    let skilled = skilled(skill);
    let closing = if parts.is_empty() {
        default_brief(target, skill)
    } else {
        match target {
            BriefTarget::Main => {
                format!("You are the main orchestrator. Follow the rules above and {skilled}")
            }
            BriefTarget::Project(name) => {
                format!("You are the {name} orchestrator. Follow the rules above and {skilled}")
            }
        }
    };
    parts.push(&closing);
    let combined = parts.join("\n\n");
    if combined.len() > ANSWER_BYTES_MAX {
        return Err(format!(
            "orchestrator brief is {} bytes, over the {ANSWER_BYTES_MAX} bytes lune types",
            combined.len()
        ));
    }
    assert_ne!(combined.trim(), "");
    assert!(combined.len() <= ANSWER_BYTES_MAX);
    Ok(combined)
}

fn default_brief(target: &BriefTarget, skill: &Path) -> String {
    let skilled = skilled(skill);
    match target {
        BriefTarget::Main => format!("You are the main orchestrator. Follow {skilled}"),
        BriefTarget::Project(name) => {
            format!("You are the {name} orchestrator. Follow {skilled}")
        }
    }
}

fn safe_filename_stem(stem: &str) -> bool {
    !stem.is_empty()
        && stem != "."
        && stem != ".."
        && !stem.contains('/')
        && !stem.contains('\\')
        && !stem.contains('\0')
        && !stem.contains("..")
}

fn read_brief_file(path: &Path) -> Result<Option<String>, String> {
    read_owned_file(path, ANSWER_BYTES_MAX)
}

fn read_owned_file(path: &Path, bytes_max: usize) -> Result<Option<String>, String> {
    assert!(bytes_max > 0);
    let flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let fd = match rustix::fs::open(path, flags, Mode::empty()) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::NOENT) => return Ok(None),
        Err(error) => return Err(format!("{}: {error}", path.display())),
    };
    let file = File::from(fd);
    let meta = file
        .metadata()
        .map_err(|error| format!("{}: {error}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    let uid = rustix::process::getuid().as_raw();
    let owner = meta.uid();
    if owner != uid && owner != 0 {
        return Err(format!(
            "{} is owned by uid {owner}, not {uid}",
            path.display()
        ));
    }
    if meta.mode() & 0o022 != 0 {
        return Err(format!("{} is writable by group or others", path.display()));
    }
    let limit = u64::try_from(bytes_max).expect("bytes_max fits u64") + 1;
    let mut bytes = Vec::new();
    file.take(limit)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    if bytes.len() > bytes_max {
        return Err(format!("{} exceeds {bytes_max} bytes", path.display()));
    }
    assert!(bytes.len() <= bytes_max);
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| format!("{} is not UTF-8", path.display()))
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    fn skilled_at() -> PathBuf {
        skill_path(Path::new("/s/Orchestrator"))
    }

    #[test]
    fn defaults_to_600_seconds() {
        let parsed = parse_toml("");
        assert_eq!(parsed.pass_secs, PassSecs::DEFAULT);
        assert_eq!(parsed.warnings, Vec::<String>::new());
    }

    #[test]
    fn reads_orchestrators_pass_secs() {
        let parsed = parse_toml("[orchestrators]\npass_secs = 120\n");
        assert_eq!(parsed.pass_secs, PassSecs::from_secs(120).unwrap());
        assert_eq!(parsed.warnings, Vec::<String>::new());
    }

    #[test]
    fn rejects_invalid_pass_secs_and_keeps_default() {
        let zero = parse_toml("[orchestrators]\npass_secs = 0\n");
        assert_eq!(zero.pass_secs, PassSecs::DEFAULT);
        assert_eq!(zero.warnings.len(), 1);

        let huge = parse_toml("[orchestrators]\npass_secs = 999999\n");
        assert_eq!(huge.pass_secs, PassSecs::DEFAULT);
        assert_eq!(huge.warnings.len(), 1);

        let wrong_type = parse_toml("[orchestrators]\npass_secs = \"fast\"\n");
        assert_eq!(wrong_type.pass_secs, PassSecs::DEFAULT);
        assert_eq!(wrong_type.warnings.len(), 1);
    }

    #[test]
    fn combines_common_and_target_brief_files() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("common.md"), "Shared rules.").unwrap();
        fs::write(dir.path().join("lune.md"), "Lune priorities.").unwrap();
        fs::write(dir.path().join("main.md"), "Main priorities.").unwrap();

        let lune = brief_in(
            dir.path(),
            &BriefTarget::Project("lune".to_owned()),
            &skilled_at(),
        )
        .unwrap();
        assert!(lune.contains("Shared rules."));
        assert!(lune.contains("Lune priorities."));
        assert!(lune.contains("You are the lune orchestrator."));
        assert!(lune.ends_with(
            "Follow the rules above and the lune-orchestrator skill \
             (read /s/Orchestrator/.claude/skills/lune-orchestrator/SKILL.md), and run one pass."
        ));

        let main = brief_in(dir.path(), &BriefTarget::Main, &skilled_at()).unwrap();
        assert!(main.contains("Shared rules."));
        assert!(main.contains("Main priorities."));
        assert!(main.contains("You are the main orchestrator."));
    }

    #[test]
    fn missing_brief_files_fall_back_to_default_brief() {
        let dir = tempfile::tempdir().unwrap();
        let brief = brief_in(
            dir.path(),
            &BriefTarget::Project("lune".to_owned()),
            &skilled_at(),
        )
        .unwrap();
        assert_eq!(
            brief,
            "You are the lune orchestrator. Follow the lune-orchestrator skill \
             (read /s/Orchestrator/.claude/skills/lune-orchestrator/SKILL.md), and run one pass."
        );
    }

    #[test]
    fn rejects_path_traversal_in_project_name() {
        let dir = tempfile::tempdir().unwrap();
        for bad in ["", ".", "..", "../secret", "a/b", "a\\b"] {
            assert!(
                brief_in(
                    dir.path(),
                    &BriefTarget::Project(bad.to_owned()),
                    &skilled_at()
                )
                .is_err(),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn rejects_group_or_world_writable_brief_and_config_files() {
        let dir = tempfile::tempdir().unwrap();
        let brief = dir.path().join("lune.md");
        fs::write(&brief, "Injected prompt.").unwrap();
        fs::set_permissions(&brief, fs::Permissions::from_mode(0o664)).unwrap();
        let err = brief_in(
            dir.path(),
            &BriefTarget::Project("lune".to_owned()),
            &skilled_at(),
        )
        .unwrap_err();
        assert!(err.contains("writable by group or others"), "{err}");

        let cfg_path = dir.path().join("config.toml");
        fs::write(&cfg_path, "[orchestrators]\npass_secs = 15\n").unwrap();
        fs::set_permissions(&cfg_path, fs::Permissions::from_mode(0o666)).unwrap();
        let cfg = load_from(&cfg_path);
        assert_eq!(cfg.pass_secs, PassSecs::DEFAULT);
        assert_eq!(cfg.warnings.len(), 1);
        assert!(cfg.warnings[0].contains("writable by group or others"));
    }
}

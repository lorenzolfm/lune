use std::env;
use std::fmt;
use std::fs::{self, File};
use std::io::{ErrorKind, Read as _};
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use rustix::fs::{Mode, OFlags};
use toml::Value;

use super::tz::TimeOfDay;

const CONFIG_BYTES_MAX: usize = 1024 * 1024;
const CONFIG_KEYS_MAX: usize = 64;
const CONFIG_WARNINGS_MAX: usize = 16;

const _: () = assert!(CONFIG_BYTES_MAX > 0);
const _: () = assert!(CONFIG_KEYS_MAX > 0);
const _: () = assert!(CONFIG_WARNINGS_MAX > 0);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BriefAt(TimeOfDay);

impl BriefAt {
    pub fn parse(raw: &str) -> Result<BriefAt, String> {
        Self::setting("brief_at", raw)
    }

    fn setting(key: &str, raw: &str) -> Result<BriefAt, String> {
        let bytes = raw.as_bytes();
        if bytes.len() != 5
            || bytes[2] != b':'
            || !bytes[0].is_ascii_digit()
            || !bytes[1].is_ascii_digit()
            || !bytes[3].is_ascii_digit()
            || !bytes[4].is_ascii_digit()
        {
            return Err(format!(
                "talk.{key} must be \"HH:MM\" (00:00-23:59), got {raw:?}"
            ));
        }
        let hour = (bytes[0] - b'0') * 10 + (bytes[1] - b'0');
        let minute = (bytes[3] - b'0') * 10 + (bytes[4] - b'0');
        TimeOfDay::new(hour, minute)
            .map(BriefAt)
            .ok_or_else(|| format!("talk.{key} must be \"HH:MM\" (00:00-23:59), got {raw:?}"))
    }

    #[must_use]
    pub const fn time(self) -> TimeOfDay {
        self.0
    }
}

impl fmt::Display for BriefAt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:02}:{:02}", self.0.hour(), self.0.minute())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QueueLimits {
    pub from: BriefAt,
    pub until: BriefAt,
    pub free_gib: u32,
    pub min_percent: u16,
}

impl Default for QueueLimits {
    fn default() -> Self {
        Self {
            from: BriefAt(TimeOfDay::new(20, 0).expect("20:00")),
            until: BriefAt(TimeOfDay::new(8, 0).expect("08:00")),
            free_gib: 20,
            min_percent: 10,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TalkConfig {
    pub brief_at: Option<BriefAt>,
    pub queue: QueueLimits,
    pub warnings: Vec<String>,
    pub queue_warnings: Vec<String>,
    pub general_warnings: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FileStamp {
    dev: u64,
    ino: u64,
    uid: u32,
    mode: u32,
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
    config: TalkConfig,
}

impl CachedConfig {
    pub fn current(&mut self) -> &TalkConfig {
        let Some(path) = config_path() else {
            self.stamp = StampState::Missing;
            self.config = TalkConfig::default();
            return &self.config;
        };
        self.current_at(&path)
    }

    pub fn current_at(&mut self, path: &Path) -> &TalkConfig {
        let next = match fs::metadata(path) {
            Ok(meta) => StampState::Present(FileStamp {
                dev: meta.dev(),
                ino: meta.ino(),
                uid: meta.uid(),
                mode: meta.mode(),
                modified: meta.modified().ok(),
                len: meta.len(),
            }),
            Err(error) if error.kind() == ErrorKind::NotFound => StampState::Missing,
            Err(_) => {
                self.stamp = StampState::Unchecked;
                self.config = load_from(path);
                return &self.config;
            }
        };
        if next != self.stamp {
            self.stamp = next;
            self.config = load_from(path);
        }
        &self.config
    }
}

#[must_use]
pub fn config_path() -> Option<PathBuf> {
    let abs = |name: &str| {
        env::var_os(name)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    let dir = abs("XDG_CONFIG_HOME").or_else(|| abs("HOME").map(|home| home.join(".config")))?;
    Some(dir.join("lune").join("config.toml"))
}

#[must_use]
pub fn load() -> TalkConfig {
    let Some(path) = config_path() else {
        return TalkConfig::default();
    };
    load_from(&path)
}

#[must_use]
pub fn load_from(path: &Path) -> TalkConfig {
    match read_owned_file(path, CONFIG_BYTES_MAX) {
        Ok(Some(text)) => parse_toml(&text),
        Ok(None) => TalkConfig::default(),
        Err(why) => TalkConfig {
            warnings: vec![why.clone()],
            queue_warnings: vec![why],
            ..TalkConfig::default()
        },
    }
}

#[must_use]
pub fn parse_toml(content: &str) -> TalkConfig {
    let mut loaded = TalkConfig::default();
    let table: Value = match toml::from_str(content) {
        Ok(value) => value,
        Err(error) => {
            push_queue_warning(&mut loaded, format!("config.toml did not parse: {error}"));
            return loaded;
        }
    };
    let Some(section) = table.get("talk") else {
        return loaded;
    };
    let Some(section) = section.as_table() else {
        push_queue_warning(&mut loaded, "[talk] must be a table".to_owned());
        return loaded;
    };
    for (seen, (key, value)) in section.iter().enumerate() {
        if seen >= CONFIG_KEYS_MAX {
            push_general_warning(
                &mut loaded,
                format!("[talk] has more than {CONFIG_KEYS_MAX} keys; remaining skipped"),
            );
            break;
        }
        match key.as_str() {
            "brief_at" => {
                let Some(raw) = value.as_str() else {
                    push_general_warning(
                        &mut loaded,
                        format!("talk.{key} must be a string in \"HH:MM\" format"),
                    );
                    continue;
                };
                match BriefAt::setting(key, raw) {
                    Ok(parsed) => loaded.brief_at = Some(parsed),
                    Err(why) => push_general_warning(&mut loaded, why),
                }
            }
            "queue_from" | "queue_until" => {
                let Some(raw) = value.as_str() else {
                    push_queue_warning(
                        &mut loaded,
                        format!("talk.{key} must be a string in \"HH:MM\" format"),
                    );
                    continue;
                };
                match BriefAt::setting(key, raw) {
                    Ok(parsed) if key == "queue_from" => loaded.queue.from = parsed,
                    Ok(parsed) => loaded.queue.until = parsed,
                    Err(why) => push_queue_warning(&mut loaded, why),
                }
            }
            "queue_free_gib" => match value.as_integer().and_then(|n| u32::try_from(n).ok()) {
                Some(n @ 1..) => loaded.queue.free_gib = n,
                _ => push_queue_warning(
                    &mut loaded,
                    "talk.queue_free_gib must be a positive integer".to_owned(),
                ),
            },
            "queue_min_percent" => match value.as_integer() {
                Some(n @ 1..=100) => loaded.queue.min_percent = n as u16,
                _ => push_queue_warning(
                    &mut loaded,
                    "talk.queue_min_percent must be in 1..=100".to_owned(),
                ),
            },
            other => {
                push_general_warning(&mut loaded, format!("unknown setting talk.{other}"));
            }
        }
    }
    if loaded.queue.from <= loaded.queue.until {
        push_queue_warning(
            &mut loaded,
            "talk.queue_from must be later than talk.queue_until for an overnight window"
                .to_owned(),
        );
    }
    assert!(loaded.warnings.len() <= CONFIG_WARNINGS_MAX);
    assert!(loaded.queue_warnings.len() <= CONFIG_WARNINGS_MAX);
    assert!(loaded.general_warnings.len() <= CONFIG_WARNINGS_MAX);
    loaded
}

fn push_warning(warnings: &mut Vec<String>, message: String) {
    if warnings.len() < CONFIG_WARNINGS_MAX {
        warnings.push(message);
    }
}

fn push_queue_warning(loaded: &mut TalkConfig, message: String) {
    push_warning(&mut loaded.queue_warnings, message.clone());
    push_warning(&mut loaded.warnings, message);
}

fn push_general_warning(loaded: &mut TalkConfig, message: String) {
    push_warning(&mut loaded.general_warnings, message.clone());
    push_warning(&mut loaded.warnings, message);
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

    #[test]
    fn defaults_to_no_scheduled_brief() {
        let parsed = parse_toml("");
        assert_eq!(parsed.brief_at, None);
        assert_eq!(parsed.warnings, Vec::<String>::new());
    }

    #[test]
    fn parses_valid_brief_at_times() {
        for (raw, hour, minute) in [("00:00", 0, 0), ("07:30", 7, 30), ("23:59", 23, 59)] {
            let parsed = parse_toml(&format!("[talk]\nbrief_at = \"{raw}\"\n"));
            assert_eq!(
                parsed.brief_at,
                Some(BriefAt(TimeOfDay::new(hour, minute).unwrap())),
                "{raw}"
            );
            assert_eq!(parsed.brief_at.unwrap().to_string(), raw);
            assert!(parsed.warnings.is_empty(), "{raw}");
        }
    }

    #[test]
    fn rejects_invalid_talk_settings_with_warnings() {
        for bad in [
            "talk = true\n",
            "[talk]\nbrief_at = 730\n",
            "[talk]\nbrief_at = \"7:30\"\n",
            "[talk]\nbrief_at = \"24:00\"\n",
            "[talk]\nbrief_at = \"07:60\"\n",
            "[talk]\nbrief_at = \"\"\n",
            "[talk]\nunknown = 1\n",
        ] {
            let parsed = parse_toml(bad);
            assert_eq!(parsed.brief_at, None, "{bad}");
            assert!(!parsed.warnings.is_empty(), "{bad}");
        }
    }

    #[test]
    fn rejects_group_or_world_writable_config_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config.toml");
        fs::write(&file, "[talk]\nbrief_at = \"07:30\"\n").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o664)).unwrap();
        let bad = load_from(&file);
        assert_eq!(bad.brief_at, None);
        assert_eq!(bad.warnings.len(), 1);
        assert!(bad.warnings[0].contains("writable by group or others"));

        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        let ok = load_from(&file);
        assert_eq!(ok.brief_at, Some(BriefAt::parse("07:30").unwrap()));
        assert_eq!(ok.warnings, Vec::<String>::new());
    }

    #[test]
    fn cached_config_reloads_when_file_permissions_are_fixed() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config.toml");
        fs::write(&file, "[talk]\nbrief_at = \"07:30\"\n").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o664)).unwrap();

        let mut cache = CachedConfig::default();
        let bad = cache.current_at(&file);
        assert_eq!(bad.brief_at, None);
        assert_eq!(bad.warnings.len(), 1);

        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        let reloaded = cache.current_at(&file);
        assert_eq!(reloaded.brief_at, Some(BriefAt::parse("07:30").unwrap()));
        assert_eq!(reloaded.warnings, Vec::<String>::new());
    }

    #[test]
    fn separates_queue_warnings_from_unrelated_talk_warnings() {
        let general = parse_toml("[talk]\nbrief_at = \"bad\"\nunknown = 1\n");
        assert!(general.queue_warnings.is_empty());
        assert_eq!(general.general_warnings.len(), 2);
        assert_eq!(general.warnings.len(), 2);

        let queue_only = parse_toml("[talk]\nqueue_from = \"99:00\"\nqueue_free_gib = 0\n");
        assert_eq!(queue_only.queue_warnings.len(), 2);
        assert!(queue_only.general_warnings.is_empty());

        let mixed = parse_toml("[talk]\nbrief_at = \"bad\"\nqueue_min_percent = 101\n");
        assert_eq!(mixed.queue_warnings.len(), 1);
        assert_eq!(mixed.general_warnings.len(), 1);
        assert_eq!(mixed.warnings.len(), 2);
    }
}

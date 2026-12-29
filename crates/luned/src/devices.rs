use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, File};
use std::io::{ErrorKind, Read as _};
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::fs_atomic::{self, FileLock};

pub const FILE: &str = "devices";

pub const DEVICES_MAX: usize = 16;

const READ_MAX: u64 = 4096;

pub const ID_BYTES_MAX: usize = 64;

pub const LABEL_BYTES_MAX: usize = 128;

const WRITABLE_BY_OTHERS: u32 = 0o022;

const ACCESSIBLE_TO_OTHERS: u32 = 0o077;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceEntry {
    pub id: DeviceId,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DevicesWriteError {
    Full { max: usize },
    TooLarge { max: u64 },
    Io(String),
}

impl fmt::Display for DevicesWriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Full { max } => write!(f, "devices allowlist already holds {max} devices"),
            Self::TooLarge { max } => {
                write!(f, "devices allowlist would exceed {max} bytes")
            }
            Self::Io(why) => f.write_str(why),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, serde::Serialize)]
#[serde(try_from = "String", into = "String")]
pub struct DeviceId(String);

impl DeviceId {
    pub fn parse(raw: &str) -> Result<Self, String> {
        Self::try_from(raw.trim().to_owned())
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<DeviceId> for String {
    fn from(id: DeviceId) -> String {
        id.0
    }
}

impl TryFrom<String> for DeviceId {
    type Error = String;

    fn try_from(id: String) -> Result<DeviceId, String> {
        if !(1..=ID_BYTES_MAX).contains(&id.len()) {
            let bytes = id.len();
            return Err(format!(
                "{id:?} is not a device's StableID: it is {bytes} bytes, not 1 to {ID_BYTES_MAX}"
            ));
        }
        if !id.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
            return Err(format!(
                "{id:?} is not a device's StableID: it has a byte that is no letter or digit"
            ));
        }
        Ok(DeviceId(id))
    }
}

impl fmt::Display for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Allowed(BTreeSet<DeviceId>);

impl Allowed {
    #[must_use]
    pub fn lets_in(&self, id: &DeviceId) -> bool {
        self.0.contains(id)
    }
}

pub fn allowed_of(text: &str) -> Result<Allowed, String> {
    let bytes = u64::try_from(text.len()).expect("a length fits in 64 bits");
    assert!(
        bytes <= READ_MAX,
        "luned reads {READ_MAX} bytes of the devices file at the most"
    );
    let mut allowed = BTreeSet::new();
    for (number, line) in (1_usize..).zip(text.lines()) {
        let Some(id) = line.split_whitespace().next() else {
            continue;
        };
        let id =
            DeviceId::try_from(id.to_owned()).map_err(|why| format!("line {number}: {why}"))?;
        allowed.insert(id);
        if allowed.len() > DEVICES_MAX {
            return Err(format!("it names more than {DEVICES_MAX} devices"));
        }
    }
    assert!(
        allowed.len() <= DEVICES_MAX,
        "luned lets in {DEVICES_MAX} devices at the most"
    );
    Ok(Allowed(allowed))
}

pub fn allowed(path: &Path) -> Result<Allowed, String> {
    let said = |why: &dyn fmt::Display| format!("{}: {why}", path.display());
    let Some(text) = read_devices_text(path).map_err(|why| said(&why))? else {
        return Ok(Allowed::default());
    };
    allowed_of(&text).map_err(|why| said(&why))
}

pub fn entries_of(text: &str) -> Result<Vec<DeviceEntry>, String> {
    let bytes = u64::try_from(text.len()).expect("a length fits in 64 bits");
    assert!(
        bytes <= READ_MAX,
        "luned reads {READ_MAX} bytes of the devices file at the most"
    );
    let mut seen: BTreeMap<DeviceId, usize> = BTreeMap::new();
    let mut entries: Vec<DeviceEntry> = Vec::new();
    for (number, line) in (1_usize..).zip(text.lines()) {
        let trimmed = line.trim();
        let Some(id_str) = trimmed.split_whitespace().next() else {
            continue;
        };
        let id =
            DeviceId::try_from(id_str.to_owned()).map_err(|why| format!("line {number}: {why}"))?;
        let label = trimmed[id_str.len()..].trim().to_owned();
        if let Some(&index) = seen.get(&id) {
            if !label.is_empty() {
                entries[index].label = label;
            }
            continue;
        }
        seen.insert(id.clone(), entries.len());
        entries.push(DeviceEntry { id, label });
        if entries.len() > DEVICES_MAX {
            return Err(format!("it names more than {DEVICES_MAX} devices"));
        }
    }
    assert!(entries.len() <= DEVICES_MAX);
    Ok(entries)
}

pub fn list(path: &Path) -> Result<Vec<DeviceEntry>, String> {
    let said = |why: &dyn fmt::Display| format!("{}: {why}", path.display());
    let Some(text) = read_devices_text(path).map_err(|why| said(&why))? else {
        return Ok(Vec::new());
    };
    entries_of(&text).map_err(|why| said(&why))
}

#[must_use]
pub fn sanitize_label(raw: &str) -> String {
    let cleaned: String = raw
        .trim_end_matches('.')
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.len() <= LABEL_BYTES_MAX {
        return collapsed;
    }
    let mut end = LABEL_BYTES_MAX;
    while end > 0 && !collapsed.is_char_boundary(end) {
        end -= 1;
    }
    let truncated = collapsed[..end].trim_end().to_owned();
    assert!(truncated.len() <= LABEL_BYTES_MAX);
    truncated
}

pub fn add(path: &Path, id: &DeviceId, label: &str) -> Result<DeviceEntry, DevicesWriteError> {
    ensure_parent_dir(path)?;
    let _lock = acquire_devices_lock(path)?;
    let mut entries = match read_devices_text(path) {
        Ok(Some(text)) => entries_of(&text)
            .map_err(|why| DevicesWriteError::Io(format!("{}: {why}", path.display())))?,
        Ok(None) => Vec::new(),
        Err(why) => return Err(DevicesWriteError::Io(format!("{}: {why}", path.display()))),
    };
    let clean_label = sanitize_label(label);
    let entry = if let Some(existing) = entries.iter_mut().find(|item| item.id == *id) {
        if !clean_label.is_empty() {
            existing.label = clean_label;
        }
        existing.clone()
    } else {
        if entries.len() >= DEVICES_MAX {
            return Err(DevicesWriteError::Full { max: DEVICES_MAX });
        }
        let entry = DeviceEntry {
            id: id.clone(),
            label: clean_label,
        };
        entries.push(entry.clone());
        entry
    };
    write_entries(path, &entries)?;
    Ok(entry)
}

pub fn revoke(path: &Path, id: &DeviceId) -> Result<bool, DevicesWriteError> {
    let Some(parent) = path.parent() else {
        return Err(DevicesWriteError::Io(format!(
            "{}: devices file has no parent directory",
            path.display()
        )));
    };
    if !parent.exists() {
        return Ok(false);
    }
    let _lock = acquire_devices_lock(path)?;
    let Some(text) = read_devices_text(path)
        .map_err(|why| DevicesWriteError::Io(format!("{}: {why}", path.display())))?
    else {
        return Ok(false);
    };
    let mut entries = entries_of(&text)
        .map_err(|why| DevicesWriteError::Io(format!("{}: {why}", path.display())))?;
    let before = entries.len();
    entries.retain(|entry| entry.id != *id);
    if entries.len() == before {
        return Ok(false);
    }
    write_entries(path, &entries)?;
    Ok(true)
}

fn read_devices_text(path: &Path) -> Result<Option<String>, String> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    owned_by_me(&file)?;
    let mut text = Vec::new();
    file.take(READ_MAX + 1)
        .read_to_end(&mut text)
        .map_err(|error| error.to_string())?;
    let bytes = u64::try_from(text.len()).expect("a length fits in 64 bits");
    if bytes > READ_MAX {
        return Err(format!("it is longer than {READ_MAX} bytes"));
    }
    String::from_utf8(text)
        .map(Some)
        .map_err(|_| "it is not UTF-8".to_owned())
}

fn ensure_parent_dir(path: &Path) -> Result<(), DevicesWriteError> {
    let parent = path.parent().ok_or_else(|| {
        DevicesWriteError::Io(format!(
            "{}: devices file has no parent directory",
            path.display()
        ))
    })?;
    fs::create_dir_all(parent)
        .map_err(|error| DevicesWriteError::Io(format!("{}: {error}", parent.display())))
}

fn acquire_devices_lock(path: &Path) -> Result<FileLock, DevicesWriteError> {
    let lock_path = lock_path_for(path)?;
    FileLock::acquire(&lock_path)
        .map_err(|error| DevicesWriteError::Io(format!("{}: {error}", lock_path.display())))
}

fn lock_path_for(path: &Path) -> Result<PathBuf, DevicesWriteError> {
    let parent = path.parent().ok_or_else(|| {
        DevicesWriteError::Io(format!(
            "{}: devices file has no parent directory",
            path.display()
        ))
    })?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            DevicesWriteError::Io(format!(
                "{}: devices file has no UTF-8 name",
                path.display()
            ))
        })?;
    Ok(parent.join(format!(".{name}.lock")))
}

fn write_entries(path: &Path, entries: &[DeviceEntry]) -> Result<(), DevicesWriteError> {
    let mut rendered = String::new();
    for entry in entries {
        rendered.push_str(&entry.id.0);
        if !entry.label.is_empty() {
            rendered.push(' ');
            rendered.push_str(&entry.label);
        }
        rendered.push('\n');
    }
    let bytes = u64::try_from(rendered.len()).expect("a length fits in 64 bits");
    if bytes > READ_MAX {
        return Err(DevicesWriteError::TooLarge { max: READ_MAX });
    }
    fs_atomic::atomic_write(path, rendered.as_bytes(), 0o600)
        .map_err(|error| DevicesWriteError::Io(format!("{}: {error}", path.display())))?;
    Ok(())
}

pub(crate) fn owned_by_me(file: &File) -> Result<(), String> {
    let metadata = file.metadata().map_err(|error| error.to_string())?;
    let me = rustix::process::getuid().as_raw();
    if metadata.uid() != me {
        return Err(format!(
            "it is user {}'s, and luned trusts only user {me}'s",
            metadata.uid()
        ));
    }
    let writable = metadata.mode() & WRITABLE_BY_OTHERS;
    if writable != 0 {
        return Err(format!(
            "others may write it (mode {:o}): chmod go-w it",
            metadata.mode() & 0o777
        ));
    }
    Ok(())
}

pub(crate) fn owned_and_private(file: &File) -> Result<(), String> {
    let metadata = file.metadata().map_err(|error| error.to_string())?;
    if !metadata.is_file() {
        return Err("it is not a regular file".to_owned());
    }
    let me = rustix::process::getuid().as_raw();
    if metadata.uid() != me {
        return Err(format!(
            "it is user {}'s, and luned trusts only user {me}'s",
            metadata.uid()
        ));
    }
    let mode = metadata.mode() & 0o777;
    if mode & ACCESSIBLE_TO_OTHERS != 0 || !matches!(mode, 0o400 | 0o600) {
        return Err(format!(
            "mode {mode:o} is not private (must be 0600 or 0400): chmod 600 it"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs::Permissions;
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    fn id(id: &str) -> DeviceId {
        DeviceId::try_from(id.to_owned()).unwrap()
    }

    #[test]
    fn a_line_lets_in_the_device_its_first_word_names_and_the_rest_is_yours() {
        let allowed =
            allowed_of("nPhone1CNTRL  phone, the one in my pocket\n\n   \n  nPad2CNTRL\n").unwrap();
        assert!(allowed.lets_in(&id("nPhone1CNTRL")));
        assert!(allowed.lets_in(&id("nPad2CNTRL")));
        assert!(!allowed.lets_in(&id("phone")));
        assert!(!allowed.lets_in(&id("nOther3CNTRL")));
        assert_eq!(allowed_of("").unwrap(), Allowed::default());
    }

    #[test]
    fn a_word_that_is_not_a_stable_id_lets_no_device_in() {
        let refused = allowed_of("nPhone1CNTRL\n# my phone\n").unwrap_err();
        assert_eq!(
            refused,
            "line 2: \"#\" is not a device's StableID: it has a byte that is no letter or digit"
        );
        let long = "n".repeat(ID_BYTES_MAX + 1);
        let refused = allowed_of(&long).unwrap_err();
        assert!(
            refused.ends_with("it is 65 bytes, not 1 to 64"),
            "{refused}"
        );
        assert!(allowed_of(&"n".repeat(ID_BYTES_MAX)).is_ok());
        assert!(allowed_of("n-1\n").is_err());
    }

    #[test]
    fn a_file_naming_more_than_16_devices_lets_none_in() {
        let ids = |count: usize| {
            (0..count)
                .map(|it| format!("n{it}CNTRL"))
                .collect::<Vec<_>>()
                .join("\n")
        };
        assert!(allowed_of(&ids(DEVICES_MAX)).is_ok());
        assert_eq!(
            allowed_of(&ids(DEVICES_MAX + 1)).unwrap_err(),
            "it names more than 16 devices"
        );
        let again = format!("{}\n{}", ids(DEVICES_MAX), ids(1));
        assert!(
            allowed_of(&again).is_ok(),
            "a device named twice is one device"
        );
    }

    #[test]
    fn a_missing_file_lets_no_device_in_and_a_long_one_is_not_read() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(FILE);
        assert_eq!(allowed(&path).unwrap(), Allowed::default());
        std::fs::write(&path, "nPhone1CNTRL phone\n").unwrap();
        std::fs::set_permissions(&path, Permissions::from_mode(0o600)).unwrap();
        assert!(allowed(&path).unwrap().lets_in(&id("nPhone1CNTRL")));
        let long = format!("nPhone1CNTRL {}\n", "x".repeat(READ_MAX as usize));
        std::fs::write(&path, long).unwrap();
        let refused = allowed(&path).unwrap_err();
        assert_eq!(
            refused,
            format!("{}: it is longer than 4096 bytes", path.display())
        );
        std::fs::write(&path, b"nPhone1CNTRL \xff\n").unwrap();
        assert!(allowed(&path).unwrap_err().ends_with("it is not UTF-8"));
    }

    #[test]
    fn a_file_others_may_write_lets_no_device_in() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(FILE);
        std::fs::write(&path, "nPhone1CNTRL phone\n").unwrap();
        for mode in [0o600, 0o644, 0o400] {
            std::fs::set_permissions(&path, Permissions::from_mode(mode)).unwrap();
            assert!(
                allowed(&path).unwrap().lets_in(&id("nPhone1CNTRL")),
                "{mode:o}"
            );
        }
        for mode in [0o620, 0o602, 0o666] {
            std::fs::set_permissions(&path, Permissions::from_mode(mode)).unwrap();
            let refused = allowed(&path).unwrap_err();
            let why = format!(
                "{}: others may write it (mode {mode:o}): chmod go-w it",
                path.display()
            );
            assert_eq!(refused, why);
        }
    }

    #[test]
    fn add_writes_0600_enforces_max_16_and_revoke_removes_entry() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("nested").join(FILE);

        let added = add(&path, &id("nPhone1CNTRL"), "phone.tail1.ts.net.\nspoof").unwrap();
        assert_eq!(added.id, id("nPhone1CNTRL"));
        assert_eq!(added.label, "phone.tail1.ts.net. spoof");

        let meta = fs::metadata(&path).unwrap();
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);

        let listed = list(&path).unwrap();
        assert_eq!(listed, vec![added]);
        assert!(allowed(&path).unwrap().lets_in(&id("nPhone1CNTRL")));

        let renamed = add(&path, &id("nPhone1CNTRL"), "renamed").unwrap();
        assert_eq!(renamed.label, "renamed");
        let preserved = add(&path, &id("nPhone1CNTRL"), "").unwrap();
        assert_eq!(preserved.label, "renamed");
        let listed = list(&path).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].label, "renamed");

        for idx in 2..=DEVICES_MAX {
            add(&path, &id(&format!("nPhone{idx}CNTRL")), "extra").unwrap();
        }
        assert_eq!(
            add(&path, &id("nOverflowCNTRL"), "overflow").unwrap_err(),
            DevicesWriteError::Full { max: DEVICES_MAX }
        );

        assert!(revoke(&path, &id("nPhone1CNTRL")).unwrap());
        assert!(!revoke(&path, &id("nPhone1CNTRL")).unwrap());
        assert!(!allowed(&path).unwrap().lets_in(&id("nPhone1CNTRL")));
        assert_eq!(list(&path).unwrap().len(), DEVICES_MAX - 1);
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}

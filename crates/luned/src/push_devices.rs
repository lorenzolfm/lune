use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use serde::{Deserialize, Serialize};

use crate::devices::DeviceId;
use crate::log;
use crate::state::{self, PrivateFileSpec, WriteDurability};

pub const FILE: &str = "push-devices.json";

pub const DEFAULT_BUNDLE_ID: &str = "com.lorenzolfm.lune";

pub(crate) const PUSH_DEVICES_MAX: usize = 16;

const TOKEN_HEX_MIN: usize = 64;

const TOKEN_HEX_MAX: usize = 256;

const BUNDLE_ID_MAX: usize = 128;

const STORE_VERSION: u32 = 1;

const STORE_BYTES_MAX: usize = 32 * 1024;

const PRIVATE_FILE: PrivateFileSpec =
    PrivateFileSpec::new("push devices store", ".push-devices", STORE_BYTES_MAX);

const _: () = assert!(PUSH_DEVICES_MAX > 0);
const _: () = assert!(TOKEN_HEX_MIN <= TOKEN_HEX_MAX);
const _: () = assert!(BUNDLE_ID_MAX > 0);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PushEnvironment {
    Sandbox,
    Production,
}

impl PushEnvironment {
    #[must_use]
    pub const fn apns_host(self) -> &'static str {
        match self {
            PushEnvironment::Sandbox => "api.sandbox.push.apple.com",
            PushEnvironment::Production => "api.push.apple.com",
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            PushEnvironment::Sandbox => "sandbox",
            PushEnvironment::Production => "production",
        }
    }

    #[must_use]
    pub fn parse_label(raw: &str) -> Option<Self> {
        match raw.trim() {
            "sandbox" => Some(PushEnvironment::Sandbox),
            "production" => Some(PushEnvironment::Production),
            _ => None,
        }
    }
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct PushToken(String);

impl PushToken {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if !(TOKEN_HEX_MIN..=TOKEN_HEX_MAX).contains(&trimmed.len()) {
            return Err(format!(
                "push device token must be {TOKEN_HEX_MIN} to {TOKEN_HEX_MAX} hex characters"
            ));
        }
        if !trimmed.len().is_multiple_of(2) || !trimmed.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err("push device token must be an even-length hexadecimal string".to_owned());
        }
        Ok(Self(trimmed.to_ascii_lowercase()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for PushToken {
    type Error = String;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

impl From<PushToken> for String {
    fn from(token: PushToken) -> Self {
        token.0
    }
}

impl fmt::Debug for PushToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct BundleId(String);

impl BundleId {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("bundle_id must not be empty".to_owned());
        }
        if trimmed.len() > BUNDLE_ID_MAX {
            return Err(format!("bundle_id exceeds {BUNDLE_ID_MAX} characters"));
        }
        if !trimmed
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
        {
            return Err("bundle_id contains unsupported characters".to_owned());
        }
        if trimmed.split('.').any(str::is_empty) {
            return Err("bundle_id must not have empty dot-separated segments".to_owned());
        }
        Ok(Self(trimmed.to_owned()))
    }

    #[must_use]
    pub fn default_app() -> Self {
        Self(DEFAULT_BUNDLE_ID.to_owned())
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for BundleId {
    type Error = String;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

impl From<BundleId> for String {
    fn from(bundle_id: BundleId) -> Self {
        bundle_id.0
    }
}

impl fmt::Display for BundleId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PushRegistration {
    pub device: DeviceId,
    pub token: PushToken,
    pub environment: PushEnvironment,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_id: Option<BundleId>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PushStoreError {
    TooManyDevices { max: usize },
    Persist(String),
}

impl fmt::Display for PushStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooManyDevices { max } => {
                write!(f, "push devices store already holds {max} devices")
            }
            Self::Persist(why) => f.write_str(why),
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DiskStore {
    version: u32,
    devices: Vec<PushRegistration>,
}

enum Backing {
    Disk(PathBuf),
    InMemory,
}

pub struct PushDeviceStore {
    backing: Backing,
    devices: Mutex<BTreeMap<DeviceId, PushRegistration>>,
}

impl PushDeviceStore {
    #[must_use]
    pub fn open_default() -> Self {
        match state::path(FILE) {
            Ok(path) => Self::open_at(path),
            Err(why) => {
                log::say(&format!("push devices store unavailable: {why}"));
                Self::in_memory()
            }
        }
    }

    #[must_use]
    pub fn open_at(path: PathBuf) -> Self {
        match load_disk(&path) {
            Ok(devices) => Self {
                backing: Backing::Disk(path),
                devices: Mutex::new(devices),
            },
            Err(why) => {
                log::say(&format!("push devices store not read: {why}"));
                Self::in_memory()
            }
        }
    }

    #[must_use]
    pub fn in_memory() -> Self {
        Self {
            backing: Backing::InMemory,
            devices: Mutex::new(BTreeMap::new()),
        }
    }

    pub fn register(
        &self,
        device: DeviceId,
        token: PushToken,
        environment: PushEnvironment,
        bundle_id: Option<BundleId>,
    ) -> Result<(), PushStoreError> {
        let mut guard = self.devices.lock().unwrap_or_else(PoisonError::into_inner);
        let registration = PushRegistration {
            device: device.clone(),
            token,
            environment,
            bundle_id,
        };
        if guard.get(&device) == Some(&registration) {
            return Ok(());
        }
        if !guard.contains_key(&device) && guard.len() >= PUSH_DEVICES_MAX {
            return Err(PushStoreError::TooManyDevices {
                max: PUSH_DEVICES_MAX,
            });
        }
        let previous = guard.insert(device.clone(), registration);
        if let Err(why) = self.persist_locked(&guard) {
            match previous {
                Some(old) => {
                    guard.insert(device, old);
                }
                None => {
                    guard.remove(&device);
                }
            }
            return Err(PushStoreError::Persist(why));
        }
        Ok(())
    }

    pub fn unregister(
        &self,
        device: &DeviceId,
        expected_token: Option<&PushToken>,
    ) -> Result<bool, PushStoreError> {
        let mut guard = self.devices.lock().unwrap_or_else(PoisonError::into_inner);
        let should_remove = match (guard.get(device), expected_token) {
            (Some(existing), Some(expected)) => existing.token == *expected,
            (Some(_), None) => true,
            (None, _) => false,
        };
        if !should_remove {
            return Ok(false);
        }
        let removed = guard.remove(device);
        if let Err(why) = self.persist_locked(&guard) {
            if let Some(old) = removed {
                guard.insert(device.clone(), old);
            }
            return Err(PushStoreError::Persist(why));
        }
        Ok(true)
    }

    pub fn evict_token(&self, token: &PushToken) -> bool {
        let mut guard = self.devices.lock().unwrap_or_else(PoisonError::into_inner);
        let before = guard.len();
        guard.retain(|_, reg| reg.token != *token);
        let evicted = guard.len() < before;
        if evicted && let Err(why) = self.persist_locked(&guard) {
            log::say(&format!(
                "push devices store not saved after eviction: {why}"
            ));
        }
        evicted
    }

    #[must_use]
    pub fn snapshot(&self) -> Vec<PushRegistration> {
        let guard = self.devices.lock().unwrap_or_else(PoisonError::into_inner);
        guard.values().cloned().collect()
    }

    fn persist_locked(&self, devices: &BTreeMap<DeviceId, PushRegistration>) -> Result<(), String> {
        let Backing::Disk(path) = &self.backing else {
            return Ok(());
        };
        let disk = DiskStore {
            version: STORE_VERSION,
            devices: devices.values().cloned().collect(),
        };
        let payload = serde_json::to_vec(&disk)
            .map_err(|error| format!("push devices store not serialized: {error}"))?;
        state::write_private_in_standard_dir(path, &payload, PRIVATE_FILE, WriteDurability::Durable)
            .map_err(|error| format!("{}: {error}", path.display()))
    }
}

fn load_disk(path: &Path) -> Result<BTreeMap<DeviceId, PushRegistration>, String> {
    let Some(bytes) = state::read_private_in_standard_dir(path, PRIVATE_FILE)? else {
        return Ok(BTreeMap::new());
    };
    let disk: DiskStore = serde_json::from_slice(&bytes)
        .map_err(|error| format!("{}: invalid push devices store: {error}", path.display()))?;
    if disk.version != STORE_VERSION {
        return Err(format!(
            "{}: unsupported push devices store version {}",
            path.display(),
            disk.version
        ));
    }
    if disk.devices.len() > PUSH_DEVICES_MAX {
        return Err(format!(
            "{}: holds more than {PUSH_DEVICES_MAX} devices",
            path.display()
        ));
    }
    let mut loaded = BTreeMap::new();
    for reg in disk.devices {
        if loaded.contains_key(&reg.device) {
            return Err(format!(
                "{}: duplicate device {}",
                path.display(),
                reg.device
            ));
        }
        loaded.insert(reg.device.clone(), reg);
    }
    Ok(loaded)
}

#[cfg(test)]
mod tests {
    use std::fs::{self, Permissions};
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

    use super::*;

    fn device(id: &str) -> DeviceId {
        DeviceId::try_from(id.to_owned()).unwrap()
    }

    fn sample_token(ch: char) -> PushToken {
        PushToken::parse(&std::iter::repeat_n(ch, 64).collect::<String>()).unwrap()
    }

    #[test]
    fn register_persists_with_0600_mode_reloads_and_skips_unchanged_writes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        let store = PushDeviceStore::open_at(path.clone());
        let upper = std::iter::repeat_n('A', 64).collect::<String>();
        let token = PushToken::parse(&upper).unwrap();

        store
            .register(
                device("nPhone1CNTRL"),
                token.clone(),
                PushEnvironment::Production,
                None,
            )
            .unwrap();

        let meta = fs::metadata(&path).unwrap();
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        let ino = meta.ino();

        store
            .register(
                device("nPhone1CNTRL"),
                token.clone(),
                PushEnvironment::Production,
                None,
            )
            .unwrap();
        assert_eq!(fs::metadata(&path).unwrap().ino(), ino);

        let reloaded = PushDeviceStore::open_at(path);
        let regs = reloaded.snapshot();
        assert_eq!(regs.len(), 1);
        assert_eq!(regs[0].device, device("nPhone1CNTRL"));
        assert_eq!(regs[0].token, sample_token('a'));
        assert_eq!(regs[0].environment, PushEnvironment::Production);
        assert_eq!(regs[0].bundle_id, None);
    }

    #[test]
    fn debug_redacts_raw_device_token() {
        let token = sample_token('b');
        let reg = PushRegistration {
            device: device("nPhone1CNTRL"),
            token: token.clone(),
            environment: PushEnvironment::Sandbox,
            bundle_id: Some(BundleId::default_app()),
        };
        let rendered = format!("{reg:?}");
        assert!(!rendered.contains(token.as_str()));
        assert!(rendered.contains("<redacted>"));
        assert_eq!(format!("{token:?}"), "<redacted>");
    }

    #[test]
    fn unregister_and_evict_remove_matching_tokens() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        let store = PushDeviceStore::open_at(path);
        let t1 = sample_token('1');
        let t2 = sample_token('2');

        store
            .register(
                device("nPhone1CNTRL"),
                t1.clone(),
                PushEnvironment::Sandbox,
                None,
            )
            .unwrap();
        store
            .register(
                device("nPad2CNTRL"),
                t2.clone(),
                PushEnvironment::Production,
                Some(BundleId::default_app()),
            )
            .unwrap();

        assert!(
            !store
                .unregister(&device("nPhone1CNTRL"), Some(&t2))
                .unwrap()
        );
        assert_eq!(store.snapshot().len(), 2);

        assert!(store.evict_token(&t1));
        assert_eq!(store.snapshot().len(), 1);
        assert_eq!(store.snapshot()[0].device, device("nPad2CNTRL"));

        assert!(store.unregister(&device("nPad2CNTRL"), None).unwrap());
        assert_eq!(store.snapshot().len(), 0);
    }

    #[test]
    fn bundle_id_rejects_empty_and_malformed_segments() {
        assert_eq!(
            BundleId::parse(DEFAULT_BUNDLE_ID).unwrap(),
            BundleId::default_app()
        );
        for bad in ["", "   ", ".com.lune", "com.lune.", "com..lune", "com/lune"] {
            assert!(BundleId::parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn load_rejects_group_or_world_readable_and_duplicate_devices_without_clobbering_disk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        let store = PushDeviceStore::open_at(path.clone());
        store
            .register(
                device("nPhone1CNTRL"),
                sample_token('c'),
                PushEnvironment::Production,
                Some(BundleId::default_app()),
            )
            .unwrap();
        fs::set_permissions(&path, Permissions::from_mode(0o644)).unwrap();
        let err = load_disk(&path).unwrap_err();
        assert!(err.contains("accessible to other users"), "{err}");

        let future = r#"{"version":99,"devices":[]}"#;
        fs::write(&path, future).unwrap();
        fs::set_permissions(&path, Permissions::from_mode(0o600)).unwrap();
        let unopened = PushDeviceStore::open_at(path.clone());
        unopened
            .register(
                device("nPhone1CNTRL"),
                sample_token('d'),
                PushEnvironment::Sandbox,
                None,
            )
            .unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), future);

        let token = sample_token('e');
        let duplicate = format!(
            r#"{{"version":1,"devices":[{{"device":"nPhone1CNTRL","token":"{}","environment":"sandbox"}},{{"device":"nPhone1CNTRL","token":"{}","environment":"production"}}]}}"#,
            token.as_str(),
            token.as_str()
        );
        fs::write(&path, duplicate).unwrap();
        fs::set_permissions(&path, Permissions::from_mode(0o600)).unwrap();
        let err = load_disk(&path).unwrap_err();
        assert!(err.contains("duplicate device"), "{err}");
    }
}

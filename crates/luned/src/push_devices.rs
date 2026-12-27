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

const PUSH_DEVICES_MAX: usize = 16;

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

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushRegistration {
    pub device: DeviceId,
    pub token: String,
    pub environment: PushEnvironment,
    pub bundle_id: String,
}

impl fmt::Debug for PushRegistration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PushRegistration")
            .field("device", &self.device)
            .field("token", &"<redacted>")
            .field("environment", &self.environment)
            .field("bundle_id", &self.bundle_id)
            .finish()
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DiskStore {
    version: u32,
    devices: Vec<PushRegistration>,
}

pub fn validate_token(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if !(TOKEN_HEX_MIN..=TOKEN_HEX_MAX).contains(&trimmed.len()) {
        return Err(format!(
            "push device token must be {TOKEN_HEX_MIN} to {TOKEN_HEX_MAX} hex characters"
        ));
    }
    if !trimmed.len().is_multiple_of(2) || !trimmed.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("push device token must be an even-length hexadecimal string".to_owned());
    }
    Ok(trimmed.to_ascii_lowercase())
}

pub fn validate_bundle_id(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(DEFAULT_BUNDLE_ID.to_owned());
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
    Ok(trimmed.to_owned())
}

pub struct PushDeviceStore {
    path: Option<PathBuf>,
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
        let initial = match load_disk(&path) {
            Ok(devices) => devices,
            Err(why) => {
                log::say(&format!("push devices store not read: {why}"));
                BTreeMap::new()
            }
        };
        Self {
            path: Some(path),
            devices: Mutex::new(initial),
        }
    }

    #[must_use]
    pub fn in_memory() -> Self {
        Self {
            path: None,
            devices: Mutex::new(BTreeMap::new()),
        }
    }

    pub fn register(
        &self,
        device: DeviceId,
        raw_token: &str,
        environment: PushEnvironment,
        raw_bundle_id: &str,
    ) -> Result<(), String> {
        let token = validate_token(raw_token)?;
        let bundle_id = validate_bundle_id(raw_bundle_id)?;
        let mut guard = self.devices.lock().unwrap_or_else(PoisonError::into_inner);
        if !guard.contains_key(&device) && guard.len() >= PUSH_DEVICES_MAX {
            return Err(format!(
                "push devices store already holds {PUSH_DEVICES_MAX} devices"
            ));
        }
        let registration = PushRegistration {
            device: device.clone(),
            token,
            environment,
            bundle_id,
        };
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
            return Err(why);
        }
        Ok(())
    }

    pub fn unregister(&self, device: &DeviceId, raw_token: Option<&str>) -> Result<bool, String> {
        let filter = match raw_token.map(str::trim).filter(|s| !s.is_empty()) {
            Some(token) => Some(validate_token(token)?),
            None => None,
        };
        let mut guard = self.devices.lock().unwrap_or_else(PoisonError::into_inner);
        let should_remove = match (guard.get(device), filter.as_deref()) {
            (Some(existing), Some(expected)) => existing.token == expected,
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
            return Err(why);
        }
        Ok(true)
    }

    pub fn evict_token(&self, token: &str) -> bool {
        let mut guard = self.devices.lock().unwrap_or_else(PoisonError::into_inner);
        let before = guard.len();
        guard.retain(|_, reg| reg.token != token);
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
        let Some(path) = self.path.as_deref() else {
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
        let token = validate_token(&reg.token)?;
        let bundle_id = validate_bundle_id(&reg.bundle_id)?;
        loaded.insert(
            reg.device.clone(),
            PushRegistration {
                device: reg.device,
                token,
                environment: reg.environment,
                bundle_id,
            },
        );
    }
    Ok(loaded)
}

#[cfg(test)]
mod tests {
    use std::fs::{self, Permissions};
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    fn device(id: &str) -> DeviceId {
        DeviceId::try_from(id.to_owned()).unwrap()
    }

    fn sample_token(ch: char) -> String {
        std::iter::repeat_n(ch, 64).collect()
    }

    #[test]
    fn register_persists_with_0600_mode_and_reloads() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        let store = PushDeviceStore::open_at(path.clone());
        let token = sample_token('a');

        store
            .register(
                device("nPhone1CNTRL"),
                &token.to_ascii_uppercase(),
                PushEnvironment::Production,
                "",
            )
            .unwrap();

        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);

        let reloaded = PushDeviceStore::open_at(path);
        let regs = reloaded.snapshot();
        assert_eq!(regs.len(), 1);
        assert_eq!(regs[0].device, device("nPhone1CNTRL"));
        assert_eq!(regs[0].token, token);
        assert_eq!(regs[0].environment, PushEnvironment::Production);
        assert_eq!(regs[0].bundle_id, DEFAULT_BUNDLE_ID);
    }

    #[test]
    fn debug_redacts_raw_device_token() {
        let token = sample_token('b');
        let reg = PushRegistration {
            device: device("nPhone1CNTRL"),
            token: token.clone(),
            environment: PushEnvironment::Sandbox,
            bundle_id: DEFAULT_BUNDLE_ID.to_owned(),
        };
        let rendered = format!("{reg:?}");
        assert!(!rendered.contains(&token));
        assert!(rendered.contains("<redacted>"));
    }

    #[test]
    fn unregister_and_evict_remove_matching_tokens() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        let store = PushDeviceStore::open_at(path);
        let t1 = sample_token('1');
        let t2 = sample_token('2');

        store
            .register(device("nPhone1CNTRL"), &t1, PushEnvironment::Sandbox, "")
            .unwrap();
        store
            .register(device("nPad2CNTRL"), &t2, PushEnvironment::Production, "")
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
    fn load_rejects_group_or_world_readable_store_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        let store = PushDeviceStore::open_at(path.clone());
        store
            .register(
                device("nPhone1CNTRL"),
                &sample_token('c'),
                PushEnvironment::Production,
                DEFAULT_BUNDLE_ID,
            )
            .unwrap();
        fs::set_permissions(&path, Permissions::from_mode(0o644)).unwrap();
        let err = load_disk(&path).unwrap_err();
        assert!(err.contains("accessible to other users"), "{err}");
    }
}

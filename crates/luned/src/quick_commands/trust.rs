use std::fs::DirBuilder;
use std::os::unix::fs::DirBuilderExt as _;
use std::path::{Path, PathBuf};

use lune_domain::projects::PATH_BYTES_MAX;
use serde::{Deserialize, Serialize};

use super::CheckoutConfig;
use crate::config_file::{OwnerPolicy, read_bounded_file};
use crate::fs_atomic::{FileLock, atomic_write};
use crate::remote::Destination;
use crate::state;

const STORE_FILE: &str = "quick-command-trust.json";

const LOCK_FILE: &str = ".quick-command-trust.lock";

const STORE_BYTES_MAX: usize = 8 * 1024 * 1024;

const TRUSTED_MAX: usize = 512;

const _: () = assert!(TRUSTED_MAX > 0);
const _: () = assert!(TRUSTED_MAX * 3 * PATH_BYTES_MAX <= STORE_BYTES_MAX);

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TrustedOnDisk {
    trusted: Vec<Trusted>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Trusted {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    on: Option<String>,
    root: String,
    file: String,
    sha256: String,
}

impl Trusted {
    fn of(on: Option<&Destination>, config: &CheckoutConfig) -> Trusted {
        Trusted {
            on: on.map(|on| on.as_str().to_owned()),
            root: config.root.as_str().to_owned(),
            file: config.file.name().to_owned(),
            sha256: config.digest.to_string(),
        }
    }

    fn same_file(&self, other: &Trusted) -> bool {
        self.on == other.on && self.root == other.root && self.file == other.file
    }
}

#[derive(Clone, Debug)]
pub struct QuickCommandTrustStore {
    path: PathBuf,
}

impl QuickCommandTrustStore {
    pub fn of_user() -> Result<Self, String> {
        state::path(STORE_FILE)
            .map(Self::at)
            .map_err(|unset| unset.to_string())
    }

    #[must_use]
    pub const fn at(path: PathBuf) -> Self {
        Self { path }
    }

    fn read(&self) -> TrustedOnDisk {
        read_bounded_file(&self.path, OwnerPolicy::CurrentUserOnly, STORE_BYTES_MAX)
            .ok()
            .flatten()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    #[must_use]
    pub fn trusts(&self, on: Option<&Destination>, config: &CheckoutConfig) -> bool {
        self.read().trusted.contains(&Trusted::of(on, config))
    }

    pub fn trust(&self, on: Option<&Destination>, config: &CheckoutConfig) -> Result<(), String> {
        let failed = |error: std::io::Error| {
            format!(
                "{}: trust in {config} was not kept: {error}",
                self.path.display()
            )
        };
        let folder = self.path.parent().unwrap_or(Path::new("."));
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(folder)
            .map_err(failed)?;
        let _lock = FileLock::acquire(&folder.join(LOCK_FILE)).map_err(failed)?;
        let entry = Trusted::of(on, config);
        let mut kept = self.read();
        kept.trusted.retain(|held| !held.same_file(&entry));
        let over = (kept.trusted.len() + 1).saturating_sub(TRUSTED_MAX);
        kept.trusted.drain(..over);
        kept.trusted.push(entry);
        assert!(kept.trusted.len() <= TRUSTED_MAX);
        let encoded = serde_json::to_vec_pretty(&kept).expect("trusted files encode as JSON");
        atomic_write(&self.path, &encoded, 0o600)
            .map(drop)
            .map_err(failed)
    }
}

#[cfg(test)]
mod tests {
    use lune_domain::projects::Dir;

    use super::super::{CheckoutFile, ConfigDigest};
    use super::*;

    fn config(root: &str, file: CheckoutFile, content: &str) -> CheckoutConfig {
        CheckoutConfig {
            root: Dir::parse(root).unwrap(),
            file,
            digest: ConfigDigest::of(content),
        }
    }

    fn store(folder: &tempfile::TempDir) -> QuickCommandTrustStore {
        QuickCommandTrustStore::at(folder.path().join("lune").join(STORE_FILE))
    }

    #[test]
    fn trust_holds_for_one_content_of_one_file_on_one_machine() {
        let folder = tempfile::tempdir().unwrap();
        let store = store(&folder);
        let approved = config("/repo", CheckoutFile::Repository, "one");
        let far: Destination = "local".parse().unwrap();
        assert!(!store.trusts(None, &approved));

        store.trust(None, &approved).unwrap();

        assert!(store.trusts(None, &approved));
        assert!(!store.trusts(Some(&far), &approved));
        for other in [
            config("/repo", CheckoutFile::Repository, "two"),
            config("/repo", CheckoutFile::Local, "one"),
            config("/elsewhere", CheckoutFile::Repository, "one"),
        ] {
            assert!(!store.trusts(None, &other), "{other:?}");
        }
    }

    #[test]
    fn trusting_a_changed_file_forgets_what_it_held_before() {
        let folder = tempfile::tempdir().unwrap();
        let store = store(&folder);
        let before = config("/repo", CheckoutFile::Repository, "one");
        let after = config("/repo", CheckoutFile::Repository, "two");
        store.trust(None, &before).unwrap();
        store.trust(None, &after).unwrap();
        assert!(!store.trusts(None, &before));
        assert!(store.trusts(None, &after));
    }

    #[test]
    fn a_full_store_forgets_its_oldest_file_and_still_takes_a_new_one() {
        let folder = tempfile::tempdir().unwrap();
        let store = store(&folder);
        let at = |index: usize| config(&format!("/repo/{index}"), CheckoutFile::Repository, "one");
        let full = TrustedOnDisk {
            trusted: (0..TRUSTED_MAX)
                .map(|index| Trusted::of(None, &at(index)))
                .collect(),
        };
        std::fs::create_dir(store.path.parent().unwrap()).unwrap();
        atomic_write(&store.path, &serde_json::to_vec(&full).unwrap(), 0o600).unwrap();
        assert!(store.trusts(None, &at(0)));

        store.trust(None, &at(TRUSTED_MAX)).unwrap();

        assert!(!store.trusts(None, &at(0)));
        assert!(store.trusts(None, &at(1)));
        assert!(store.trusts(None, &at(TRUSTED_MAX)));
    }

    #[test]
    fn an_unreadable_store_trusts_nothing() {
        let folder = tempfile::tempdir().unwrap();
        let store = store(&folder);
        let approved = config("/repo", CheckoutFile::Repository, "one");
        store.trust(None, &approved).unwrap();
        atomic_write(&store.path, b"{", 0o600).unwrap();
        assert!(!store.trusts(None, &approved));
    }

    #[test]
    fn trust_kept_from_two_threads_at_once_keeps_both() {
        let folder = tempfile::tempdir().unwrap();
        let store = store(&folder);
        std::thread::scope(|scope| {
            for thread in 0..4 {
                let store = &store;
                scope.spawn(move || {
                    for index in 0..8 {
                        let root = format!("/repo/{thread}/{index}");
                        let config = config(&root, CheckoutFile::Repository, "one");
                        store.trust(None, &config).unwrap();
                    }
                });
            }
        });
        assert_eq!(store.read().trusted.len(), 32);
    }
}

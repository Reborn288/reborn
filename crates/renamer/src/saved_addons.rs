//! Saved Stremio addons. The profile keeps names and IDs, with the manifests
//! stored in the system keyring alongside the application's other credentials.
//! The web interface may run without a keyring (Docker, NAS): there they go to
//! an owner-only file in the data folder, see [`SavedAddons::with_private_file`].
use reborn_core::{Secret, hash::ResumableSha256};
use reborn_worker::{
    config::write_private,
    secrets::{LayeredStore, SecretError, SecretStore},
    service::Res,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const UNAVAILABLE: &str = "addon_store_unavailable";
const MISSING: &str = "addon_store_missing";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct SavedAddon {
    pub id: String,
    pub name: String,
    /// The service of «Buscar enlaces» it belongs to, by its address: names
    /// are free and may be alike.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,
}

fn service_of(manifest: &Secret) -> Option<String> {
    let url = url::Url::parse(manifest.expose()).ok()?;
    let service = match url.host_str()? {
        "pelis-addon.com" => "pelis",
        "addon.peerflix.mov" => "peerflix",
        _ => return None,
    };
    Some(service.to_owned())
}

#[derive(Default)]
pub struct SavedAddons {
    operations: Mutex<()>,
    private_file: bool,
}

struct Registry<'a> {
    dir: &'a Path,
    secrets: &'a dyn SecretStore,
}

impl SavedAddons {
    /// Without a system keyring, keeps the manifest URLs in an owner-only
    /// file. Unix only: elsewhere the file could not be made private.
    pub fn with_private_file() -> Self {
        Self {
            private_file: cfg!(unix),
            ..Self::default()
        }
    }

    fn with_registry<T>(
        &self,
        dir: &Path,
        secrets: &LayeredStore,
        work: impl FnOnce(Registry<'_>) -> Res<T>,
    ) -> Res<T> {
        let _guard = self.operations.lock().map_err(|_| UNAVAILABLE)?;
        if self.private_file && !secrets.keyring_available() {
            let file = PrivateFile(dir.join("saved-addons.secrets.json"));
            return work(Registry {
                dir,
                secrets: &file,
            });
        }
        work(Registry { dir, secrets })
    }

    pub fn list(&self, dir: &Path, secrets: &LayeredStore) -> Res<Vec<SavedAddon>> {
        self.with_registry(dir, secrets, |registry| registry.load())
    }

    pub fn save(
        &self,
        dir: &Path,
        secrets: &LayeredStore,
        manifest: &Secret,
        name: &str,
    ) -> Res<SavedAddon> {
        self.with_registry(dir, secrets, |registry| registry.save(manifest, name))
    }

    pub fn url(&self, dir: &Path, secrets: &LayeredStore, id: &str) -> Res<Secret> {
        self.with_registry(dir, secrets, |registry| registry.url(id))
    }

    pub fn remove(&self, dir: &Path, secrets: &LayeredStore, id: &str) -> Res<()> {
        self.with_registry(dir, secrets, |registry| registry.remove(id))
    }
}

/// Manifest URLs in one owner-only file. `SavedAddons` serializes its use.
struct PrivateFile(PathBuf);

impl PrivateFile {
    fn read(&self) -> Result<BTreeMap<String, String>, SecretError> {
        match std::fs::read(&self.0) {
            // the error of a broken file is not kept: it could quote a URL
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|_| SecretError::Backend("invalid saved addons file".into())),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(error) => Err(SecretError::Backend(error.to_string())),
        }
    }

    fn write(&self, urls: &BTreeMap<String, String>) -> Result<(), SecretError> {
        let bytes =
            serde_json::to_vec_pretty(urls).map_err(|e| SecretError::Backend(e.to_string()))?;
        write_private(&self.0, &bytes).map_err(|e| SecretError::Backend(e.to_string()))
    }
}

impl SecretStore for PrivateFile {
    fn get(&self, name: &str) -> Result<Option<Secret>, SecretError> {
        Ok(self.read()?.remove(name).map(Secret::new))
    }

    fn set(&self, name: &str, value: &Secret) -> Result<(), SecretError> {
        let mut urls = self.read()?;
        urls.insert(name.to_owned(), value.expose().to_owned());
        self.write(&urls)
    }

    fn delete(&self, name: &str) -> Result<(), SecretError> {
        let mut urls = self.read()?;
        if urls.remove(name).is_some() {
            self.write(&urls)?;
        }
        Ok(())
    }

    fn describe(&self) -> &'static str {
        "owner-only file"
    }
}

impl Registry<'_> {
    fn load(&self) -> Res<Vec<SavedAddon>> {
        match std::fs::read(self.dir.join("saved-addons.json")) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|_| UNAVAILABLE.into()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(Vec::new()),
            Err(_) => Err(UNAVAILABLE.into()),
        }
    }

    fn write(&self, items: &[SavedAddon]) -> Res<()> {
        let bytes = serde_json::to_vec_pretty(items).map_err(|_| UNAVAILABLE)?;
        write_private(&self.dir.join("saved-addons.json"), &bytes).map_err(|_| UNAVAILABLE.into())
    }

    fn id(&self, manifest: &Secret) -> String {
        let mut digest = ResumableSha256::new();
        digest.update(self.dir.as_os_str().as_encoded_bytes());
        digest.update(&[0]);
        digest.update(manifest.expose().as_bytes());
        digest.finalize_hex()
    }

    fn save(&self, manifest: &Secret, name: &str) -> Res<SavedAddon> {
        let mut items = self.load()?;
        let item = SavedAddon {
            id: self.id(manifest),
            name: name.to_owned(),
            service: service_of(manifest),
        };
        let key = secret_key(&item.id);
        let existing = items.iter().any(|entry| entry.id == item.id);
        self.secrets.set(&key, manifest).map_err(|_| UNAVAILABLE)?;
        if items.iter().any(|entry| entry == &item) {
            return Ok(item);
        }
        items.retain(|entry| entry.id != item.id);
        items.insert(0, item.clone());
        if let Err(error) = self.write(&items) {
            if !existing {
                let _ = self.secrets.delete(&key);
            }
            return Err(error);
        }
        Ok(item)
    }

    fn url(&self, id: &str) -> Res<Secret> {
        if !self.load()?.iter().any(|item| item.id == id) {
            return Err(MISSING.into());
        }
        self.secrets
            .get(&secret_key(id))
            .map_err(|_| UNAVAILABLE)?
            .ok_or_else(|| MISSING.into())
    }

    fn remove(&self, id: &str) -> Res<()> {
        let mut items = self.load()?;
        let index = items.iter().position(|item| item.id == id).ok_or(MISSING)?;
        let item = items.remove(index);
        self.write(&items)?;
        if self.secrets.delete(&secret_key(id)).is_err() {
            items.insert(index, item);
            self.write(&items)?;
            return Err(UNAVAILABLE.into());
        }
        Ok(())
    }
}

fn secret_key(id: &str) -> String {
    format!("stremio.addon.{id}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use reborn_worker::secrets::MemorySecretStore;

    #[test]
    fn reopens_a_saved_addon_and_keeps_urls_out_of_the_profile() {
        let dir = tempfile::tempdir().unwrap();
        let secrets = MemorySecretStore::default();
        let registry = Registry {
            dir: dir.path(),
            secrets: &secrets,
        };
        let url = Secret::new("https://addon.example/private-path/manifest.json");
        let saved = registry.save(&url, "Demo").unwrap();
        assert_eq!(registry.save(&url, "Demo").unwrap(), saved);

        let reopened = Registry {
            dir: dir.path(),
            secrets: &secrets,
        };
        assert_eq!(reopened.load().unwrap(), std::slice::from_ref(&saved));
        assert!(reopened.url(&saved.id).unwrap() == url);
        let index = std::fs::read_to_string(dir.path().join("saved-addons.json")).unwrap();
        assert!(!index.contains("private-path"));
        reopened.remove(&saved.id).unwrap();
        assert!(reopened.load().unwrap().is_empty());
        assert_eq!(reopened.url(&saved.id), Err(MISSING.into()));
        assert!(secrets.get(&secret_key(&saved.id)).unwrap().is_none());
    }

    #[test]
    fn keeps_separate_profiles_and_multiple_configurations() {
        let one = tempfile::tempdir().unwrap();
        let two = tempfile::tempdir().unwrap();
        let secrets = MemorySecretStore::default();
        let primary = Registry {
            dir: one.path(),
            secrets: &secrets,
        };
        let secondary = Registry {
            dir: two.path(),
            secrets: &secrets,
        };
        let a = Secret::new("https://addon.example/a/manifest.json");
        let b = Secret::new("https://addon.example/b/manifest.json");
        let saved_a = primary.save(&a, "Demo").unwrap();
        let saved_b = primary.save(&b, "Demo").unwrap();
        let unrelated = secondary.save(&a, "Demo").unwrap();
        assert_eq!(primary.load().unwrap(), [saved_b, saved_a.clone()]);
        assert_ne!(saved_a.id, unrelated.id);
        assert_eq!(secondary.url(&saved_a.id), Err(MISSING.into()));
    }

    #[test]
    fn the_service_goes_by_the_address_and_not_by_the_name() {
        let dir = tempfile::tempdir().unwrap();
        let secrets = MemorySecretStore::default();
        // one saved by an older version has no service
        let old = r#"[{"id": "1", "name": "Demo"}]"#;
        std::fs::write(dir.path().join("saved-addons.json"), old).unwrap();
        let registry = Registry {
            dir: dir.path(),
            secrets: &secrets,
        };
        assert_eq!(registry.load().unwrap()[0].service, None);
        let save = |url: &str, name| {
            let saved = registry.save(&Secret::new(url), name).unwrap();
            saved.service
        };
        let pelis = save("https://pelis-addon.com/abcdefgh/manifest.json", "Demo");
        assert_eq!(pelis.as_deref(), Some("pelis"));
        let other = save("https://addon.example/manifest.json", "Mis Pelis");
        assert_eq!(other, None);
    }

    fn without_keyring() -> LayeredStore {
        LayeredStore {
            env: reborn_worker::secrets::EnvSecretStore,
            keyring: None,
            session: MemorySecretStore::default(),
        }
    }

    #[cfg(unix)]
    #[test]
    fn without_a_keyring_the_web_keeps_urls_in_a_private_file() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let secrets = without_keyring();
        let a = Secret::new("https://addon.example/a/manifest.json");
        let b = Secret::new("https://addon.example/b/manifest.json");
        let store = SavedAddons::with_private_file();
        let saved_a = store.save(dir, &secrets, &a, "A").unwrap();
        let saved_b = store.save(dir, &secrets, &b, "B").unwrap();

        // after a restart
        let store = SavedAddons::with_private_file();
        let secrets = without_keyring();
        assert_eq!(
            store.list(dir, &secrets).unwrap(),
            [saved_b.clone(), saved_a.clone()]
        );
        assert!(store.url(dir, &secrets, &saved_a.id).unwrap() == a);
        let file = dir.join("saved-addons.secrets.json");
        let mode = std::fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);

        store.remove(dir, &secrets, &saved_a.id).unwrap();
        assert!(!std::fs::read_to_string(&file).unwrap().contains("/a/"));
        assert!(store.url(dir, &secrets, &saved_b.id).unwrap() == b);
    }

    #[test]
    fn the_desktop_never_writes_urls_to_disk() {
        let temp = tempfile::tempdir().unwrap();
        let url = Secret::new("https://addon.example/a/manifest.json");
        let store = SavedAddons::default();
        assert_eq!(
            store.save(temp.path(), &without_keyring(), &url, "A"),
            Err(UNAVAILABLE.into())
        );
        assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 0);
    }
}

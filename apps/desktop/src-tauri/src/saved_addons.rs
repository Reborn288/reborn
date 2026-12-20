//! Saved Stremio addons. The profile keeps names and IDs, with the manifests
//! stored in the system keyring alongside the application's other credentials.
use reborn_core::{Secret, hash::ResumableSha256};
use reborn_worker::{
    config::write_private,
    secrets::SecretStore,
    service::{LocalService, Res},
};
use serde::{Deserialize, Serialize};
use std::io::ErrorKind;
use std::path::Path;
use std::sync::Mutex;

const UNAVAILABLE: &str = "addon_store_unavailable";
const MISSING: &str = "addon_store_missing";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct SavedAddon {
    pub id: String,
    pub name: String,
}

#[derive(Default)]
pub struct SavedAddons {
    operations: Mutex<()>,
}

struct Registry<'a> {
    dir: &'a Path,
    secrets: &'a dyn SecretStore,
}

impl SavedAddons {
    fn with_registry<T>(
        &self,
        app: &LocalService,
        work: impl FnOnce(Registry<'_>) -> Res<T>,
    ) -> Res<T> {
        let _guard = self.operations.lock().map_err(|_| UNAVAILABLE)?;
        work(Registry {
            dir: app.data_dir(),
            secrets: app.secrets().as_ref(),
        })
    }

    pub fn list(&self, app: &LocalService) -> Res<Vec<SavedAddon>> {
        self.with_registry(app, |registry| registry.load())
    }

    pub fn save(&self, app: &LocalService, manifest: &Secret, name: &str) -> Res<SavedAddon> {
        self.with_registry(app, |registry| registry.save(manifest, name))
    }

    pub fn url(&self, app: &LocalService, id: &str) -> Res<Secret> {
        self.with_registry(app, |registry| registry.url(id))
    }

    pub fn remove(&self, app: &LocalService, id: &str) -> Res<()> {
        self.with_registry(app, |registry| registry.remove(id))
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
}

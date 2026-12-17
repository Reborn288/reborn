//! Credential storage for the worker.
//!
//! Secrets come from the system keyring, environment variables, or files
//! explicitly selected through `*_FILE` variables ([`EnvSecretStore`]).
//! Without a keyring, CLI coordinator enrollment saves the worker token in
//! an owner-only file on Unix next to `worker.json`. To read that file, set
//! `REBORN_COORDINATOR_TOKEN_FILE` to its path. Secrets never go in `worker.json`.

use reborn_core::Secret;
use std::collections::HashMap;
use std::sync::Mutex;

pub const KEYRING_SERVICE: &str = "reborn";

/// Well-known secret names.
pub mod names {
    pub const ALLDEBRID_API_KEY: &str = "alldebrid.api_key";
    pub fn usenet_password(profile: &str) -> String {
        format!("usenet.{profile}.password")
    }
    pub fn proxy_password(provider: &str) -> String {
        format!("proxy.{provider}.password")
    }
    pub const COORDINATOR_TOKEN: &str = "coordinator.token";
}

#[derive(Debug, thiserror::Error)]
pub enum SecretError {
    #[error(
        "the system keyring is not available ({0}). Use environment variables or *_FILE secrets instead"
    )]
    Unavailable(String),
    #[error("keyring error: {0}")]
    Backend(String),
    #[error("this secret store is read-only")]
    ReadOnly,
    #[error("invalid secret name")]
    InvalidName,
}

pub trait SecretStore: Send + Sync {
    fn get(&self, name: &str) -> Result<Option<Secret>, SecretError>;
    fn set(&self, name: &str, value: &Secret) -> Result<(), SecretError>;
    /// Stores per-job material in the keyring when available, otherwise in
    /// process memory. The default preserves existing store behavior.
    fn set_job_secret(&self, name: &str, value: &Secret) -> Result<(), SecretError> {
        self.set(name, value)
    }
    fn delete(&self, name: &str) -> Result<(), SecretError>;
    fn describe(&self) -> &'static str;
}

fn check_name(name: &str) -> Result<(), SecretError> {
    if name.is_empty()
        || name.len() > 128
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        return Err(SecretError::InvalidName);
    }
    Ok(())
}

/// OS keyring.
pub struct KeyringStore {
    /// The macOS desktop session keeps previously authorized reads in memory.
    cache: Option<Mutex<HashMap<String, Secret>>>,
}

impl KeyringStore {
    /// Fails if the platform credential store cannot be initialized.
    pub fn open() -> Result<Self, SecretError> {
        match keyring::Entry::store_status() {
            Ok(()) => Ok(Self { cache: None }),
            Err(e) => Err(SecretError::Unavailable(e.to_string())),
        }
    }

    fn entry(name: &str) -> Result<keyring::Entry, SecretError> {
        check_name(name)?;
        keyring::Entry::new(KEYRING_SERVICE, name).map_err(|e| SecretError::Backend(e.to_string()))
    }

    fn read_entry(name: &str) -> Result<Option<Secret>, SecretError> {
        match Self::entry(name)?.get_password() {
            Ok(value) => Ok(Some(Secret::new(value))),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(SecretError::Backend(e.to_string())),
        }
    }

    fn read_cached(
        &self,
        name: &str,
        load: impl FnOnce(&str) -> Result<Option<Secret>, SecretError>,
    ) -> Result<Option<Secret>, SecretError> {
        let Some(cache) = &self.cache else {
            return load(name);
        };
        let mut cache = cache.lock().unwrap();
        if let Some(value) = cache.get(name) {
            return Ok(Some(value.clone()));
        }
        let value = load(name)?;
        if let Some(secret) = &value {
            cache.insert(name.to_string(), secret.clone());
        }
        Ok(value)
    }
}

impl SecretStore for KeyringStore {
    fn get(&self, name: &str) -> Result<Option<Secret>, SecretError> {
        self.read_cached(name, Self::read_entry)
    }
    fn set(&self, name: &str, value: &Secret) -> Result<(), SecretError> {
        let cache = self.cache.as_ref().map(|cache| cache.lock().unwrap());
        Self::entry(name)?
            .set_password(value.expose())
            .map_err(|e| SecretError::Backend(e.to_string()))?;
        if let Some(mut cache) = cache {
            cache.insert(name.to_string(), value.clone());
        }
        Ok(())
    }
    fn delete(&self, name: &str) -> Result<(), SecretError> {
        let cache = self.cache.as_ref().map(|cache| cache.lock().unwrap());
        match Self::entry(name)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => {
                if let Some(mut cache) = cache {
                    cache.remove(name);
                }
                Ok(())
            }
            Err(e) => Err(SecretError::Backend(e.to_string())),
        }
    }
    fn describe(&self) -> &'static str {
        "system keyring"
    }
}

/// Read-only store for headless deployments.
///
/// `alldebrid.api_key` → `REBORN_ALLDEBRID_API_KEY` or the file named by
/// `REBORN_ALLDEBRID_API_KEY_FILE` (Docker/Kubernetes secrets).
pub struct EnvSecretStore;

impl EnvSecretStore {
    pub fn var_name(name: &str) -> String {
        format!(
            "REBORN_{}",
            name.replace(['.', '-'], "_").to_ascii_uppercase()
        )
    }

    /// Checks whether either override is set, even if its value is empty.
    pub fn is_configured(name: &str) -> bool {
        let var = Self::var_name(name);
        std::env::var_os(&var).is_some() || std::env::var_os(format!("{var}_FILE")).is_some()
    }
}

impl SecretStore for EnvSecretStore {
    fn get(&self, name: &str) -> Result<Option<Secret>, SecretError> {
        check_name(name)?;
        let var = Self::var_name(name);
        if let Ok(v) = std::env::var(&var)
            && !v.is_empty()
        {
            return Ok(Some(Secret::new(v)));
        }
        if let Some(path) = std::env::var_os(format!("{var}_FILE")) {
            let v = std::fs::read_to_string(&path)
                .map_err(|e| SecretError::Backend(format!("{var}_FILE: {e}")))?;
            let v = v.trim_end_matches(['\r', '\n']).to_string();
            if !v.is_empty() {
                return Ok(Some(Secret::new(v)));
            }
        }
        Ok(None)
    }
    fn set(&self, _: &str, _: &Secret) -> Result<(), SecretError> {
        Err(SecretError::ReadOnly)
    }
    fn delete(&self, _: &str) -> Result<(), SecretError> {
        Err(SecretError::ReadOnly)
    }
    fn describe(&self) -> &'static str {
        "environment variables"
    }
}

/// In-memory store for tests and for secrets typed at startup.
#[derive(Default)]
pub struct MemorySecretStore {
    map: Mutex<HashMap<String, Secret>>,
}

impl SecretStore for MemorySecretStore {
    fn get(&self, name: &str) -> Result<Option<Secret>, SecretError> {
        check_name(name)?;
        Ok(self.map.lock().unwrap().get(name).cloned())
    }
    fn set(&self, name: &str, value: &Secret) -> Result<(), SecretError> {
        check_name(name)?;
        self.map
            .lock()
            .unwrap()
            .insert(name.to_string(), value.clone());
        Ok(())
    }
    fn delete(&self, name: &str) -> Result<(), SecretError> {
        self.map.lock().unwrap().remove(name);
        Ok(())
    }
    fn describe(&self) -> &'static str {
        "memory (this session only)"
    }
}

/// Environment first (explicit override), then the keyring if available.
pub struct LayeredStore {
    pub env: EnvSecretStore,
    pub keyring: Option<KeyringStore>,
    pub session: MemorySecretStore,
}

impl LayeredStore {
    pub fn system() -> Self {
        Self {
            env: EnvSecretStore,
            keyring: KeyringStore::open().ok(),
            session: MemorySecretStore::default(),
        }
    }

    pub(crate) fn desktop() -> Self {
        let mut store = Self::system();
        if cfg!(target_os = "macos")
            && let Some(keyring) = &mut store.keyring
        {
            keyring.cache = Some(Mutex::new(HashMap::new()));
        }
        store
    }

    pub fn keyring_available(&self) -> bool {
        self.keyring.is_some()
    }
}

impl SecretStore for LayeredStore {
    fn get(&self, name: &str) -> Result<Option<Secret>, SecretError> {
        if let Some(v) = self.env.get(name)? {
            return Ok(Some(v));
        }
        if let Some(v) = self.session.get(name)? {
            return Ok(Some(v));
        }
        match &self.keyring {
            Some(k) => k.get(name),
            None => Ok(None),
        }
    }
    /// Stores in the keyring. Without a keyring, refuses (no plain-text
    /// fallback); callers may keep it for the session with `session.set`.
    fn set(&self, name: &str, value: &Secret) -> Result<(), SecretError> {
        match &self.keyring {
            Some(k) => k.set(name, value),
            None => Err(SecretError::Unavailable("no keyring on this system".into())),
        }
    }
    fn set_job_secret(&self, name: &str, value: &Secret) -> Result<(), SecretError> {
        match &self.keyring {
            Some(k) => k.set(name, value),
            None => self.session.set(name, value),
        }
    }
    fn delete(&self, name: &str) -> Result<(), SecretError> {
        self.session.delete(name)?;
        match &self.keyring {
            Some(k) => k.delete(name),
            None => Ok(()),
        }
    }
    fn describe(&self) -> &'static str {
        if self.keyring.is_some() {
            "system keyring"
        } else {
            "environment / session only"
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_keyring_reuses_authorized_reads_but_can_retry_errors_and_missing_entries() {
        let store = KeyringStore {
            cache: Some(Mutex::new(HashMap::new())),
        };
        assert!(
            store
                .read_cached("test.secret", |_| Err(SecretError::Backend(
                    "denied".into()
                )))
                .is_err()
        );
        assert!(
            store
                .read_cached("test.secret", |_| Ok(None))
                .unwrap()
                .is_none()
        );
        assert_eq!(
            store
                .read_cached("test.secret", |_| Ok(Some(Secret::new("example"))))
                .unwrap(),
            Some(Secret::new("example"))
        );
        assert_eq!(
            store
                .read_cached("test.secret", |_| panic!(
                    "a cached value must not reopen the keyring"
                ))
                .unwrap(),
            Some(Secret::new("example"))
        );
    }

    #[test]
    fn env_names_and_files() {
        assert_eq!(
            EnvSecretStore::var_name("usenet.main.password"),
            "REBORN_USENET_MAIN_PASSWORD"
        );
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("k");
        std::fs::write(&f, "from-file\n").unwrap();
        // SAFETY: test-only env mutation with unique variable names.
        unsafe {
            std::env::set_var("REBORN_TEST_ONLY_FILE", &f);
            std::env::set_var("REBORN_TEST_DIRECT", "direct");
        }
        assert_eq!(
            EnvSecretStore.get("test.only").unwrap().unwrap().expose(),
            "from-file"
        );
        assert_eq!(
            EnvSecretStore.get("test.direct").unwrap().unwrap().expose(),
            "direct"
        );
        assert!(EnvSecretStore.get("test.absent").unwrap().is_none());
        assert!(EnvSecretStore.set("x", &Secret::new("y")).is_err());
    }

    #[test]
    fn rejects_bad_names() {
        let m = MemorySecretStore::default();
        assert!(matches!(m.get("../x"), Err(SecretError::InvalidName)));
        assert!(matches!(m.get(""), Err(SecretError::InvalidName)));
    }

    #[test]
    fn layered_without_keyring_never_persists() {
        let l = LayeredStore {
            env: EnvSecretStore,
            keyring: None,
            session: MemorySecretStore::default(),
        };
        assert!(matches!(
            l.set("a.b", &Secret::new("v")),
            Err(SecretError::Unavailable(_))
        ));
        l.session.set("a.b", &Secret::new("v")).unwrap();
        assert_eq!(l.get("a.b").unwrap().unwrap().expose(), "v");
        l.set_job_secret("direct.mock", &Secret::new("url"))
            .unwrap();
        assert_eq!(
            l.session.get("direct.mock").unwrap().unwrap().expose(),
            "url"
        );
    }
}

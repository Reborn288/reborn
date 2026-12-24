//! The «Renombrador multimedia» state and its operations, shared by the
//! desktop app (Tauri commands), the web interface and the CLI. They only
//! touch the renamer's own state, its metadata keys and the files the user
//! picks; nothing here reaches the worker, the coordinator or any upload path.
//!
//! The «Subir» tab identifies its files with the same operations on a second
//! session (`scope: "upload"`), which never renames anything; the upload
//! itself is in [`crate::upload`].

use super::history::HistoryEntry;
use super::mediainfo;
use super::providers::{self, Candidate, Client, Endpoints, Keys, MediaKind};
use super::session::{ItemView, Options, RenameReport, ScanMode, ScanReport, Session};
use reborn_core::Secret;
use reborn_worker::secrets::{LayeredStore, SecretStore};
use reborn_worker::staged_copies::CopyCleaner;
use serde::Serialize;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use tokio::sync::Mutex;

type Res<T> = Result<T, String>;

pub const SECRET_TMDB: &str = "media_renamer.tmdb_api_key";
pub const SECRET_TVDB: &str = "media_renamer.tvdb_api_key";
pub const SECRET_TVDB_PIN: &str = "media_renamer.tvdb_pin";

fn err<E: std::fmt::Display>(e: E) -> String {
    reborn_core::redact(&e.to_string())
}

pub struct RenamerState {
    session: Arc<Mutex<Session>>,
    /// Files picked in the «Subir» tab (names are only proposed).
    upload_session: Arc<Mutex<Session>>,
    history_path: PathBuf,
    secrets: Arc<LayeredStore>,
    client: Mutex<Option<Arc<Client>>>,
    /// Metadata services (tests point them at local doubles).
    endpoints: Endpoints,
    /// Which keys exist, cached (reading the keychain is not free).
    keys_cache: std::sync::Mutex<Option<(bool, bool, bool)>>,
    /// Removes the copies «Subir» made once these lists let them go.
    copies: OnceLock<Arc<CopyCleaner>>,
}

impl RenamerState {
    pub fn new(secrets: Arc<LayeredStore>, history_path: PathBuf) -> Self {
        Self::with_endpoints(secrets, history_path, Endpoints::default())
    }

    /// As [`Self::new`], with other metadata services (local test doubles).
    pub fn with_endpoints(
        secrets: Arc<LayeredStore>,
        history_path: PathBuf,
        endpoints: Endpoints,
    ) -> Self {
        Self {
            endpoints,
            session: Arc::new(Mutex::new(Session::with_history(history_path.clone()))),
            upload_session: Arc::new(Mutex::new(Session::for_upload())),
            history_path,
            secrets,
            client: Mutex::new(None),
            keys_cache: std::sync::Mutex::new(None),
            copies: OnceLock::new(),
        }
    }

    /// Lets the copies «Subir» makes on this computer be removed: the ones in
    /// these lists stay, and taking files out of them lets theirs go.
    pub fn clean_copies(&self, cleaner: Arc<CopyCleaner>) {
        if self.copies.set(Arc::clone(&cleaner)).is_err() {
            return;
        }
        let sessions = [&self.session, &self.upload_session].map(Arc::clone);
        // Called on the cleaner's thread, never from async code.
        cleaner.watch_list(move || {
            let listed = sessions.iter().map(|s| s.blocking_lock().sources());
            listed.flatten().collect()
        });
    }

    fn files_let_go(&self) {
        if let Some(copies) = self.copies.get() {
            copies.request();
        }
    }

    fn secret(&self, name: &str) -> Option<Secret> {
        self.secrets
            .get(name)
            .ok()
            .flatten()
            .filter(|s| !s.is_empty())
    }

    async fn client(&self) -> Res<Arc<Client>> {
        let mut c = self.client.lock().await;
        if let Some(c) = c.as_ref() {
            return Ok(Arc::clone(c));
        }
        let keys = Keys {
            tmdb: self.secret(SECRET_TMDB),
            tvdb: self.secret(SECRET_TVDB),
            tvdb_pin: self.secret(SECRET_TVDB_PIN),
        };
        let client = Arc::new(Client::new(self.endpoints.clone(), keys).map_err(err)?);
        *c = Some(Arc::clone(&client));
        Ok(client)
    }

    fn keys_view(&self) -> KeysView {
        let mut cache = self.keys_cache.lock().unwrap_or_else(|e| e.into_inner());
        let (tmdb, tvdb, tvdb_pin) = *cache.get_or_insert_with(|| {
            (
                self.secret(SECRET_TMDB).is_some(),
                self.secret(SECRET_TVDB).is_some(),
                self.secret(SECRET_TVDB_PIN).is_some(),
            )
        });
        KeysView {
            tmdb,
            tvdb,
            tvdb_pin,
        }
    }

    /// The renamer's session, or the «Subir» tab's with `scope: "upload"`.
    pub fn session(&self, scope: Option<&str>) -> Res<&Arc<Mutex<Session>>> {
        match scope {
            None | Some("renamer") => Ok(&self.session),
            Some("upload") => Ok(&self.upload_session),
            Some(_) => Err("invalid_scope".into()),
        }
    }

    pub async fn snapshot_of(&self, scope: Option<&str>) -> Res<Snapshot> {
        let keys = self.keys_view();
        let s = self.session(scope)?.lock().await;
        Ok(Snapshot {
            items: s.views(),
            options: s.options.clone(),
            can_undo: s.can_undo(),
            keys,
            mediainfo_library: mediainfo::ffi::library_path(),
            mediainfo_version: mediainfo::ffi::version(),
            scan: None,
        })
    }

    async fn snapshot(&self) -> Snapshot {
        match self.snapshot_of(None).await {
            Ok(s) => s,
            Err(_) => unreachable!("the renamer scope always exists"),
        }
    }
}

/// Which keys are configured (never the keys themselves).
#[derive(Serialize)]
pub struct KeysView {
    pub tmdb: bool,
    pub tvdb: bool,
    pub tvdb_pin: bool,
}

#[derive(Serialize)]
pub struct Snapshot {
    pub items: Vec<ItemView>,
    pub options: Options,
    pub can_undo: bool,
    pub keys: KeysView,
    /// Where libmediainfo was loaded from; `None` = built-in reader only.
    pub mediainfo_library: Option<String>,
    /// e.g. `MediaInfoLib - v22.12`.
    pub mediainfo_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scan: Option<ScanReport>,
}

#[derive(Serialize)]
pub struct WithReport {
    pub report: RenameReport,
    pub state: Snapshot,
}

fn absolute(p: &str) -> Res<PathBuf> {
    let path = PathBuf::from(p);
    if !path.is_absolute() {
        return Err("invalid_path".into());
    }
    Ok(path)
}

impl RenamerState {
    pub async fn state(&self, scope: Option<String>) -> Res<Snapshot> {
        self.snapshot_of(scope.as_deref()).await
    }

    pub async fn scan(
        &self,
        paths: Vec<String>,
        mode: ScanMode,
        scope: Option<String>,
    ) -> Res<Snapshot> {
        let paths = paths.iter().map(|p| absolute(p)).collect::<Res<Vec<_>>>()?;
        let session = Arc::clone(self.session(scope.as_deref())?);
        let report =
            tokio::task::spawn_blocking(move || session.blocking_lock().scan_report(&paths, mode))
                .await
                .map_err(err)?;
        let mut snapshot = self.snapshot_of(scope.as_deref()).await?;
        snapshot.scan = Some(report);
        Ok(snapshot)
    }

    pub async fn clear(&self, scope: Option<String>) -> Res<Snapshot> {
        self.session(scope.as_deref())?.lock().await.clear();
        self.files_let_go();
        self.snapshot_of(scope.as_deref()).await
    }

    pub async fn remove(&self, ids: Vec<u32>, scope: Option<String>) -> Res<Snapshot> {
        self.session(scope.as_deref())?.lock().await.remove(&ids);
        self.files_let_go();
        self.snapshot_of(scope.as_deref()).await
    }

    pub async fn identify(&self, ids: Vec<u32>, scope: Option<String>) -> Res<Snapshot> {
        let session = self.session(scope.as_deref())?;
        let client = self.client().await?;
        Session::identify(session, &client, &ids)
            .await
            .map_err(err)?;
        self.snapshot_of(scope.as_deref()).await
    }

    pub async fn search(
        &self,
        id: u32,
        kind: MediaKind,
        query: String,
        year: Option<i32>,
        scope: Option<String>,
    ) -> Res<Snapshot> {
        let session = self.session(scope.as_deref())?;
        let client = self.client().await?;
        Session::search(session, &client, id, kind, &query, year.unwrap_or(0))
            .await
            .map_err(err)?;
        self.snapshot_of(scope.as_deref()).await
    }

    pub async fn choose(
        &self,
        ids: Vec<u32>,
        candidate: Candidate,
        scope: Option<String>,
    ) -> Res<Snapshot> {
        let session = self.session(scope.as_deref())?;
        let client = self.client().await?;
        Session::choose(session, &client, &ids, candidate)
            .await
            .map_err(err)?;
        self.snapshot_of(scope.as_deref()).await
    }

    /// Titles by name, on TMDB. Empty without its key or an answer.
    pub(crate) async fn search_titles(&self, query: &str, kind: MediaKind) -> Vec<Candidate> {
        if !self.keys_view().tmdb {
            return Vec::new();
        }
        let Ok(client) = self.client().await else {
            return Vec::new();
        };
        let found = match kind {
            MediaKind::Movie => client.search_movie(query, 0, "", "").await,
            MediaKind::Tv => client.search_tv(query, 0, "").await,
        };
        let mut found = found.unwrap_or_default();
        found.retain(|c| c.tmdb_id.parse::<u64>().is_ok_and(|id| id > 0));
        found
    }

    /// Identifies items of «Subir» as the TMDB title they were searched for.
    /// Returns how many are; the rest are left as they were.
    pub(crate) async fn identify_as(&self, ids: &[u32], kind: MediaKind, tmdb: u64) -> usize {
        let scope = || Some("upload".to_owned());
        let wanted = tmdb.to_string();
        let Some(first) = ids.first() else {
            return 0;
        };
        let query = format!("tmdb:{tmdb}");
        let Ok(state) = self.search(*first, kind, query, None, scope()).await else {
            return 0;
        };
        let candidate = state
            .items
            .into_iter()
            .find(|i| i.id == *first)
            .and_then(|i| i.candidates.into_iter().find(|c| c.tmdb_id == wanted));
        let Some(candidate) = candidate else {
            return 0;
        };
        match self.choose(ids.to_vec(), candidate, scope()).await {
            Ok(_) => ids.len(),
            Err(_) => 0,
        }
    }

    pub async fn set_episode(
        &self,
        id: u32,
        season: i32,
        episodes: Vec<i32>,
        scope: Option<String>,
    ) -> Res<Snapshot> {
        self.session(scope.as_deref())?
            .lock()
            .await
            .set_episode(id, season, episodes);
        self.snapshot_of(scope.as_deref()).await
    }

    /// Hand-set audio languages of an item (empty: back to the detected ones).
    pub async fn set_languages(
        &self,
        id: u32,
        languages: Vec<String>,
        scope: Option<String>,
    ) -> Res<Snapshot> {
        self.session(scope.as_deref())?
            .lock()
            .await
            .set_languages(id, languages)?;
        self.snapshot_of(scope.as_deref()).await
    }

    pub async fn set_upload_languages(
        &self,
        ids: Vec<u32>,
        languages: Vec<String>,
        replace: bool,
    ) -> Res<Snapshot> {
        self.upload_session
            .lock()
            .await
            .set_languages_bulk(&ids, &languages, replace)?;
        self.snapshot_of(Some("upload")).await
    }

    pub async fn set_details(
        &self,
        id: u32,
        details: crate::session::ManualDetails,
        scope: Option<String>,
    ) -> Res<Snapshot> {
        self.session(scope.as_deref())?
            .lock()
            .await
            .set_details(id, details)?;
        self.snapshot_of(scope.as_deref()).await
    }

    pub async fn set_kind(&self, id: u32, kind: MediaKind, scope: Option<String>) -> Res<Snapshot> {
        self.session(scope.as_deref())?
            .lock()
            .await
            .set_kind(id, kind);
        self.snapshot_of(scope.as_deref()).await
    }

    pub async fn set_options(&self, options: Options) -> Res<Snapshot> {
        if let Some(root) = options.tv_root.as_deref().filter(|r| !r.trim().is_empty()) {
            absolute(root)?;
        }
        self.session.lock().await.options = options;
        Ok(self.snapshot().await)
    }

    pub async fn rename(&self, ids: Vec<u32>) -> Res<WithReport> {
        let session = Arc::clone(&self.session);
        let report = tokio::task::spawn_blocking(move || session.blocking_lock().rename(&ids))
            .await
            .map_err(err)?;
        Ok(WithReport {
            report,
            state: self.snapshot().await,
        })
    }

    pub async fn undo(&self) -> Res<WithReport> {
        let session = Arc::clone(&self.session);
        let report = tokio::task::spawn_blocking(move || session.blocking_lock().undo())
            .await
            .map_err(err)?;
        Ok(WithReport {
            report,
            state: self.snapshot().await,
        })
    }

    /// Recent persistent rename/undo history entries (newest first), read off
    /// disk without holding the session mutex.
    pub async fn history(&self, limit: Option<usize>) -> Res<Vec<HistoryEntry>> {
        let path = self.history_path.clone();
        let max = limit.unwrap_or(100).min(1000);
        tokio::task::spawn_blocking(move || crate::history::read_recent(&path, max))
            .await
            .map_err(err)
    }

    /// Stores or clears (empty value) one of the renamer's keys. Write-only.
    pub async fn set_key(&self, kind: String, value: String) -> Res<Snapshot> {
        let (name, valid): (&str, fn(&str) -> bool) = match kind.as_str() {
            "tmdb" => (SECRET_TMDB, providers::valid_tmdb_key),
            "tvdb" => (SECRET_TVDB, providers::valid_tvdb_key),
            "tvdb_pin" => (SECRET_TVDB_PIN, |p: &str| {
                (1..=64).contains(&p.trim().len())
                    && p.trim().bytes().all(|b| b.is_ascii_alphanumeric())
            }),
            _ => return Err("invalid_kind".into()),
        };
        let value = Secret::new(value.trim());
        if value.is_empty() {
            self.secrets.delete(name).map_err(err)?;
        } else {
            if !valid(value.expose()) {
                return Err("invalid_key".into());
            }
            self.secrets.set(name, &value).map_err(err)?;
        }
        // the next request logs in with the new keys
        *self.client.lock().await = None;
        *self.keys_cache.lock().unwrap_or_else(|e| e.into_inner()) = None;
        Ok(self.snapshot().await)
    }
}

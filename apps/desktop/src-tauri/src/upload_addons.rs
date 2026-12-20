use crate::saved_addons::{SavedAddon, SavedAddons};
use reborn_core::Secret;
use reborn_worker::service::{LocalService, Res};
use reborn_worker::stremio::{Addon, AddonError, AddonInfo, Episode, Kind, StreamSource};
use serde::Serialize;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};
use tauri::State;
use tokio::sync::Semaphore;

/// The active addon, posters and source URLs stay in the backend. The UI only
/// receives display metadata and references to the current catalog and sources.
pub struct AddonState {
    inner: Mutex<Session>,
    poster_slots: Semaphore,
}

impl Default for AddonState {
    fn default() -> Self {
        Self {
            inner: Mutex::default(),
            poster_slots: Semaphore::new(4),
        }
    }
}

#[derive(Default)]
struct Session {
    connection: u64,
    request: u64,
    catalog_request: u64,
    addon: Option<Arc<Addon>>,
    sources: BTreeMap<u32, StreamSource>,
    next_source: u32,
    posters: BTreeMap<u32, Secret>,
    next_poster: u32,
}

impl AddonState {
    fn lock(&self) -> Res<MutexGuard<'_, Session>> {
        self.inner.lock().map_err(|_| selection_error())
    }

    pub fn source(&self, id: u32) -> Option<StreamSource> {
        self.lock().ok()?.sources.get(&id).cloned()
    }

    fn connected(&self) -> Res<(u64, Arc<Addon>)> {
        let session = self.lock()?;
        Ok((
            session.connection,
            session.addon.clone().ok_or_else(selection_error)?,
        ))
    }
}

fn selection_error() -> String {
    AddonError::Selection.to_string()
}

#[derive(Serialize)]
pub struct Stream {
    id: u32,
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
}

#[derive(Serialize)]
pub struct StreamList {
    streams: Vec<Stream>,
    unsupported: usize,
}

async fn connect(app: &LocalService, state: &AddonState, manifest_url: Secret) -> Res<Arc<Addon>> {
    let connection = {
        let mut session = state.lock()?;
        session.connection += 1;
        session.addon = None;
        session.sources.clear();
        session.posters.clear();
        session.connection
    };
    let addon = app
        .stremio_client()
        .await?
        .connect(manifest_url)
        .await
        .map_err(|error| error.to_string())?;
    let mut session = state.lock()?;
    if session.connection != connection {
        return Err(selection_error());
    }
    let addon = Arc::new(addon);
    session.addon = Some(Arc::clone(&addon));
    Ok(addon)
}

#[derive(Serialize)]
pub struct AddonConnection {
    addon: AddonInfo,
    #[serde(skip_serializing_if = "Option::is_none")]
    saved: Option<SavedAddon>,
}

#[tauri::command]
pub async fn up_addon_connect(
    app: State<'_, Arc<LocalService>>,
    state: State<'_, AddonState>,
    registry: State<'_, Arc<SavedAddons>>,
    manifest_url: String,
) -> Res<AddonConnection> {
    let addon = connect(&app, &state, Secret::new(manifest_url)).await?;
    let info = addon.info().clone();
    let app = Arc::clone(&app);
    let registry = Arc::clone(&registry);
    let saved = tauri::async_runtime::spawn_blocking(move || {
        registry.save(&app, addon.manifest_url(), addon.info().name())
    })
    .await
    .ok()
    .and_then(Result::ok);
    Ok(AddonConnection { addon: info, saved })
}

#[tauri::command]
pub fn up_addon_list(
    app: State<'_, Arc<LocalService>>,
    registry: State<'_, Arc<SavedAddons>>,
) -> Res<Vec<SavedAddon>> {
    registry.list(&app)
}

#[tauri::command]
pub async fn up_addon_open(
    app: State<'_, Arc<LocalService>>,
    state: State<'_, AddonState>,
    registry: State<'_, Arc<SavedAddons>>,
    id: String,
) -> Res<AddonInfo> {
    let app_for_url = Arc::clone(&app);
    let registry = Arc::clone(&registry);
    let manifest = tauri::async_runtime::spawn_blocking(move || registry.url(&app_for_url, &id))
        .await
        .map_err(|_| "addon_store_unavailable".to_owned())??;
    Ok(connect(&app, &state, manifest).await?.info().clone())
}

#[tauri::command]
pub async fn up_addon_remove(
    app: State<'_, Arc<LocalService>>,
    registry: State<'_, Arc<SavedAddons>>,
    id: String,
) -> Res<()> {
    let app = Arc::clone(&app);
    let registry = Arc::clone(&registry);
    tauri::async_runtime::spawn_blocking(move || registry.remove(&app, &id))
        .await
        .map_err(|_| "addon_store_unavailable".to_owned())?
}

#[derive(Serialize)]
pub struct CatalogTitle {
    id: String,
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    poster_id: Option<u32>,
}

#[tauri::command]
pub async fn up_addon_catalog(
    app: State<'_, Arc<LocalService>>,
    state: State<'_, AddonState>,
    kind: Kind,
    catalog_id: String,
    search: Option<String>,
) -> Res<Vec<CatalogTitle>> {
    let (connection, request, addon) = {
        let mut session = state.lock()?;
        session.catalog_request += 1;
        session.posters.clear();
        (
            session.connection,
            session.catalog_request,
            session.addon.clone().ok_or_else(selection_error)?,
        )
    };
    let titles = app
        .stremio_client()
        .await?
        .catalog(&addon, kind, &catalog_id, search.as_deref())
        .await
        .map_err(|error| error.to_string())?;
    let mut session = state.lock()?;
    if session.connection != connection || session.catalog_request != request {
        return Err(selection_error());
    }
    titles
        .into_iter()
        .map(|title| {
            let poster_id = if let Some(poster) = title.poster {
                let id = session.next_poster;
                session.next_poster = id.checked_add(1).ok_or_else(selection_error)?;
                session.posters.insert(id, poster);
                Some(id)
            } else {
                None
            };
            Ok(CatalogTitle {
                id: title.id,
                name: title.name,
                poster_id,
            })
        })
        .collect()
}

#[tauri::command]
pub async fn up_addon_poster(
    app: State<'_, Arc<LocalService>>,
    state: State<'_, AddonState>,
    poster_id: u32,
) -> Res<Option<String>> {
    let _slot = state
        .poster_slots
        .acquire()
        .await
        .map_err(|_| selection_error())?;
    let source = state.lock()?.posters.get(&poster_id).cloned();
    let Some(source) = source else {
        return Ok(None);
    };
    let image = app
        .stremio_client()
        .await?
        .poster(&source)
        .await
        .unwrap_or(None);
    Ok(image.filter(|_| {
        state
            .lock()
            .is_ok_and(|session| session.posters.contains_key(&poster_id))
    }))
}

#[tauri::command]
pub async fn up_addon_episodes(
    app: State<'_, Arc<LocalService>>,
    state: State<'_, AddonState>,
    id: String,
) -> Res<Vec<Episode>> {
    let (connection, addon) = state.connected()?;
    let episodes = app
        .stremio_client()
        .await?
        .episodes(&addon, &id)
        .await
        .map_err(|error| error.to_string())?;
    if state.lock()?.connection != connection {
        return Err(selection_error());
    }
    Ok(episodes)
}

#[tauri::command]
pub async fn up_addon_streams(
    app: State<'_, Arc<LocalService>>,
    state: State<'_, AddonState>,
    kind: Kind,
    id: String,
) -> Res<StreamList> {
    let (connection, request, addon) = {
        let mut session = state.lock()?;
        session.request += 1;
        session.sources.clear();
        (
            session.connection,
            session.request,
            session.addon.clone().ok_or_else(selection_error)?,
        )
    };
    let (sources, unsupported) = app
        .stremio_client()
        .await?
        .streams(&addon, kind, &id)
        .await
        .map_err(|error| error.to_string())?;
    let mut session = state.lock()?;
    if session.connection != connection || session.request != request {
        return Err(selection_error());
    }
    let mut streams = Vec::with_capacity(sources.len());
    for source in sources {
        let id = session.next_source;
        session.next_source = id.checked_add(1).ok_or_else(selection_error)?;
        streams.push(Stream {
            id,
            name: source.name.clone().unwrap_or_default(),
            description: source.description.clone(),
        });
        session.sources.insert(id, source);
    }
    Ok(StreamList {
        streams,
        unsupported,
    })
}

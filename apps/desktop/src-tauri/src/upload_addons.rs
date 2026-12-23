//! Tauri commands of «Addons» in the «Subir» tab. The logic lives in
//! `reborn_renamer::addons`, shared with the web interface.

use reborn_renamer::addons::{self, AddonConnection, AddonState, CatalogTitle, StreamList};
use reborn_renamer::saved_addons::SavedAddon;
use reborn_worker::service::{LocalService, Res};
use reborn_worker::stremio::{AddonInfo, Episode, Kind};
use std::sync::Arc;
use tauri::State;

#[tauri::command]
pub async fn up_addon_connect(
    app: State<'_, Arc<LocalService>>,
    state: State<'_, AddonState>,
    manifest_url: String,
) -> Res<AddonConnection> {
    addons::connect(&app, &state, manifest_url).await
}

#[tauri::command]
pub async fn up_addon_list(
    app: State<'_, Arc<LocalService>>,
    state: State<'_, AddonState>,
) -> Res<Vec<SavedAddon>> {
    addons::list(&app, &state).await
}

#[tauri::command]
pub async fn up_addon_open(
    app: State<'_, Arc<LocalService>>,
    state: State<'_, AddonState>,
    id: String,
) -> Res<AddonInfo> {
    addons::open(&app, &state, id).await
}

#[tauri::command]
pub async fn up_addon_remove(
    app: State<'_, Arc<LocalService>>,
    state: State<'_, AddonState>,
    id: String,
) -> Res<()> {
    addons::remove(&app, &state, id).await
}

#[tauri::command]
pub async fn up_addon_catalog(
    app: State<'_, Arc<LocalService>>,
    state: State<'_, AddonState>,
    kind: Kind,
    catalog_id: String,
    search: Option<String>,
) -> Res<Vec<CatalogTitle>> {
    addons::catalog(&app, &state, kind, catalog_id, search).await
}

#[tauri::command]
pub async fn up_addon_poster(
    app: State<'_, Arc<LocalService>>,
    state: State<'_, AddonState>,
    poster_id: u32,
) -> Res<Option<String>> {
    addons::poster(&app, &state, poster_id).await
}

#[tauri::command]
pub async fn up_addon_episodes(
    app: State<'_, Arc<LocalService>>,
    state: State<'_, AddonState>,
    id: String,
) -> Res<Vec<Episode>> {
    addons::episodes(&app, &state, id).await
}

#[tauri::command]
pub async fn up_addon_streams(
    app: State<'_, Arc<LocalService>>,
    state: State<'_, AddonState>,
    kind: Kind,
    id: String,
) -> Res<StreamList> {
    addons::streams(&app, &state, kind, id).await
}

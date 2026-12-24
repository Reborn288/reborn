//! Tauri commands of «Buscar enlaces». The logic lives in
//! `reborn_renamer::links`, shared with the web interface.

use reborn_renamer::RenamerState;
use reborn_renamer::addons::AddonState;
use reborn_renamer::links::{self, LinksState, listen};
use reborn_worker::service::{LocalService, Res};
use reborn_worker::stremio::Kind;
use std::collections::BTreeMap;
use std::sync::Arc;
use tauri::State;

type App<'a> = State<'a, Arc<LocalService>>;
type Links<'a> = State<'a, LinksState>;

#[tauri::command]
pub async fn lk_search(
    app: App<'_>,
    links: Links<'_>,
    renamer: State<'_, RenamerState>,
    query: String,
    kind: Kind,
) -> Res<Vec<links::Title>> {
    links::search(&app, &renamer, &links, query, kind).await
}

#[tauri::command]
pub async fn lk_title(
    app: App<'_>,
    links: Links<'_>,
    id: String,
    kind: Kind,
) -> Res<links::TitleSheet> {
    links::title(&app, &links, id, kind).await
}

#[tauri::command]
pub async fn lk_poster(app: App<'_>, links: Links<'_>, id: String) -> Res<Option<String>> {
    links::poster(&app, &links, id).await
}

#[tauri::command]
pub async fn lk_versions(
    app: App<'_>,
    links: Links<'_>,
    addons: State<'_, AddonState>,
    query: links::VersionsQuery,
) -> Res<links::Versions> {
    links::versions(&app, &addons, &links, query).await
}

#[tauri::command]
pub async fn lk_check(app: App<'_>, links: Links<'_>, ids: Vec<u32>) -> Res<BTreeMap<u32, bool>> {
    links::check(&app, &links, ids).await
}

#[tauri::command]
pub async fn lk_send(
    app: App<'_>,
    links: Links<'_>,
    renamer: State<'_, RenamerState>,
    ids: Vec<u32>,
    kind: Kind,
    tmdb_id: Option<u64>,
) -> Res<links::SendReport> {
    links::send(&app, &renamer, &links, ids, kind, tmdb_id).await
}

#[tauri::command]
pub async fn lk_direct(app: App<'_>, links: Links<'_>, id: u32) -> Res<links::Direct> {
    links::direct(&app, &links, id).await
}

#[tauri::command]
pub fn lk_magnets(links: Links<'_>, ids: Vec<u32>) -> Res<BTreeMap<u32, String>> {
    links::magnets(&links, ids)
}

#[tauri::command]
pub fn lk_nebula(app: App<'_>, links: Links<'_>) -> links::nebula::Status {
    links::nebula_status(&app, &links)
}

#[tauri::command]
pub async fn lk_nebula_update(app: App<'_>, links: Links<'_>) -> Res<links::nebula::Status> {
    links::nebula_update(&app, &links).await
}

#[tauri::command]
pub fn lk_nebula_resolved(
    links: Links<'_>,
    reference: String,
    url: String,
    previous: Option<String>,
) -> Res<()> {
    links::nebula_resolved(&links, reference, &url, previous)
}

#[tauri::command]
pub fn lk_listener(app: App<'_>, links: Links<'_>) -> listen::Status {
    links::listener_status(&app, &links)
}

#[tauri::command]
pub async fn lk_listener_install(app: App<'_>, links: Links<'_>) -> Res<listen::Status> {
    links::listener_install(&app, &links).await
}

#[tauri::command]
pub async fn lk_listener_remove(app: App<'_>, links: Links<'_>) -> Res<listen::Status> {
    links::listener_remove(&app, &links).await
}

#[tauri::command]
pub async fn lk_listen(app: App<'_>, links: Links<'_>, id: u32) -> Res<listen::Heard> {
    links::listen(&app, &links, id).await
}

#[tauri::command]
pub async fn lk_clip(
    app: App<'_>,
    links: Links<'_>,
    id: u32,
    track: usize,
    from_secs: u64,
) -> Res<listen::Clip> {
    links::clip(&app, &links, id, track, from_secs).await
}

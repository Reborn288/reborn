//! Tauri commands of the «Subir» tab. The logic lives in
//! `reborn_renamer::upload`, shared with the web interface and the CLI.

use reborn_renamer::RenamerState;
use reborn_renamer::session::ScanMode;
pub use reborn_renamer::upload::DirectDownload;
use reborn_renamer::upload::{self, AddReport, DownloadWatch, LinkRequest, StartReport};
use reborn_worker::local_remote::DirectDownloadProgress;
use reborn_worker::local_upload::{LocalPublicationStatus, LocalUploadView};
use reborn_worker::service::{LocalService, Res};
use serde::Deserialize;
use std::sync::Arc;
use tauri::{State, Webview, ipc::JavaScriptChannelId};

#[derive(Deserialize)]
pub struct DirectDownloadRequest {
    id: String,
    progress: JavaScriptChannelId,
}

/// Adds the videos from one or more direct or AllDebrid links to the «Subir» list.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn up_add_link(
    app: State<'_, Arc<LocalService>>,
    st: State<'_, RenamerState>,
    active_download: State<'_, DirectDownload>,
    webview: Webview,
    link: String,
    mode: ScanMode,
    password: Option<String>,
    direct: Option<bool>,
    allow_download: Option<bool>,
    download: Option<DirectDownloadRequest>,
) -> Res<AddReport> {
    let watch = download.map(|d| {
        let channel = d.progress.channel_on::<_, DirectDownloadProgress>(webview);
        DownloadWatch {
            id: d.id,
            on_progress: Box::new(move |progress| {
                let _ = channel.send(progress);
            }),
        }
    });
    let req = LinkRequest {
        link,
        mode,
        password,
        direct,
        allow_download,
    };
    upload::add_link(&app, &st, &active_download, req, watch).await
}

#[tauri::command]
pub fn up_cancel_direct_download(
    active_download: State<'_, DirectDownload>,
    download_id: String,
) -> bool {
    active_download.cancel(&download_id)
}

/// Prepares the selected Stremio source with the usual direct-link import.
#[tauri::command]
pub async fn up_add_addon_stream(
    app: State<'_, Arc<LocalService>>,
    st: State<'_, RenamerState>,
    addon: State<'_, reborn_renamer::addons::AddonState>,
    stream_id: u32,
    mode: ScanMode,
) -> Res<AddReport> {
    let source = addon
        .source(stream_id)
        .ok_or_else(|| "addon_selection_invalid".to_owned())?;
    upload::add_addon_stream(&app, &st, source, mode).await
}

#[tauri::command]
pub async fn up_add_nzb(
    app: State<'_, Arc<LocalService>>,
    st: State<'_, RenamerState>,
    paths: Vec<String>,
    mode: ScanMode,
) -> Res<AddReport> {
    upload::add_nzb(&app, &st, paths, mode).await
}

#[tauri::command]
pub async fn up_add_telegram(
    app: State<'_, Arc<LocalService>>,
    st: State<'_, RenamerState>,
    files: Vec<reborn_provider_telegram::TgFileRef>,
    mode: ScanMode,
    password: Option<String>,
) -> Res<AddReport> {
    upload::add_telegram(&app, &st, files, mode, password).await
}

#[tauri::command]
pub async fn up_add_archives(
    app: State<'_, Arc<LocalService>>,
    st: State<'_, RenamerState>,
    paths: Vec<String>,
    mode: ScanMode,
    password: Option<String>,
) -> Res<AddReport> {
    upload::add_archives(&app, &st, paths, mode, password).await
}

#[tauri::command]
pub async fn up_start(
    app: State<'_, Arc<LocalService>>,
    st: State<'_, RenamerState>,
    ids: Vec<u32>,
    account: Option<String>,
) -> Res<StartReport> {
    upload::start(&app, &st, ids, account).await
}

#[tauri::command]
pub async fn up_list(app: State<'_, Arc<LocalService>>) -> Res<Vec<LocalUploadView>> {
    upload::list(&app).await
}

#[tauri::command]
pub async fn up_retry_publication(
    app: State<'_, Arc<LocalService>>,
    id: String,
) -> Res<LocalPublicationStatus> {
    app.retry_local_publication(&id).await
}

#[tauri::command]
pub async fn up_catalog_versions(
    app: State<'_, Arc<LocalService>>,
    queries: Vec<reborn_protocol::CatalogIdentity>,
    offset: u32,
) -> Res<Option<reborn_protocol::CatalogVersionsResponse>> {
    app.uploader_catalog_versions(reborn_protocol::CatalogVersionsRequest { queries, offset })
        .await
}

#[tauri::command]
pub async fn up_publication_status(
    app: State<'_, Arc<LocalService>>,
    job_ids: Vec<String>,
) -> Res<Option<reborn_protocol::LocalPublicationStatusResponse>> {
    app.uploader_publication_status(reborn_protocol::LocalPublicationStatusRequest { job_ids })
        .await
}

/// Pauses or resumes one «Subir» upload (its own pause, not «Colaborar»'s).
#[tauri::command]
pub async fn up_pause(app: State<'_, Arc<LocalService>>, id: String, paused: bool) -> Res<bool> {
    upload::pause(&app, id, paused).await
}

#[tauri::command]
pub async fn up_cancel(app: State<'_, Arc<LocalService>>, id: String) -> Res<bool> {
    upload::cancel(&app, id).await
}

#[tauri::command]
pub async fn up_dismiss(app: State<'_, Arc<LocalService>>, id: String) -> Res<bool> {
    upload::dismiss(&app, id).await
}

#[tauri::command]
pub async fn up_fresh(app: State<'_, Arc<LocalService>>, id: String) -> Res<String> {
    upload::fresh(&app, id).await
}

#[tauri::command]
pub async fn up_nzb(app: State<'_, Arc<LocalService>>, id: String) -> Res<Option<String>> {
    upload::nzb(&app, id).await
}

//! «Catálogo»: the whole catalogue of the coordinator, by title, filtered
//! and paged (see `reborn_protocol::CatalogBrowseRequest`). Watching a
//! version is `preview::catalog_preview`. `None` means the coordinator has
//! no catalogue tab (older) or this app is not joined to one.

use reborn_protocol::{
    CatalogBrowseRequest, CatalogBrowseResponse, CatalogFacetsResponse,
    CatalogTitleVersionsRequest, CatalogTitleVersionsResponse,
};
use reborn_worker::service::{LocalService, Res};
use std::io::Write;
use std::sync::Arc;
use tauri::{AppHandle, State};
use tauri_plugin_dialog::DialogExt;

#[tauri::command]
pub async fn catalog_browse(
    app: State<'_, Arc<LocalService>>,
    request: CatalogBrowseRequest,
) -> Res<Option<CatalogBrowseResponse>> {
    app.uploader_catalog_browse(request).await
}

#[tauri::command]
pub async fn catalog_facets(
    app: State<'_, Arc<LocalService>>,
) -> Res<Option<CatalogFacetsResponse>> {
    app.uploader_catalog_facets().await
}

#[tauri::command]
pub async fn catalog_title_versions(
    app: State<'_, Arc<LocalService>>,
    request: CatalogTitleVersionsRequest,
) -> Res<Option<CatalogTitleVersionsResponse>> {
    app.uploader_catalog_title_versions(request).await
}

#[tauri::command]
pub async fn catalog_download_nzb(
    handle: AppHandle,
    app: State<'_, Arc<LocalService>>,
    preview: String,
) -> Res<bool> {
    let download = app.download_catalog_nzb(&preview).await?;
    let save = tauri::async_runtime::spawn_blocking(move || {
        let Some(path) = handle
            .dialog()
            .file()
            .set_file_name(download.name)
            .add_filter("NZB", &["nzb"])
            .blocking_save_file()
        else {
            return Ok(false);
        };
        let path = path.into_path().map_err(std::io::Error::other)?;
        let parent = path.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        file.write_all(download.nzb_xml.as_bytes())?;
        file.persist(path).map_err(|error| error.error)?;
        Ok::<_, std::io::Error>(true)
    });
    save.await
        .map_err(|e| reborn_core::redact(&e.to_string()))?
        .map_err(|e| reborn_core::redact(&e.to_string()))
}

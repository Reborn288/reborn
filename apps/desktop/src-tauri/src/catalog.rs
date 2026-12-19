//! «Catálogo»: the whole catalogue of the coordinator, by title, filtered
//! and paged (see `reborn_protocol::CatalogBrowseRequest`). Watching a
//! version is `preview::catalog_preview`. `None` means the coordinator has
//! no catalogue tab (older) or this app is not joined to one.

use reborn_protocol::{
    CatalogBrowseRequest, CatalogBrowseResponse, CatalogFacetsResponse,
    CatalogTitleVersionsRequest, CatalogTitleVersionsResponse,
};
use reborn_worker::service::{LocalService, Res};
use std::sync::Arc;
use tauri::State;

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

//! «Subir» in the web interface: the same renamer and upload operations the
//! desktop app uses (`reborn_renamer`), plus Telegram. Local paths come from
//! the browser, so every one is resolved inside the upload folders
//! ([`UploadRoots`]); without upload folders no local path is accepted, while
//! links, NZBs sent from the browser and Telegram still work.

use super::{ApiError, call};
use reborn_renamer::RenamerState;
use reborn_renamer::addons::{self, AddonState};
use reborn_renamer::links::{self, LinksState};
use reborn_renamer::preview::{self, PreviewStreams};
use reborn_renamer::providers::{Candidate, MediaKind};
use reborn_renamer::roots::UploadRoots;
use reborn_renamer::saved_addons::SavedAddons;
use reborn_renamer::session::ScanMode;
use reborn_renamer::upload::{self, DirectDownload, DownloadWatch, LinkRequest};
use reborn_worker::service::LocalService;
use reborn_worker::stremio::Kind as AddonKind;
use serde::Deserialize;
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Arc;

/// Largest NZB the browser may send (`up_add_nzb_upload`).
pub const MAX_NZB_UPLOAD: usize = 64 * 1024 * 1024;

pub struct WebState {
    pub service: Arc<LocalService>,
    pub renamer: RenamerState,
    pub roots: UploadRoots,
    pub download: DirectDownload,
    /// Where NZBs sent from the browser are kept (inside the data folder).
    pub nzb_dir: PathBuf,
    /// Files of the «Subir» list ready to be watched (`/preview/…`).
    pub previews: Arc<PreviewStreams>,
    /// «Addons»: one connected addon, shared by every open page.
    pub addons: AddonState,
    /// «Buscar enlaces».
    pub links: LinksState,
}

impl WebState {
    pub fn new(service: Arc<LocalService>, roots: UploadRoots) -> Self {
        let data = service.data_dir().to_path_buf();
        let renamer = RenamerState::new(service.secrets(), data.join("renamer-history-web.jsonl"));
        renamer.clean_copies(service.copies());
        Self {
            renamer,
            nzb_dir: data.join("web-nzb"),
            service,
            roots,
            download: DirectDownload::default(),
            previews: Arc::default(),
            addons: AddonState::new(SavedAddons::with_private_file()),
            links: LinksState::default(),
        }
    }
}

/// The web only identifies files for «Subir»: the renamer's own tab (which
/// renames files on disk) stays in the desktop app.
fn upload_scope(scope: Option<String>) -> Result<Option<String>, String> {
    match scope.as_deref() {
        Some("upload") => Ok(scope),
        _ => Err("invalid_scope".into()),
    }
}

#[derive(Deserialize)]
struct Empty {}
#[derive(Deserialize)]
struct LinkSearch {
    query: String,
    kind: AddonKind,
}
#[derive(Deserialize)]
struct LinkTitle {
    id: String,
    kind: AddonKind,
}
#[derive(Deserialize)]
struct LinkVersions {
    query: links::VersionsQuery,
}
#[derive(Deserialize)]
struct LinkIds {
    ids: Vec<u32>,
}
#[derive(Deserialize)]
struct LinkResolved {
    reference: String,
    url: String,
    previous: Option<String>,
}
#[derive(Deserialize)]
struct LinkId {
    id: u32,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LinkSend {
    ids: Vec<u32>,
    kind: AddonKind,
    tmdb_id: Option<u64>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LinkClip {
    id: u32,
    track: usize,
    from_secs: u64,
}
#[derive(Deserialize)]
struct Scope {
    scope: Option<String>,
}
#[derive(Deserialize)]
struct Scan {
    paths: Vec<String>,
    mode: ScanMode,
    scope: Option<String>,
}
#[derive(Deserialize)]
struct Ids {
    ids: Vec<u32>,
    scope: Option<String>,
}
#[derive(Deserialize)]
struct SetUploadLanguages {
    ids: Vec<u32>,
    languages: Vec<String>,
    replace: bool,
}
#[derive(Deserialize)]
struct CatalogVersions {
    queries: Vec<reborn_protocol::CatalogIdentity>,
    #[serde(default)]
    offset: u32,
}
#[derive(Deserialize)]
struct CatalogBrowse {
    request: reborn_protocol::CatalogBrowseRequest,
}
#[derive(Deserialize)]
struct CatalogTitleVersions {
    request: reborn_protocol::CatalogTitleVersionsRequest,
}
#[derive(Deserialize)]
struct CatalogPreview {
    preview: String,
}
#[derive(Deserialize)]
struct NoArgs {}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PublicationStatus {
    job_ids: Vec<String>,
}
#[derive(Deserialize)]
struct Search {
    id: u32,
    kind: MediaKind,
    query: String,
    year: Option<i32>,
    scope: Option<String>,
}
#[derive(Deserialize)]
struct Choose {
    ids: Vec<u32>,
    candidate: Candidate,
    scope: Option<String>,
}
#[derive(Deserialize)]
struct Episode {
    id: u32,
    season: i32,
    episodes: Vec<i32>,
    scope: Option<String>,
}
#[derive(Deserialize)]
struct Details {
    id: u32,
    details: reborn_renamer::session::ManualDetails,
    scope: Option<String>,
}
#[derive(Deserialize)]
struct Languages {
    id: u32,
    languages: Vec<String>,
    scope: Option<String>,
}
#[derive(Deserialize)]
struct Kind {
    id: u32,
    kind: MediaKind,
    scope: Option<String>,
}
#[derive(Deserialize)]
struct Key {
    kind: String,
    value: String,
}
#[derive(Deserialize)]
struct AddLink {
    #[serde(flatten)]
    request: LinkRequest,
    /// A full download the user approved: its id, to cancel it.
    #[serde(default)]
    download: Option<Id>,
}
#[derive(Deserialize)]
struct Paths {
    paths: Vec<String>,
    mode: ScanMode,
    #[serde(default)]
    password: Option<String>,
}
#[derive(Deserialize)]
struct Telegram {
    files: Vec<reborn_provider_telegram::TgFileRef>,
    mode: ScanMode,
    #[serde(default)]
    password: Option<String>,
}
#[derive(Deserialize)]
struct BrowserFiles {
    files: Vec<reborn_worker::browser_source::BrowserFileRef>,
    mode: ScanMode,
    #[serde(default)]
    password: Option<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Start {
    ids: Vec<u32>,
    account: Option<String>,
}
#[derive(Deserialize)]
struct Id {
    id: String,
}
#[derive(Deserialize)]
struct Item {
    id: u32,
}
#[derive(Deserialize)]
struct Paused {
    id: String,
    paused: bool,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DownloadId {
    download_id: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AddonManifest {
    manifest_url: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AddonCatalog {
    kind: AddonKind,
    catalog_id: String,
    search: Option<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AddonPoster {
    poster_id: u32,
}
#[derive(Deserialize)]
struct AddonStreams {
    kind: AddonKind,
    id: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AddonStream {
    stream_id: u32,
    mode: ScanMode,
}
#[derive(Deserialize)]
struct Browse {
    path: Option<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TgApi {
    api_id: i32,
    api_hash: String,
}
#[derive(Deserialize)]
struct Phone {
    phone: String,
}
#[derive(Deserialize)]
struct Code {
    code: String,
}
#[derive(Deserialize)]
struct Password {
    password: String,
}
#[derive(Deserialize)]
struct Requests {
    query: reborn_worker::requests::RequestQuery,
}
#[derive(Deserialize)]
struct RequestStatus {
    id: u64,
    status: String,
}
#[derive(Deserialize)]
struct Titles {
    query: reborn_worker::requests::TitleQuery,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Title {
    kind: String,
    tmdb_id: u64,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Episodes {
    tmdb_id: u64,
    season: u32,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RequestStatusMany {
    ids: Vec<u64>,
    status: String,
    #[serde(default)]
    tmdb_id: Option<u64>,
    /// The page sends `null` when no single episode is picked.
    #[serde(default)]
    episodes: Option<Vec<reborn_worker::requests::SeasonEpisode>>,
}
#[derive(Deserialize)]
struct Catalog {
    q: String,
    #[serde(default)]
    kind: Option<String>,
}
#[derive(Deserialize)]
struct Reports {
    query: reborn_worker::requests::ReportQuery,
}
#[derive(Deserialize)]
struct NewReport {
    report: reborn_worker::requests::NewReport,
}
#[derive(Deserialize)]
struct ReportId {
    id: u64,
}
#[derive(Deserialize)]
struct ReportStatus {
    id: u64,
    status: String,
    #[serde(default)]
    note: Option<String>,
}
#[derive(Deserialize)]
struct TgSearch {
    query: String,
    cursor: Option<String>,
}

/// Handles a «Subir», renamer (upload scope), Telegram, upload-folder or
/// «Peticiones» command; `None` if `command` is none of them.
pub async fn command(st: &WebState, command: &str, args: Value) -> Option<Result<Value, ApiError>> {
    let r = &st.renamer;
    let app = &*st.service;
    let roots = &st.roots;
    Some(match command {
        // renamer, «Subir» list only
        "mr_state" => {
            call::<Scope, _, _, _>(
                args,
                |a| async move { r.state(upload_scope(a.scope)?).await },
            )
            .await
        }
        "mr_scan" => {
            call::<Scan, _, _, _>(args, |a| async move {
                let scope = upload_scope(a.scope)?;
                r.scan(roots.resolve_all(&a.paths)?, a.mode, scope).await
            })
            .await
        }
        "mr_clear" => {
            call::<Scope, _, _, _>(
                args,
                |a| async move { r.clear(upload_scope(a.scope)?).await },
            )
            .await
        }
        "mr_remove" => {
            call::<Ids, _, _, _>(args, |a| async move {
                r.remove(a.ids, upload_scope(a.scope)?).await
            })
            .await
        }
        "mr_identify" => {
            call::<Ids, _, _, _>(args, |a| async move {
                r.identify(a.ids, upload_scope(a.scope)?).await
            })
            .await
        }
        "mr_search" => {
            call::<Search, _, _, _>(args, |a| async move {
                let scope = upload_scope(a.scope)?;
                r.search(a.id, a.kind, a.query, a.year, scope).await
            })
            .await
        }
        "mr_choose" => {
            call::<Choose, _, _, _>(args, |a| async move {
                r.choose(a.ids, a.candidate, upload_scope(a.scope)?).await
            })
            .await
        }
        "mr_set_episode" => {
            call::<Episode, _, _, _>(args, |a| async move {
                let scope = upload_scope(a.scope)?;
                r.set_episode(a.id, a.season, a.episodes, scope).await
            })
            .await
        }
        "mr_set_languages" => {
            call::<Languages, _, _, _>(args, |a| async move {
                r.set_languages(a.id, a.languages, upload_scope(a.scope)?)
                    .await
            })
            .await
        }
        "mr_set_details" => {
            call::<Details, _, _, _>(args, |a| async move {
                r.set_details(a.id, a.details, upload_scope(a.scope)?).await
            })
            .await
        }
        "mr_set_kind" => {
            call::<Kind, _, _, _>(args, |a| async move {
                r.set_kind(a.id, a.kind, upload_scope(a.scope)?).await
            })
            .await
        }
        "mr_set_key" => call::<Key, _, _, _>(args, |a| r.set_key(a.kind, a.value)).await,

        // «Subir»
        "up_add_link" => {
            call::<AddLink, _, _, _>(args, |a| {
                // the page shows a bar without a percentage
                let watch = a.download.map(|d| DownloadWatch {
                    id: d.id,
                    on_progress: Box::new(|_| {}),
                });
                upload::add_link(app, r, &st.download, a.request, watch)
            })
            .await
        }
        "up_cancel_direct_download" => {
            call::<DownloadId, _, _, _>(args, |a| async move {
                Ok::<_, String>(st.download.cancel(&a.download_id))
            })
            .await
        }
        "up_add_nzb" => {
            call::<Paths, _, _, _>(args, |a| async move {
                upload::add_nzb(app, r, roots.resolve_all(&a.paths)?, a.mode).await
            })
            .await
        }
        "up_add_archives" => {
            call::<Paths, _, _, _>(args, |a| async move {
                let paths = roots.resolve_all(&a.paths)?;
                upload::add_archives(app, r, paths, a.mode, a.password).await
            })
            .await
        }
        "up_add_telegram" => {
            call::<Telegram, _, _, _>(args, |a| {
                upload::add_telegram(app, r, a.files, a.mode, a.password)
            })
            .await
        }
        "up_add_browser" => {
            call::<BrowserFiles, _, _, _>(args, |a| {
                upload::add_browser(app, r, a.files, a.mode, a.password)
            })
            .await
        }
        "lk_search" => {
            call::<LinkSearch, _, _, _>(args, |a| links::search(app, r, &st.links, a.query, a.kind))
                .await
        }
        "lk_title" => {
            call::<LinkTitle, _, _, _>(args, |a| links::title(app, &st.links, a.id, a.kind)).await
        }
        "lk_poster" => call::<Id, _, _, _>(args, |a| links::poster(app, &st.links, a.id)).await,
        "lk_versions" => {
            call::<LinkVersions, _, _, _>(args, |a| {
                links::versions(app, &st.addons, &st.links, a.query)
            })
            .await
        }
        "lk_check" => call::<LinkIds, _, _, _>(args, |a| links::check(app, &st.links, a.ids)).await,
        "lk_send" => {
            call::<LinkSend, _, _, _>(args, |a| {
                links::send(app, r, &st.links, a.ids, a.kind, a.tmdb_id)
            })
            .await
        }
        "lk_direct" => call::<LinkId, _, _, _>(args, |a| links::direct(app, &st.links, a.id)).await,
        "lk_magnets" => {
            call::<LinkIds, _, _, _>(args, |a| async { links::magnets(&st.links, a.ids) }).await
        }
        "lk_nebula" => {
            call::<Empty, _, _, _>(args, |_| async {
                Ok::<_, String>(links::nebula_status(app, &st.links))
            })
            .await
        }
        "lk_nebula_update" => {
            call::<Empty, _, _, _>(args, |_| links::nebula_update(app, &st.links)).await
        }
        "lk_nebula_resolved" => {
            call::<LinkResolved, _, _, _>(args, |a| async move {
                links::nebula_resolved(&st.links, a.reference, &a.url, a.previous)
            })
            .await
        }
        "lk_listener" => {
            call::<Empty, _, _, _>(args, |_| async {
                Ok::<_, String>(links::listener_status(app, &st.links))
            })
            .await
        }
        "lk_listener_install" => {
            call::<Empty, _, _, _>(args, |_| links::listener_install(app, &st.links)).await
        }
        "lk_listener_remove" => {
            call::<Empty, _, _, _>(args, |_| links::listener_remove(app, &st.links)).await
        }
        "lk_listen" => call::<LinkId, _, _, _>(args, |a| links::listen(app, &st.links, a.id)).await,
        "lk_clip" => {
            call::<LinkClip, _, _, _>(args, |a| {
                links::clip(app, &st.links, a.id, a.track, a.from_secs)
            })
            .await
        }
        "up_addon_connect" => {
            call::<AddonManifest, _, _, _>(args, |a| {
                addons::connect(app, &st.addons, a.manifest_url)
            })
            .await
        }
        "up_addon_list" => call::<Empty, _, _, _>(args, |_| addons::list(app, &st.addons)).await,
        "up_addon_open" => call::<Id, _, _, _>(args, |a| addons::open(app, &st.addons, a.id)).await,
        "up_addon_remove" => {
            call::<Id, _, _, _>(args, |a| addons::remove(app, &st.addons, a.id)).await
        }
        "up_addon_catalog" => {
            call::<AddonCatalog, _, _, _>(args, |a| {
                addons::catalog(app, &st.addons, a.kind, a.catalog_id, a.search)
            })
            .await
        }
        "up_addon_poster" => {
            call::<AddonPoster, _, _, _>(args, |a| addons::poster(app, &st.addons, a.poster_id))
                .await
        }
        "up_addon_episodes" => {
            call::<Id, _, _, _>(args, |a| addons::episodes(app, &st.addons, a.id)).await
        }
        "up_addon_streams" => {
            call::<AddonStreams, _, _, _>(args, |a| addons::streams(app, &st.addons, a.kind, a.id))
                .await
        }
        "up_add_addon_stream" => {
            call::<AddonStream, _, _, _>(args, |a| async move {
                let source = st
                    .addons
                    .source(a.stream_id)
                    .ok_or_else(|| "addon_selection_invalid".to_owned())?;
                upload::add_addon_stream(app, r, source, a.mode).await
            })
            .await
        }
        "browser_status" => {
            call::<Empty, _, _, _>(args, |_| async move {
                let hub = app.browser_hub().await;
                Ok::<_, String>(serde_json::json!({
                    "connected": hub.connected(),
                    "waiting": hub.waiting(),
                }))
            })
            .await
        }
        "up_start" => {
            call::<Start, _, _, _>(args, |a| upload::start(app, r, a.ids, a.account)).await
        }
        "up_list" => call::<Empty, _, _, _>(args, |_| upload::list(app)).await,
        // every file streamed: the server's files are not on this computer
        "up_preview" => {
            call::<Item, _, _, _>(args, |a| {
                preview::prepare(app, r, &st.previews, a.id, false)
            })
            .await
        }
        "up_pause" => call::<Paused, _, _, _>(args, |a| upload::pause(app, a.id, a.paused)).await,
        "up_cancel" => call::<Id, _, _, _>(args, |a| upload::cancel(app, a.id)).await,
        "up_dismiss" => call::<Id, _, _, _>(args, |a| upload::dismiss(app, a.id)).await,
        "up_fresh" => call::<Id, _, _, _>(args, |a| upload::fresh(app, a.id)).await,
        "up_retry_publication" => {
            call::<Id, _, _, _>(
                args,
                |a| async move { app.retry_local_publication(&a.id).await },
            )
            .await
        }
        "up_nzb" => call::<Id, _, _, _>(args, |a| upload::nzb(app, a.id)).await,
        "up_set_languages" => {
            call::<SetUploadLanguages, _, _, _>(args, |a| {
                r.set_upload_languages(a.ids, a.languages, a.replace)
            })
            .await
        }
        "up_catalog_versions" => {
            call::<CatalogVersions, _, _, _>(args, |a| {
                app.uploader_catalog_versions(reborn_protocol::CatalogVersionsRequest {
                    queries: a.queries,
                    offset: a.offset,
                })
            })
            .await
        }
        // «Catálogo»: the coordinator's catalogue by title
        "catalog_browse" => {
            call::<CatalogBrowse, _, _, _>(args, |a| app.uploader_catalog_browse(a.request)).await
        }
        "catalog_facets" => call::<NoArgs, _, _, _>(args, |_| app.uploader_catalog_facets()).await,
        "catalog_title_versions" => {
            call::<CatalogTitleVersions, _, _, _>(args, |a| {
                app.uploader_catalog_title_versions(a.request)
            })
            .await
        }
        "catalog_preview" => {
            call::<CatalogPreview, _, _, _>(args, |a| async move {
                let (source, size, name) = app.open_catalog_preview(&a.preview).await?;
                let path = st.previews.add(source, size, &name);
                Ok(preview::PreviewOpen::Stream { path, name })
            })
            .await
        }
        "catalog_download_nzb" => {
            call::<CatalogPreview, _, _, _>(args, |a| async move {
                app.download_catalog_nzb(&a.preview).await
            })
            .await
        }
        "up_publication_status" => {
            call::<PublicationStatus, _, _, _>(args, |a| {
                app.uploader_publication_status(reborn_protocol::LocalPublicationStatusRequest {
                    job_ids: a.job_ids,
                })
            })
            .await
        }

        // upload folders on this server
        "fs_browse" => {
            call::<Browse, _, _, _>(args, |a| async move { roots.browse(a.path.as_deref()) }).await
        }

        // Telegram
        "tg_status" => call::<Empty, _, _, _>(args, |_| app.telegram_status()).await,
        "tg_set_api" => {
            call::<TgApi, _, _, _>(args, |a| app.telegram_set_api(a.api_id, a.api_hash)).await
        }
        "tg_forget" => call::<Empty, _, _, _>(args, |_| app.telegram_forget()).await,
        "tg_login_qr" => call::<Empty, _, _, _>(args, |_| app.telegram_login_qr()).await,
        "tg_login_phone" => {
            call::<Phone, _, _, _>(args, |a| app.telegram_login_phone(a.phone)).await
        }
        "tg_login_code" => call::<Code, _, _, _>(args, |a| app.telegram_login_code(a.code)).await,
        "tg_login_password" => {
            call::<Password, _, _, _>(args, |a| app.telegram_login_password(a.password)).await
        }
        "tg_login_cancel" => call::<Empty, _, _, _>(args, |_| app.telegram_login_cancel()).await,
        "tg_logout" => call::<Empty, _, _, _>(args, |_| app.telegram_logout()).await,
        "tg_search" => {
            call::<TgSearch, _, _, _>(args, |a| app.telegram_search(a.query, a.cursor)).await
        }

        // «Peticiones»
        "rq_me" => call::<Empty, _, _, _>(args, |_| app.requests_me()).await,
        "rq_list" => call::<Requests, _, _, _>(args, |a| app.requests_list(a.query)).await,
        "rq_set_status" => {
            call::<RequestStatus, _, _, _>(args, |a| async move {
                app.requests_set_status(a.id, &a.status).await
            })
            .await
        }
        "rq_titles" => call::<Titles, _, _, _>(args, |a| app.requests_titles(a.query)).await,
        "rq_title" => {
            call::<Title, _, _, _>(args, |a| async move {
                app.requests_title(&a.kind, a.tmdb_id).await
            })
            .await
        }
        "rq_episodes" => {
            call::<Episodes, _, _, _>(args, |a| app.requests_episodes(a.tmdb_id, a.season)).await
        }
        "rq_set_status_many" => {
            call::<RequestStatusMany, _, _, _>(args, |a| async move {
                app.requests_set_status_many(
                    a.ids,
                    &a.status,
                    a.tmdb_id,
                    a.episodes.unwrap_or_default(),
                )
                .await
            })
            .await
        }
        "rq_catalog" => {
            call::<Catalog, _, _, _>(args, |a| async move {
                app.requests_catalog(&a.q, a.kind.as_deref()).await
            })
            .await
        }
        "rq_reports" => call::<Reports, _, _, _>(args, |a| app.requests_reports(a.query)).await,
        "rq_report" => call::<NewReport, _, _, _>(args, |a| app.requests_report(a.report)).await,
        "rq_report_vote" => {
            call::<ReportId, _, _, _>(args, |a| app.requests_report_vote(a.id)).await
        }
        "rq_report_status" => {
            call::<ReportStatus, _, _, _>(args, |a| async move {
                app.requests_report_status(a.id, &a.status, a.note).await
            })
            .await
        }
        _ => return None,
    })
}

/// Name of an NZB sent from the browser: the base name, made safe, ending in `.nzb`.
pub fn nzb_file_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let mut clean: String = base
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '.' | '-' | '_' | ' ' | '(' | ')' | '[' | ']') {
                c
            } else {
                '_'
            }
        })
        .take(150)
        .collect();
    clean = clean.trim_matches(['.', ' ']).to_string();
    if clean.is_empty() {
        clean = "subida".into();
    }
    if !clean.to_ascii_lowercase().ends_with(".nzb") {
        clean.push_str(".nzb");
    }
    clean
}

/// Saves an NZB sent from the browser in its own folder under the data
/// folder and adds its videos to the «Subir» list.
pub async fn add_uploaded_nzb(
    st: &WebState,
    name: &str,
    mode: ScanMode,
    content: Vec<u8>,
) -> Result<upload::AddReport, String> {
    if content.is_empty() || content.len() > MAX_NZB_UPLOAD {
        return Err("nzb_too_large".into());
    }
    let dir = st.nzb_dir.join(format!("{:016x}", rand_id()));
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|e| e.to_string())?;
    let path = dir.join(nzb_file_name(name));
    tokio::fs::write(&path, &content)
        .await
        .map_err(|e| e.to_string())?;
    upload::add_nzb(
        &st.service,
        &st.renamer,
        vec![path.to_string_lossy().into_owned()],
        mode,
    )
    .await
}

fn rand_id() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default(),
    );
    h.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nzb_names_are_made_safe() {
        assert_eq!(nzb_file_name("Peli (2024).nzb"), "Peli (2024).nzb");
        assert_eq!(nzb_file_name("../../etc/passwd"), "passwd.nzb");
        assert_eq!(nzb_file_name("C:\\x\\a.NZB"), "a.NZB");
        assert_eq!(nzb_file_name("..."), "subida.nzb");
        assert_eq!(nzb_file_name("a$b;c.nzb"), "a_b_c.nzb");
    }

    #[test]
    fn only_the_upload_scope_is_reachable() {
        assert!(upload_scope(Some("upload".into())).is_ok());
        assert!(upload_scope(None).is_err());
        assert!(upload_scope(Some("renamer".into())).is_err());
    }

    /// What `apps/desktop/src/lib/ipc.ts` sends when the optional data is
    /// missing: `null`, which only an `Option` accepts.
    #[test]
    fn the_page_may_leave_optional_arguments_empty() {
        fn read<T: serde::de::DeserializeOwned>(args: Value) -> T {
            serde_json::from_value(args.clone()).unwrap_or_else(|e| panic!("{args}: {e}"))
        }
        use serde_json::json;

        let a: AddLink = read(json!({
            "link": "https://x.example/a.7z", "mode": "auto", "password": null,
            "direct": true, "allowDownload": true, "download": {"id": "d", "progress": null},
        }));
        assert_eq!(a.request.allow_download, Some(true));
        assert_eq!(a.download.unwrap().id, "d");
        let a: AddLink = read(json!({
            "link": "https://x.example/a.mkv", "mode": "auto", "password": null,
            "direct": false, "allowDownload": false, "download": null,
        }));
        assert!(a.download.is_none());

        let a: RequestStatusMany = read(json!({
            "ids": [1], "status": "in_progress", "tmdbId": null, "episodes": null,
        }));
        assert!(a.tmdb_id.is_none() && a.episodes.is_none());
        let a: RequestStatusMany = read(json!({
            "ids": [], "status": "done", "tmdbId": 82,
            "episodes": [{"season": 1, "episode": 2}],
        }));
        assert_eq!((a.tmdb_id, a.episodes.unwrap().len()), (Some(82), 1));

        read::<Paths>(json!({"paths": [], "mode": "tv", "password": null}));
        read::<Telegram>(json!({"files": [], "mode": "movies", "password": null}));
        read::<BrowserFiles>(json!({"files": [], "mode": "auto", "password": null}));
        read::<Start>(json!({"ids": [1], "account": null}));
        read::<Browse>(json!({"path": null}));
        read::<TgSearch>(json!({"query": "x", "cursor": null}));
        read::<Search>(json!({
            "id": 1, "kind": "movie", "query": "x", "year": null, "scope": "upload",
        }));
        read::<CatalogVersions>(json!({"offset": 0, "queries": [{
            "kind": "movie", "tmdb_id": 1, "tvdb_id": null, "season": null, "episodes": [],
        }]}));
        read::<CatalogTitleVersions>(json!({"request": {
            "kind": "tv", "tmdb_id": null, "tvdb_id": 1, "season": null, "offset": 0,
            "filters": {"kind": null, "search": null, "review": null, "versions": null},
        }}));
        read::<Catalog>(json!({"q": "x", "kind": null}));
        read::<ReportStatus>(json!({"id": 1, "status": "resolved", "note": null}));
    }
}

/// Browser as the origin: a WebSocket per open tab. The server sends
/// `{"type":"read","id","fingerprint","start","end"}`; the browser answers
/// with a binary message (8-byte big-endian id, then the bytes) or
/// `{"type":"error","id","error"}`, and tells which files it holds with
/// `{"type":"files","fingerprints":[…]}`.
pub mod browser {
    use super::WebState;
    use axum::extract::ws::{Message, WebSocket};
    use bytes::Bytes;
    use futures::{SinkExt, StreamExt};
    use reborn_worker::browser_source::CHUNK;
    use serde::Deserialize;
    use serde_json::json;
    use std::sync::Arc;

    /// Largest message a browser may send: one chunk and its id.
    pub const MAX_MESSAGE: usize = CHUNK as usize + 64 * 1024;

    #[derive(Deserialize)]
    #[serde(tag = "type", rename_all = "snake_case")]
    enum FromBrowser {
        Files { fingerprints: Vec<String> },
        Error { id: u64, error: String },
    }

    pub async fn session(state: Arc<WebState>, socket: WebSocket) {
        let hub = state.service.browser_hub().await;
        let (conn, mut requests) = hub.connect();
        let (mut sink, mut stream) = socket.split();
        loop {
            tokio::select! {
                req = requests.recv() => {
                    let Some(r) = req else { break };
                    let text = json!({
                        "type": "read",
                        "id": r.id,
                        "fingerprint": r.fingerprint,
                        "start": r.start,
                        "end": r.end,
                    })
                    .to_string();
                    if sink.send(Message::Text(text.into())).await.is_err() {
                        break;
                    }
                }
                msg = stream.next() => match msg {
                    Some(Ok(Message::Binary(b))) if b.len() >= 8 => {
                        let mut id = [0u8; 8];
                        id.copy_from_slice(&b[..8]);
                        let data: Bytes = b.slice(8..);
                        hub.respond(u64::from_be_bytes(id), Ok(data));
                    }
                    Some(Ok(Message::Text(t))) => match serde_json::from_str::<FromBrowser>(&t) {
                        Ok(FromBrowser::Files { fingerprints }) => {
                            hub.announce(conn, fingerprints.into_iter().take(10_000));
                        }
                        Ok(FromBrowser::Error { id, error }) => {
                            let error = if error == "file_changed" { error } else { "browser_read_failed".into() };
                            hub.respond(id, Err(error));
                        }
                        Err(_) => {}
                    },
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    _ => {}
                },
            }
        }
        hub.disconnect(conn);
    }
}

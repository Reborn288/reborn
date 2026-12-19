//! «Peticiones» tab: what people asked for on the request site. Uploaders
//! take a request («En curso»), let it go or mark it done; finished uploads
//! are reported by the worker on their own. Its «Reportes» part lists what
//! does not work: anyone reports a version from Reborn's catalog (or
//! something with no title), and uploaders review, resolve or dismiss it.

use reborn_worker::requests::{
    BulkOutcome, CatalogResults, NewReport, ReportOutcome, ReportPage, ReportQuery, RequestPage,
    SeasonEpisode, SeasonEpisodes, RequestQuery, RequestsMe, TitleDetail, TitlePage, TitleQuery,
};
use reborn_worker::service::{LocalService, Res};
use std::sync::Arc;
use tauri::State;

#[tauri::command]
pub async fn rq_me(app: State<'_, Arc<LocalService>>) -> Res<RequestsMe> {
    app.requests_me().await
}

#[tauri::command]
pub async fn rq_list(app: State<'_, Arc<LocalService>>, query: RequestQuery) -> Res<RequestPage> {
    app.requests_list(query).await
}

/// `in_progress` (take it), `pending` (let it go) or `done`.
#[tauri::command]
pub async fn rq_set_status(app: State<'_, Arc<LocalService>>, id: u64, status: String) -> Res<()> {
    app.requests_set_status(id, &status).await
}

#[tauri::command]
pub async fn rq_titles(app: State<'_, Arc<LocalService>>, query: TitleQuery) -> Res<TitlePage> {
    app.requests_titles(query).await
}

#[tauri::command]
pub async fn rq_title(
    app: State<'_, Arc<LocalService>>,
    kind: String,
    tmdb_id: u64,
) -> Res<TitleDetail> {
    app.requests_title(&kind, tmdb_id).await
}

#[tauri::command]
pub async fn rq_episodes(
    app: State<'_, Arc<LocalService>>,
    tmdb_id: u64,
    season: u32,
) -> Res<SeasonEpisodes> {
    app.requests_episodes(tmdb_id, season).await
}

/// Several at once: `in_progress` (take them), `pending` (let them go) or `done`;
/// `episodes` are single episodes of series `tmdb_id` asked for whole.
#[tauri::command]
pub async fn rq_set_status_many(
    app: State<'_, Arc<LocalService>>,
    ids: Vec<u64>,
    status: String,
    tmdb_id: Option<u64>,
    episodes: Option<Vec<SeasonEpisode>>,
) -> Res<BulkOutcome> {
    app.requests_set_status_many(ids, &status, tmdb_id, episodes.unwrap_or_default())
        .await
}

/// Reborn's catalog by text, version by version (to pick what to report).
#[tauri::command]
pub async fn rq_catalog(
    app: State<'_, Arc<LocalService>>,
    q: String,
    kind: Option<String>,
) -> Res<CatalogResults> {
    app.requests_catalog(&q, kind.as_deref()).await
}

#[tauri::command]
pub async fn rq_reports(app: State<'_, Arc<LocalService>>, query: ReportQuery) -> Res<ReportPage> {
    app.requests_reports(query).await
}

#[tauri::command]
pub async fn rq_report(app: State<'_, Arc<LocalService>>, report: NewReport) -> Res<ReportOutcome> {
    app.requests_report(report).await
}

/// «A mí también».
#[tauri::command]
pub async fn rq_report_vote(app: State<'_, Arc<LocalService>>, id: u64) -> Res<ReportOutcome> {
    app.requests_report_vote(id).await
}

/// `in_review` (take it), `open` (let it go), `resolved` or `dismissed`.
#[tauri::command]
pub async fn rq_report_status(
    app: State<'_, Arc<LocalService>>,
    id: u64,
    status: String,
    note: Option<String>,
) -> Res<()> {
    app.requests_report_status(id, &status, note).await
}

//! The request site (`reborn-requests`): uploaders see what people asked for,
//! take a request («En curso») or let it go, and every finished upload is
//! reported so the requests it answers close by themselves. The site also
//! keeps reports of what does not work («Reportes»): a version picked from
//! Reborn's catalog, or something with no title, that uploaders review,
//! resolve or dismiss.
//!
//! The site is a separate service. It signs uploaders in with their Reborn
//! worker token (it keeps a copy of the coordinator's token hashes and nicks),
//! so only joined workers with a nick can use it. It is a third-party URL for
//! this computer: every call goes through [`reborn_providers::net_guard`].

use crate::config::WorkerConfig;
use crate::runner::WorkerContext;
use crate::secrets::names;
use reborn_core::Secret;
use reborn_protocol::{LocalMediaKind, LocalMediaMetadata};
use reborn_providers::net_guard::{self, NetPolicy};
use serde::{Deserialize, Serialize};
use std::time::Duration;
use url::Url;

/// Where the request site lives unless the config says otherwise.
pub const DEFAULT_REQUESTS_URL: &str = "https://peticiones.reborn.dns.army";

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum RequestsError {
    /// Not joined to a coordinator, or no worker token on this computer.
    #[error("requests_not_joined")]
    NotJoined,
    /// The site does not know this worker (no nick yet, revoked, or not
    /// copied yet: it copies the workers every few minutes).
    #[error("requests_unauthorized")]
    Unauthorized,
    /// Someone else has it «En curso».
    #[error("requests_taken")]
    Taken,
    #[error("requests_forbidden")]
    Forbidden,
    #[error("requests_not_found")]
    NotFound,
    #[error("requests_rate_limited")]
    RateLimited,
    #[error("requests_bad_url")]
    BadUrl,
    /// The site refused it with this code (`search_again`, `invalid`,
    /// `no_catalog`, `reborn`…), shown as `requests_<code>`.
    #[error("requests_{0}")]
    Code(String),
    #[error("requests_unavailable: {0}")]
    Http(String),
}

/// A code from the site's error answer, kept only when it is a plain word.
fn site_code(body: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(body).ok()?;
    let c = v.get("code")?.as_str()?;
    (!c.is_empty() && c.len() <= 40 && c.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'))
        .then(|| c.to_string())
}

/// Who the site says we are.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RequestsMe {
    pub label: String,
    #[serde(default)]
    pub uploader: bool,
}

/// One request, as the site lists it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RequestItem {
    pub id: u64,
    /// `movie` or `series`.
    #[serde(rename = "type")]
    pub kind: String,
    pub tmdb_id: u64,
    /// `None` = the whole series (or a film).
    pub season: Option<u32>,
    /// `None` = the whole season.
    pub episode: Option<u32>,
    /// `pending`, `approved`, `in_progress`, `rejected` or `done`.
    pub status: String,
    pub votes: i64,
    pub title: Option<String>,
    pub year: Option<i32>,
    pub poster: Option<String>,
    pub note: Option<String>,
    /// Who has it (nick or collaborator label).
    pub handled_by: Option<String>,
    /// Imported from a catalog («Moria»), or `None` when asked on the site.
    pub source: Option<String>,
    /// Ours («En curso» by this worker).
    #[serde(default)]
    pub mine: bool,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RequestPage {
    pub total: u64,
    pub items: Vec<RequestItem>,
}

/// What to list. Everything empty = open requests, most voted first.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RequestQuery {
    /// `open` (default), `in_progress`, `done` or `rejected`.
    #[serde(default)]
    pub status: Option<String>,
    /// `movie` or `series`.
    #[serde(default)]
    pub kind: Option<String>,
    /// Title contains this.
    #[serde(default)]
    pub q: Option<String>,
    /// Only these TMDB ids (at most 200).
    #[serde(default)]
    pub tmdb: Vec<u64>,
    #[serde(default)]
    pub offset: u64,
}

/// What to list grouped by title. Everything empty = titles with open
/// requests, most voted first.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct TitleQuery {
    /// `open` (default), `in_progress`, `done` or `rejected`.
    #[serde(default)]
    pub status: Option<String>,
    /// `movie` or `series`.
    #[serde(default)]
    pub kind: Option<String>,
    /// Title contains this.
    #[serde(default)]
    pub q: Option<String>,
    /// Titles to skip (pages of 40).
    #[serde(default)]
    pub offset: u64,
}

/// A film, or a series with its requests (whole, by season or by episode).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TitleGroup {
    #[serde(rename = "type")]
    pub kind: String,
    pub tmdb_id: u64,
    pub title: Option<String>,
    pub year: Option<i32>,
    pub poster: Option<String>,
    /// All its requests' votes.
    pub votes: i64,
    /// By season and episode.
    pub requests: Vec<RequestItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TitlePage {
    pub total: u64,
    pub items: Vec<TitleGroup>,
}

/// One season, as TMDB lists it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SheetSeason {
    pub season: u32,
    pub name: Option<String>,
    pub episodes: u32,
    #[serde(default)]
    pub air_date: Option<String>,
}

/// TMDB's sheet of a title, as the request site keeps it.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct TitleSheet {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub original_title: Option<String>,
    #[serde(default)]
    pub year: Option<i32>,
    #[serde(default)]
    pub poster: Option<String>,
    #[serde(default)]
    pub backdrop: Option<String>,
    #[serde(default)]
    pub overview: Option<String>,
    #[serde(default)]
    pub tagline: Option<String>,
    #[serde(default)]
    pub genres: Vec<String>,
    #[serde(default)]
    pub rating: Option<f64>,
    /// Minutes (a film, or a usual episode).
    #[serde(default)]
    pub runtime: Option<u32>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub imdb_id: Option<String>,
    #[serde(default)]
    pub seasons: Vec<SheetSeason>,
}

/// One title with every request for it and TMDB's sheet (`None` when the
/// site could not get it).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TitleDetail {
    #[serde(flatten)]
    pub group: TitleGroup,
    #[serde(default)]
    pub info: Option<TitleSheet>,
}

/// An episode's name.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EpisodeName {
    pub episode: u32,
    pub name: Option<String>,
    #[serde(default)]
    pub air_date: Option<String>,
}

/// A season's episodes, and which of them Reborn has (`None` when the site
/// cannot tell, or is older than this field).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SeasonEpisodes {
    pub episodes: Vec<EpisodeName>,
    #[serde(default)]
    pub have: Option<Vec<u32>>,
}

/// An episode by season and number.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct SeasonEpisode {
    pub season: u32,
    pub episode: u32,
}

/// What a change of several requests did.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct BulkOutcome {
    pub changed: Vec<u64>,
    /// «En curso» with someone else (or gone): left as they were.
    pub skipped: Vec<u64>,
}

/// One version in Reborn's catalog, as the request site's search gives it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CatalogVersion {
    /// Reborn's id of the version: what a report names.
    pub id: String,
    /// Release name.
    pub name: String,
    /// `movie` or `series`.
    pub kind: String,
    pub tmdb_id: Option<u64>,
    pub season: Option<u32>,
    /// `None` with a season: a season pack.
    pub episode: Option<u32>,
    #[serde(default)]
    pub show: Option<String>,
    #[serde(default)]
    pub year: Option<i32>,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub resolution: Option<String>,
    #[serde(default)]
    pub language: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CatalogResults {
    pub items: Vec<CatalogVersion>,
}

/// One report, as the site lists it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ReportItem {
    pub id: u64,
    /// `movie`, `series`, or `None` for a report with no title.
    #[serde(rename = "type")]
    pub kind: Option<String>,
    pub tmdb_id: Option<u64>,
    pub season: Option<u32>,
    pub episode: Option<u32>,
    /// `unavailable`, `wrong`, `advert`, `audio`, `subtitles`, `quality` or `other`.
    pub reason: String,
    /// The version's release name.
    pub release: Option<String>,
    #[serde(default)]
    pub release_id: Option<String>,
    pub detail: Option<String>,
    /// `open`, `in_review`, `resolved` or `dismissed`.
    pub status: String,
    /// Reports of the same problem («a mí también»), this one included.
    pub votes: i64,
    pub nick: Option<String>,
    /// The title, or what a report with no title is about.
    pub title: Option<String>,
    pub year: Option<i32>,
    pub poster: Option<String>,
    /// The answer of whoever handled it.
    pub note: Option<String>,
    pub handled_by: Option<String>,
    /// Ours («En revisión» by this worker).
    #[serde(default)]
    pub mine: bool,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ReportPage {
    pub total: u64,
    pub items: Vec<ReportItem>,
}

/// What to list. Everything empty = active reports (open and in review).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReportQuery {
    /// `active` (default), `open`, `in_review`, `resolved` or `dismissed`.
    #[serde(default)]
    pub status: Option<String>,
    /// `movie` or `series`.
    #[serde(default)]
    pub kind: Option<String>,
    /// Title or version contains this.
    #[serde(default)]
    pub q: Option<String>,
    /// Reports to skip (pages of 40).
    #[serde(default)]
    pub offset: u64,
}

/// A new report: a version from the catalog (`release_id`), or none
/// (`untitled`, with an optional `subject` and a required `detail`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct NewReport {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_id: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub untitled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nick: Option<String>,
}

/// What the site did with a report or an «a mí también».
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ReportOutcome {
    pub report: ReportItem,
    /// A new report (not added to one already open).
    #[serde(default)]
    pub created: bool,
    /// It counted (not repeated today from this address).
    #[serde(default)]
    pub counted: bool,
}

/// At most this many requests change in one call (the site's limit).
pub const BULK_MAX: usize = 2000;

/// A finished upload, as the site wants it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UploadReport {
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub tmdb_id: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub season: Option<u32>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub episodes: Vec<u32>,
}

impl UploadReport {
    /// The report for an upload identified as `m`; `None` without a TMDB id
    /// or (for a series) without a season.
    pub fn from_metadata(m: &LocalMediaMetadata) -> Option<Self> {
        let tmdb_id = m.tmdb_id.filter(|&id| id > 0)?;
        Some(match m.kind {
            LocalMediaKind::Movie => Self {
                kind: "movie",
                tmdb_id,
                season: None,
                episodes: Vec::new(),
            },
            LocalMediaKind::Tv => Self {
                kind: "series",
                tmdb_id,
                season: Some(m.season?),
                episodes: m.episodes.clone(),
            },
        })
    }
}

/// What the site did with a report.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct UploadOutcome {
    /// Requests closed («Hecha»).
    pub closed: Vec<u64>,
    /// Requests now «En curso» with us (a season or series still incomplete).
    pub taken: Vec<u64>,
}

/// The request site's URL for `config` (the default when not set).
pub fn requests_url(config: &WorkerConfig) -> &str {
    config
        .requests_url
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .unwrap_or(DEFAULT_REQUESTS_URL)
}

pub struct RequestsClient {
    http: reqwest::Client,
    base: Url,
    token: Secret,
}

impl RequestsClient {
    pub fn new(base: &str, token: Secret, policy: NetPolicy) -> Result<Self, RequestsError> {
        let mut base = Url::parse(base.trim()).map_err(|_| RequestsError::BadUrl)?;
        net_guard::check_url(&base, policy).map_err(|_| RequestsError::BadUrl)?;
        if !base.path().ends_with('/') {
            let p = format!("{}/", base.path());
            base.set_path(&p);
        }
        let http = net_guard::guarded_client(policy, reborn_providers::http::USER_AGENT)
            .map_err(|e| RequestsError::Http(reborn_core::redact(&e.to_string())))?;
        Ok(Self { http, base, token })
    }

    /// The client for this worker: its request site and its coordinator token.
    pub fn for_context(ctx: &WorkerContext) -> Result<Self, RequestsError> {
        let c = &ctx.config.coordinator;
        if !c.enabled || c.url.is_none() {
            return Err(RequestsError::NotJoined);
        }
        let token = ctx
            .secrets
            .get(names::COORDINATOR_TOKEN)
            .ok()
            .flatten()
            .ok_or(RequestsError::NotJoined)?;
        let url = requests_url(&ctx.config);
        // A site on this computer (tests, a local copy) may be plain http.
        let local = Url::parse(url)
            .ok()
            .and_then(|u| {
                u.host_str()
                    .map(|h| matches!(h, "localhost" | "127.0.0.1" | "[::1]"))
            })
            .unwrap_or(false);
        let policy = if local {
            NetPolicy::LOCAL_TESTING
        } else {
            NetPolicy::STRICT
        };
        Self::new(url, token, policy)
    }

    fn url(&self, path: &str) -> Result<Url, RequestsError> {
        self.base.join(path).map_err(|_| RequestsError::BadUrl)
    }

    async fn send<R: serde::de::DeserializeOwned>(
        &self,
        req: reqwest::RequestBuilder,
    ) -> Result<Option<R>, RequestsError> {
        let r = req
            .bearer_auth(self.token.expose())
            .timeout(Duration::from_secs(30))
            .send()
            .await
            .map_err(|e| RequestsError::Http(reborn_core::redact(&e.without_url().to_string())))?;
        match r.status().as_u16() {
            200 | 201 => r
                .json()
                .await
                .map(Some)
                .map_err(|_| RequestsError::Http("invalid answer".into())),
            204 => Ok(None),
            s @ (400 | 502 | 503) => {
                let body = r.text().await.unwrap_or_default();
                Err(site_code(&body)
                    .map(RequestsError::Code)
                    .unwrap_or_else(|| RequestsError::Http(format!("HTTP {s}"))))
            }
            401 => Err(RequestsError::Unauthorized),
            403 => Err(RequestsError::Forbidden),
            404 => Err(RequestsError::NotFound),
            409 => Err(RequestsError::Taken),
            429 => Err(RequestsError::RateLimited),
            s => Err(RequestsError::Http(format!("HTTP {s}"))),
        }
    }

    pub async fn me(&self) -> Result<RequestsMe, RequestsError> {
        let req = self.http.get(self.url("api/me")?);
        self.send(req)
            .await?
            .ok_or_else(|| RequestsError::Http("empty answer".into()))
    }

    pub async fn list(&self, q: &RequestQuery) -> Result<RequestPage, RequestsError> {
        let mut url = self.url("api/requests")?;
        {
            let mut p = url.query_pairs_mut();
            p.append_pair("status", q.status.as_deref().unwrap_or("open"));
            if let Some(k) = q
                .kind
                .as_deref()
                .filter(|k| matches!(*k, "movie" | "series"))
            {
                p.append_pair("type", k);
            }
            if let Some(text) = q.q.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
                p.append_pair("q", text);
            }
            if !q.tmdb.is_empty() {
                let ids: Vec<String> = q.tmdb.iter().take(200).map(u64::to_string).collect();
                p.append_pair("tmdb", &ids.join(","));
            }
            if q.offset > 0 {
                p.append_pair("offset", &q.offset.to_string());
            }
        }
        self.send(self.http.get(url))
            .await?
            .ok_or_else(|| RequestsError::Http("empty answer".into()))
    }

    /// `in_progress` (take it), `pending` (let it go) or `done`.
    pub async fn set_status(&self, id: u64, status: &str) -> Result<(), RequestsError> {
        let req = self
            .http
            .post(self.url(&format!("api/requests/{id}/status"))?)
            .json(&serde_json::json!({ "status": status }));
        self.send::<serde_json::Value>(req).await.map(|_| ())
    }

    /// Requests grouped by title.
    pub async fn titles(&self, q: &TitleQuery) -> Result<TitlePage, RequestsError> {
        let mut url = self.url("api/titles")?;
        {
            let mut p = url.query_pairs_mut();
            p.append_pair("status", q.status.as_deref().unwrap_or("open"));
            if let Some(k) = q
                .kind
                .as_deref()
                .filter(|k| matches!(*k, "movie" | "series"))
            {
                p.append_pair("type", k);
            }
            if let Some(text) = q.q.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
                p.append_pair("q", text);
            }
            if q.offset > 0 {
                p.append_pair("offset", &q.offset.to_string());
            }
        }
        self.send(self.http.get(url))
            .await?
            .ok_or_else(|| RequestsError::Http("empty answer".into()))
    }

    /// One title: TMDB's sheet and every request for it.
    pub async fn title(&self, kind: &str, tmdb_id: u64) -> Result<TitleDetail, RequestsError> {
        if !matches!(kind, "movie" | "series") || tmdb_id == 0 {
            return Err(RequestsError::NotFound);
        }
        let url = self.url(&format!("api/titles/{kind}/{tmdb_id}"))?;
        self.send(self.http.get(url))
            .await?
            .ok_or_else(|| RequestsError::Http("empty answer".into()))
    }

    /// A season's episodes (names from TMDB) and which Reborn has.
    pub async fn episodes(
        &self,
        tmdb_id: u64,
        season: u32,
    ) -> Result<SeasonEpisodes, RequestsError> {
        let url = self.url(&format!("api/tv/{tmdb_id}/season/{season}"))?;
        self.send(self.http.get(url))
            .await?
            .ok_or_else(|| RequestsError::Http("empty answer".into()))
    }

    /// Changes several requests at once (`in_progress`, `pending` or `done`),
    /// and single `episodes` of series `tmdb_id` asked for whole (the site
    /// makes each its own request first).
    pub async fn set_status_many(
        &self,
        ids: &[u64],
        status: &str,
        tmdb_id: Option<u64>,
        episodes: &[SeasonEpisode],
    ) -> Result<BulkOutcome, RequestsError> {
        let mut out = BulkOutcome::default();
        if let Some(tmdb_id) = tmdb_id {
            for chunk in episodes.chunks(BULK_MAX) {
                let req =
                    self.http
                        .post(self.url("api/requests/status")?)
                        .json(&serde_json::json!({
                            "ids": [], "status": status, "tmdb_id": tmdb_id, "episodes": chunk,
                        }));
                let r: BulkOutcome = self.send(req).await?.unwrap_or_default();
                out.changed.extend(r.changed);
                out.skipped.extend(r.skipped);
            }
        }
        for chunk in ids.chunks(BULK_MAX) {
            let req = self
                .http
                .post(self.url("api/requests/status")?)
                .json(&serde_json::json!({ "ids": chunk, "status": status }));
            let r: BulkOutcome = self.send(req).await?.unwrap_or_default();
            out.changed.extend(r.changed);
            out.skipped.extend(r.skipped);
        }
        Ok(out)
    }

    /// Searches Reborn's catalog (through the site): the versions it has.
    pub async fn catalog(
        &self,
        q: &str,
        kind: Option<&str>,
    ) -> Result<CatalogResults, RequestsError> {
        let mut url = self.url("api/catalog")?;
        {
            let mut p = url.query_pairs_mut();
            p.append_pair("q", q.trim());
            if let Some(k) = kind.filter(|k| matches!(*k, "movie" | "series")) {
                p.append_pair("type", k);
            }
        }
        self.send(self.http.get(url))
            .await?
            .ok_or_else(|| RequestsError::Http("empty answer".into()))
    }

    /// Reports of what does not work.
    pub async fn reports(&self, q: &ReportQuery) -> Result<ReportPage, RequestsError> {
        let mut url = self.url("api/reports")?;
        {
            let mut p = url.query_pairs_mut();
            p.append_pair("status", q.status.as_deref().unwrap_or("active"));
            if let Some(k) = q
                .kind
                .as_deref()
                .filter(|k| matches!(*k, "movie" | "series"))
            {
                p.append_pair("type", k);
            }
            if let Some(text) = q.q.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
                p.append_pair("q", text);
            }
            if q.offset > 0 {
                p.append_pair("offset", &q.offset.to_string());
            }
        }
        self.send(self.http.get(url))
            .await?
            .ok_or_else(|| RequestsError::Http("empty answer".into()))
    }

    /// Sends a report (or adds to the open one of the same version and reason).
    pub async fn report(&self, r: &NewReport) -> Result<ReportOutcome, RequestsError> {
        let req = self.http.post(self.url("api/reports")?).json(r);
        self.send(req)
            .await?
            .ok_or_else(|| RequestsError::Http("empty answer".into()))
    }

    /// «A mí también» on a report.
    pub async fn vote_report(&self, id: u64) -> Result<ReportOutcome, RequestsError> {
        let req = self.http.post(self.url(&format!("api/reports/{id}/vote"))?);
        self.send(req)
            .await?
            .ok_or_else(|| RequestsError::Http("empty answer".into()))
    }

    /// `in_review` (take it), `open` (let it go), `resolved` or `dismissed`,
    /// with an optional answer that everyone sees.
    pub async fn set_report_status(
        &self,
        id: u64,
        status: &str,
        note: Option<&str>,
    ) -> Result<(), RequestsError> {
        let body = match note {
            Some(n) => serde_json::json!({ "status": status, "note": n }),
            None => serde_json::json!({ "status": status }),
        };
        let req = self
            .http
            .post(self.url(&format!("api/reports/{id}/status"))?)
            .json(&body);
        self.send::<serde_json::Value>(req).await.map(|_| ())
    }

    pub async fn report_upload(&self, r: &UploadReport) -> Result<UploadOutcome, RequestsError> {
        let req = self.http.post(self.url("api/uploads")?).json(r);
        Ok(self.send(req).await?.unwrap_or_default())
    }
}

/// Tells the request site, in the background, that an upload identified as
/// `metadata` is now in Reborn. Failures are only logged: the site also checks
/// its «En curso» requests against Reborn by itself.
pub fn report_in_background(ctx: &WorkerContext, metadata: &LocalMediaMetadata) {
    let Some(report) = UploadReport::from_metadata(metadata) else {
        return;
    };
    let client = match RequestsClient::for_context(ctx) {
        Ok(c) => c,
        Err(e) => {
            tracing::debug!(error = %e, "upload not reported to the request site");
            return;
        }
    };
    tokio::spawn(async move {
        match client.report_upload(&report).await {
            Ok(o) => tracing::info!(
                closed = o.closed.len(),
                taken = o.taken.len(),
                "upload reported to the request site"
            ),
            Err(e) => tracing::warn!(error = %e, "could not report the upload to the request site"),
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(
        kind: LocalMediaKind,
        tmdb: Option<u64>,
        season: Option<u32>,
        eps: &[u32],
    ) -> LocalMediaMetadata {
        LocalMediaMetadata {
            kind,
            tmdb_id: tmdb,
            tvdb_id: None,
            season,
            episodes: eps.to_vec(),
            audio_languages: vec!["spa".into()],
            quality: None,
        }
    }

    #[test]
    fn reports_only_identified_uploads() {
        assert_eq!(
            UploadReport::from_metadata(&meta(LocalMediaKind::Movie, Some(78), None, &[])),
            Some(UploadReport {
                kind: "movie",
                tmdb_id: 78,
                season: None,
                episodes: vec![]
            })
        );
        assert_eq!(
            UploadReport::from_metadata(&meta(LocalMediaKind::Tv, Some(1399), Some(2), &[5, 6])),
            Some(UploadReport {
                kind: "series",
                tmdb_id: 1399,
                season: Some(2),
                episodes: vec![5, 6]
            })
        );
        assert_eq!(
            UploadReport::from_metadata(&meta(LocalMediaKind::Movie, None, None, &[])),
            None
        );
        assert_eq!(
            UploadReport::from_metadata(&meta(LocalMediaKind::Tv, Some(1), None, &[1])),
            None
        );
        let json = serde_json::to_value(
            UploadReport::from_metadata(&meta(LocalMediaKind::Movie, Some(78), None, &[])).unwrap(),
        )
        .unwrap();
        assert_eq!(json, serde_json::json!({ "type": "movie", "tmdb_id": 78 }));
    }

    #[test]
    fn reads_titles_and_their_sheet() {
        let page: TitlePage = serde_json::from_value(serde_json::json!({
            "total": 1,
            "items": [{
                "type": "series", "tmdb_id": 82, "title": "Animaniacs", "year": 1993, "poster": null, "votes": 0,
                "requests": [{
                    "id": 7, "type": "series", "tmdb_id": 82, "season": 1, "episode": 51, "status": "pending",
                    "votes": 0, "nick": null, "title": "Animaniacs", "year": 1993, "poster": null,
                    "note": "Enlace de Moria caído", "handled_by": null, "source": "Moria",
                    "created_at": 1, "updated_at": 1
                }]
            }]
        }))
        .unwrap();
        assert_eq!(page.items[0].requests[0].episode, Some(51));
        let detail: TitleDetail = serde_json::from_value(serde_json::json!({
            "type": "movie", "tmdb_id": 78, "title": "Blade Runner", "year": 1982, "poster": null, "votes": 3,
            "requests": [],
            "info": { "title": "Blade Runner", "genres": ["Ciencia ficción"], "rating": 7.9, "runtime": 117,
                      "imdb_id": "tt0083658", "seasons": [], "something_new": true }
        }))
        .unwrap();
        assert_eq!(detail.group.tmdb_id, 78);
        let info = detail.info.unwrap();
        assert_eq!(info.genres, vec!["Ciencia ficción".to_string()]);
        assert_eq!(info.runtime, Some(117));
        let none: TitleDetail = serde_json::from_value(serde_json::json!({
            "type": "series", "tmdb_id": 1, "title": null, "year": null, "poster": null, "votes": 0, "requests": [], "info": null
        }))
        .unwrap();
        assert!(none.info.is_none());
    }

    #[test]
    fn reads_a_season_with_what_reborn_has() {
        let now: SeasonEpisodes = serde_json::from_value(serde_json::json!({
            "episodes": [{ "episode": 1, "name": "Uno", "air_date": null }, { "episode": 2, "name": null }],
            "have": [2]
        }))
        .unwrap();
        assert_eq!(now.episodes.len(), 2);
        assert_eq!(now.have, Some(vec![2]));
        // a site from before «have», or one that cannot ask Reborn
        let old: SeasonEpisodes =
            serde_json::from_value(serde_json::json!({ "episodes": [], "have": null })).unwrap();
        assert_eq!(old.have, None);
        assert_eq!(
            serde_json::to_value(SeasonEpisode {
                season: 1,
                episode: 2
            })
            .unwrap(),
            serde_json::json!({ "season": 1, "episode": 2 })
        );
    }

    #[test]
    fn reads_reports_and_the_catalog() {
        let page: ReportPage = serde_json::from_value(serde_json::json!({
            "total": 2,
            "items": [
                { "id": 1, "type": "movie", "tmdb_id": 78, "season": null, "episode": null, "reason": "advert",
                  "release": "Blade.Runner.1982.720p", "release_id": "abc", "detail": "anuncio en bucle",
                  "status": "in_review", "votes": 3, "nick": "Eva", "title": "Blade Runner", "year": 1982,
                  "poster": null, "note": null, "handled_by": "ana", "mine": true, "created_at": 1, "updated_at": 2 },
                { "id": 2, "type": null, "tmdb_id": null, "season": null, "episode": null, "reason": "unavailable",
                  "release": null, "detail": "no aparece", "status": "open", "votes": 1, "nick": null,
                  "title": "Los Simpson T35", "year": null, "poster": null, "note": null, "handled_by": null,
                  "created_at": 1, "updated_at": 1 }
            ]
        }))
        .unwrap();
        assert!(page.items[0].mine);
        assert_eq!(page.items[1].kind, None, "a report with no title");
        assert_eq!(page.items[1].release_id, None);
        let found: CatalogResults = serde_json::from_value(serde_json::json!({
            "items": [{ "id": "g1", "name": "Show.S01.720p", "kind": "series", "tmdb_id": 1, "season": 1,
                        "episode": null, "show": "Show", "year": 2020, "size": 10, "resolution": "720p",
                        "language": "spa" }]
        }))
        .unwrap();
        assert_eq!(found.items[0].episode, None);
        // only what is set is sent
        let picked = NewReport {
            release_id: Some("g1".into()),
            reason: "audio".into(),
            ..Default::default()
        };
        assert_eq!(
            serde_json::to_value(&picked).unwrap(),
            serde_json::json!({ "release_id": "g1", "reason": "audio" })
        );
        let free = NewReport {
            untitled: true,
            subject: Some("Algo".into()),
            reason: "other".into(),
            detail: Some("pasa algo".into()),
            ..Default::default()
        };
        assert_eq!(
            serde_json::to_value(&free).unwrap(),
            serde_json::json!({ "untitled": true, "subject": "Algo", "reason": "other", "detail": "pasa algo" })
        );
    }

    #[test]
    fn keeps_only_plain_error_codes() {
        assert_eq!(
            site_code(r#"{"error":"x","code":"search_again"}"#),
            Some("search_again".into())
        );
        assert_eq!(site_code(r#"{"code":"no such thing!"}"#), None);
        assert_eq!(site_code("<html>"), None);
        assert_eq!(
            RequestsError::Code("search_again".into()).to_string(),
            "requests_search_again"
        );
    }

    #[test]
    fn rejects_insecure_urls() {
        let t = || Secret::new("a".repeat(64));
        assert!(RequestsClient::new("http://peticiones.example", t(), NetPolicy::STRICT).is_err());
        assert!(RequestsClient::new("https://127.0.0.1", t(), NetPolicy::STRICT).is_err());
        assert!(
            RequestsClient::new("https://user:pw@peticiones.example", t(), NetPolicy::STRICT)
                .is_err()
        );
        assert!(RequestsClient::new("https://peticiones.example", t(), NetPolicy::STRICT).is_ok());
    }
}

//! In-process coordinator for worker and CLI tests.
//!
//! The real coordinator lives in its own repository (`Reborn288/reborn-coordinator`),
//! which runs the worker end to end against it. This double speaks the same
//! worker protocol (`reborn-protocol`) with just enough behaviour for the
//! tool's own tests: single-use enrollment tokens, bearer worker tokens, a
//! FIFO of links, fenced leases and counters of finished jobs.
//!
//! Endpoints it does not model answer the way an older coordinator does
//! (`404` for duplicate checks and the community overview, no replica work).

use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use reborn_protocol as proto;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use tokio::task::JoinHandle;

/// Lease length handed out with each assignment, in seconds.
pub const LEASE_SECS: i64 = 30;

#[derive(Default)]
struct Inner {
    next_id: u64,
    enrollment: HashSet<String>,
    /// worker token → (worker id, name)
    workers: HashMap<String, (String, String)>,
    queue: VecDeque<(String, String)>,
    /// assignment id → (lease token, worker id, job id)
    active: HashMap<String, (String, String, String)>,
    completed: Vec<proto::CompleteRequest>,
    failed: Vec<proto::FailRequest>,
    local_publications: Vec<(String, proto::LocalPublicationRequest)>,
    accepts_local: bool,
    live_uploads: Vec<proto::LiveUploadRequest>,
    /// Reports received, also the ones answered with 404.
    live_upload_requests: u32,
    local_publications_unavailable: bool,
    accepts_uploader_queries: bool,
    catalog_versions: Vec<(proto::CatalogIdentity, proto::CatalogVersion)>,
    /// The «Catálogo» tab: off until [`CoordinatorMock::enable_catalog_browse`].
    accepts_catalog_browse: bool,
    catalog_titles: Vec<proto::CatalogTitle>,
    /// Preview token → (NZB XML, name).
    catalog_previews: HashMap<String, (String, String)>,
    duplicate_hashes: Vec<(u64, String)>,
    /// Duplicate checks still to answer with a server error.
    failing_duplicate_checks: u32,
    /// `(supports_nzb_source, supports_hoster_source)` of every claim.
    claims: Vec<(bool, bool)>,
    /// Copy tasks (Usenet -> 1Fichier); 404 until `enable_copy`.
    copy_enabled: bool,
    copy_tasks: Vec<CopyTask>,
    copy_reports: Vec<(i64, serde_json::Value)>,
    copy_fails: Vec<(i64, String, bool)>,
    copy_pauses: Vec<serde_json::Value>,
    copy_renewals: u32,
    /// Sizes told before each upload, and the one that is already copied.
    copy_sizes: Vec<i64>,
    copy_names: Vec<String>,
    copy_known: Option<i64>,
    copy_claims: u32,
    /// Requests about a copy task still to answer with 404.
    proxy_404: u32,
    report_failures: u32,
}

/// One copy task handed out by the mock.
pub struct CopyTask {
    pub task_id: i64,
    pub catalog_file_id: i64,
    pub nzb_id: String,
    pub publish_name: String,
    pub size: i64,
    pub sha256: String,
    pub nzb_xml: String,
    pub lease_token: Option<String>,
}

impl Inner {
    fn id(&mut self, prefix: &str) -> String {
        self.next_id += 1;
        format!("{prefix}{:06}", self.next_id)
    }

    /// A worker-token-shaped secret (`wkr_` + 64 hex chars), unique per call.
    fn token(&mut self, prefix: &str) -> String {
        self.next_id += 1;
        let mut bytes = [0u8; 32];
        bytes[..8].copy_from_slice(&self.next_id.to_le_bytes());
        bytes[8..16].copy_from_slice(
            &std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
                .to_le_bytes()[..8],
        );
        format!("{prefix}{}", data_encoding::HEXLOWER.encode(&bytes))
    }
}

type Shared = Arc<Mutex<Inner>>;

/// A running mock coordinator; stops when dropped.
pub struct CoordinatorMock {
    pub url: String,
    state: Shared,
    task: JoinHandle<()>,
}

impl Drop for CoordinatorMock {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or_default()
}

impl CoordinatorMock {
    pub async fn start() -> Self {
        let state: Shared = Arc::default();
        let worker = Router::new()
            .route("/register", post(register))
            .route("/status", post(ok_empty))
            .route("/profile", post(ok_empty))
            .route("/claim", post(claim))
            .route("/heartbeat", post(heartbeat))
            .route("/complete", post(complete))
            .route("/fail", post(fail))
            .route("/check-duplicate", post(check_duplicate))
            .route("/live-upload", post(live_upload))
            .route("/catalog-versions", post(catalog_versions))
            .route("/local-publication-status", post(local_publication_status))
            .route("/catalog-browse", post(catalog_browse))
            .route("/catalog-facets", post(catalog_facets))
            .route("/catalog-title-versions", post(catalog_title_versions))
            .route("/catalog-preview", post(catalog_preview))
            .route(
                "/local-publication",
                post(local_publication).layer(DefaultBodyLimit::max(proto::MAX_NZB_BYTES * 2)),
            )
            .route("/copy/{task_id}/nzb", get(copy_nzb))
            .route("/copy/{task_id}/report", post(copy_report))
            .route("/copy/{task_id}/fail", post(copy_fail))
            .route(
                "/copy/{task_id}/renew",
                post(copy_renew).layer(axum::extract::DefaultBodyLimit::max(1024)),
            )
            .route("/replica/poll", post(replica_poll))
            .route("/replica/report", post(ok_empty))
            .route("/overview", get(overview))
            .route("/community", get(not_offered));
        let app = Router::new()
            .nest("/api/v1/worker", worker)
            .route("/healthz", get(|| async { "ok" }))
            .with_state(Arc::clone(&state));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self { url, state, task }
    }

    /// A new single-use enrollment token.
    pub fn enrollment_token(&self) -> String {
        let mut s = self.state.lock().unwrap();
        let t = s.token("enr_");
        s.enrollment.insert(t.clone());
        t
    }

    /// Registers a worker directly: `(worker id, worker token)`.
    pub fn register_worker(&self, name: &str) -> (String, String) {
        let mut s = self.state.lock().unwrap();
        let id = s.id("w");
        let token = s.token("wkr_");
        s.workers.insert(token.clone(), (id.clone(), name.into()));
        (id, token)
    }

    /// The worker id a token belongs to.
    pub fn authenticate(&self, token: &str) -> Option<String> {
        let s = self.state.lock().unwrap();
        s.workers.get(token).map(|(id, _)| id.clone())
    }

    pub fn worker_count(&self) -> usize {
        self.state.lock().unwrap().workers.len()
    }

    /// Queues a link; returns its job id.
    pub fn enqueue(&self, link: &str) -> String {
        let mut s = self.state.lock().unwrap();
        let id = s.id("j");
        s.queue.push_back((id.clone(), link.into()));
        id
    }

    /// Jobs completed with a valid lease.
    pub fn completed(&self) -> Vec<proto::CompleteRequest> {
        self.state.lock().unwrap().completed.clone()
    }

    /// Failures reported with a valid lease.
    /// `(supports_nzb_source, supports_hoster_source)` of every claim so far.
    pub fn claims(&self) -> Vec<(bool, bool)> {
        self.state.lock().unwrap().claims.clone()
    }

    pub fn failed(&self) -> Vec<proto::FailRequest> {
        self.state.lock().unwrap().failed.clone()
    }

    /// Opt in to the local-worker endpoints. The default models an older server.
    pub fn set_local_publications_unavailable(&self, unavailable: bool) {
        self.state.lock().unwrap().local_publications_unavailable = unavailable;
    }

    pub fn enable_local_uploads(&self) {
        self.state.lock().unwrap().accepts_local = true;
    }

    pub fn enable_uploader_queries(&self) {
        self.state.lock().unwrap().accepts_uploader_queries = true;
    }

    /// Serves the routes of the «Catálogo» tab (absent by default, as in a
    /// coordinator older than 0.1.59).
    pub fn enable_catalog_browse(&self) {
        self.state.lock().unwrap().accepts_catalog_browse = true;
    }

    /// Adds a title to the catalogue tab; `nzbs` gives, per version (in
    /// order), the NZB its preview token opens.
    pub fn seed_catalog_title(&self, title: proto::CatalogTitle, nzbs: Vec<(String, String)>) {
        let mut state = self.state.lock().unwrap();
        for (version, nzb) in title.versions.iter().zip(nzbs) {
            state.catalog_previews.insert(version.preview.clone(), nzb);
        }
        state.catalog_titles.push(title);
    }

    pub fn seed_catalog_version(
        &self,
        identity: proto::CatalogIdentity,
        version: proto::CatalogVersion,
    ) {
        self.state
            .lock()
            .unwrap()
            .catalog_versions
            .push((identity, version));
    }

    /// Answers the next `n` duplicate checks with `503`, like a coordinator
    /// too busy to reply in time.
    pub fn fail_duplicate_checks(&self, n: u32) {
        self.state.lock().unwrap().failing_duplicate_checks = n;
    }

    pub fn seed_local_duplicate(&self, size: u64, hash: String) {
        self.state
            .lock()
            .unwrap()
            .duplicate_hashes
            .push((size, hash));
    }

    /// Accepted progress reports of manual uploads, in order.
    pub fn live_uploads(&self) -> Vec<proto::LiveUploadRequest> {
        self.state.lock().unwrap().live_uploads.clone()
    }

    pub fn live_upload_requests(&self) -> u32 {
        self.state.lock().unwrap().live_upload_requests
    }

    pub fn local_publications(&self) -> Vec<proto::LocalPublicationRequest> {
        self.state
            .lock()
            .unwrap()
            .local_publications
            .iter()
            .map(|(_, request)| request.clone())
            .collect()
    }
}

fn worker_of(s: &Inner, headers: &HeaderMap) -> Option<String> {
    let token = headers
        .get(axum::http::header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")?;
    s.workers.get(token).map(|(id, _)| id.clone())
}

async fn register(State(st): State<Shared>, Json(req): Json<proto::RegisterRequest>) -> Response {
    let mut s = st.lock().unwrap();
    if req.protocol_version != proto::PROTOCOL_VERSION {
        return StatusCode::CONFLICT.into_response();
    }
    if !s.enrollment.remove(&req.enrollment_token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let id = s.id("w");
    let token = s.token("wkr_");
    s.workers
        .insert(token.clone(), (id.clone(), req.worker_name));
    Json(proto::RegisterResponse {
        worker_id: id,
        worker_token: token,
    })
    .into_response()
}

async fn ok_empty(State(st): State<Shared>, headers: HeaderMap) -> StatusCode {
    match worker_of(&st.lock().unwrap(), &headers) {
        Some(_) => StatusCode::NO_CONTENT,
        None => StatusCode::UNAUTHORIZED,
    }
}

async fn not_offered() -> StatusCode {
    StatusCode::NOT_FOUND
}

async fn local_publication(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(request): Json<proto::LocalPublicationRequest>,
) -> StatusCode {
    let mut state = st.lock().unwrap();
    if !state.accepts_local {
        return StatusCode::NOT_FOUND;
    }
    if state.local_publications_unavailable {
        return StatusCode::SERVICE_UNAVAILABLE;
    }
    let Some(worker) = worker_of(&state, &headers) else {
        return StatusCode::UNAUTHORIZED;
    };
    if !state
        .local_publications
        .iter()
        .any(|(id, prior)| id == &worker && prior.manifest.job_id == request.manifest.job_id)
    {
        state.local_publications.push((worker, request));
    }
    StatusCode::NO_CONTENT
}

async fn live_upload(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(request): Json<proto::LiveUploadRequest>,
) -> StatusCode {
    let mut state = st.lock().unwrap();
    state.live_upload_requests += 1;
    if !state.accepts_local {
        return StatusCode::NOT_FOUND;
    }
    if worker_of(&state, &headers).is_none() {
        return StatusCode::UNAUTHORIZED;
    }
    state.live_uploads.push(request);
    StatusCode::NO_CONTENT
}

async fn catalog_versions(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(request): Json<proto::CatalogVersionsRequest>,
) -> Response {
    let state = st.lock().unwrap();
    if !state.accepts_uploader_queries {
        return StatusCode::NOT_FOUND.into_response();
    }
    if worker_of(&state, &headers).is_none() {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let results = request
        .queries
        .iter()
        .map(|query| proto::CatalogVersions {
            versions: state
                .catalog_versions
                .iter()
                .filter(|(candidate, _)| candidate == query)
                .skip(request.offset as usize)
                .map(|(_, version)| version.clone())
                .collect(),
            has_more: false,
        })
        .collect();
    Json(proto::CatalogVersionsResponse { results }).into_response()
}

async fn local_publication_status(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(request): Json<proto::LocalPublicationStatusRequest>,
) -> Response {
    let state = st.lock().unwrap();
    if !state.accepts_uploader_queries {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Some(worker) = worker_of(&state, &headers) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let publications = state
        .local_publications
        .iter()
        .filter(|(owner, publication)| {
            *owner == worker && request.job_ids.contains(&publication.manifest.job_id)
        })
        .map(|(_, publication)| proto::PublicationReviewEntry {
            job_id: publication.manifest.job_id.clone(),
            publication: proto::PublicationReview {
                visible_in_api: false,
                verified: false,
                identification_confirmed: false,
                unavailable: false,
            },
        })
        .collect();
    Json(proto::LocalPublicationStatusResponse { publications }).into_response()
}

async fn check_duplicate(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(query): Json<proto::DuplicateCheckQuery>,
) -> Response {
    use proto::DuplicateStatus;
    let mut state = st.lock().unwrap();
    if state.failing_duplicate_checks > 0 {
        state.failing_duplicate_checks -= 1;
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let proto::DuplicateCheckQuery::Local(request) = query else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if !state.accepts_local {
        return StatusCode::NOT_FOUND.into_response();
    }
    if worker_of(&state, &headers).is_none() {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let matches = |f: &proto::DuplicateCheckFile| {
        state.duplicate_hashes.iter().any(|(size, hash)| {
            f.size == *size && f.sample_hash.as_ref().is_none_or(|sample| sample == hash)
        })
    };
    let status = if request.files.is_empty() || !request.files.iter().all(matches) {
        DuplicateStatus::Unique
    } else if request.files.iter().any(|f| f.sample_hash.is_none()) {
        DuplicateStatus::NeedSamples
    } else {
        DuplicateStatus::Reused
    };
    Json(proto::DuplicateCheckResponse { status }).into_response()
}

async fn overview(State(st): State<Shared>, headers: HeaderMap) -> Response {
    let s = st.lock().unwrap();
    if worker_of(&s, &headers).is_none() {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    Json(proto::NetworkOverview {
        jobs_pending: s.queue.len() as u64,
        jobs_active: s.active.len() as u64,
        workers_active: s.workers.len() as u64,
        ..Default::default()
    })
    .into_response()
}

async fn replica_poll(State(st): State<Shared>, headers: HeaderMap) -> Response {
    if worker_of(&st.lock().unwrap(), &headers).is_none() {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    Json(proto::ReplicaPollResponse {
        assignment: None,
        next_poll_secs: Some(3600),
    })
    .into_response()
}

async fn claim(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(body): Json<serde_json::Value>,
) -> Response {
    let Ok(req) = serde_json::from_value::<proto::ClaimRequest>(body.clone()) else {
        return StatusCode::UNPROCESSABLE_ENTITY.into_response();
    };
    let mut s = st.lock().unwrap();
    let Some(worker) = worker_of(&s, &headers) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    s.claims
        .push((req.supports_nzb_source, req.supports_hoster_source));
    let job = if req.supports_hoster_source || req.supports_nzb_source {
        s.queue.pop_front()
    } else {
        None
    };
    let assignment = job.map(|(job_id, link)| {
        let assignment_id = s.id("a");
        let lease_token = s.token("lease_");
        s.active.insert(
            assignment_id.clone(),
            (lease_token.clone(), worker, job_id.clone()),
        );
        proto::Assignment {
            job_id,
            assignment_id,
            lease_token,
            attempt: 1,
            link,
            assigned_at: now(),
            lease_expires_at: now() + LEASE_SECS,
            heartbeat_interval_secs: 1,
            replica_generation: 0,
        }
    });
    let copy = if assignment.is_none() && !req.prefetch {
        next_copy(&mut s, &body)
    } else {
        None
    };
    let base = proto::ClaimResponse {
        assignment,
        recommended_limits: Default::default(),
        retry_after_secs: 1,
        accepts_par2_companions: true,
        update_required: false,
        min_worker_version: None,
    };
    let mut answer = serde_json::to_value(base).expect("plain data");
    if let Some(copy) = copy {
        answer["copy"] = copy;
    }
    Json(answer).into_response()
}

/// Checks the bearer token and the assignment's fencing token.
fn lease_ok(s: &Inner, headers: &HeaderMap, assignment_id: &str, lease_token: &str) -> bool {
    let Some(worker) = worker_of(s, headers) else {
        return false;
    };
    s.active
        .get(assignment_id)
        .is_some_and(|(lease, owner, _)| lease == lease_token && *owner == worker)
}

async fn heartbeat(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<proto::HeartbeatRequest>,
) -> Response {
    let s = st.lock().unwrap();
    if worker_of(&s, &headers).is_none() {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let stop = (!lease_ok(&s, &headers, &req.assignment_id, &req.lease_token))
        .then_some(proto::StopReason::LeaseLost);
    Json(proto::HeartbeatResponse {
        lease_expires_at: now() + LEASE_SECS,
        stop,
    })
    .into_response()
}

async fn complete(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<proto::CompleteRequest>,
) -> StatusCode {
    let mut s = st.lock().unwrap();
    if worker_of(&s, &headers).is_none() {
        return StatusCode::UNAUTHORIZED;
    }
    if !lease_ok(&s, &headers, &req.assignment_id, &req.lease_token) {
        return StatusCode::CONFLICT;
    }
    s.active.remove(&req.assignment_id);
    s.completed.push(req);
    StatusCode::NO_CONTENT
}

async fn fail(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<proto::FailRequest>,
) -> StatusCode {
    let mut s = st.lock().unwrap();
    if worker_of(&s, &headers).is_none() {
        return StatusCode::UNAUTHORIZED;
    }
    if !lease_ok(&s, &headers, &req.assignment_id, &req.lease_token) {
        return StatusCode::CONFLICT;
    }
    s.active.remove(&req.assignment_id);
    s.failed.push(req);
    StatusCode::NO_CONTENT
}

fn catalog_gate(state: &Inner, headers: &HeaderMap) -> Result<String, StatusCode> {
    if !state.accepts_catalog_browse {
        return Err(StatusCode::NOT_FOUND);
    }
    worker_of(state, headers).ok_or(StatusCode::UNAUTHORIZED)
}

/// Kind, `mine` and pages; the real coordinator filters much more.
async fn catalog_browse(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(request): Json<proto::CatalogBrowseRequest>,
) -> Response {
    let state = st.lock().unwrap();
    if let Err(status) = catalog_gate(&state, &headers) {
        return status.into_response();
    }
    let size = match request.page_size {
        0 => proto::MAX_BROWSE_PAGE_SIZE,
        n => n.min(proto::MAX_BROWSE_PAGE_SIZE),
    } as usize;
    let matching: Vec<&proto::CatalogTitle> = state
        .catalog_titles
        .iter()
        .filter(|t| request.kind.is_none_or(|k| k == t.kind))
        .filter(|t| !request.mine || t.versions.iter().any(|v| v.mine))
        .collect();
    let start = request.page as usize * size;
    let titles: Vec<proto::CatalogTitle> = matching
        .iter()
        .skip(start)
        .take(size)
        .map(|t| (*t).clone())
        .collect();
    Json(proto::CatalogBrowseResponse {
        has_more: start + titles.len() < matching.len(),
        total: matching.len() as u64,
        titles,
    })
    .into_response()
}

async fn catalog_facets(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(_): Json<proto::CatalogFacetsRequest>,
) -> Response {
    let state = st.lock().unwrap();
    if let Err(status) = catalog_gate(&state, &headers) {
        return status.into_response();
    }
    let mut resolutions: Vec<proto::CatalogFacetValue> = vec![];
    for version in state.catalog_titles.iter().flat_map(|t| &t.versions) {
        let Some(resolution) = &version.version.resolution else {
            continue;
        };
        match resolutions.iter_mut().find(|v| &v.value == resolution) {
            Some(v) => v.count += 1,
            None => resolutions.push(proto::CatalogFacetValue {
                value: resolution.clone(),
                count: 1,
            }),
        }
    }
    Json(proto::CatalogFacetsResponse {
        resolutions,
        titles: state.catalog_titles.len() as u64,
        versions: state
            .catalog_titles
            .iter()
            .map(|t| t.versions.len() as u64)
            .sum(),
        complete: true,
        ..Default::default()
    })
    .into_response()
}

async fn catalog_title_versions(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(request): Json<proto::CatalogTitleVersionsRequest>,
) -> Response {
    let state = st.lock().unwrap();
    if let Err(status) = catalog_gate(&state, &headers) {
        return status.into_response();
    }
    let versions = state
        .catalog_titles
        .iter()
        .filter(|t| {
            t.kind == request.kind && t.tmdb_id == request.tmdb_id && t.tvdb_id == request.tvdb_id
        })
        .flat_map(|t| t.versions.iter().cloned())
        .filter(|v| request.season.is_none_or(|s| v.version.season == Some(s)))
        .skip(request.offset as usize)
        .collect();
    Json(proto::CatalogTitleVersionsResponse {
        versions,
        has_more: false,
    })
    .into_response()
}

async fn catalog_preview(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(request): Json<proto::CatalogPreviewRequest>,
) -> Response {
    let state = st.lock().unwrap();
    if let Err(status) = catalog_gate(&state, &headers) {
        return status.into_response();
    }
    match state.catalog_previews.get(&request.preview) {
        Some((nzb_xml, name)) => Json(proto::CatalogPreviewResponse {
            nzb_xml: nzb_xml.clone(),
            name: name.clone(),
        })
        .into_response(),
        None => StatusCode::GONE.into_response(),
    }
}

// ───── Copy tasks (Usenet -> 1Fichier) ─────

impl CoordinatorMock {
    /// Turns on the copy routes (404 until then, like an older coordinator).
    pub fn enable_copy(&self) {
        self.state.lock().unwrap().copy_enabled = true;
    }

    /// Adds a copy task and returns its id.
    pub fn enqueue_copy(
        &self,
        nzb_id: &str,
        nzb_xml: &str,
        publish_name: &str,
        size: i64,
        sha256: &str,
    ) -> i64 {
        let mut s = self.state.lock().unwrap();
        s.next_id += 1;
        let task_id = s.next_id as i64;
        s.copy_tasks.push(CopyTask {
            task_id,
            catalog_file_id: task_id,
            nzb_id: nzb_id.to_string(),
            publish_name: publish_name.to_string(),
            size,
            sha256: sha256.to_string(),
            nzb_xml: nzb_xml.to_string(),
            lease_token: None,
        });
        task_id
    }

    /// Reports received: `(task_id, body)`.
    pub fn copy_reports(&self) -> Vec<(i64, serde_json::Value)> {
        self.state.lock().unwrap().copy_reports.clone()
    }

    /// Failures received: `(task_id, error, release)`.
    pub fn copy_fails(&self) -> Vec<(i64, String, bool)> {
        self.state.lock().unwrap().copy_fails.clone()
    }

    /// What was said of each copy given back because of a pause.
    pub fn copy_pauses(&self) -> Vec<serde_json::Value> {
        self.state.lock().unwrap().copy_pauses.clone()
    }

    /// Exact sizes received before each upload.
    pub fn copy_sizes(&self) -> Vec<i64> {
        self.state.lock().unwrap().copy_sizes.clone()
    }

    /// Names received of the files that were inside volumes.
    pub fn copy_names(&self) -> Vec<String> {
        self.state.lock().unwrap().copy_names.clone()
    }

    /// A file of this size is already on 1Fichier.
    pub fn know_copy(&self, size: i64) {
        self.state.lock().unwrap().copy_known = Some(size);
    }

    pub fn copy_renewals(&self) -> u32 {
        self.state.lock().unwrap().copy_renewals
    }

    /// Times a worker asked for a copy task.
    pub fn copy_claims(&self) -> u32 {
        self.state.lock().unwrap().copy_claims
    }

    /// Hands the task to someone else: its lease stops being valid.
    pub fn lose_copy_lease(&self, task_id: i64) {
        let mut s = self.state.lock().unwrap();
        let task = s.copy_tasks.iter_mut().find(|t| t.task_id == task_id);
        task.expect("copy task").lease_token = Some("lse_other".into());
    }

    /// Answers the next `n` NZB downloads, renewals or reports of a copy with
    /// 404, as a reverse proxy does while the coordinator restarts.
    pub fn restart_behind_proxy(&self, n: u32) {
        self.state.lock().unwrap().proxy_404 = n;
    }

    /// Answers the next `n` reports of a copy with a server error.
    pub fn fail_copy_reports(&self, n: u32) {
        self.state.lock().unwrap().report_failures = n;
    }
}

/// Hands out the next copy that fits, if the worker takes copies.
fn next_copy(s: &mut Inner, body: &serde_json::Value) -> Option<serde_json::Value> {
    if !s.copy_enabled || body["supports_copy"] != true {
        return None;
    }
    s.copy_claims += 1;
    let max = body["copy_max_bytes"].as_i64().unwrap_or(i64::MAX);
    let mut tasks = s.copy_tasks.iter_mut();
    let t = tasks.find(|t| t.lease_token.is_none() && t.size <= max)?;
    let token = format!("lse_mock{}", t.task_id);
    t.lease_token = Some(token.clone());
    Some(serde_json::json!({
        "task_id": t.task_id,
        "catalog_file_id": t.catalog_file_id,
        "nzb_id": t.nzb_id,
        "lease_token": token,
        "lease_expires_at": now() + LEASE_SECS,
        "publish_name": t.publish_name,
        "size": t.size,
        "sha256": (!t.sha256.is_empty()).then_some(&t.sha256),
    }))
}

async fn copy_nzb(
    State(st): State<Shared>,
    headers: HeaderMap,
    Path(task_id): Path<i64>,
) -> Response {
    let mut s = st.lock().unwrap();
    if !s.copy_enabled {
        return StatusCode::NOT_FOUND.into_response();
    }
    if s.proxy_404 > 0 {
        s.proxy_404 -= 1;
        return StatusCode::NOT_FOUND.into_response();
    }
    let Some(t) = s.copy_tasks.iter().find(|t| t.task_id == task_id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let tok = headers
        .get("x-lease-token")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if t.lease_token.as_deref() != Some(tok) {
        return StatusCode::CONFLICT.into_response();
    }
    (
        [(
            axum::http::header::CONTENT_TYPE,
            "application/x-nzb".to_string(),
        )],
        t.nzb_xml.clone(),
    )
        .into_response()
}

async fn copy_report(
    State(st): State<Shared>,
    headers: HeaderMap,
    Path(task_id): Path<i64>,
    Json(body): Json<serde_json::Value>,
) -> Response {
    let mut s = st.lock().unwrap();
    if !s.copy_enabled {
        return StatusCode::NOT_FOUND.into_response();
    }
    if worker_of(&s, &headers).is_none() {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if s.proxy_404 > 0 {
        s.proxy_404 -= 1;
        return StatusCode::NOT_FOUND.into_response();
    }
    if s.report_failures > 0 {
        s.report_failures -= 1;
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let tok = body["lease_token"].as_str().unwrap_or("");
    match s.copy_tasks.iter().find(|t| t.task_id == task_id) {
        Some(t) if t.lease_token.as_deref() == Some(tok) => {
            s.copy_reports.push((task_id, body));
            StatusCode::NO_CONTENT.into_response()
        }
        _ => StatusCode::CONFLICT.into_response(),
    }
}

async fn copy_fail(
    State(st): State<Shared>,
    headers: HeaderMap,
    Path(task_id): Path<i64>,
    Json(body): Json<serde_json::Value>,
) -> Response {
    let mut s = st.lock().unwrap();
    if !s.copy_enabled {
        return StatusCode::NOT_FOUND.into_response();
    }
    if worker_of(&s, &headers).is_none() {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let tok = body["lease_token"].as_str().unwrap_or("");
    let release = body["release"].as_bool().unwrap_or(false);
    let Some(task) = s
        .copy_tasks
        .iter_mut()
        .find(|t| t.task_id == task_id && t.lease_token.as_deref() == Some(tok))
    else {
        return StatusCode::CONFLICT.into_response();
    };
    if release {
        // Anyone may take it at once, the same worker included.
        task.lease_token = None;
    }
    let error = body["error"].as_str().unwrap_or("").to_string();
    s.copy_fails.push((task_id, error, release));
    if !body["paused"].is_null() {
        s.copy_pauses.push(body["paused"].clone());
    }
    StatusCode::NO_CONTENT.into_response()
}

async fn copy_renew(
    State(st): State<Shared>,
    headers: HeaderMap,
    Path(task_id): Path<i64>,
    Json(body): Json<serde_json::Value>,
) -> Response {
    let mut s = st.lock().unwrap();
    if !s.copy_enabled {
        return StatusCode::NOT_FOUND.into_response();
    }
    if worker_of(&s, &headers).is_none() {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let tok = body["lease_token"].as_str().unwrap_or("");
    if s.copy_tasks
        .iter()
        .find(|t| t.task_id == task_id)
        .is_none_or(|t| t.lease_token.as_deref() != Some(tok))
    {
        return StatusCode::CONFLICT.into_response();
    }
    if s.proxy_404 > 0 {
        s.proxy_404 -= 1;
        return StatusCode::NOT_FOUND.into_response();
    }
    if let Some(name) = body["name"].as_str() {
        s.copy_names.push(name.into());
    }
    if let Some(size) = body["size"].as_i64() {
        s.copy_sizes.push(size);
        if s.copy_known == Some(size) {
            return StatusCode::CONFLICT.into_response();
        }
    }
    s.copy_renewals += 1;
    Json(serde_json::json!({ "lease_expires_at": now() + LEASE_SECS })).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn enrollment_is_single_use_and_leases_are_fenced() {
        let c = CoordinatorMock::start().await;
        let http = reqwest_like::Client::new();
        let enr = c.enrollment_token();
        let reg = proto::RegisterRequest {
            protocol_version: proto::PROTOCOL_VERSION,
            enrollment_token: enr,
            worker_name: "t".into(),
            platform: "test".into(),
            app_version: "0".into(),
        };
        let (status, body) = http.post(&c.url, "register", None, &reg).await;
        assert_eq!(status, 200);
        let r: proto::RegisterResponse = serde_json::from_str(&body).unwrap();
        assert!(r.worker_token.starts_with("wkr_"));
        assert_eq!(c.authenticate(&r.worker_token), Some(r.worker_id));
        assert_eq!(
            http.post(&c.url, "register", None, &reg).await.0,
            401,
            "spent"
        );

        c.enqueue("https://hoster.example/x");
        let claim = proto::ClaimRequest {
            protocol_version: proto::PROTOCOL_VERSION,
            supports_nzb_source: false,
            supports_hoster_source: true,
            supports_replica_generation: true,
            prefetch: false,
            source_account: None,
        };
        assert_eq!(http.post(&c.url, "claim", None, &claim).await.0, 401);
        let (_, body) = http
            .post(&c.url, "claim", Some(&r.worker_token), &claim)
            .await;
        let a = serde_json::from_str::<proto::ClaimResponse>(&body)
            .unwrap()
            .assignment
            .unwrap();
        let fail = |lease_token: String| proto::FailRequest {
            assignment_id: a.assignment_id.clone(),
            lease_token,
            error: "x".into(),
            retryable: true,
            retry_after_secs: None,
            source_account: None,
            release: false,
            source_banned: false,
        };
        let wrong = http
            .post(&c.url, "fail", Some(&r.worker_token), &fail("nope".into()))
            .await;
        assert_eq!(wrong.0, 409);
        let ok = http
            .post(
                &c.url,
                "fail",
                Some(&r.worker_token),
                &fail(a.lease_token.clone()),
            )
            .await;
        assert_eq!(ok.0, 204);
        assert_eq!(c.failed().len(), 1);
        assert!(c.completed().is_empty());
    }

    /// Minimal HTTP/1.1 client over a TCP stream (testkit has no HTTP client).
    mod reqwest_like {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        pub struct Client;

        impl Client {
            pub fn new() -> Self {
                Self
            }

            pub async fn post<B: serde::Serialize>(
                &self,
                base: &str,
                path: &str,
                token: Option<&str>,
                body: &B,
            ) -> (u16, String) {
                let host = base.trim_start_matches("http://");
                let body = serde_json::to_string(body).unwrap();
                let auth = token
                    .map(|t| format!("Authorization: Bearer {t}\r\n"))
                    .unwrap_or_default();
                let req = format!(
                    "POST /api/v1/worker/{path} HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\n{auth}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let mut s = tokio::net::TcpStream::connect(host).await.unwrap();
                s.write_all(req.as_bytes()).await.unwrap();
                let mut out = String::new();
                s.read_to_string(&mut out).await.unwrap();
                let status = out[9..12].parse().unwrap();
                let body = out.split("\r\n\r\n").nth(1).unwrap_or_default().to_string();
                (status, body)
            }
        }
    }
}

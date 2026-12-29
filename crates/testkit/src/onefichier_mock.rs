//! In-process mock of the 1Fichier API v1: the guest upload
//! (`get_upload_server`, `upload.cgi`, `end.pl`) and the account calls the
//! coordinator verification uses (`file/cp.cgi`, `download/get_token.cgi`,
//! `file/rm.cgi`). Answers have the shape shown in
//! <https://1fichier.com/api.html>.

use axum::body::{Body, to_bytes};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

struct MockState {
    base: String,
    api_key: String,
    blobs: Mutex<HashMap<String, Vec<u8>>>,
    names: Mutex<HashMap<String, String>>,
    requests: AtomicU64,
    uploads_started: AtomicU64,
    uploads: AtomicU64,
    upload_fail: AtomicBool,
    ip_locked: AtomicBool,
    end_pl_failures: AtomicU64,
    answer_delay_ms: AtomicU64,
    cp_fail: AtomicBool,
}

impl MockState {
    fn authorized(&self, headers: &HeaderMap) -> bool {
        headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v == format!("Bearer {}", self.api_key))
    }
}

fn id_of(url: &str) -> String {
    url.strip_prefix("https://1fichier.com/?")
        .unwrap_or("")
        .to_string()
}

/// Counts a guest request; the answer to all of them while the IP is locked
/// (the message Nebula's client recognises).
fn locked(s: &MockState) -> Option<Response> {
    s.requests.fetch_add(1, Ordering::Relaxed);
    s.ip_locked.load(Ordering::Relaxed).then(|| {
        let body = json!({ "status": "KO", "message": "IP Locked" });
        (StatusCode::FORBIDDEN, Json(body)).into_response()
    })
}

async fn get_upload_server(State(s): State<Arc<MockState>>) -> Response {
    if let Some(r) = locked(&s) {
        return r;
    }
    Json(json!({ "url": s.base, "id": "up1" })).into_response()
}

/// The `filename` of a one-part multipart body.
fn multipart_name(raw: &[u8]) -> String {
    let head = String::from_utf8_lossy(&raw[..raw.len().min(1024)]).into_owned();
    head.split("filename=\"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .unwrap_or_default()
        .to_string()
}

/// The file bytes of a one-part multipart body.
fn multipart_body(raw: &[u8]) -> Vec<u8> {
    let start = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|i| i + 4)
        .unwrap_or(0);
    let end = raw[start..]
        .windows(3)
        .rposition(|w| w == b"\r\n-")
        .map(|i| start + i)
        .unwrap_or(raw.len());
    raw[start..end.min(raw.len())].to_vec()
}

async fn upload(State(s): State<Arc<MockState>>, body: Body) -> Response {
    if let Some(r) = locked(&s) {
        return r;
    }
    s.uploads_started.fetch_add(1, Ordering::Relaxed);
    // A body cut short is an upload that never happened.
    let Ok(body) = to_bytes(body, usize::MAX).await else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if s.upload_fail.load(Ordering::Relaxed) {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    let delay = s.answer_delay_ms.load(Ordering::Relaxed);
    tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
    let n = s.uploads.fetch_add(1, Ordering::Relaxed) + 1;
    let id = format!("f{n}");
    s.names
        .lock()
        .unwrap()
        .insert(id.clone(), multipart_name(&body));
    s.blobs
        .lock()
        .unwrap()
        .insert(id.clone(), multipart_body(&body));
    (
        StatusCode::FOUND,
        [(header::LOCATION, format!("/end.pl?xid={id}"))],
    )
        .into_response()
}

async fn end_pl(
    State(s): State<Arc<MockState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    if let Some(r) = locked(&s) {
        return r;
    }
    let left = &s.end_pl_failures;
    if left
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1))
        .is_ok()
    {
        return StatusCode::BAD_GATEWAY.into_response();
    }
    let id = q.get("xid").cloned().unwrap_or_default();
    let size = s
        .blobs
        .lock()
        .unwrap()
        .get(&id)
        .map(|b| b.len())
        .unwrap_or(0);
    Json(json!({
        "incoming": 1,
        "links": [{
            "download": format!("https://1fichier.com/?{id}"),
            "filename": s.names.lock().unwrap().get(&id),
            "remove": format!("https://1fichier.com/remove/{id}/rm{id}"),
            "size": size.to_string(),
            "whirlpool": "0".repeat(128),
        }]
    }))
    .into_response()
}

async fn copy(
    State(s): State<Arc<MockState>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Result<Json<Value>, StatusCode> {
    if !s.authorized(&headers) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    if s.cp_fail.load(Ordering::Relaxed) {
        return Err(StatusCode::INTERNAL_SERVER_ERROR);
    }
    let from = body["urls"][0].as_str().unwrap_or("").to_string();
    let id = id_of(&from);
    let to_id = format!("central{id}");
    let bytes = s
        .blobs
        .lock()
        .unwrap()
        .get(&id)
        .cloned()
        .unwrap_or_default();
    s.blobs.lock().unwrap().insert(to_id.clone(), bytes);
    Ok(Json(json!({
        "status": "OK",
        "copied": 1,
        "urls": [{ "from_url": from, "to_url": format!("https://1fichier.com/?{to_id}") }],
    })))
}

async fn get_token(
    State(s): State<Arc<MockState>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Result<Json<Value>, StatusCode> {
    if !s.authorized(&headers) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let id = id_of(body["url"].as_str().unwrap_or(""));
    if !s.blobs.lock().unwrap().contains_key(&id) {
        return Err(StatusCode::NOT_FOUND);
    }
    Ok(Json(json!({ "url": format!("{}/blob/{id}", s.base) })))
}

async fn rm(
    State(s): State<Arc<MockState>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Result<Json<Value>, StatusCode> {
    if !s.authorized(&headers) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let mut blobs = s.blobs.lock().unwrap();
    let mut removed = 0;
    for f in body["files"].as_array().into_iter().flatten() {
        if blobs
            .remove(&id_of(f["url"].as_str().unwrap_or("")))
            .is_some()
        {
            removed += 1;
        }
    }
    Ok(Json(json!({ "status": "OK", "removed": removed })))
}

async fn blob(
    State(s): State<Arc<MockState>>,
    Path(id): Path<String>,
) -> Result<Vec<u8>, StatusCode> {
    s.blobs
        .lock()
        .unwrap()
        .get(&id)
        .cloned()
        .ok_or(StatusCode::NOT_FOUND)
}

/// A 1Fichier server on localhost: uploads land in `blobs` as `f1`, `f2`…
/// and copies as `central<id>`.
pub struct OneFichierMock {
    pub addr: SocketAddr,
    state: Arc<MockState>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for OneFichierMock {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl OneFichierMock {
    pub async fn start() -> Self {
        Self::with_key("test-key").await
    }

    pub async fn with_key(key: &str) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let state = Arc::new(MockState {
            base: format!("http://{addr}"),
            api_key: key.to_string(),
            blobs: Mutex::default(),
            names: Mutex::default(),
            requests: AtomicU64::default(),
            uploads_started: AtomicU64::default(),
            uploads: AtomicU64::default(),
            upload_fail: AtomicBool::default(),
            ip_locked: AtomicBool::default(),
            end_pl_failures: AtomicU64::default(),
            answer_delay_ms: AtomicU64::default(),
            cp_fail: AtomicBool::default(),
        });
        let app = Router::new()
            .route("/v1/upload/get_upload_server.cgi", post(get_upload_server))
            .route("/upload.cgi", post(upload))
            .route("/end.pl", get(end_pl))
            .route("/v1/file/cp.cgi", post(copy))
            .route("/v1/download/get_token.cgi", post(get_token))
            .route("/v1/file/rm.cgi", post(rm))
            .route("/blob/{id}", get(blob))
            .with_state(Arc::clone(&state));
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self { addr, state, task }
    }

    pub fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub fn api_base(&self) -> String {
        format!("http://{}/v1", self.addr)
    }

    /// Uploads received to the last byte.
    pub fn uploads(&self) -> u64 {
        self.state.uploads.load(Ordering::Relaxed)
    }

    /// Uploads begun, also the ones cut short.
    pub fn uploads_started(&self) -> u64 {
        self.state.uploads_started.load(Ordering::Relaxed)
    }

    /// Guest requests answered (upload server, upload and report).
    pub fn requests(&self) -> u64 {
        self.state.requests.load(Ordering::Relaxed)
    }

    /// The remote name the upload `id` was given.
    pub fn name(&self, id: &str) -> Option<String> {
        self.state.names.lock().unwrap().get(id).cloned()
    }

    /// The bytes stored under `id` (`f1`, `f2`… for uploads; `central<id>` for copies).
    pub fn blob(&self, id: &str) -> Option<Vec<u8>> {
        self.state.blobs.lock().unwrap().get(id).cloned()
    }

    pub fn put_blob(&self, id: &str, bytes: Vec<u8>) {
        self.state
            .blobs
            .lock()
            .unwrap()
            .insert(id.to_string(), bytes);
    }

    pub fn fail_uploads(&self, fail: bool) {
        self.state.upload_fail.store(fail, Ordering::Relaxed);
    }

    /// Blocks the IP: every guest request gets 1Fichier's «IP Locked».
    pub fn lock_ip(&self, locked: bool) {
        self.state.ip_locked.store(locked, Ordering::Relaxed);
    }

    /// Answers the next `n` requests to end.pl with a server error.
    pub fn fail_end_pl(&self, n: u64) {
        self.state.end_pl_failures.store(n, Ordering::Relaxed);
    }

    /// Takes `delay` to answer an upload it has whole.
    pub fn answer_after(&self, delay: std::time::Duration) {
        let ms = delay.as_millis() as u64;
        self.state.answer_delay_ms.store(ms, Ordering::Relaxed);
    }

    pub fn fail_copy(&self, fail: bool) {
        self.state.cp_fail.store(fail, Ordering::Relaxed);
    }
}

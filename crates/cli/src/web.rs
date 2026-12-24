//! Local browser interface for the same worker service used by the desktop shell.

mod auth;
#[cfg(test)]
mod tests;
pub mod upload;

use self::auth::AuthState;
use self::upload::WebState;
use axum::body::Body;
use axum::extract::rejection::JsonRejection;
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{HeaderValue, Request, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use reborn_core::Secret;
use reborn_worker::service::LocalService;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::io::Read;
use std::net::SocketAddr;
use std::path::Path as FilePath;
use std::sync::Arc;
use tokio::net::TcpListener;

include!(concat!(env!("OUT_DIR"), "/web_assets.rs"));

pub async fn serve(
    listen: SocketAddr,
    password_file: Option<&FilePath>,
    allowed_host: &[String],
    secure_cookie: bool,
    allow_poweroff: bool,
) -> Result<(), String> {
    let password = password_file.map(read_password).transpose()?;
    let require_password = !listen.ip().is_loopback();
    if require_password && password.is_none() {
        return Err("non-loopback listen addresses require a web password via --password-file or REBORN_WEB_PASSWORD_FILE".into());
    }
    let mut hosts = allowed_host
        .iter()
        .map(|host| validate_authority(host))
        .collect::<Result<Vec<_>, _>>()?;
    if Assets::get("index.html").is_none() {
        return Err("the desktop frontend is not embedded; run `pnpm --dir apps/desktop build` and rebuild with `cargo build -p reborn-cli --features web`".into());
    }

    let listener = TcpListener::bind(listen)
        .await
        .map_err(|e| format!("could not listen on {listen}: {e}"))?;
    let actual = listener.local_addr().map_err(|e| e.to_string())?;
    hosts.extend([actual.to_string(), format!("localhost:{}", actual.port())]);
    // Browsers omit the port for default HTTP and HTTPS authorities.
    if matches!(actual.port(), 80 | 443) {
        hosts.extend(["localhost".into(), actual.ip().to_string()]);
    }
    let auth = AuthState::new(password.as_ref(), require_password, secure_cookie, hosts)?;
    drop(password);
    let service = Arc::new(
        LocalService::web_with_poweroff(allow_poweroff).map_err(|e| reborn_core::redact(&e))?,
    );
    if let Err(error) = service.auto_start().await {
        eprintln!("worker could not start: {}", reborn_core::redact(&error));
    }
    let configured = service
        .get_config()
        .await
        .map(|c| c.upload_dirs)
        .unwrap_or_default();
    let roots = reborn_renamer::roots::UploadRoots::from_env_or(&configured);
    if roots.is_empty() {
        println!(
            "«Subir»: no upload folders (upload_dirs / REBORN_UPLOAD_DIRS); local files are off"
        );
    } else {
        for root in roots.roots() {
            println!("«Subir»: upload folder {}", root.display());
        }
    }
    let app = app_with(Arc::new(WebState::new(Arc::clone(&service), roots)), auth);
    println!("reborn web listening at http://{actual}/");
    let shutdown = tokio_util::sync::CancellationToken::new();
    let service_shutdown = Arc::clone(&service);
    let service_shutdown_token = shutdown.clone();
    let shutdown_task = tokio::spawn(async move {
        service_shutdown_token.cancelled().await;
        // Docker kills the process after 10 s, whatever is still open.
        let flush = || tokio::task::spawn_blocking(reborn_transfer::checkpoint::flush_all);
        let _ = flush().await;
        service_shutdown.shutdown().await;
        let _ = flush().await;
    });
    let result = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal(shutdown.clone()))
    .await
    .map_err(|e| format!("web server failed: {e}"));
    shutdown.cancel();
    let _ = shutdown_task.await;
    result
}

fn read_password(path: &FilePath) -> Result<Secret, String> {
    const LIMIT: u64 = 4096;
    let mut password = String::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(LIMIT + 3).read_to_string(&mut password))
        .map_err(|e| format!("could not read web password file: {e}"))?;
    let length = password.trim_end_matches(['\r', '\n']).len();
    password.truncate(length);
    let password = Secret::new(password);
    if password.expose().trim().is_empty() || length as u64 > LIMIT {
        return Err(
            "the web password file must contain a non-empty password of at most 4096 bytes".into(),
        );
    }
    Ok(password)
}

fn validate_authority(value: &str) -> Result<String, String> {
    let invalid = "invalid --allowed-host: use a host or host:port";
    let authority = value
        .parse::<axum::http::uri::Authority>()
        .map_err(|_| invalid)?;
    if value.contains(['@', '*', '%'])
        || authority.port().is_some_and(|p| p.as_u16() == 0)
        || value.ends_with(':')
    {
        return Err(invalid.into());
    }
    Ok(authority.as_str().to_ascii_lowercase())
}

#[cfg(test)]
fn app(service: Arc<LocalService>, auth: AuthState) -> Router {
    app_with(
        Arc::new(WebState::new(
            service,
            reborn_renamer::roots::UploadRoots::default(),
        )),
        auth,
    )
}

fn app_with(state: Arc<WebState>, auth: AuthState) -> Router {
    let auth_routes = Router::new()
        .route("/api/session", get(auth::session))
        .route(
            "/api/login",
            post(auth::login).layer(DefaultBodyLimit::max(32 * 1024)),
        )
        .route("/api/logout", post(auth::logout))
        .with_state(auth.clone());

    let previews = reborn_renamer::preview::router(Arc::clone(&state.previews));
    Router::new()
        .route("/api/{command}", post(command))
        .route(
            "/api/ws/browser-source",
            get({
                let auth = auth.clone();
                move |state: State<Arc<WebState>>,
                      query: Query<WsQuery>,
                      headers: axum::http::HeaderMap,
                      ws: axum::extract::WebSocketUpgrade| {
                    browser_ws(state, auth, query, headers, ws)
                }
            }),
        )
        .route(
            "/api/up_add_nzb_upload",
            post(nzb_upload).layer(DefaultBodyLimit::max(upload::MAX_NZB_UPLOAD)),
        )
        .with_state(state)
        .merge(auth_routes)
        // only a token given to a signed-in session opens a file
        .merge(previews)
        .fallback(static_asset)
        .layer(middleware::from_fn_with_state(
            auth,
            auth::security_middleware,
        ))
        .layer(middleware::from_fn(security_headers))
}

async fn shutdown_signal(shutdown: tokio_util::sync::CancellationToken) {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut signal) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            signal.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! { _ = ctrl_c => {}, _ = terminate => {} }
    shutdown.cancel();
}

async fn security_headers(request: Request<Body>, next: Next) -> Response {
    let api = request.uri().path() == "/api" || request.uri().path().starts_with("/api/");
    let mut response = next.run(request).await;
    apply_security_headers(response.headers_mut());
    if api {
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    response
}

#[derive(serde::Deserialize)]
struct WsQuery {
    csrf: String,
}

/// The browser as an origin of «Subir» (see `upload::browser`). A GET, so
/// the session and CSRF token are checked here (Host and Origin were
/// checked by the middleware).
async fn browser_ws(
    State(state): State<Arc<WebState>>,
    auth: AuthState,
    Query(q): Query<WsQuery>,
    headers: axum::http::HeaderMap,
    ws: axum::extract::WebSocketUpgrade,
) -> Response {
    if !auth.session_allows(&headers, &q.csrf) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": "authentication required"})),
        )
            .into_response();
    }
    ws.max_message_size(upload::browser::MAX_MESSAGE)
        .max_frame_size(upload::browser::MAX_MESSAGE)
        .on_upgrade(move |socket| upload::browser::session(state, socket))
}

#[derive(serde::Deserialize)]
struct NzbUpload {
    name: String,
    mode: reborn_renamer::session::ScanMode,
}

/// An NZB chosen in the browser: the body is the file, `name` and `mode` go
/// in the query string.
async fn nzb_upload(
    State(state): State<Arc<WebState>>,
    Query(q): Query<NzbUpload>,
    body: axum::body::Bytes,
) -> Result<Json<Value>, ApiError> {
    let report = upload::add_uploaded_nzb(&state, &q.name, q.mode, body.to_vec())
        .await
        .map_err(ApiError::internal)?;
    serde_json::to_value(report)
        .map(Json)
        .map_err(|e| ApiError::internal(format!("could not serialize response: {e}")))
}

async fn command(
    State(state): State<Arc<WebState>>,
    Path(command): Path<String>,
    body: Result<Json<Value>, JsonRejection>,
) -> Result<Json<Value>, ApiError> {
    let Json(args) = body.map_err(|_| ApiError::bad_request("request body must be valid JSON"))?;
    if let Some(result) = upload::command(&state, &command, args.clone()).await {
        return result.map(Json);
    }
    let service = &state.service;
    let result = match command.as_str() {
        "overview" => call::<Empty, _, _, _>(args, |_| service.overview()).await,
        "network_community" => call::<Empty, _, _, _>(args, |_| service.network_community()).await,
        "get_config" => call::<Empty, _, _, _>(args, |_| service.get_config()).await,
        "save_config" => {
            call::<SaveConfig, _, _, _>(args, |a| service.save_config(a.config, a.restart)).await
        }
        "set_secret" => {
            call::<SetSecret, _, _, _>(args, |a| service.set_secret(a.kind, a.profile, a.value))
                .await
        }
        "check_network_proxy" => {
            call::<ProxyProviderArg, _, _, _>(args, |a| service.check_network_proxy(a.provider))
                .await
        }
        "check_alldebrid" => call::<Empty, _, _, _>(args, |_| service.check_alldebrid()).await,
        "check_usenet" => {
            call::<Role, _, _, _>(args, |a| service.check_usenet(a.role, a.profile)).await
        }
        "set_manual_pause" => {
            call::<Pause, _, _, _>(args, |a| service.set_manual_pause(a.paused)).await
        }
        "set_after_current" => {
            call::<SetAfterCurrent, _, _, _>(args, |a| service.set_after_current(a.action)).await
        }
        "set_upload_after" => {
            call::<SetUploadAfter, _, _, _>(args, |a| service.set_upload_after(a.plan)).await
        }
        "set_scheduled_stop" => {
            call::<SetScheduledStop, _, _, _>(args, |a| service.set_scheduled_stop(a.stop)).await
        }
        "cancel_poweroff" => call::<Empty, _, _, _>(args, |_| service.cancel_poweroff()).await,
        "poweroff_now" => call::<Empty, _, _, _>(args, |_| service.poweroff_now()).await,
        "dismiss_after_notice" => {
            call::<Empty, _, _, _>(args, |_| service.dismiss_after_notice()).await
        }
        "reset_upload_cap" => call::<Empty, _, _, _>(args, |_| service.reset_upload_cap()).await,
        "coordinator_join" => {
            call::<Join, _, _, _>(args, |a| {
                service.coordinator_join(a.url, a.token, a.name, a.consent)
            })
            .await
        }
        "coordinator_set_url" => {
            call::<SetUrl, _, _, _>(args, |a| service.coordinator_set_url(a.url)).await
        }
        "coordinator_leave" => call::<Empty, _, _, _>(args, |_| service.coordinator_leave()).await,
        "worker_start" => call::<Empty, _, _, _>(args, |_| service.worker_start()).await,
        "worker_stop" => call::<Empty, _, _, _>(args, |_| service.worker_stop()).await,
        "update_status" => call::<Empty, _, _, _>(args, |_| service.update_status()).await,
        "update_check" => call::<Empty, _, _, _>(args, |_| service.update_check()).await,
        "update_apply" => call::<Empty, _, _, _>(args, |_| service.update_apply()).await,
        _ => return Err(ApiError::bad_request("unknown command")),
    };
    result.map(Json)
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct SaveConfig {
    config: reborn_worker::WorkerConfig,
    #[serde(default)]
    restart: Option<bool>,
}
#[derive(serde::Deserialize)]
struct Empty {}
#[derive(serde::Deserialize)]
struct SetSecret {
    kind: String,
    profile: Option<String>,
    value: String,
}
#[derive(serde::Deserialize)]
struct ProxyProviderArg {
    provider: String,
}
#[derive(serde::Deserialize)]
struct Role {
    role: Option<String>,
    #[serde(default)]
    profile: Option<String>,
}
#[derive(serde::Deserialize)]
struct Pause {
    paused: bool,
}
#[derive(serde::Deserialize)]
struct SetAfterCurrent {
    action: Option<reborn_worker::AfterAction>,
}
#[derive(serde::Deserialize)]
struct SetUploadAfter {
    plan: Option<reborn_worker::AfterPlan>,
}
#[derive(serde::Deserialize)]
struct SetScheduledStop {
    stop: Option<reborn_worker::ScheduledStop>,
}
#[derive(serde::Deserialize)]
struct Join {
    url: String,
    token: String,
    name: String,
    consent: bool,
}
#[derive(serde::Deserialize)]
struct SetUrl {
    url: String,
}

pub(crate) async fn call<A: DeserializeOwned, F, Fut, T>(
    args: Value,
    invoke: F,
) -> Result<Value, ApiError>
where
    F: FnOnce(A) -> Fut,
    Fut: std::future::Future<Output = Result<T, String>>,
    T: serde::Serialize,
{
    let args = serde_json::from_value::<A>(args)
        .map_err(|_| ApiError::bad_request("invalid arguments"))?;
    let value = invoke(args).await.map_err(ApiError::internal)?;
    serde_json::to_value(value)
        .map_err(|e| ApiError::internal(format!("could not serialize response: {e}")))
}

#[derive(Debug)]
pub(crate) struct ApiError {
    status: StatusCode,
    message: String,
}
impl ApiError {
    fn bad_request(message: &str) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            message: message.into(),
        }
    }
    fn internal(message: String) -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: reborn_core::redact(&message),
        }
    }
}
impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(json!({"error": self.message}))).into_response()
    }
}

async fn static_asset(request: Request<Body>) -> Response {
    if request.uri().path() == "/api" || request.uri().path().starts_with("/api/") {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"error": "unknown API route"})),
        )
            .into_response();
    }
    if request.method() != axum::http::Method::GET && request.method() != axum::http::Method::HEAD {
        return (StatusCode::METHOD_NOT_ALLOWED, "method not allowed").into_response();
    }
    let uri_path = request.uri().path().trim_start_matches('/');
    let wanted = if uri_path.is_empty() {
        "index.html"
    } else {
        uri_path
    };
    let (path, file) = if let Some(file) = Assets::get(wanted) {
        (wanted, file)
    } else if let Some(file) = Assets::get("index.html") {
        ("index.html", file)
    } else {
        return (StatusCode::NOT_FOUND, "not found").into_response();
    };
    let body = if request.method() == axum::http::Method::HEAD {
        Body::empty()
    } else {
        Body::from(file.data.into_owned())
    };
    let mut response = Response::new(body);
    let mime = mime_guess::from_path(path)
        .first_or_octet_stream()
        .essence_str()
        .to_owned();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(&mime)
            .unwrap_or(HeaderValue::from_static("application/octet-stream")),
    );
    response
}

/// The image hosts must match the desktop app's (`csp` in `tauri.conf.json`):
/// the posters of «Peticiones» and «Catálogo» come from TMDB. `connect-src`
/// has the one service the page itself asks («Buscar enlaces» with Nebula).
fn apply_security_headers(h: &mut axum::http::HeaderMap) {
    h.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static("default-src 'self'; base-uri 'none'; object-src 'none'; frame-ancestors 'none'; form-action 'self'; script-src 'self'; style-src 'self'; style-src-attr 'unsafe-inline'; img-src 'self' data: https://image.tmdb.org; connect-src 'self' https://nebula.dns.army"));
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
}

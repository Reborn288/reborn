//! Watching a file of the «Subir» list before uploading it.
//!
//! Every origin is read as when uploading it ([`ByteSource`]: a file of this
//! computer, a file inside archives, a link, an NZB, a Telegram message) and
//! served over HTTP with byte ranges, so a player (VLC, the browser) can
//! seek. Each file gets an unguessable token in its URL; nothing else is
//! served and nothing is written to disk.
//!
//! The desktop app serves it on `127.0.0.1` ([`PreviewServer`]); the web
//! interface mounts [`router`] on its own server.

use crate::service::RenamerState;
use crate::session::PreviewTarget;
use axum::Router;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use bytes::Bytes;
use futures::StreamExt;
use reborn_providers::{ByteSource, LocalFileSource, SourceError};
use reborn_worker::service::{LocalService, Res};
use serde::Serialize;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Files kept ready to be watched at once (the oldest is forgotten).
const MAX_STREAMS: usize = 8;
/// How long a preview URL works (a long film, paused for a while).
const STREAM_TTL: Duration = Duration::from_secs(8 * 3600);
/// Path of the preview URLs.
pub const ROUTE: &str = "/preview/{token}/{name}";

/// A file ready to be watched: where it is read from, its size and name.
struct Stream {
    source: Arc<dyn ByteSource>,
    size: u64,
    name: String,
    created: Instant,
}

/// The files that can be watched, by token.
#[derive(Default)]
pub struct PreviewStreams {
    streams: Mutex<HashMap<String, Stream>>,
}

impl PreviewStreams {
    /// Makes `source` watchable and returns the path of its URL
    /// (`/preview/<token>/<name>`).
    pub fn add(&self, source: Arc<dyn ByteSource>, size: u64, name: &str) -> String {
        let token = reborn_core::ids::random_token();
        let name = url_name(name);
        let mut streams = self.streams.lock().unwrap();
        streams.retain(|_, s| s.created.elapsed() < STREAM_TTL);
        while streams.len() >= MAX_STREAMS {
            let Some(oldest) = streams
                .iter()
                .min_by_key(|(_, s)| s.created)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            streams.remove(&oldest);
        }
        let path = format!("/preview/{token}/{name}");
        streams.insert(
            token,
            Stream {
                source,
                size,
                name,
                created: Instant::now(),
            },
        );
        path
    }

    fn get(&self, token: &str) -> Option<(Arc<dyn ByteSource>, u64, String)> {
        let streams = self.streams.lock().unwrap();
        let s = streams
            .get(token)
            .filter(|s| s.created.elapsed() < STREAM_TTL)?;
        Some((Arc::clone(&s.source), s.size, s.name.clone()))
    }
}

/// How the preview of an item is opened.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PreviewOpen {
    /// A plain file of this computer, opened as is.
    File { path: std::path::PathBuf },
    /// Streamed: the path of its URL on the preview server.
    Stream { path: String, name: String },
}

/// Prepares the main video of item `id` of the «Subir» list to be watched.
/// With `local_files` a plain file of this computer is opened directly
/// (desktop app); otherwise every file is streamed (web interface).
pub async fn prepare(
    app: &LocalService,
    st: &RenamerState,
    streams: &PreviewStreams,
    id: u32,
    local_files: bool,
) -> Res<PreviewOpen> {
    let target = st
        .session(Some("upload"))?
        .lock()
        .await
        .preview_target(id)
        .ok_or_else(|| "item_not_found".to_string())?;
    let (source, size, name): (Arc<dyn ByteSource>, u64, String) = match target {
        PreviewTarget::Local(path) => {
            let meta = std::fs::metadata(&path).map_err(|_| "remote_file_missing".to_string())?;
            if !meta.is_file() {
                return Err("remote_file_missing".into());
            }
            if local_files {
                return Ok(PreviewOpen::File { path });
            }
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            (Arc::new(LocalFileSource::new(path)), meta.len(), name)
        }
        PreviewTarget::Remote { origin, file } => {
            let source = app.open_preview(&origin, &file).await?;
            (source, file.size, file.name)
        }
    };
    let name = url_name(&name);
    let path = streams.add(source, size, &name);
    Ok(PreviewOpen::Stream { path, name })
}

/// The preview URLs, to mount on an HTTP server.
pub fn router(streams: Arc<PreviewStreams>) -> Router {
    Router::new()
        .route(ROUTE, get(serve).head(serve))
        .with_state(streams)
}

/// Serves the previews on `127.0.0.1` (desktop app). Started on first use.
#[derive(Default)]
pub struct PreviewServer {
    pub streams: Arc<PreviewStreams>,
    addr: tokio::sync::OnceCell<SocketAddr>,
}

impl PreviewServer {
    /// `http://127.0.0.1:<port>`, starting the server if needed.
    pub async fn base_url(&self) -> Res<String> {
        let addr = self
            .addr
            .get_or_try_init(|| async {
                let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
                    .await
                    .map_err(|e| format!("preview server: {e}"))?;
                let addr = listener
                    .local_addr()
                    .map_err(|e| format!("preview server: {e}"))?;
                let app = router(Arc::clone(&self.streams));
                tokio::spawn(async move {
                    if let Err(e) = axum::serve(listener, app).await {
                        tracing::warn!(error = %e, "preview server stopped");
                    }
                });
                Ok::<_, String>(addr)
            })
            .await?;
        Ok(format!("http://{addr}"))
    }
}

/// A file name safe in a URL path: letters, digits and `.-_`, the rest
/// as `_` (it only gives the player a hint of the format).
fn url_name(name: &str) -> String {
    let clean: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .take(120)
        .collect();
    let clean = clean.trim_start_matches('.').to_string();
    if clean.is_empty() {
        "video".into()
    } else {
        clean
    }
}

fn content_type(name: &str) -> &'static str {
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "mkv" => "video/x-matroska",
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "avi" => "video/x-msvideo",
        "ts" | "m2ts" | "mts" => "video/mp2t",
        "mov" => "video/quicktime",
        "wmv" => "video/x-ms-wmv",
        "mpg" | "mpeg" => "video/mpeg",
        _ => "application/octet-stream",
    }
}

/// The requested range `[start, end]` (inclusive) of a file of `size`
/// bytes: `None` without a `Range` header, `Err` when it cannot be met.
fn requested_range(headers: &HeaderMap, size: u64) -> Option<Result<(u64, u64), ()>> {
    let value = headers.get(header::RANGE)?.to_str().ok()?;
    let spec = value.trim().strip_prefix("bytes=")?;
    // one range only: players never ask for several
    if spec.contains(',') {
        return None;
    }
    let (a, b) = spec.split_once('-')?;
    let (a, b) = (a.trim(), b.trim());
    let range = if a.is_empty() {
        let n: u64 = b.parse().ok()?;
        if n == 0 || size == 0 {
            return Some(Err(()));
        }
        (size.saturating_sub(n), size - 1)
    } else {
        let start: u64 = a.parse().ok()?;
        let end = if b.is_empty() {
            size.saturating_sub(1)
        } else {
            b.parse::<u64>().ok()?.min(size.saturating_sub(1))
        };
        if start >= size || end < start {
            return Some(Err(()));
        }
        (start, end)
    };
    Some(Ok(range))
}

async fn serve(
    State(streams): State<Arc<PreviewStreams>>,
    Path((token, _name)): Path<(String, String)>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let Some((source, size, name)) = streams.get(&token) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let (status, start, end) = match requested_range(&headers, size) {
        None => (StatusCode::OK, 0, size.saturating_sub(1)),
        Some(Ok((start, end))) => (StatusCode::PARTIAL_CONTENT, start, end),
        Some(Err(())) => {
            return (
                StatusCode::RANGE_NOT_SATISFIABLE,
                [(header::CONTENT_RANGE, format!("bytes */{size}"))],
            )
                .into_response();
        }
    };
    let len = if size == 0 { 0 } else { end - start + 1 };
    let mut builder = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, content_type(&name))
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_LENGTH, len)
        .header(header::CACHE_CONTROL, "no-store")
        .header(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("default-src 'none'; media-src 'self'"),
        );
    if status == StatusCode::PARTIAL_CONTENT {
        builder = builder.header(header::CONTENT_RANGE, format!("bytes {start}-{end}/{size}"));
    }
    if method == Method::HEAD || len == 0 {
        return builder
            .body(Body::empty())
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    }
    let opened = match source.open_range(start, end + 1).await {
        Ok(o) => o,
        Err(e) => {
            tracing::warn!(error = %e, "preview could not open the file");
            return StatusCode::BAD_GATEWAY.into_response();
        }
    };
    if opened.start_offset > start {
        return StatusCode::BAD_GATEWAY.into_response();
    }
    let body = window(opened.stream, start - opened.start_offset, len);
    builder
        .body(Body::from_stream(body))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// `len` bytes of `stream` after skipping `skip` (a source that could not
/// start at the asked offset).
fn window(
    stream: futures::stream::BoxStream<'static, Result<Bytes, SourceError>>,
    skip: u64,
    len: u64,
) -> impl futures::Stream<Item = Result<Bytes, std::io::Error>> + Send + 'static {
    stream
        .scan((skip, len), |(skip, left), chunk| {
            let out = match chunk {
                Err(e) => Some(Err(std::io::Error::other(e.to_string()))),
                Ok(mut b) => {
                    if *left == 0 {
                        return futures::future::ready(None);
                    }
                    let drop = (*skip).min(b.len() as u64);
                    *skip -= drop;
                    b = b.slice(drop as usize..);
                    let keep = (*left).min(b.len() as u64);
                    *left -= keep;
                    b.truncate(keep as usize);
                    Some(Ok(b))
                }
            };
            futures::future::ready(out)
        })
        .filter(|r| futures::future::ready(!matches!(r, Ok(b) if b.is_empty())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::Request;
    use tower::ServiceExt;

    fn ranges(v: &str, size: u64) -> Option<Result<(u64, u64), ()>> {
        let mut h = HeaderMap::new();
        h.insert(header::RANGE, v.parse().unwrap());
        requested_range(&h, size)
    }

    #[test]
    fn parses_ranges() {
        assert_eq!(ranges("bytes=0-", 100), Some(Ok((0, 99))));
        assert_eq!(ranges("bytes=10-19", 100), Some(Ok((10, 19))));
        assert_eq!(ranges("bytes=90-500", 100), Some(Ok((90, 99))));
        assert_eq!(ranges("bytes=-10", 100), Some(Ok((90, 99))));
        assert_eq!(ranges("bytes=-500", 100), Some(Ok((0, 99))));
        assert_eq!(ranges("bytes=100-", 100), Some(Err(())));
        assert_eq!(ranges("bytes=20-10", 100), Some(Err(())));
        assert_eq!(ranges("bytes=0-1,5-6", 100), None);
        assert_eq!(ranges("items=0-1", 100), None);
    }

    #[test]
    fn names_are_safe_in_urls() {
        assert_eq!(url_name("Dark S01E01 (2017).mkv"), "Dark_S01E01__2017_.mkv");
        assert_eq!(url_name("../../etc/passwd"), "_.._etc_passwd");
        assert_eq!(url_name(""), "video");
        assert_eq!(content_type("a.MKV"), "video/x-matroska");
        assert_eq!(content_type("noext"), "application/octet-stream");
    }

    async fn get(app: Router, uri: &str, range: Option<&str>) -> (StatusCode, HeaderMap, Vec<u8>) {
        let mut req = Request::get(uri);
        if let Some(r) = range {
            req = req.header(header::RANGE, r);
        }
        let res = app.oneshot(req.body(Body::empty()).unwrap()).await.unwrap();
        let (parts, body) = res.into_parts();
        let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
        (parts.status, parts.headers, bytes.to_vec())
    }

    #[tokio::test]
    async fn serves_ranges_of_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("film.mkv");
        let data: Vec<u8> = (0..=255u8).cycle().take(5000).collect();
        std::fs::write(&path, &data).unwrap();
        let streams = Arc::new(PreviewStreams::default());
        let url = streams.add(Arc::new(LocalFileSource::new(&path)), 5000, "film.mkv");
        assert!(url.ends_with("/film.mkv"));
        let app = router(Arc::clone(&streams));

        let (status, headers, body) = get(app.clone(), &url, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers[header::CONTENT_TYPE], "video/x-matroska");
        assert_eq!(headers[header::ACCEPT_RANGES], "bytes");
        assert_eq!(body, data);

        let (status, headers, body) = get(app.clone(), &url, Some("bytes=1000-1999")).await;
        assert_eq!(status, StatusCode::PARTIAL_CONTENT);
        assert_eq!(headers[header::CONTENT_RANGE], "bytes 1000-1999/5000");
        assert_eq!(body, data[1000..2000]);

        let (status, _, body) = get(app.clone(), &url, Some("bytes=-16")).await;
        assert_eq!(status, StatusCode::PARTIAL_CONTENT);
        assert_eq!(body, data[4984..]);

        let (status, _, _) = get(app.clone(), &url, Some("bytes=6000-")).await;
        assert_eq!(status, StatusCode::RANGE_NOT_SATISFIABLE);

        let (status, _, _) = get(app, "/preview/wrong/film.mkv", None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn the_local_server_answers_on_loopback() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clip.mp4");
        let data: Vec<u8> = (0..=255u8).cycle().take(3000).collect();
        std::fs::write(&path, &data).unwrap();
        let server = PreviewServer::default();
        let base = server.base_url().await.unwrap();
        assert!(base.starts_with("http://127.0.0.1:"), "{base}");
        // started once
        assert_eq!(server.base_url().await.unwrap(), base);
        let url = server
            .streams
            .add(Arc::new(LocalFileSource::new(&path)), 3000, "clip.mp4");
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let host = base.trim_start_matches("http://");
        let mut tcp = tokio::net::TcpStream::connect(host).await.unwrap();
        let request = format!(
            "GET {url} HTTP/1.1\r\nHost: {host}\r\nRange: bytes=2000-\r\nConnection: close\r\n\r\n"
        );
        tcp.write_all(request.as_bytes()).await.unwrap();
        let mut response = Vec::new();
        tcp.read_to_end(&mut response).await.unwrap();
        assert!(response.starts_with(b"HTTP/1.1 206"));
        assert!(response.ends_with(&data[2000..]));
        let head = response.len() - 1000;
        assert!(response[..head].ends_with(b"\r\n\r\n"));
    }

    #[test]
    fn keeps_a_bounded_number_of_streams() {
        let streams = PreviewStreams::default();
        let source: Arc<dyn ByteSource> = Arc::new(LocalFileSource::new("/nonexistent"));
        let first = streams.add(Arc::clone(&source), 1, "a.mkv");
        for _ in 0..MAX_STREAMS {
            streams.add(Arc::clone(&source), 1, "b.mkv");
        }
        let token = first.split('/').nth(2).unwrap();
        assert!(streams.get(token).is_none());
        assert_eq!(streams.streams.lock().unwrap().len(), MAX_STREAMS);
    }

    /// A source that cannot seek: it always starts at 0.
    struct FromStart(Vec<u8>);

    #[async_trait::async_trait]
    impl ByteSource for FromStart {
        async fn open(&self, _offset: u64) -> Result<reborn_providers::OpenedStream, SourceError> {
            let chunks: Vec<Result<Bytes, SourceError>> = self
                .0
                .chunks(7)
                .map(|c| Ok(Bytes::copy_from_slice(c)))
                .collect();
            Ok(reborn_providers::OpenedStream {
                stream: futures::stream::iter(chunks).boxed(),
                start_offset: 0,
                validators: Default::default(),
                range_supported: false,
                name_hints: Default::default(),
            })
        }
    }

    #[tokio::test]
    async fn skips_to_the_range_when_the_source_cannot_seek() {
        let data: Vec<u8> = (0..100u8).collect();
        let streams = Arc::new(PreviewStreams::default());
        let url = streams.add(Arc::new(FromStart(data.clone())), 100, "x.mp4");
        let (status, _, body) = get(router(streams), &url, Some("bytes=33-61")).await;
        assert_eq!(status, StatusCode::PARTIAL_CONTENT);
        assert_eq!(body, data[33..62]);
    }
}

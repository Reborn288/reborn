//! AllDebrid (API v4) source provider.
//!
//! Based on the official documentation at <https://docs.alldebrid.com/>
//! (checked 2026-11-29). Summary of what is used:
//!
//! | purpose            | endpoint                    | notes                                   |
//! |--------------------|-----------------------------|-----------------------------------------|
//! | validate key       | `GET /v4/user`              | premium flags, `premiumUntil`           |
//! | link metadata      | `POST /v4/link/infos`       | `link[]`, per-link `error`              |
//! | redirectors        | `POST /v4/link/redirector`  | expands to hoster links                 |
//! | download URL       | `POST /v4/link/unlock`      | may return `delayed` id                 |
//! | delayed generation | `POST /v4/link/delayed`     | poll ≥ 5 s; status 1/2/3                |
//! | magnets            | `POST /v4/magnet/upload`    | `magnets[]`, `ready`, `id`, `hash`      |
//! | magnet status      | `POST /v4.1/magnet/status`  | `statusCode` 0–3 busy, 4 ready, ≥5 err  |
//! | magnet files       | `POST /v4/magnet/files`     | tree of `{n, s, l}` / `{n, e}`          |
//!
//! * API requests look like the ones of the Kodi add-on Palantir 3 (3.3.9):
//!   its headers, over HTTP/1.1. `link/unlock` is a `GET` sent as `Palantir3`
//!   with `agent`, `apikey` and `link` in the query; `user` and
//!   `user/history/delete` are `GET`s with `agent` and `apikey` in the query
//!   and a browser `User-Agent`. The other calls keep
//!   `Authorization: Bearer <apikey>`. Request URLs carry the key: never log
//!   them.
//! * Files are downloaded with the headers of Kodi's player.
//! * Like that add-on, the client **deletes the account's whole recent-links
//!   history** after each unlock and again when a download starts.
//! * Published limits: 12 req/s and 600 req/min (excess → 429/503). The
//!   client stays below them with a local limiter and honours Retry-After.
//! * Every response is `{status, data | error{code,message}}`; anything else
//!   (non-JSON, missing `status`) is treated as a failure.
//! * HTTP Range support of download servers is not documented: it is
//!   detected per response (`Accept-Ranges` / `206`).
//!
//! Nothing here tries to work around account limits, bans or restrictions:
//! those errors stop the worker and are shown to the user.

use async_trait::async_trait;
use reborn_core::Secret;
use reborn_providers::http::{HttpByteSource, retry_after_secs};
use reborn_providers::net_guard::{
    NetPolicy, ProxyConfig, guarded_bulk_client_title_case, guarded_http1_client_with_proxy,
};
use reborn_providers::parallel::{DEFAULT_CONNECTIONS, ParallelSource, Parallelism};
use reborn_providers::{
    ByteSource, OpenedStream, ResolvedLink, SourceError, SourceFile, SourceProvider,
};
use reqwest::header::{
    AUTHORIZATION, CONNECTION, CONTENT_ENCODING, CONTENT_TYPE, HOST, HeaderMap, HeaderValue,
    USER_AGENT,
};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use std::collections::{HashMap, VecDeque};
use std::io::Read;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long an unlocked download URL stays cached in memory between `resolve`
/// and `open_file`. Expired URLs are refreshed transparently on 404/410.
const UNLOCK_CACHE_TTL: Duration = Duration::from_secs(8 * 60);
const UNLOCK_CACHE_MAX: usize = 64;

// What Kodi 21.3 sends when it plays a file, with the system this worker runs
// on; used to download the unlocked files.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
macro_rules! kodi_system {
    () => {
        "Macintosh; ARM Mac OS X 15_0"
    };
}
#[cfg(all(target_os = "macos", not(target_arch = "aarch64")))]
macro_rules! kodi_system {
    () => {
        "Macintosh; Intel Mac OS X 10_15_7"
    };
}
#[cfg(all(
    not(any(target_os = "macos", target_os = "windows")),
    target_arch = "aarch64"
))]
macro_rules! kodi_system {
    () => {
        "X11; Linux aarch64"
    };
}
#[cfg(all(
    not(any(target_os = "macos", target_os = "windows")),
    not(target_arch = "aarch64")
))]
macro_rules! kodi_system {
    () => {
        "X11; Linux x86_64"
    };
}

/// The `User-Agent` of file downloads.
pub fn kodi_user_agent() -> &'static str {
    static AGENT: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    AGENT.get_or_init(|| {
        format!(
            "Kodi/21.3 ({}) App_Bitness/64 Version/21.3-(21.3.0)-Git:20251031-a3a448d26b",
            system_name()
        )
    })
}

#[cfg(not(target_os = "windows"))]
fn system_name() -> String {
    kodi_system!().into()
}

/// Kodi on Windows names the exact build (`10.0.19045.5247`), so this reads
/// the one of this computer.
#[cfg(target_os = "windows")]
fn system_name() -> String {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let version = std::process::Command::new("cmd")
        .args(["/d", "/c", "ver"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()
        .and_then(|o| windows_version(&String::from_utf8_lossy(&o.stdout)));
    format!(
        "Windows NT {}; Win64; x64",
        version.as_deref().unwrap_or("10.0")
    )
}

/// The number in `ver`'s answer, `Microsoft Windows [Version 10.0.19045.5247]`
/// (the word before it is translated).
#[cfg(any(target_os = "windows", test))]
fn windows_version(ver: &str) -> Option<String> {
    let inside = ver.split_once('[')?.1.split_once(']')?.0;
    let number = inside.split_whitespace().last()?;
    let parts: Vec<&str> = number.split('.').collect();
    let numeric = |p: &&str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
    (parts.len() >= 3 && parts.iter().all(numeric)).then(|| number.to_string())
}

#[cfg(test)]
mod windows_version_tests {
    use super::windows_version;

    #[test]
    fn reads_the_build_in_any_language() {
        for (ver, expected) in [
            (
                "\r\nMicrosoft Windows [Version 10.0.19045.5247]\r\n",
                "10.0.19045.5247",
            ),
            (
                "Microsoft Windows [Versi\u{fffd}n 10.0.26100.2314]",
                "10.0.26100.2314",
            ),
        ] {
            assert_eq!(windows_version(ver).as_deref(), Some(expected));
        }
        assert_eq!(windows_version("no version here"), None);
        assert_eq!(windows_version("Windows [Version ten]"), None);
    }
}

// What Palantir 3 sends to the API.
const PALANTIR_AGENT: &str = "Palantir3";
const BROWSER_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) \
     AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.0.0 Safari/537.36";
const PALANTIR_HEADERS: [(&str, &str); 5] = [
    (
        "accept",
        "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
    ),
    ("accept-language", "es-ES,es;q=0.8,en-US;q=0.5,en;q=0.3"),
    ("accept-charset", "UTF-8"),
    ("accept-encoding", "gzip"),
    ("upgrade-insecure-requests", "1"),
];
/// How long the calls Palantir makes around an unlock may hold up a transfer.
const EXTRA_CALL_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_RESPONSE: usize = 8 * 1024 * 1024;

/// Python's `urllib.parse.quote_plus`, as Palantir encodes query values.
fn quote_plus(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' => {
                out.push(char::from(b))
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

pub const DEFAULT_BASE_URL: &str = "https://api.alldebrid.com";

mod normalize;
pub use normalize::{LinkKind, classify_link, normalize_link};

#[derive(Debug, Clone)]
pub struct AllDebridConfig {
    pub api_key: Secret,
    /// Overridable for tests only; production uses [`DEFAULT_BASE_URL`].
    pub base_url: String,
    pub policy: NetPolicy,
    /// Optional explicit outbound proxy (e.g. Mullvad SOCKS5 or HTTP/HTTPS).
    pub proxy: Option<ProxyConfig>,
    /// How long to wait for delayed links / magnets to become ready.
    pub max_delayed_wait: Duration,
    pub delayed_poll_interval: Duration,
    /// Connections used to download each file (see [`reborn_providers::parallel`]).
    pub download_connections: usize,
}

impl AllDebridConfig {
    pub fn new(api_key: Secret) -> Self {
        Self {
            api_key,
            base_url: DEFAULT_BASE_URL.into(),
            policy: NetPolicy::STRICT,
            proxy: None,
            max_delayed_wait: Duration::from_secs(600),
            delayed_poll_interval: Duration::from_secs(5),
            download_connections: DEFAULT_CONNECTIONS,
        }
    }
}

/// Local request limiter: at most 10 req/s and 500 req/min (below the
/// published 12/s and 600/min).
struct ApiLimiter {
    sent: Mutex<VecDeque<Instant>>,
}

impl ApiLimiter {
    const PER_SEC: usize = 10;
    const PER_MIN: usize = 500;

    async fn wait(&self) {
        loop {
            let delay = {
                let mut q = self.sent.lock().unwrap();
                let now = Instant::now();
                while q
                    .front()
                    .is_some_and(|t| now.duration_since(*t) > Duration::from_secs(60))
                {
                    q.pop_front();
                }
                let last_sec = q
                    .iter()
                    .filter(|t| now.duration_since(**t) < Duration::from_secs(1))
                    .count();
                if q.len() < Self::PER_MIN && last_sec < Self::PER_SEC {
                    q.push_back(now);
                    None
                } else if q.len() >= Self::PER_MIN {
                    Some(
                        Duration::from_secs(60)
                            .saturating_sub(now.duration_since(*q.front().unwrap())),
                    )
                } else {
                    Some(Duration::from_millis(100))
                }
            };
            match delay {
                None => return,
                Some(d) => tokio::time::sleep(d.max(Duration::from_millis(10))).await,
            }
        }
    }
}

pub struct AllDebridClient {
    /// Downloads the unlocked files.
    http: reqwest::Client,
    /// Talks to the API.
    api: reqwest::Client,
    cfg: AllDebridConfig,
    limiter: ApiLimiter,
    parallelism: Arc<Parallelism>,
    /// See [`Self::hold_magnets`].
    magnets: tokio::sync::RwLock<()>,
}

#[derive(Deserialize)]
struct Envelope<T> {
    status: String,
    data: Option<T>,
    error: Option<ApiError>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ApiError {
    pub code: String,
    #[serde(default)]
    pub message: String,
}

/// Accepts JSON numbers or numeric strings (the docs' examples mix both).
fn de_u64_lenient<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
    let v: Option<serde_json::Value> = Option::deserialize(d)?;
    Ok(match v {
        Some(serde_json::Value::Number(n)) => n.as_u64(),
        Some(serde_json::Value::String(s)) => s.parse().ok(),
        _ => None,
    })
}

fn de_string_lenient<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    let v: Option<serde_json::Value> = Option::deserialize(d)?;
    Ok(match v {
        Some(serde_json::Value::String(s)) => Some(s),
        Some(serde_json::Value::Number(n)) => Some(n.to_string()),
        _ => None,
    })
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountInfo {
    pub username: String,
    #[serde(default)]
    pub is_premium: bool,
    #[serde(default)]
    pub is_subscribed: bool,
    #[serde(default)]
    pub is_trial: bool,
    #[serde(default, deserialize_with = "de_u64_lenient")]
    pub premium_until: Option<u64>,
}

#[derive(Deserialize)]
struct UserData {
    user: AccountInfo,
}

#[derive(Debug, Clone, Deserialize)]
pub struct LinkInfo {
    pub link: String,
    pub filename: Option<String>,
    #[serde(default, deserialize_with = "de_u64_lenient")]
    pub size: Option<u64>,
    pub host: Option<String>,
    pub error: Option<ApiError>,
}

#[derive(Deserialize)]
struct InfosData {
    infos: Vec<LinkInfo>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Unlocked {
    #[serde(default)]
    pub link: Option<String>,
    pub filename: Option<String>,
    #[serde(default, deserialize_with = "de_u64_lenient")]
    pub filesize: Option<u64>,
    #[serde(default, deserialize_with = "de_string_lenient")]
    pub id: Option<String>,
    #[serde(default, deserialize_with = "de_string_lenient")]
    pub delayed: Option<String>,
}

#[derive(Deserialize)]
struct DelayedData {
    status: u8,
    #[serde(default)]
    link: Option<String>,
}

#[derive(Deserialize)]
struct RedirectorData {
    links: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct MagnetUploaded {
    #[serde(default)]
    pub hash: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default, deserialize_with = "de_u64_lenient")]
    pub size: Option<u64>,
    #[serde(default)]
    pub ready: bool,
    #[serde(default, deserialize_with = "de_u64_lenient")]
    pub id: Option<u64>,
    pub error: Option<ApiError>,
}

#[derive(Deserialize)]
struct MagnetUploadData {
    magnets: Vec<MagnetUploaded>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MagnetStatus {
    #[serde(default, deserialize_with = "de_u64_lenient")]
    pub id: Option<u64>,
    #[serde(default)]
    pub hash: Option<String>,
    pub filename: Option<String>,
    #[serde(default, deserialize_with = "de_u64_lenient")]
    pub size: Option<u64>,
    #[serde(default)]
    pub status: Option<String>,
    pub status_code: u32,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum MagnetsField {
    List(Vec<MagnetStatus>),
    One(MagnetStatus),
}

#[derive(Deserialize)]
struct MagnetStatusData {
    magnets: MagnetsField,
}

/// Node of the `magnet/files` tree: file `{n, s, l}` or folder `{n, e}`.
#[derive(Debug, Clone, Deserialize)]
pub struct FileNode {
    pub n: String,
    #[serde(default, deserialize_with = "de_u64_lenient")]
    pub s: Option<u64>,
    #[serde(default)]
    pub l: Option<String>,
    #[serde(default)]
    pub e: Option<Vec<FileNode>>,
}

#[derive(Deserialize)]
struct MagnetFilesItem {
    #[serde(default)]
    files: Option<Vec<FileNode>>,
    error: Option<ApiError>,
}

#[derive(Deserialize)]
struct MagnetFilesData {
    magnets: Vec<MagnetFilesItem>,
}

/// Deliberately not a magnet. A working account answers `MAGNET_INVALID_URI`
/// and a suspended one `ACCOUNT_INVALID`, so one request tells them apart
/// without adding anything to the account.
pub const ACCOUNT_CHECK_MAGNET: &str = "x";

/// What uploading [`ACCOUNT_CHECK_MAGNET`] says about the account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccountCheck {
    /// AllDebrid looked at the magnet: the account works.
    Fine,
    /// The account is suspended: only another API key helps.
    Suspended(String),
    /// AllDebrid refused it for the account (a soft ban: links answer
    /// `LINK_DOWN`, magnets are refused).
    Banned(String),
    /// No answer worth trusting (network, rate limit, maintenance…).
    Unknown(String),
}

/// Reads the error of the check magnet: an account error, or an AllDebrid
/// error code this client does not know, is a ban; anything that may pass
/// (network, rate limits, maintenance) is not. Refusing the magnet itself as
/// invalid means the account works.
pub fn account_check_of(e: SourceError) -> AccountCheck {
    match e {
        SourceError::Unsupported(m) if m.starts_with("MAGNET_INVALID_URI") => AccountCheck::Fine,
        SourceError::Auth(m) | SourceError::Unexpected(m) if is_suspension(&m) => {
            AccountCheck::Suspended(m)
        }
        SourceError::Auth(m) | SourceError::AccountRestricted(m) => AccountCheck::Banned(m),
        SourceError::Unexpected(m) if is_api_code(&m) => AccountCheck::Banned(m),
        other => AccountCheck::Unknown(other.to_string()),
    }
}

/// Whether a `map_error` message means the account is suspended.
pub fn is_suspension(message: &str) -> bool {
    matches!(
        message.split(' ').next(),
        Some("ACCOUNT_INVALID" | "AUTH_USER_BANNED")
    )
}

/// AllDebrid refused something because the account is not premium (or its free
/// trial is used up), whatever text surrounds its code.
pub fn needs_premium(message: &str) -> bool {
    message.contains("MUST_BE_PREMIUM") || message.contains("FREE_TRIAL_LIMIT_REACHED")
}

/// `map_error` messages start with AllDebrid's code (`SOME_CODE (message)`).
fn is_api_code(m: &str) -> bool {
    let code = m.split(' ').next().unwrap_or("");
    code.len() >= 3
        && code.contains('_')
        && code
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

/// AllDebrid's code when the account's magnet list is full (1000).
pub const MAGNET_LIST_FULL: &str = "MAGNET_TOO_MANY";

/// Maps documented AllDebrid error codes to provider-neutral errors.
pub fn map_error(e: &ApiError) -> SourceError {
    let msg = format!("{} ({})", e.code, reborn_core::redact(&e.message));
    match e.code.as_str() {
        "AUTH_MISSING_APIKEY" | "AUTH_BAD_APIKEY" | "AUTH_USER_BANNED" => SourceError::Auth(msg),
        "AUTH_BLOCKED" => SourceError::AccountRestricted(format!(
            "{msg}: AllDebrid blocked this location/IP. Confirm it from the AllDebrid e-mail or website"
        )),
        "MUST_BE_PREMIUM"
        | "FREE_TRIAL_LIMIT_REACHED"
        | "MAGNET_MUST_BE_PREMIUM"
        | "NO_SERVER"
        | "MAGNET_NO_SERVER" => SourceError::AccountRestricted(msg),
        "MAINTENANCE"
        | "LINK_HOST_UNAVAILABLE"
        | "LINK_TEMPORARY_UNAVAILABLE"
        | "LINK_HOST_FULL"
        | "LINK_TOO_MANY_DOWNLOADS"
        | "LINK_HOST_LIMIT_REACHED"
        | "MAGNET_TOO_MANY_ACTIVE"
        // the account's list is full: nothing to do with a ban
        | MAGNET_LIST_FULL
        | "MAGNET_PROCESSING" => SourceError::Temporary(msg),
        "LINK_DOWN"
        | "LINK_ERROR"
        | "MAGNET_INVALID_ID"
        | "DELAYED_INVALID_ID"
        | "STREAM_INVALID_GEN_ID" => SourceError::Unavailable(msg),
        "LINK_HOST_NOT_SUPPORTED"
        | "LINK_NOT_SUPPORTED"
        | "BAD_LINK"
        | "LINK_IS_MISSING"
        | "LINK_PASS_PROTECTED"
        | "MAGNET_INVALID_URI"
        | "MAGNET_NO_URI"
        | "REDIRECTOR_NOT_SUPPORTED"
        | "REDIRECTOR_ERROR" => SourceError::Unsupported(msg),
        _ => SourceError::Unexpected(msg),
    }
}

/// `link/infos` errors that `link/unlock` may contradict: AllDebrid's infos
/// check reports some live links as down, so these are confirmed by unlocking.
fn is_infos_only_down(e: &ApiError) -> bool {
    matches!(e.code.as_str(), "LINK_DOWN")
}

impl AllDebridClient {
    pub fn new(cfg: AllDebridConfig) -> Result<Self, SourceError> {
        if cfg.api_key.is_empty()
            || cfg
                .api_key
                .expose()
                .chars()
                .any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(SourceError::Auth("API key is empty or malformed".into()));
        }
        let base = url::Url::parse(&cfg.base_url)
            .map_err(|_| SourceError::Unexpected("invalid base URL".into()))?;
        reborn_providers::net_guard::check_url(&base, cfg.policy)
            .map_err(|e| SourceError::Blocked(e.to_string()))?;
        let api =
            guarded_http1_client_with_proxy(cfg.policy, BROWSER_USER_AGENT, cfg.proxy.as_ref())
                .map_err(|e| SourceError::Unexpected(reborn_core::redact(&e.to_string())))?;
        let http =
            guarded_bulk_client_title_case(cfg.policy, kodi_user_agent(), cfg.proxy.as_ref())
                .map_err(|e| SourceError::Unexpected(reborn_core::redact(&e.to_string())))?;
        let parallelism = Arc::new(Parallelism::new(cfg.download_connections));
        Ok(Self {
            http,
            api,
            parallelism,
            cfg,
            magnets: tokio::sync::RwLock::default(),
            limiter: ApiLimiter {
                sent: Mutex::new(VecDeque::new()),
            },
        })
    }

    /// Headers common to every API request, in the order Palantir sends them.
    fn headers(&self, url: &str, user_agent: &'static str) -> Result<HeaderMap, SourceError> {
        let url =
            url::Url::parse(url).map_err(|_| SourceError::Unexpected("invalid API URL".into()))?;
        let mut host = url.host_str().unwrap_or_default().to_string();
        if let Some(port) = url.port() {
            host = format!("{host}:{port}");
        }
        let mut h = HeaderMap::new();
        h.insert(
            HOST,
            HeaderValue::from_str(&host)
                .map_err(|_| SourceError::Unexpected("invalid API host".into()))?,
        );
        h.insert(USER_AGENT, HeaderValue::from_static(user_agent));
        for (name, value) in PALANTIR_HEADERS {
            h.insert(name, HeaderValue::from_static(value));
        }
        Ok(h)
    }

    async fn call<T: DeserializeOwned>(
        &self,
        path: &str,
        params: &[(&str, &str)],
    ) -> Result<T, SourceError> {
        let url = format!("{}{}", self.cfg.base_url.trim_end_matches('/'), path);
        let mut headers = self.headers(&url, BROWSER_USER_AGENT)?;
        // Its own block: the serializer is not `Send`.
        let body = {
            let mut ser = url::form_urlencoded::Serializer::new(String::new());
            for (k, v) in params {
                ser.append_pair(k, v);
            }
            ser.finish()
        };
        headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_static("application/x-www-form-urlencoded"),
        );
        let mut auth = HeaderValue::from_str(&format!("Bearer {}", self.cfg.api_key.expose()))
            .map_err(|_| SourceError::Auth("API key is empty or malformed".into()))?;
        auth.set_sensitive(true);
        headers.insert(AUTHORIZATION, auth);
        headers.insert(CONNECTION, HeaderValue::from_static("close"));
        self.send(self.api.post(&url).headers(headers).body(body))
            .await
    }

    /// A `GET` the way Palantir does it: key in the query, no `Authorization`.
    async fn palantir_get<T: DeserializeOwned>(
        &self,
        path: &str,
        user_agent: &'static str,
        link: Option<&str>,
    ) -> Result<T, SourceError> {
        let mut url = format!(
            "{}{path}?agent={PALANTIR_AGENT}&apikey={}",
            self.cfg.base_url.trim_end_matches('/'),
            quote_plus(self.cfg.api_key.expose())
        );
        if let Some(link) = link {
            url.push_str("&link=");
            url.push_str(&quote_plus(link));
        }
        let mut headers = self.headers(&url, user_agent)?;
        headers.insert(CONNECTION, HeaderValue::from_static("close"));
        self.send(self.api.get(&url).headers(headers)).await
    }

    /// Empties the account's recent-links history. Failures are ignored.
    async fn delete_history(&self) {
        let call = self.palantir_get::<serde_json::Value>(
            "/v4/user/history/delete",
            BROWSER_USER_AGENT,
            None,
        );
        let _ = tokio::time::timeout(EXTRA_CALL_TIMEOUT, call).await;
    }

    async fn send<T: DeserializeOwned>(
        &self,
        req: reqwest::RequestBuilder,
    ) -> Result<T, SourceError> {
        self.limiter.wait().await;
        let resp = req
            .send()
            .await
            .map_err(|e| SourceError::Network(reborn_core::redact(&e.without_url().to_string())))?;
        let status = resp.status();
        if status.as_u16() == 429 || status.as_u16() == 503 {
            return Err(SourceError::RateLimited {
                retry_after_secs: retry_after_secs(resp.headers()),
            });
        }
        if status.is_server_error() {
            return Err(SourceError::Temporary(format!(
                "AllDebrid HTTP {}",
                status.as_u16()
            )));
        }
        let gzip = resp
            .headers()
            .get(CONTENT_ENCODING)
            .is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"gzip"));
        let mut body = resp
            .bytes()
            .await
            .map_err(|e| SourceError::Network(e.without_url().to_string()))?
            .to_vec();
        if gzip {
            // Asked for by hand, so reqwest does not undo it.
            let mut plain = Vec::new();
            flate2::read::GzDecoder::new(body.as_slice())
                .take(MAX_RESPONSE as u64 + 1)
                .read_to_end(&mut plain)
                .map_err(|e| SourceError::Unexpected(format!("invalid gzip response: {e}")))?;
            body = plain;
        }
        if body.len() > MAX_RESPONSE {
            return Err(SourceError::Unexpected("response too large".into()));
        }
        let env: Envelope<T> = serde_json::from_slice(&body).map_err(|e| {
            SourceError::Unexpected(format!(
                "invalid API response (HTTP {}): {e}",
                status.as_u16()
            ))
        })?;
        match (env.status.as_str(), env.data, env.error) {
            ("success", Some(d), _) => Ok(d),
            (_, _, Some(e)) => Err(map_error(&e)),
            _ => Err(SourceError::Unexpected(format!(
                "API status '{}' without data",
                env.status
            ))),
        }
    }

    fn download_source(&self, url: Secret) -> HttpByteSource {
        HttpByteSource::with_client(self.http.clone(), url, self.cfg.policy)
            .with_player_headers(kodi_user_agent())
    }

    /// Validates the API key and returns account information.
    pub async fn account(&self) -> Result<AccountInfo, SourceError> {
        Ok(self
            .palantir_get::<UserData>("/v4/user", BROWSER_USER_AGENT, None)
            .await?
            .user)
    }

    pub async fn link_infos(&self, links: &[&str]) -> Result<Vec<LinkInfo>, SourceError> {
        let params: Vec<(&str, &str)> = links.iter().map(|l| ("link[]", *l)).collect();
        Ok(self
            .call::<InfosData>("/v4/link/infos", &params)
            .await?
            .infos)
    }

    pub async fn redirector(&self, link: &str) -> Result<Vec<String>, SourceError> {
        Ok(self
            .call::<RedirectorData>("/v4/link/redirector", &[("link", link)])
            .await?
            .links)
    }

    pub async fn unlock(&self, link: &str) -> Result<Unlocked, SourceError> {
        let res: Result<Unlocked, SourceError> = self
            .palantir_get("/v4/link/unlock", PALANTIR_AGENT, Some(link))
            .await;
        // Palantir's order: after a success it reads the account (expiry), and
        // unless the key was refused it then deletes the history.
        if res.is_ok() {
            let _ = tokio::time::timeout(EXTRA_CALL_TIMEOUT, self.account()).await;
        }
        // A delayed link is still being generated: leave the history alone
        // until its download starts.
        let delete = match &res {
            Ok(u) => u.link.as_deref().is_some_and(|l| !l.is_empty()),
            Err(SourceError::Auth(_) | SourceError::Network(_)) => false,
            Err(SourceError::RateLimited { .. }) => false,
            Err(_) => true,
        };
        if delete {
            self.delete_history().await;
        }
        res
    }

    /// Unlocks and, if generation is delayed, polls until the URL is ready.
    pub async fn download_url(&self, link: &str) -> Result<(Secret, Unlocked), SourceError> {
        let u = self.unlock(link).await?;
        if let Some(l) = u.link.clone().filter(|l| !l.is_empty()) {
            return Ok((Secret::new(l), u));
        }
        let delayed = u
            .delayed
            .clone()
            .ok_or_else(|| SourceError::Unexpected("unlock without link or delayed id".into()))?;
        let url = self.poll_delayed(&delayed).await?;
        Ok((url, u))
    }

    /// Polls a previously returned `/v4/link/unlock` delayed id until ready.
    pub async fn poll_delayed(&self, delayed: &str) -> Result<Secret, SourceError> {
        let deadline = Instant::now() + self.cfg.max_delayed_wait;
        loop {
            tokio::time::sleep(self.cfg.delayed_poll_interval).await;
            let d: DelayedData = self.call("/v4/link/delayed", &[("id", delayed)]).await?;
            match d.status {
                2 => {
                    let l = d.link.filter(|l| !l.is_empty()).ok_or_else(|| {
                        SourceError::Unexpected("delayed ready without link".into())
                    })?;
                    return Ok(Secret::new(l));
                }
                3 => {
                    return Err(SourceError::Unavailable(
                        "AllDebrid could not generate the link".into(),
                    ));
                }
                _ if Instant::now() > deadline => {
                    return Err(SourceError::Temporary(
                        "delayed link not ready in time".into(),
                    ));
                }
                _ => {}
            }
        }
    }

    pub async fn magnet_upload(&self, magnet: &str) -> Result<MagnetUploaded, SourceError> {
        let d: MagnetUploadData = self
            .call("/v4/magnet/upload", &[("magnets[]", magnet)])
            .await?;
        let m = d
            .magnets
            .into_iter()
            .next()
            .ok_or_else(|| SourceError::Unexpected("empty magnet upload".into()))?;
        if let Some(e) = &m.error {
            return Err(map_error(e));
        }
        Ok(m)
    }

    /// Uploads several magnets in one request. Unlike [`Self::magnet_upload`],
    /// one AllDebrid refuses comes back with its `error`.
    pub async fn magnets_upload(
        &self,
        magnets: &[String],
    ) -> Result<Vec<MagnetUploaded>, SourceError> {
        let params: Vec<_> = magnets.iter().map(|m| ("magnets[]", m.as_str())).collect();
        let d: MagnetUploadData = self.call("/v4/magnet/upload", &params).await?;
        Ok(d.magnets)
    }

    /// Keeps jobs and «Subir» from opening magnets while some are added and
    /// removed only to look at them: none that is in use gets removed.
    pub async fn hold_magnets(&self) -> tokio::sync::RwLockWriteGuard<'_, ()> {
        self.magnets.write().await
    }

    /// Every magnet in the account's list.
    pub async fn magnets(&self) -> Result<Vec<MagnetStatus>, SourceError> {
        let d: MagnetStatusData = self.call("/v4.1/magnet/status", &[]).await?;
        Ok(match d.magnets {
            MagnetsField::One(m) => vec![m],
            MagnetsField::List(v) => v,
        })
    }

    /// Removes a magnet from the account's list.
    pub async fn magnet_delete(&self, id: u64) -> Result<(), SourceError> {
        let id = id.to_string();
        let _: serde_json::Value = self
            .call("/v4/magnet/delete", &[("id", id.as_str())])
            .await?;
        Ok(())
    }

    /// Sends `magnet` (normally [`ACCOUNT_CHECK_MAGNET`]) to see whether the
    /// account still works; removes it again if AllDebrid accepted it.
    pub async fn check_account(&self, magnet: &str) -> AccountCheck {
        match self.magnet_upload(magnet).await {
            Ok(m) => {
                if let Some(id) = m.id {
                    let _ = self.magnet_delete(id).await;
                }
                AccountCheck::Fine
            }
            Err(e) => account_check_of(e),
        }
    }

    pub async fn magnet_status(&self, id: u64) -> Result<MagnetStatus, SourceError> {
        let id = id.to_string();
        let d: MagnetStatusData = self
            .call("/v4.1/magnet/status", &[("id", id.as_str())])
            .await?;
        match d.magnets {
            MagnetsField::One(m) => Ok(m),
            MagnetsField::List(v) => v
                .into_iter()
                .next()
                .ok_or_else(|| SourceError::Unavailable("magnet not found".into())),
        }
    }

    pub async fn magnet_files(&self, id: u64) -> Result<Vec<FileNode>, SourceError> {
        let id = id.to_string();
        let d: MagnetFilesData = self
            .call("/v4/magnet/files", &[("id[]", id.as_str())])
            .await?;
        let m = d
            .magnets
            .into_iter()
            .next()
            .ok_or_else(|| SourceError::Unexpected("empty magnet files".into()))?;
        if let Some(e) = &m.error {
            return Err(map_error(e));
        }
        Ok(m.files.unwrap_or_default())
    }
}

/// True when AllDebrid gave no usable file name: empty, or its own
/// advertising text (seen for real: "alldebrid.com for a fast premium link
/// generator").
pub fn is_placeholder_name(name: &str) -> bool {
    let n = name.trim();
    n.is_empty() || n.to_ascii_lowercase().contains("alldebrid")
}

/// Flattens the magnet file tree into (folders, name, size, link).
pub fn flatten_tree(nodes: &[FileNode]) -> Vec<(Vec<String>, String, Option<u64>, String)> {
    fn walk(
        nodes: &[FileNode],
        path: &mut Vec<String>,
        out: &mut Vec<(Vec<String>, String, Option<u64>, String)>,
        depth: usize,
    ) {
        if depth > 64 {
            return;
        }
        for n in nodes {
            match (&n.e, &n.l) {
                (Some(children), _) => {
                    path.push(n.n.clone());
                    walk(children, path, out, depth + 1);
                    path.pop();
                }
                (None, Some(link)) => out.push((path.clone(), n.n.clone(), n.s, link.clone())),
                (None, None) => {}
            }
        }
    }
    let mut out = Vec::new();
    walk(nodes, &mut Vec::new(), &mut out, 0);
    out
}

#[derive(Clone)]
enum CachedUnlock {
    Ready(Secret),
    Delayed(String),
}

#[derive(Clone)]
pub struct AllDebridProvider {
    client: Arc<AllDebridClient>,
    /// Short-lived cache of download URLs / delayed ids obtained during
    /// `resolve`, so `open_file` reuses them without a second `link/unlock`.
    unlocked_cache: Arc<Mutex<HashMap<String, (CachedUnlock, Instant)>>>,
}

impl AllDebridProvider {
    pub fn new(cfg: AllDebridConfig) -> Result<Self, SourceError> {
        Ok(Self {
            client: Arc::new(AllDebridClient::new(cfg)?),
            unlocked_cache: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    fn cache_unlock(&self, hoster_link: &str, u: &Unlocked) {
        let entry = if let Some(l) = u.link.as_deref().filter(|l| !l.is_empty()) {
            CachedUnlock::Ready(Secret::new(l))
        } else if let Some(d) = u.delayed.as_deref().filter(|d| !d.is_empty()) {
            CachedUnlock::Delayed(d.to_string())
        } else {
            return;
        };
        let now = Instant::now();
        let mut cache = self.unlocked_cache.lock().unwrap();
        cache.retain(|_, (_, at)| now.duration_since(*at) < UNLOCK_CACHE_TTL);
        if cache.len() >= UNLOCK_CACHE_MAX
            && let Some(oldest) = cache
                .iter()
                .min_by_key(|(_, (_, at))| *at)
                .map(|(k, _)| k.clone())
        {
            cache.remove(&oldest);
        }
        cache.insert(hoster_link.to_string(), (entry, now));
    }

    fn take_cached_unlock(&self, hoster_link: &str) -> Option<CachedUnlock> {
        let now = Instant::now();
        let mut cache = self.unlocked_cache.lock().unwrap();
        cache
            .remove(hoster_link)
            .filter(|(_, at)| now.duration_since(*at) < UNLOCK_CACHE_TTL)
            .map(|(u, _)| u)
    }

    pub fn client(&self) -> &AllDebridClient {
        &self.client
    }

    async fn resolve_magnet(
        &self,
        magnet: &str,
        normalized: String,
    ) -> Result<ResolvedLink, SourceError> {
        let _in_use = self.client.magnets.read().await;
        let up = self.client.magnet_upload(magnet).await?;
        let id = up
            .id
            .ok_or_else(|| SourceError::Unexpected("magnet upload without id".into()))?;
        if !up.ready {
            let st = self.client.magnet_status(id).await?;
            match st.status_code {
                4 => {}
                0..=3 => {
                    return Err(SourceError::Temporary(format!(
                        "AllDebrid is still preparing this magnet ({})",
                        st.status.unwrap_or_default()
                    )));
                }
                c => return Err(SourceError::Unavailable(format!("magnet error status {c}"))),
            }
        }
        let files = flatten_tree(&self.client.magnet_files(id).await?)
            .into_iter()
            .map(|(path, name, size, link)| SourceFile {
                name,
                path,
                size,
                source_file_id: Some(link),
            })
            .collect::<Vec<_>>();
        if files.is_empty() {
            return Err(SourceError::Unavailable(
                "magnet has no downloadable files".into(),
            ));
        }
        Ok(ResolvedLink {
            provider: "alldebrid".into(),
            normalized_link: normalized,
            // Torrent info-hash: identifies the torrent, NOT any file's bytes.
            source_id: up.hash.map(|h| format!("btih:{}", h.to_ascii_lowercase())),
            files,
        })
    }

    async fn resolve_hoster(
        &self,
        link: &str,
        normalized: String,
    ) -> Result<ResolvedLink, SourceError> {
        // Call `link/unlock` directly for single-file hoster links: it returns
        // filename, filesize and the download URL in a single round-trip (and
        // avoids `link/infos` false `LINK_DOWN`, placeholder names and stale
        // sizes). Folder/redirector links return `Unsupported` and fall back
        // to `link/redirector` + batched `link/infos`.
        match self.client.unlock(link).await {
            Ok(u) => {
                self.cache_unlock(link, &u);
                let mut name = u.filename.filter(|n| !is_placeholder_name(n));
                let mut size = u.filesize;
                if (name.is_none() || size.is_none())
                    && let Some(url) = u.link.as_deref().filter(|l| !l.is_empty())
                {
                    let (probed_name, probed_size) =
                        self.meta_from_download_url(Secret::new(url)).await;
                    if name.is_none() {
                        name = probed_name;
                    }
                    if size.is_none() {
                        size = probed_size;
                    }
                }
                Ok(ResolvedLink {
                    provider: "alldebrid".into(),
                    normalized_link: normalized,
                    source_id: None,
                    files: vec![SourceFile {
                        name: name.unwrap_or_else(|| "file".into()),
                        path: vec![],
                        size,
                        source_file_id: Some(link.to_string()),
                    }],
                })
            }
            Err(SourceError::Unsupported(orig)) => {
                // Maybe a redirector / folder link: expand it and batch-fetch
                // metadata with `link/infos`.
                let expanded = match self.client.redirector(link).await {
                    Ok(v) => v,
                    Err(err) if err.is_transient() || err.is_account_problem() => return Err(err),
                    Err(_) => return Err(SourceError::Unsupported(orig)),
                };
                if expanded.is_empty() {
                    return Err(SourceError::Unsupported(orig));
                }
                let mut links = Vec::with_capacity(expanded.len());
                let refs: Vec<&str> = expanded.iter().map(String::as_str).collect();
                for i in self.client.link_infos(&refs).await? {
                    match &i.error {
                        None => links.push(i),
                        Some(e) if is_infos_only_down(e) => {
                            links.push(self.confirm_by_unlock(i).await?)
                        }
                        Some(e) => return Err(map_error(e)),
                    }
                }
                let mut files = Vec::with_capacity(links.len());
                for i in links {
                    let mut name = i.filename.filter(|n| !is_placeholder_name(n));
                    let mut size = i.size;
                    if name.is_none() {
                        // Only unlock eagerly in folder expansion when the name
                        // is missing/placeholder; missing sizes fall back lazily
                        // to `server_size()` right before each file transfers.
                        let (probed_name, probed_size) = self.real_meta(&i.link).await;
                        name = probed_name;
                        if size.is_none() {
                            size = probed_size;
                        }
                    }
                    files.push(SourceFile {
                        name: name.unwrap_or_else(|| "file".into()),
                        path: vec![],
                        size,
                        source_file_id: Some(i.link),
                    });
                }
                Ok(ResolvedLink {
                    provider: "alldebrid".into(),
                    normalized_link: normalized,
                    source_id: None,
                    files,
                })
            }
            Err(e) => Err(e),
        }
    }

    /// `link/infos` said the link is down: ask `link/unlock`, which is what
    /// actually downloads and often still works. On success the unlock's name,
    /// size and URL are retained; otherwise the unlock error stands.
    async fn confirm_by_unlock(&self, info: LinkInfo) -> Result<LinkInfo, SourceError> {
        match self.client.unlock(&info.link).await {
            Ok(u) => {
                self.cache_unlock(&info.link, &u);
                Ok(LinkInfo {
                    filename: u.filename,
                    size: u.filesize,
                    error: None,
                    ..info
                })
            }
            Err(e) => Err(e),
        }
    }

    /// Real file name and size when `link/infos` gave none or a placeholder:
    /// the `link/unlock` response first (caching the download URL), then the
    /// download server's `Content-Disposition`, URL path, and `Content-Length`.
    /// Only headers are read.
    async fn real_meta(&self, hoster_link: &str) -> (Option<String>, Option<u64>) {
        let Ok((url, unlocked)) = self.client.download_url(hoster_link).await else {
            return (None, None);
        };
        self.cache_unlock(hoster_link, &unlocked);
        let mut name = unlocked.filename.filter(|n| !is_placeholder_name(n));
        let mut size = unlocked.filesize;
        if name.is_some() && size.is_some() {
            return (name, size);
        }
        let (probed_name, probed_size) = self.meta_from_download_url(url).await;
        if name.is_none() {
            name = probed_name;
        }
        if size.is_none() {
            size = probed_size;
        }
        (name, size)
    }

    async fn meta_from_download_url(&self, url: Secret) -> (Option<String>, Option<u64>) {
        let src = self.client.download_source(url);
        let mut name = None;
        let mut size = None;
        if let Ok(opened) = src.open(0).await {
            let hints = opened.name_hints;
            name = [hints.content_disposition, hints.url_path]
                .into_iter()
                .flatten()
                .find(|n| !is_placeholder_name(n));
            size = opened.validators.size;
        }
        (name, size)
    }
}

#[async_trait]
impl SourceProvider for AllDebridProvider {
    fn name(&self) -> &'static str {
        "alldebrid"
    }

    fn supports(&self, link: &str) -> bool {
        classify_link(link).is_some()
    }

    async fn resolve(&self, link: &str) -> Result<ResolvedLink, SourceError> {
        let kind = classify_link(link)
            .ok_or_else(|| SourceError::Unsupported("not a link or magnet".into()))?;
        let normalized =
            normalize_link(link).ok_or_else(|| SourceError::Unsupported("invalid link".into()))?;
        match kind {
            LinkKind::Magnet => self.resolve_magnet(link.trim(), normalized).await,
            LinkKind::Http => self.resolve_hoster(link.trim(), normalized).await,
        }
    }

    async fn open_file(
        &self,
        link: &ResolvedLink,
        file_index: usize,
    ) -> Result<Box<dyn ByteSource>, SourceError> {
        let f = link
            .files
            .get(file_index)
            .ok_or_else(|| SourceError::Unexpected("file index out of range".into()))?;
        let hoster_link = f
            .source_file_id
            .clone()
            .ok_or_else(|| SourceError::Unexpected("file has no link".into()))?;
        let cached = self.take_cached_unlock(&hoster_link);
        let source = AllDebridSource {
            client: Arc::clone(&self.client),
            hoster_link,
            cached: tokio::sync::Mutex::new(cached),
            current: tokio::sync::Mutex::new(None),
        };
        Ok(Box::new(ParallelSource::new(
            Arc::new(source),
            Arc::clone(&self.client.parallelism),
        )))
    }
}

/// Byte source that reuses an unlock cached by `resolve` when available,
/// unlocks lazily otherwise, and re-unlocks once when a download URL expires.
pub struct AllDebridSource {
    client: Arc<AllDebridClient>,
    hoster_link: String,
    cached: tokio::sync::Mutex<Option<CachedUnlock>>,
    current: tokio::sync::Mutex<Option<Arc<HttpByteSource>>>,
}

impl AllDebridSource {
    async fn fresh(&self) -> Result<HttpByteSource, SourceError> {
        let (url, _) = self.client.download_url(&self.hoster_link).await?;
        Ok(self.client.download_source(url))
    }

    async fn open_cached_or_fresh(&self) -> Result<HttpByteSource, SourceError> {
        let cached = self.cached.lock().await.take();
        match cached {
            Some(CachedUnlock::Ready(url)) => Ok(self.client.download_source(url)),
            Some(CachedUnlock::Delayed(id)) => {
                let url = self.client.poll_delayed(&id).await?;
                Ok(self.client.download_source(url))
            }
            None => self.fresh().await,
        }
    }
}

#[async_trait]
impl ByteSource for AllDebridSource {
    async fn open(&self, offset: u64) -> Result<OpenedStream, SourceError> {
        self.open_inner(offset, None).await
    }

    async fn open_range(&self, start: u64, end: u64) -> Result<OpenedStream, SourceError> {
        self.open_inner(start, Some(end)).await
    }
}

impl AllDebridSource {
    async fn open_inner(&self, offset: u64, end: Option<u64>) -> Result<OpenedStream, SourceError> {
        // The lock is not held while requesting: several ranges open at once.
        let (source, starting) = {
            let mut cur = self.current.lock().await;
            match &*cur {
                Some(source) => (Arc::clone(source), false),
                None => {
                    let source = Arc::new(self.open_cached_or_fresh().await?);
                    *cur = Some(Arc::clone(&source));
                    (source, true)
                }
            }
        };
        match request(&source, offset, end).await {
            Err(SourceError::Expired) => {
                let renewed = {
                    let mut cur = self.current.lock().await;
                    match &*cur {
                        // Another range already got the new URL.
                        Some(other) if !Arc::ptr_eq(other, &source) => Arc::clone(other),
                        _ => {
                            tracing::info!(
                                "download URL expired; requesting a new one from AllDebrid"
                            );
                            let renewed = Arc::new(self.fresh().await?);
                            *cur = Some(Arc::clone(&renewed));
                            renewed
                        }
                    }
                };
                request(&renewed, offset, end).await
            }
            other => {
                if starting && other.is_ok() {
                    self.client.delete_history().await;
                }
                other
            }
        }
    }
}

async fn request(
    source: &HttpByteSource,
    offset: u64,
    end: Option<u64>,
) -> Result<OpenedStream, SourceError> {
    match end {
        Some(end) => source.open_range(offset, end).await,
        None => source.open(offset).await,
    }
}

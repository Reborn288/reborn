//! 1Fichier guest upload for the copy loop: an upload server, a multipart
//! POST with a Content-Length and the link read from end.pl, as documented in
//! <https://1fichier.com/api.html>.

use bytes::Bytes;
use data_encoding::HEXLOWER;
use futures::{Stream, StreamExt, stream};
use reborn_core::ids::random_token;
use reborn_providers::net_guard::{NetPolicy, guarded_client, guarded_upload_client};
use reborn_providers::{ByteSource, SourceError};
use reborn_transfer::Progress;
use reborn_transfer::limiter::Limits;
use reqwest::header;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// 1Fichier API v1.
pub const API: &str = "https://api.1fichier.com/v1";
/// Time between two requests: the API takes 3 per second from one IP.
const GATE: Duration = Duration::from_millis(600);
/// 1Fichier drops an upload that takes longer.
const UPLOAD_LIMIT: Duration = Duration::from_secs(4 * 3600);
/// An upload that has not moved for this long is dead.
const STALL: Duration = Duration::from_secs(180);
/// Once it has everything, 1Fichier may take this long to store it.
const ANSWER: Duration = Duration::from_secs(30 * 60);
/// Longest pause, however many came before.
const MAX_PAUSE: Duration = Duration::from_secs(6 * 3600);

/// Why a copy did not end.
#[derive(Debug, Clone)]
pub enum UploadError {
    /// This worker cannot copy now (1Fichier or Usenet do not answer), and
    /// no big transfer was lost: the task is not to blame.
    Worker(String),
    /// The Usenet account does not work: only the user can fix it.
    Account(String),
    /// An attempt of the task is spent: its content is wrong or incomplete,
    /// or a repair or an upload was cut. Those start from zero, so a task
    /// that could be cut any number of times would never end.
    Task(String),
}

impl UploadError {
    pub fn message(&self) -> &str {
        match self {
            UploadError::Worker(m) | UploadError::Account(m) | UploadError::Task(m) => m,
        }
    }

    pub(crate) fn spent(self) -> Self {
        UploadError::Task(self.message().to_owned())
    }
}

impl From<SourceError> for UploadError {
    fn from(e: SourceError) -> Self {
        if e.is_account_problem() {
            UploadError::Account(e.to_string())
        } else if e.is_transient() {
            UploadError::Worker(e.to_string())
        } else {
            UploadError::Task(e.to_string())
        }
    }
}

/// A file 1Fichier has stored.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Uploaded {
    pub download: String,
    pub remove_code: String,
    pub whirlpool: String,
}

#[derive(Deserialize)]
struct UploadServer {
    url: String,
    id: String,
}

#[derive(Deserialize)]
struct Report {
    links: Vec<Link>,
}

#[derive(Deserialize)]
struct Link {
    download: String,
    /// The whole removal link: `https://1fichier.com/remove/<id>/<code>`.
    remove: String,
    #[serde(default)]
    size: serde_json::Value,
    #[serde(default)]
    whirlpool: String,
}

/// When 1Fichier may be asked again. It counts by IP, so the whole worker
/// shares one, also across reloads.
#[derive(Default)]
pub struct Pace(Mutex<Turn>);

#[derive(Default)]
struct Turn {
    next: Option<Instant>,
    paused_until: Option<Instant>,
    /// Pauses since the last finished upload: each one doubles the next.
    pauses: u32,
}

impl Pace {
    pub(crate) fn paused(&self) -> bool {
        let until = self.0.lock().unwrap().paused_until;
        until.is_some_and(|t| t > Instant::now())
    }

    /// Leaves 1Fichier alone for `minutes`, or more after other pauses.
    fn pause(&self, minutes: u64) {
        let mut turn = self.0.lock().unwrap();
        let pause = Duration::from_secs((minutes * 60) << turn.pauses.min(8)).min(MAX_PAUSE);
        turn.pauses += 1;
        turn.paused_until = Some(Instant::now() + pause);
        tracing::warn!(minutes = pause.as_secs() / 60, "leaving 1Fichier alone");
    }

    /// Takes the next free turn and returns how long until it.
    fn wait(&self) -> Duration {
        let mut turn = self.0.lock().unwrap();
        let now = Instant::now();
        let at = turn.next.map_or(now, |next| next.max(now));
        turn.next = Some(at + GATE);
        at - now
    }
}

pub struct OneFichier {
    api: reqwest::Client,
    upload: reqwest::Client,
    base: String,
    policy: NetPolicy,
    limits: Arc<Limits>,
    stall: Duration,
    pace: Arc<Pace>,
    /// Traffic of every upload, for the quotas.
    pub progress: Arc<Progress>,
    /// The current upload was sent to the end: cutting it saves nothing.
    pub(crate) whole: Arc<AtomicBool>,
    /// When the current upload began.
    pub(crate) began: Mutex<Instant>,
}

impl OneFichier {
    pub fn new(policy: NetPolicy, limits: Arc<Limits>, pace: Arc<Pace>) -> Result<Self, String> {
        let agent = reborn_providers::http::USER_AGENT;
        Ok(Self {
            api: guarded_client(policy, agent).map_err(|e| e.to_string())?,
            upload: guarded_upload_client(policy, agent, UPLOAD_LIMIT)
                .map_err(|e| e.to_string())?,
            base: API.to_string(),
            policy,
            limits,
            stall: STALL,
            pace,
            progress: Arc::default(),
            whole: Arc::default(),
            began: Mutex::new(Instant::now()),
        })
    }

    /// Overrides the API base (tests).
    pub fn with_base(mut self, base: &str) -> Self {
        self.base = base.trim_end_matches('/').to_string();
        self
    }

    /// Overrides how long an upload may stand still (tests).
    pub fn with_stall(mut self, stall: Duration) -> Self {
        self.stall = stall;
        self
    }

    /// Whether 1Fichier is being left alone after refusing or failing.
    pub fn paused(&self) -> bool {
        self.pace.paused()
    }

    /// Sends one request when its turn comes. A refusal starts a pause:
    /// repeating refused requests is what gets an IP blocked.
    async fn ask(
        &self,
        request: reqwest::RequestBuilder,
    ) -> Result<(header::HeaderMap, String), UploadError> {
        if self.paused() {
            return Err(UploadError::Worker("1fichier: paused".into()));
        }
        tokio::time::sleep(self.pace.wait()).await;
        let network =
            |e: reqwest::Error| UploadError::Worker(format!("1fichier: {}", e.without_url()));
        let r = request.send().await.map_err(network)?;
        let (status, headers) = (r.status(), r.headers().clone());
        let text = r.text().await.map_err(network)?;
        if let Some(minutes) = refusal(status.as_u16(), &text) {
            self.pace.pause(minutes);
            return Err(UploadError::Worker(format!("1fichier refused: {status}")));
        }
        if status.is_server_error() {
            return Err(UploadError::Worker(format!("1fichier: {status}")));
        }
        Ok((headers, text))
    }

    /// 1Fichier did not do its part. Going on with other tasks would spend
    /// their attempts too, and failed uploads come before a block.
    fn failing(&self, e: UploadError) -> UploadError {
        if !self.paused() {
            self.pace.pause(5);
        }
        e
    }

    /// Uploads `source` (exactly `size` bytes) as a guest under `name`. With
    /// `sha256`, content that does not match is never completed.
    pub async fn upload_guest(
        &self,
        source: &dyn ByteSource,
        size: u64,
        sha256: Option<&str>,
        name: &str,
    ) -> Result<Uploaded, UploadError> {
        let end = self.send(source, size, sha256, name).await?;
        self.link(&end, size).await.map_err(UploadError::spent)
    }

    /// Uploads the file and returns the address that tells its link.
    pub(crate) async fn send(
        &self,
        source: &dyn ByteSource,
        size: u64,
        sha256: Option<&str>,
        name: &str,
    ) -> Result<reqwest::Url, UploadError> {
        let request = self
            .api
            .post(format!("{}/upload/get_upload_server.cgi", self.base))
            .json(&serde_json::json!({}));
        let (_, text) = self.ask(request).await.map_err(|e| self.failing(e))?;
        let no_server = || self.failing(UploadError::Worker("1fichier: no upload server".into()));
        let server: UploadServer = serde_json::from_str(&text).map_err(|_| no_server())?;
        let url = self
            .upload_host(&server.url)
            .and_then(|host| host.join(&format!("/upload.cgi?id={}", server.id)).ok())
            .ok_or_else(no_server)?;

        // The file as the only multipart part. What ends the body early is
        // kept apart: reqwest only says that sending it failed.
        *self.began.lock().unwrap() = Instant::now();
        let boundary = format!("----reborn{}", random_token());
        let head = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file[]\"; filename=\"{name}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
        );
        let tail = format!("\r\n--{boundary}--\r\n");
        let length = head.len() as u64 + size + tail.len() as u64;
        let hash = Arc::new(Mutex::new(Sha256::new()));
        let cut: Arc<Mutex<Option<UploadError>>> = Arc::default();
        let opened = source.open(0).await;
        let opened = opened.map_err(|e| UploadError::from(e).spent())?;
        let moved = Arc::new(Mutex::new(Instant::now()));
        // Who a stall is to blame on: Usenet, while a read of it is waiting.
        let reading = Arc::new(AtomicBool::new(false));
        let read = watched(opened.stream, Arc::clone(&reading));
        let content = read.then({
            let (moved, hash) = (Arc::clone(&moved), Arc::clone(&hash));
            let (limits, progress) = (Arc::clone(&self.limits), Arc::clone(&self.progress));
            move |chunk| {
                let (moved, hash, limits) = (moved.clone(), hash.clone(), limits.clone());
                let progress = Arc::clone(&progress);
                async move {
                    let chunk = chunk?;
                    limits.download.acquire(chunk.len() as u64).await;
                    limits.upload.acquire(chunk.len() as u64).await;
                    let len = chunk.len() as u64;
                    progress.bytes_downloaded.fetch_add(len, Ordering::Relaxed);
                    progress.bytes_uploaded.fetch_add(len, Ordering::Relaxed);
                    progress.bytes_confirmed.fetch_add(len, Ordering::Relaxed);
                    hash.lock().unwrap().update(&chunk);
                    *moved.lock().unwrap() = Instant::now();
                    Ok(chunk)
                }
            }
        });
        let want = sha256.map(str::to_ascii_lowercase);
        let (sent_all, whole) = (Arc::clone(&moved), Arc::clone(&self.whole));
        let last = stream::once(async move {
            *sent_all.lock().unwrap() = Instant::now() + ANSWER;
            let got = HEXLOWER.encode(&hash.lock().unwrap().clone().finalize());
            match want {
                // Without its last line 1Fichier discards the upload.
                Some(want) if want != got => Err(UploadError::Task(
                    "the content on Usenet is not the catalog's (SHA-256)".into(),
                )),
                _ => {
                    whole.store(true, Ordering::Relaxed);
                    Ok(Bytes::from(tail))
                }
            }
        });
        let body = stream::once(async move { Ok(Bytes::from(head)) })
            .chain(content)
            .chain(last)
            .map({
                let cut = Arc::clone(&cut);
                move |chunk| {
                    chunk.map_err(|e: UploadError| {
                        let reason = std::io::Error::other(e.message().to_owned());
                        *cut.lock().unwrap() = Some(e);
                        reason
                    })
                }
            });
        let request = self
            .upload
            .post(url.clone())
            .header(
                header::CONTENT_TYPE,
                format!("multipart/form-data; boundary={boundary}"),
            )
            .header(header::CONTENT_LENGTH, length)
            .timeout(UPLOAD_LIMIT)
            .body(reqwest::Body::wrap_stream(body));
        let sent = tokio::select! {
            sent = self.ask(request) => sent,
            _ = stalled(&moved, self.stall) => {
                if reading.load(Ordering::Relaxed) {
                    let usenet = UploadError::Task("Usenet stopped answering".into());
                    cut.lock().unwrap().get_or_insert(usenet);
                }
                Err(UploadError::Task("the upload stalled".into()))
            }
        };
        let headers = match sent {
            Ok((headers, _)) => headers,
            Err(e) => {
                let ours = cut.lock().unwrap().take();
                return Err(ours.unwrap_or_else(|| self.failing(e)).spent());
            }
        };

        match headers.get(header::LOCATION).map(|l| l.to_str()) {
            Some(Ok(location)) => url.join(location),
            _ => url.join(&format!("/end.pl?xid={}", server.id)),
        }
        .map_err(|_| UploadError::Task("1fichier: bad end.pl address".into()))
    }

    /// The link of a file that is already there. `Worker`: 1Fichier did not
    /// answer, so ask again later rather than upload it twice.
    pub(crate) async fn link(
        &self,
        end: &reqwest::Url,
        size: u64,
    ) -> Result<Uploaded, UploadError> {
        let mut answered = false;
        for attempt in 1..=5 {
            let request = self.api.get(end.clone()).header("JSON", "1");
            let answer = self.ask(request).await;
            answered = answer.is_ok();
            if let Ok((_, text)) = answer
                && let Ok(report) = serde_json::from_str::<Report>(&text)
                && let Some(link) = report.links.into_iter().next()
            {
                self.pace.0.lock().unwrap().pauses = 0;
                return stored(link, size);
            }
            if self.paused() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(1500) * attempt).await;
        }
        let no_link = String::from("1fichier: no link for the uploaded file");
        Err(self.failing(if answered {
            UploadError::Task(no_link)
        } else {
            UploadError::Worker(no_link)
        }))
    }

    /// Files only go to 1Fichier's own servers (or to the local mock, the
    /// only one reached without TLS).
    fn upload_host(&self, host: &str) -> Option<reqwest::Url> {
        let url = if host.contains("://") {
            reqwest::Url::parse(host)
        } else {
            reqwest::Url::parse(&format!("https://{host}"))
        }
        .ok()?;
        let ours = url.host_str().is_some_and(|h| h.ends_with(".1fichier.com"));
        (ours || self.policy.allow_http).then_some(url)
    }
}

fn stored(link: Link, size: u64) -> Result<Uploaded, UploadError> {
    let got = link
        .size
        .as_u64()
        .or_else(|| link.size.as_str()?.parse().ok());
    if let Some(got) = got.filter(|got| *got != size) {
        return Err(UploadError::Task(format!(
            "1fichier stored {got} bytes of {size}"
        )));
    }
    let code = link.remove.trim_end_matches('/').rsplit('/').next();
    Ok(Uploaded {
        remove_code: code.unwrap_or_default().to_owned(),
        download: link.download,
        whirlpool: link.whirlpool,
    })
}

/// `stream`, with `reading` set while the next chunk is being waited for.
fn watched<S: Stream + Unpin>(stream: S, reading: Arc<AtomicBool>) -> impl Stream<Item = S::Item> {
    stream::unfold((stream, reading), |(mut stream, reading)| async {
        reading.store(true, Ordering::Relaxed);
        let chunk = stream.next().await;
        reading.store(false, Ordering::Relaxed);
        Some((chunk?, (stream, reading)))
    })
}

/// Ends `limit` after `moved`, which may be in the future.
async fn stalled(moved: &Mutex<Instant>, limit: Duration) {
    loop {
        let end = *moved.lock().unwrap() + limit;
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return;
        }
        tokio::time::sleep(left).await;
    }
}

/// Minutes to leave 1Fichier alone after this answer (`None`: it is not a
/// refusal). Messages and times are those of Nebula's client.
fn refusal(status: u16, text: &str) -> Option<u64> {
    let text = text.to_ascii_lowercase();
    let says = |message: &str| text.contains(message);
    if says("ip locked") || says("account locked") {
        Some(40)
    } else if says("flood") || status == 429 {
        Some(5)
    } else if says("only 1 location") || says("#934") || (400..500).contains(&status) {
        Some(15)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Else the silence of 1Fichier after the last chunk is Usenet's fault.
    #[tokio::test]
    async fn nothing_is_being_read_once_the_file_ends() {
        let reading = Arc::new(AtomicBool::new(false));
        let mut read = Box::pin(watched(stream::iter([1]), Arc::clone(&reading)));
        assert_eq!((read.next().await, read.next().await), (Some(1), None));
        assert!(!reading.load(Ordering::Relaxed));
    }

    #[test]
    fn tells_a_refusal_from_an_answer() {
        assert_eq!(refusal(200, r#"{"url":"up1.1fichier.com"}"#), None);
        assert_eq!(refusal(502, "Bad gateway"), None);
        assert_eq!(refusal(200, r#"{"message":"IP Locked"}"#), Some(40));
        assert_eq!(refusal(403, ""), Some(15));
        assert_eq!(refusal(429, ""), Some(5));
    }

    #[test]
    fn pauses_grow_up_to_six_hours() {
        let pace = Pace::default();
        assert!(!pace.paused());
        for expected in [40, 80, 160, 320, 360, 360] {
            pace.pause(40);
            let until = pace.0.lock().unwrap().paused_until.unwrap();
            let left = (until - Instant::now()).as_secs().div_ceil(60);
            assert_eq!(left, expected);
        }
        assert!(pace.paused());
    }

    #[test]
    fn uploads_only_go_to_1fichier() {
        let (limits, pace) = (Arc::new(Limits::unlimited()), Arc::default());
        let client = OneFichier::new(NetPolicy::STRICT, limits, pace).unwrap();
        assert!(client.upload_host("up3.1fichier.com").is_some());
        for host in [
            "evil.example",
            "evil.example/?.1fichier.com",
            "http://127.0.0.1",
        ] {
            assert!(client.upload_host(host).is_none(), "{host}");
        }
    }
}

//! «Subir» with the browser as the origin: the web interface of a server
//! (a VPS) uploads files chosen on the user's own computer. The browser
//! keeps the `File`s; the server asks it for byte ranges over a WebSocket
//! and uploads them as they arrive. Nothing is written to the server's disk.
//!
//! Files are known by a fingerprint the browser computes (size plus a hash
//! of samples of the content). When the tab closes or the computer sleeps
//! the reads wait for a browser that has the same file again (chosen anew
//! after reopening the page): the upload stays where it was and resumes.

use async_trait::async_trait;
use bytes::Bytes;
use futures::{StreamExt, stream};
use reborn_providers::{ByteSource, NameHints, OpenedStream, SourceError, Validators};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{Notify, mpsc, oneshot};

/// Bytes asked for at a time.
pub const CHUNK: u64 = 1024 * 1024;
/// Chunks asked for at once per file.
const IN_FLIGHT: usize = 3;
/// Longest a read waits for one chunk from a connected browser.
const CHUNK_TIMEOUT: Duration = Duration::from_secs(120);
/// Longest a read waits for a browser that has the file at all.
pub const MAX_WAIT: Duration = Duration::from_secs(6 * 3600);

/// A file chosen in the browser.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct BrowserFileRef {
    pub name: String,
    pub size: u64,
    /// Hex hash of the size and content samples, from the browser.
    pub fingerprint: String,
}

impl BrowserFileRef {
    pub fn key(&self) -> String {
        format!("{}:{}", self.fingerprint, self.size)
    }

    pub fn valid(&self) -> bool {
        (16..=128).contains(&self.fingerprint.len())
            && self.fingerprint.bytes().all(|b| b.is_ascii_hexdigit())
            && !self.name.is_empty()
            && self.name.len() <= 255
    }
}

/// What the server asks a browser for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ReadRequest {
    pub id: u64,
    pub fingerprint: String,
    pub start: u64,
    pub end: u64,
}

struct Conn {
    files: HashSet<String>,
    tx: mpsc::UnboundedSender<ReadRequest>,
}

struct Pending {
    conn: u64,
    tx: oneshot::Sender<Result<Bytes, String>>,
}

#[derive(Default)]
struct State {
    next_conn: u64,
    next_req: u64,
    conns: HashMap<u64, Conn>,
    pending: HashMap<u64, Pending>,
    /// Files reads are waiting for, with how many reads wait for each.
    waiting: BTreeMap<String, (BrowserFileRef, usize)>,
}

/// The browsers connected to this server and the reads waiting on them.
#[derive(Default)]
pub struct BrowserHub {
    state: Mutex<State>,
    changed: Notify,
}

impl std::fmt::Debug for BrowserHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BrowserHub")
    }
}

impl BrowserHub {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A browser connected: its id and where its read requests arrive.
    pub fn connect(&self) -> (u64, mpsc::UnboundedReceiver<ReadRequest>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let mut s = self.lock();
        s.next_conn += 1;
        let id = s.next_conn;
        s.conns.insert(
            id,
            Conn {
                files: HashSet::new(),
                tx,
            },
        );
        (id, rx)
    }

    /// The files (fingerprints) browser `conn` can read from now.
    pub fn announce(&self, conn: u64, fingerprints: impl IntoIterator<Item = String>) {
        if let Some(c) = self.lock().conns.get_mut(&conn) {
            c.files = fingerprints.into_iter().collect();
        }
        self.changed.notify_waiters();
    }

    /// The browser left: its pending reads fail and are asked again elsewhere.
    pub fn disconnect(&self, conn: u64) {
        let mut s = self.lock();
        s.conns.remove(&conn);
        let gone: Vec<u64> = s
            .pending
            .iter()
            .filter(|(_, p)| p.conn == conn)
            .map(|(id, _)| *id)
            .collect();
        for id in gone {
            if let Some(p) = s.pending.remove(&id) {
                let _ = p.tx.send(Err("browser_gone".into()));
            }
        }
        drop(s);
        self.changed.notify_waiters();
    }

    /// The answer of a browser to read `id`.
    pub fn respond(&self, id: u64, result: Result<Bytes, String>) {
        if let Some(p) = self.lock().pending.remove(&id) {
            let _ = p.tx.send(result);
        }
    }

    /// Browsers connected now.
    pub fn connected(&self) -> usize {
        self.lock().conns.len()
    }

    /// Files reads are waiting for (no browser has them now).
    pub fn waiting(&self) -> Vec<BrowserFileRef> {
        self.lock()
            .waiting
            .values()
            .map(|(f, _)| f.clone())
            .collect()
    }

    fn has(&self, fingerprint: &str) -> bool {
        self.lock()
            .conns
            .values()
            .any(|c| c.files.contains(fingerprint))
    }

    /// Asks a browser that has `file` for `start..end`; `None` if none has it.
    fn ask(
        &self,
        file: &BrowserFileRef,
        start: u64,
        end: u64,
    ) -> Option<(u64, oneshot::Receiver<Result<Bytes, String>>)> {
        let mut s = self.lock();
        let conn = s
            .conns
            .iter()
            .filter(|(_, c)| c.files.contains(&file.fingerprint))
            .map(|(id, _)| *id)
            .max()?;
        s.next_req += 1;
        let id = s.next_req;
        let (tx, rx) = oneshot::channel();
        let req = ReadRequest {
            id,
            fingerprint: file.fingerprint.clone(),
            start,
            end,
        };
        if s.conns[&conn].tx.send(req).is_err() {
            return None;
        }
        s.pending.insert(id, Pending { conn, tx });
        Some((id, rx))
    }

    fn wait_start(&self, file: &BrowserFileRef) {
        let mut s = self.lock();
        s.waiting
            .entry(file.key())
            .or_insert_with(|| (file.clone(), 0))
            .1 += 1;
    }

    fn wait_end(&self, file: &BrowserFileRef) {
        let mut s = self.lock();
        let key = file.key();
        if let Some((_, n)) = s.waiting.get_mut(&key) {
            *n -= 1;
            if *n == 0 {
                s.waiting.remove(&key);
            }
        }
    }

    /// Waits up to `max` for a browser that has `file`.
    async fn wait_for(&self, file: &BrowserFileRef, max: Duration) -> Result<(), SourceError> {
        if self.has(&file.fingerprint) {
            return Ok(());
        }
        self.wait_start(file);
        let deadline = tokio::time::Instant::now() + max;
        let result = loop {
            let changed = self.changed.notified();
            if self.has(&file.fingerprint) {
                break Ok(());
            }
            if tokio::time::timeout_at(deadline, changed).await.is_err() {
                break Err(SourceError::Unexpected("browser_gone".into()));
            }
        };
        self.wait_end(file);
        result
    }

    /// Reads `start..end` of `file` from a browser, waiting up to `max_wait`
    /// for one that has it (and again if it leaves halfway).
    pub async fn read(
        &self,
        file: &BrowserFileRef,
        start: u64,
        end: u64,
        max_wait: Duration,
    ) -> Result<Bytes, SourceError> {
        loop {
            self.wait_for(file, max_wait).await?;
            let Some((id, rx)) = self.ask(file, start, end) else {
                continue;
            };
            match tokio::time::timeout(CHUNK_TIMEOUT, rx).await {
                Ok(Ok(Ok(bytes))) => {
                    if bytes.len() as u64 != end - start {
                        return Err(SourceError::Changed);
                    }
                    return Ok(bytes);
                }
                Ok(Ok(Err(e))) if e == "browser_gone" => continue,
                Ok(Ok(Err(e))) if e == "file_changed" => return Err(SourceError::Changed),
                Ok(Ok(Err(e))) => return Err(SourceError::Unexpected(e)),
                // the browser stopped answering: ask again (maybe another one)
                Ok(Err(_)) | Err(_) => {
                    self.respond(id, Err("timeout".into()));
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            }
        }
    }
}

/// A file in the user's browser, read in chunks through [`BrowserHub`].
pub struct BrowserByteSource {
    hub: Arc<BrowserHub>,
    file: BrowserFileRef,
    max_wait: Duration,
}

impl BrowserByteSource {
    pub fn new(hub: Arc<BrowserHub>, file: BrowserFileRef) -> Self {
        Self::with_wait(hub, file, MAX_WAIT)
    }

    /// As [`Self::new`], waiting at most `max_wait` for the browser (listing
    /// waits little: the browser has just announced the files).
    pub fn with_wait(hub: Arc<BrowserHub>, file: BrowserFileRef, max_wait: Duration) -> Self {
        Self {
            hub,
            file,
            max_wait,
        }
    }
}

#[async_trait]
impl ByteSource for BrowserByteSource {
    async fn open(&self, offset: u64) -> Result<OpenedStream, SourceError> {
        self.open_range(offset, self.file.size).await
    }

    async fn open_range(&self, start: u64, end: u64) -> Result<OpenedStream, SourceError> {
        let size = self.file.size;
        if start > size {
            return Err(SourceError::Unexpected("range past the end".into()));
        }
        let end = end.clamp(start, size);
        let offsets: Vec<u64> = (start..end).step_by(CHUNK as usize).collect();
        let (hub, file, max_wait) = (self.hub.clone(), self.file.clone(), self.max_wait);
        let parts = stream::iter(offsets)
            .map(move |off| {
                let (hub, file) = (hub.clone(), file.clone());
                async move { hub.read(&file, off, (off + CHUNK).min(end), max_wait).await }
            })
            .buffered(IN_FLIGHT);
        Ok(OpenedStream {
            stream: parts.boxed(),
            start_offset: start,
            validators: Validators {
                size: Some(size),
                etag: Some(self.file.key()),
                last_modified: None,
            },
            range_supported: true,
            name_hints: NameHints {
                content_disposition: Some(self.file.name.clone()),
                url_path: None,
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::TryStreamExt;

    fn file(len: u64) -> BrowserFileRef {
        BrowserFileRef {
            name: "Peli.mkv".into(),
            size: len,
            fingerprint: "00112233445566778899aabbccddeeff".into(),
        }
    }

    /// A browser that serves `data` (and stops after `limit` answers).
    fn serve(
        hub: Arc<BrowserHub>,
        data: Arc<Vec<u8>>,
        limit: usize,
    ) -> tokio::task::JoinHandle<()> {
        let (conn, mut rx) = hub.connect();
        hub.announce(conn, [file(data.len() as u64).fingerprint]);
        tokio::spawn(async move {
            let mut n = 0;
            while let Some(r) = rx.recv().await {
                if n == limit {
                    hub.disconnect(conn);
                    return;
                }
                n += 1;
                let b = Bytes::copy_from_slice(&data[r.start as usize..r.end as usize]);
                hub.respond(r.id, Ok(b));
            }
        })
    }

    #[tokio::test]
    async fn reads_ranges_from_the_browser() {
        let data: Arc<Vec<u8>> = Arc::new((0..3_500_000u32).map(|i| (i % 251) as u8).collect());
        let hub = Arc::new(BrowserHub::default());
        serve(hub.clone(), data.clone(), usize::MAX);
        let src = BrowserByteSource::new(hub.clone(), file(data.len() as u64));
        let all: Vec<Bytes> = src
            .open(0)
            .await
            .unwrap()
            .stream
            .try_collect()
            .await
            .unwrap();
        assert_eq!(all.concat(), *data);
        let part: Vec<Bytes> = src
            .open_range(1_000_001, 2_200_000)
            .await
            .unwrap()
            .stream
            .try_collect()
            .await
            .unwrap();
        assert_eq!(part.concat(), data[1_000_001..2_200_000]);
    }

    #[tokio::test]
    async fn a_closed_tab_waits_for_the_file_again_and_resumes() {
        let data: Arc<Vec<u8>> = Arc::new((0..4_200_000u32).map(|i| (i % 241) as u8).collect());
        let hub = Arc::new(BrowserHub::default());
        // the first browser leaves after two chunks
        serve(hub.clone(), data.clone(), 2);
        let src = BrowserByteSource::new(hub.clone(), file(data.len() as u64));
        let reader = tokio::spawn(async move {
            let all: Vec<Bytes> = src
                .open(0)
                .await
                .unwrap()
                .stream
                .try_collect()
                .await
                .unwrap();
            all.concat()
        });
        // the read waits for the file…
        let mut waited = false;
        for _ in 0..200 {
            if hub.waiting().len() == 1 {
                waited = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(waited, "the read should wait for the browser");
        assert_eq!(hub.waiting()[0].name, "Peli.mkv");
        // …a browser with another file does not help…
        let (other, _rx) = hub.connect();
        hub.announce(other, ["ffffffffffffffffffffffffffffffff".to_string()]);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(hub.waiting().len(), 1);
        // …the same file chosen again resumes it
        serve(hub.clone(), data.clone(), usize::MAX);
        let got = tokio::time::timeout(Duration::from_secs(10), reader)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(got, *data);
        assert!(hub.waiting().is_empty());
    }

    #[tokio::test]
    async fn without_a_browser_the_wait_ends() {
        let hub = Arc::new(BrowserHub::default());
        let src = BrowserByteSource::with_wait(hub, file(10), Duration::from_millis(50));
        let r: Result<Vec<Bytes>, _> = src.open(0).await.unwrap().stream.try_collect().await;
        assert!(r.is_err());
    }

    #[tokio::test]
    async fn a_short_answer_means_the_file_changed() {
        let hub = Arc::new(BrowserHub::default());
        let (conn, mut rx) = hub.connect();
        hub.announce(conn, [file(10).fingerprint]);
        let h = hub.clone();
        tokio::spawn(async move {
            while let Some(r) = rx.recv().await {
                h.respond(r.id, Ok(Bytes::from_static(b"abc")));
            }
        });
        let err = hub
            .read(&file(10), 0, 10, Duration::from_secs(1))
            .await
            .unwrap_err();
        assert!(matches!(err, SourceError::Changed));
    }

    #[test]
    fn fingerprints_are_checked() {
        assert!(file(1).valid());
        let mut f = file(1);
        f.fingerprint = "zz".into();
        assert!(!f.valid());
    }
}

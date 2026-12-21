//! Downloads one file over several connections at once.
//!
//! The file is asked for in consecutive ranges, several of them in flight, and
//! handed to the consumer in order, so it looks like any other [`ByteSource`].
//! If the server objects (no ranges, too many requests, a range that keeps
//! failing), the file carries on over a single connection and the [`Parallelism`]
//! stays at one for a while.

use crate::{ByteSource, OpenedStream, SourceError, Validators};
use async_trait::async_trait;
use bytes::Bytes;
use futures::StreamExt;
use futures::stream::{self, BoxStream};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};
use tokio::task::JoinHandle;

pub const DEFAULT_CONNECTIONS: usize = 3;
pub const MAX_CONNECTIONS: usize = 10;

/// Bytes asked for per request. About one chunk per connection is held in RAM.
const CHUNK: u64 = 8 * 1024 * 1024;
/// How long to stay on one connection after the server objected.
const BACK_OFF: Duration = Duration::from_secs(3600);
/// Attempts at one chunk before giving up on parallel downloading.
const CHUNK_ATTEMPTS: u32 = 3;

/// How many connections a file may use, shared by every file of a provider.
#[derive(Debug)]
pub struct Parallelism {
    connections: usize,
    chunk: u64,
    single_until: Mutex<Option<Instant>>,
}

impl Parallelism {
    pub fn new(connections: usize) -> Self {
        Self {
            connections: connections.clamp(1, MAX_CONNECTIONS),
            chunk: CHUNK,
            single_until: Mutex::new(None),
        }
    }

    /// Smaller ranges, so tests need only small files.
    #[doc(hidden)]
    pub fn with_chunk_size(mut self, bytes: u64) -> Self {
        self.chunk = bytes.max(1);
        self
    }

    /// Connections the next file should use.
    pub fn active(&self) -> usize {
        match *self.single_until.lock().unwrap() {
            Some(until) if Instant::now() < until => 1,
            _ => self.connections,
        }
    }

    fn back_off(&self, why: &str) {
        if self.active() > 1 {
            tracing::warn!("{why}; downloading with one connection for a while");
        }
        *self.single_until.lock().unwrap() = Some(Instant::now() + BACK_OFF);
    }
}

/// A [`ByteSource`] read over several connections.
pub struct ParallelSource {
    inner: Arc<dyn ByteSource>,
    parallelism: Arc<Parallelism>,
}

impl ParallelSource {
    pub fn new(inner: Arc<dyn ByteSource>, parallelism: Arc<Parallelism>) -> Self {
        Self { inner, parallelism }
    }

    async fn open_single(
        &self,
        offset: u64,
        end: Option<u64>,
    ) -> Result<OpenedStream, SourceError> {
        match end {
            Some(end) => self.inner.open_range(offset, end).await,
            None => self.inner.open(offset).await,
        }
    }

    async fn open_parallel(
        &self,
        offset: u64,
        end: Option<u64>,
    ) -> Result<OpenedStream, SourceError> {
        let connections = self.parallelism.active();
        let chunk = self.parallelism.chunk;
        if connections <= 1 || end.is_some_and(|e| e.saturating_sub(offset) <= chunk) {
            return self.open_single(offset, end).await;
        }
        let first_end = offset.saturating_add(chunk);
        let mut first = match self.inner.open_range(offset, first_end).await {
            Ok(first) => first,
            // For example an empty file, which has no range to ask for.
            Err(
                SourceError::Changed | SourceError::Unexpected(_) | SourceError::Unsupported(_),
            ) => return self.open_single(offset, end).await,
            Err(e) => {
                if matches!(e, SourceError::RateLimited { .. }) {
                    self.parallelism.back_off("the server is limiting requests");
                }
                return Err(e);
            }
        };
        // A 200 also "starts" at 0: it is only told apart by the missing support.
        if first.start_offset != offset || !first.range_supported {
            self.parallelism.back_off("the server ignores ranges");
            return Ok(first);
        }
        let Some(total) = first.validators.size else {
            return self.open_single(offset, end).await;
        };
        let stop = end.map_or(total, |e| e.min(total));
        if first_end >= stop {
            // The whole request fitted in the first range.
            return Ok(first);
        }
        let plan = Plan {
            inner: Arc::clone(&self.inner),
            parallelism: Arc::clone(&self.parallelism),
            validators: first.validators.clone(),
            end,
            stop,
            connections,
        };
        let head = std::mem::replace(&mut first.stream, stream::empty().boxed());
        // Nothing else is requested until somebody actually reads.
        first.stream = stream::once(async move { plan.run(head, offset, first_end) })
            .flatten()
            .boxed();
        Ok(first)
    }
}

#[async_trait]
impl ByteSource for ParallelSource {
    async fn open(&self, offset: u64) -> Result<OpenedStream, SourceError> {
        self.open_parallel(offset, None).await
    }

    async fn open_range(&self, start: u64, end: u64) -> Result<OpenedStream, SourceError> {
        self.open_parallel(start, Some(end)).await
    }
}

/// Stops the task when nobody wants its result any more.
struct Task<T>(JoinHandle<T>);

impl<T> Drop for Task<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

struct Plan {
    inner: Arc<dyn ByteSource>,
    parallelism: Arc<Parallelism>,
    validators: Validators,
    /// End the caller asked for.
    end: Option<u64>,
    /// Where the data actually ends.
    stop: u64,
    connections: usize,
}

type Chunk = Task<Result<Vec<Bytes>, SourceError>>;
type Body = BoxStream<'static, Result<Bytes, SourceError>>;

struct Reader {
    plan: Plan,
    /// The first range, while it is being read, and its connection.
    head: Option<(Body, Option<OwnedSemaphorePermit>)>,
    head_end: u64,
    chunks: mpsc::Receiver<Chunk>,
    _producer: Task<()>,
    ready: std::vec::IntoIter<Bytes>,
    /// Next byte to hand over.
    pos: u64,
    /// Set once the rest is read over a single connection.
    single: Option<BoxStream<'static, Result<Bytes, SourceError>>>,
    done: bool,
}

impl Plan {
    fn run(
        self,
        head: BoxStream<'static, Result<Bytes, SourceError>>,
        start: u64,
        head_end: u64,
    ) -> BoxStream<'static, Result<Bytes, SourceError>> {
        let (tx, chunks) = mpsc::channel::<Chunk>(self.connections);
        let slots = Arc::new(Semaphore::new(self.connections));
        // The first range is one of the connections.
        let head_slot = Arc::clone(&slots).try_acquire_owned().ok();
        let producer = {
            let inner = Arc::clone(&self.inner);
            let validators = self.validators.clone();
            let chunk = self.parallelism.chunk;
            let stop = self.stop;
            tokio::spawn(async move {
                let mut next = head_end;
                while next < stop {
                    let end = next.saturating_add(chunk).min(stop);
                    let Ok(slot) = Arc::clone(&slots).acquire_owned().await else {
                        return;
                    };
                    let (inner, validators) = (Arc::clone(&inner), validators.clone());
                    let task = Task(tokio::spawn(async move {
                        let data = fetch(inner, next, end, validators).await;
                        drop(slot);
                        data
                    }));
                    if tx.send(task).await.is_err() {
                        return;
                    }
                    next = end;
                }
            })
        };
        let reader = Reader {
            plan: self,
            head: Some((head, head_slot)),
            head_end,
            chunks,
            _producer: Task(producer),
            ready: Vec::new().into_iter(),
            pos: start,
            single: None,
            done: false,
        };
        stream::unfold(reader, |mut reader| async move {
            reader.next().await.map(|item| (item, reader))
        })
        .boxed()
    }
}

impl Reader {
    async fn next(&mut self) -> Option<Result<Bytes, SourceError>> {
        loop {
            if self.done {
                return None;
            }
            if let Some(single) = &mut self.single {
                return single.next().await;
            }
            if let Some(data) = self.ready.next() {
                self.pos += data.len() as u64;
                return Some(Ok(data));
            }
            let failure = if let Some((head, _)) = &mut self.head {
                match head.next().await {
                    Some(Ok(mut data)) => {
                        data.truncate((self.head_end - self.pos).min(data.len() as u64) as usize);
                        self.pos += data.len() as u64;
                        if self.pos == self.head_end {
                            self.head = None;
                        }
                        return Some(Ok(data));
                    }
                    // Cut short: ask for what is missing of the first range.
                    _ => {
                        let (inner, validators) =
                            (Arc::clone(&self.plan.inner), self.plan.validators.clone());
                        let rest = fetch(inner, self.pos, self.head_end, validators).await;
                        self.head = None;
                        match rest {
                            Ok(data) => {
                                self.ready = data.into_iter();
                                continue;
                            }
                            Err(e) => e,
                        }
                    }
                }
            } else {
                let Some(mut chunk) = self.chunks.recv().await else {
                    self.done = true;
                    // A short stream is noticed by the consumer as truncated.
                    return None;
                };
                match (&mut chunk.0).await {
                    Ok(Ok(data)) => {
                        self.ready = data.into_iter();
                        continue;
                    }
                    Ok(Err(e)) => e,
                    Err(_) => SourceError::Unexpected("download task failed".into()),
                }
            };
            // Stop the other requests before going on alone.
            self.chunks.close();
            while self.chunks.try_recv().is_ok() {}
            if matches!(failure, SourceError::Changed) {
                self.done = true;
                return Some(Err(failure));
            }
            self.plan
                .parallelism
                .back_off(&format!("parallel download failed ({failure})"));
            match self.resume_single().await {
                Ok(stream) => self.single = Some(stream),
                Err(e) => {
                    self.done = true;
                    return Some(Err(e));
                }
            }
        }
    }

    async fn resume_single(
        &mut self,
    ) -> Result<BoxStream<'static, Result<Bytes, SourceError>>, SourceError> {
        let opened = match self.plan.end {
            Some(end) => self.plan.inner.open_range(self.pos, end).await?,
            None => self.plan.inner.open(self.pos).await?,
        };
        if opened.start_offset != self.pos && opened.start_offset != 0 {
            return Err(SourceError::Network(
                "the download could not be resumed".into(),
            ));
        }
        if !self.plan.validators.compatible_with(&opened.validators) {
            return Err(SourceError::Changed);
        }
        // A server that ignores the range starts over: drop what we have.
        let skip = self.pos - opened.start_offset;
        Ok(skipping(opened.stream, skip))
    }
}

fn skipping(
    stream: BoxStream<'static, Result<Bytes, SourceError>>,
    mut skip: u64,
) -> BoxStream<'static, Result<Bytes, SourceError>> {
    stream
        .filter_map(move |item| {
            let item = item.map(|mut bytes| {
                let drop = skip.min(bytes.len() as u64);
                skip -= drop;
                bytes.split_off(drop as usize)
            });
            std::future::ready(match item {
                Ok(bytes) if bytes.is_empty() => None,
                item => Some(item),
            })
        })
        .boxed()
}

/// Reads `[start, end)` whole, picking up where a cut connection left it.
async fn fetch(
    inner: Arc<dyn ByteSource>,
    start: u64,
    end: u64,
    validators: Validators,
) -> Result<Vec<Bytes>, SourceError> {
    let mut data = Vec::new();
    let mut pos = start;
    let mut attempt = 0;
    loop {
        let error = match inner.open_range(pos, end).await {
            Ok(mut response) => {
                if response.start_offset != pos {
                    return Err(SourceError::Unexpected("the server ignored a range".into()));
                }
                if !validators.compatible_with(&response.validators) {
                    return Err(SourceError::Changed);
                }
                let mut error = SourceError::Network("the range ended early".into());
                while pos < end {
                    match response.stream.next().await {
                        Some(Ok(mut bytes)) => {
                            bytes.truncate((end - pos).min(bytes.len() as u64) as usize);
                            pos += bytes.len() as u64;
                            data.push(bytes);
                        }
                        Some(Err(e)) => {
                            error = e;
                            break;
                        }
                        None => break,
                    }
                }
                if pos == end {
                    return Ok(data);
                }
                error
            }
            Err(e) => e,
        };
        attempt += 1;
        if attempt >= CHUNK_ATTEMPTS || !matches!(error, SourceError::Network(_)) {
            return Err(error);
        }
        tokio::time::sleep(Duration::from_millis(500) * attempt).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net_guard::NetPolicy;
    use crate::{HttpByteSource, HttpClientOptions};
    use reborn_core::Secret;
    use reborn_testkit::http_origin::{FileSpec, HttpOrigin};
    use reborn_testkit::synthetic;
    use std::sync::atomic::{AtomicU32, Ordering};

    const SIZE: u64 = 1_000_000;

    fn expected(seed: u64, offset: u64, len: u64) -> Vec<u8> {
        synthetic::bytes(seed, offset, len as usize)
    }

    fn source(url: String, connections: usize) -> (ParallelSource, Arc<Parallelism>) {
        let http = HttpByteSource::new(
            Secret::new(url),
            HttpClientOptions {
                policy: NetPolicy::LOCAL_TESTING,
            },
        )
        .unwrap();
        let parallelism = Arc::new(Parallelism::new(connections).with_chunk_size(64 * 1024));
        (
            ParallelSource::new(Arc::new(http), Arc::clone(&parallelism)),
            parallelism,
        )
    }

    async fn read_all(mut opened: OpenedStream) -> Vec<u8> {
        let mut all = Vec::new();
        while let Some(chunk) = opened.stream.next().await {
            all.extend_from_slice(&chunk.unwrap());
        }
        all
    }

    #[tokio::test]
    async fn several_ranges_arrive_in_order() {
        let origin = HttpOrigin::start().await;
        let url = origin.add("a.bin", FileSpec::new(SIZE, 1));
        let (source, _) = source(url, 3);
        let whole = source.open(0).await.unwrap();
        assert_eq!(whole.validators.size, Some(SIZE));
        assert_eq!(read_all(whole).await, expected(1, 0, SIZE));
        assert_eq!(origin.state.range_requests.load(Ordering::Relaxed), 16);
        let rest = source.open(123_457).await.unwrap();
        assert_eq!(read_all(rest).await, expected(1, 123_457, SIZE - 123_457));
        let slice = source.open_range(1_000, 500_000).await.unwrap();
        assert_eq!(read_all(slice).await, expected(1, 1_000, 499_000));
    }

    #[tokio::test]
    async fn one_connection_is_a_single_request() {
        let origin = HttpOrigin::start().await;
        let url = origin.add("a.bin", FileSpec::new(SIZE, 2));
        let (source, _) = source(url, 1);
        assert_eq!(
            read_all(source.open(0).await.unwrap()).await,
            expected(2, 0, SIZE)
        );
        assert_eq!(origin.state.requests.load(Ordering::Relaxed), 1);
    }

    /// Ends the first ranges after one piece, like a dropped connection.
    struct Cut(HttpByteSource, AtomicU32);

    #[async_trait]
    impl ByteSource for Cut {
        async fn open(&self, offset: u64) -> Result<OpenedStream, SourceError> {
            self.0.open(offset).await
        }

        async fn open_range(&self, start: u64, end: u64) -> Result<OpenedStream, SourceError> {
            let mut opened = self.0.open_range(start, end).await?;
            if self.1.load(Ordering::Relaxed) > 0 {
                self.1.fetch_sub(1, Ordering::Relaxed);
                opened.stream = opened.stream.take(1).boxed();
            }
            Ok(opened)
        }
    }

    fn http(url: String) -> HttpByteSource {
        HttpByteSource::new(
            Secret::new(url),
            HttpClientOptions {
                policy: NetPolicy::LOCAL_TESTING,
            },
        )
        .unwrap()
    }

    #[tokio::test]
    async fn a_cut_range_is_asked_for_again() {
        let origin = HttpOrigin::start().await;
        let url = origin.add("a.bin", FileSpec::new(SIZE, 3));
        let parallelism = Arc::new(Parallelism::new(3).with_chunk_size(256 * 1024));
        let source = ParallelSource::new(
            Arc::new(Cut(http(url), AtomicU32::new(2))),
            Arc::clone(&parallelism),
        );
        assert_eq!(
            read_all(source.open(0).await.unwrap()).await,
            expected(3, 0, SIZE)
        );
        assert_eq!(parallelism.active(), 3);
    }

    #[tokio::test]
    async fn a_server_without_ranges_gets_one_connection() {
        let origin = HttpOrigin::start().await;
        let mut spec = FileSpec::new(SIZE, 4);
        spec.range_support = false;
        let (source, parallelism) = source(origin.add("a.bin", spec), 3);
        assert_eq!(
            read_all(source.open(0).await.unwrap()).await,
            expected(4, 0, SIZE)
        );
        assert_eq!(parallelism.active(), 1);
    }

    /// Honours the first range only; after it, the whole file every time.
    struct Forgetful(HttpByteSource);

    #[async_trait]
    impl ByteSource for Forgetful {
        async fn open(&self, offset: u64) -> Result<OpenedStream, SourceError> {
            let _ = offset;
            self.0.open(0).await
        }

        async fn open_range(&self, start: u64, end: u64) -> Result<OpenedStream, SourceError> {
            if start == 0 {
                self.0.open_range(start, end).await
            } else {
                self.0.open(0).await
            }
        }
    }

    #[tokio::test]
    async fn ranges_ignored_halfway_do_not_repeat_bytes() {
        let origin = HttpOrigin::start().await;
        let url = origin.add("a.bin", FileSpec::new(SIZE, 6));
        let parallelism = Arc::new(Parallelism::new(3).with_chunk_size(64 * 1024));
        let source = ParallelSource::new(Arc::new(Forgetful(http(url))), Arc::clone(&parallelism));
        assert_eq!(
            read_all(source.open(0).await.unwrap()).await,
            expected(6, 0, SIZE)
        );
        assert_eq!(parallelism.active(), 1);
    }

    #[tokio::test]
    async fn empty_and_tiny_files() {
        // The test server cannot serve ranges of an empty file.
        for size in [1, 64 * 1024, 64 * 1024 + 1] {
            let origin = HttpOrigin::start().await;
            let url = origin.add("a.bin", FileSpec::new(size, 7));
            let (source, parallelism) = source(url, 10);
            assert_eq!(
                read_all(source.open(0).await.unwrap()).await,
                expected(7, 0, size)
            );
            assert_eq!(parallelism.active(), 10, "{size}");
        }
    }

    #[tokio::test]
    async fn the_first_bytes_do_not_wait_for_a_whole_range() {
        let origin = HttpOrigin::start().await;
        let mut spec = FileSpec::new(SIZE, 8);
        spec.throttle_bps = 256 * 1024;
        let http = http(origin.add("a.bin", spec));
        let parallelism = Arc::new(Parallelism::new(3).with_chunk_size(512 * 1024));
        let source = ParallelSource::new(Arc::new(http), parallelism);
        let mut opened = source.open(0).await.unwrap();
        // A whole range takes two seconds at this speed.
        let first = tokio::time::timeout(Duration::from_millis(1500), opened.stream.next()).await;
        assert!(!first.unwrap().unwrap().unwrap().is_empty());
    }

    /// Answers the first range and refuses every other bounded one.
    struct Limited(HttpByteSource);

    #[async_trait]
    impl ByteSource for Limited {
        async fn open(&self, offset: u64) -> Result<OpenedStream, SourceError> {
            self.0.open(offset).await
        }

        async fn open_range(&self, start: u64, end: u64) -> Result<OpenedStream, SourceError> {
            if start > 0 {
                return Err(SourceError::RateLimited {
                    retry_after_secs: None,
                });
            }
            self.0.open_range(start, end).await
        }
    }

    #[tokio::test]
    async fn a_refusal_carries_on_with_one_connection() {
        let origin = HttpOrigin::start().await;
        let url = origin.add("a.bin", FileSpec::new(SIZE, 5));
        let http = HttpByteSource::new(
            Secret::new(url),
            HttpClientOptions {
                policy: NetPolicy::LOCAL_TESTING,
            },
        )
        .unwrap();
        let parallelism = Arc::new(Parallelism::new(3).with_chunk_size(64 * 1024));
        let source = ParallelSource::new(Arc::new(Limited(http)), Arc::clone(&parallelism));
        assert_eq!(
            read_all(source.open(0).await.unwrap()).await,
            expected(5, 0, SIZE)
        );
        assert_eq!(parallelism.active(), 1);
    }
}

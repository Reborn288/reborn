//! Streaming byte source for external NZB worker jobs.
//!
//! This source deliberately accepts a parsed NZB file and a configured NNTP
//! server only. It never interprets a hostname from NZB content.

use async_trait::async_trait;
use bytes::Bytes;
use crc32fast::Hasher;
use futures::stream::{self, BoxStream, StreamExt, TryStreamExt};
use reborn_nntp::{NntpConfig, NntpConnection, NntpError};
use reborn_nzb::{NzbFile, Segment};
use reborn_providers::{ByteSource, NameHints, OpenedStream, SourceError, Validators};
use reborn_transfer::ConnectionSplit;
use reborn_transfer::split::LimitPermit;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncSeekExt, AsyncWriteExt};

const CHUNK: usize = 64 * 1024;

/// How the articles of an NZB are downloaded: up to `connections` NNTP
/// connections in parallel, each with up to `pipeline` `BODY` commands in
/// flight. With a [`ConnectionSplit`], the number of connections follows
/// `split.download` (shared with the posters of the same account) and
/// `connections` is ignored. At most `connections * pipeline` decoded
/// segments are held in memory ahead of the consumer.
#[derive(Debug, Clone)]
pub struct NzbFetch {
    pub connections: usize,
    pub pipeline: usize,
    pub split: Option<Arc<ConnectionSplit>>,
}

/// `BODY` commands sent ahead on each download connection.
pub const DEFAULT_PIPELINE: usize = 2;

impl NzbFetch {
    /// One connection, one article at a time (the behaviour before D35).
    pub const SEQUENTIAL: NzbFetch = NzbFetch {
        connections: 1,
        pipeline: 1,
        split: None,
    };

    /// Download side of `split`, with the default pipeline depth.
    pub fn with_split(split: Arc<ConnectionSplit>) -> Self {
        Self {
            connections: split.max_download(),
            pipeline: DEFAULT_PIPELINE,
            split: Some(split),
        }
    }

    fn normalized(self) -> Self {
        let connections = match &self.split {
            Some(split) => split.max_download(),
            None => self.connections.clamp(1, 100),
        };
        Self {
            connections,
            pipeline: self.pipeline.clamp(1, 32),
            split: self.split,
        }
    }
}

impl Default for NzbFetch {
    fn default() -> Self {
        Self::SEQUENTIAL
    }
}

/// NNTP-backed source for one already parsed NZB file.
pub struct NzbByteSource {
    config: NntpConfig,
    /// Other download accounts, asked (in order) for articles `config`
    /// does not have.
    fallbacks: Arc<Vec<NntpConfig>>,
    segments: Arc<Vec<Segment>>,
    size: u64,
    name: String,
    /// Decoded size of the first part: every part but the last has this size
    /// in practice, which lets `open(offset)` start at the right segment.
    part_len: u64,
    /// Start of the file (from the first article), for readers of headers.
    head: Bytes,
    fetch: NzbFetch,
}

/// Bytes of the first article kept by [`NzbByteSource::inspect`].
const HEAD_BYTES: usize = 64 * 1024;

impl NzbByteSource {
    /// Reads the first article for the original size and name. The remaining
    /// articles are read directly by the transfer engine's byte stream.
    pub async fn inspect(
        config: NntpConfig,
        file: NzbFile,
    ) -> Result<(Self, u64, String), SourceError> {
        Self::inspect_with_fallbacks(config, Vec::new(), file).await
    }

    /// Like [`Self::inspect`], asking `fallbacks` (other download accounts,
    /// often other backbones) for articles the main account lacks.
    pub async fn inspect_with_fallbacks(
        config: NntpConfig,
        fallbacks: Vec<NntpConfig>,
        file: NzbFile,
    ) -> Result<(Self, u64, String), SourceError> {
        let mut segments = file.segments;
        segments.sort_by_key(|s| s.number);
        let first = segments
            .first()
            .ok_or_else(|| SourceError::Unexpected("NZB has no segments".into()))?;
        let published_name = quoted_subject_name(&file.subject);
        let mut conn = NntpConnection::connect(&config)
            .await
            .map_err(map_nntp_error)?;
        let body = conn.body_with_retries(&config, &first.message_id).await;
        conn.quit().await;
        let part = finish_article(body, &fallbacks, first, published_name.as_deref()).await?;
        reborn_yenc::validate_name(&part.name)
            .map_err(|_| SourceError::Unexpected("invalid yEnc file name".into()))?;
        if part.offset != 0 || part.data.is_empty() || part.data.len() as u64 > part.file_size {
            return Err(SourceError::Changed);
        }
        let name = published_name.unwrap_or_else(|| part.name.clone());
        if name.is_empty()
            || name.len() > 255
            || name.trim() != name
            || name.chars().any(char::is_control)
        {
            return Err(SourceError::Unexpected("invalid NZB file name".into()));
        }
        let size = part.file_size;
        let source = Self {
            config,
            fallbacks: Arc::new(fallbacks),
            segments: Arc::new(segments),
            size,
            name: name.clone(),
            part_len: part.data.len() as u64,
            head: Bytes::copy_from_slice(&part.data[..part.data.len().min(HEAD_BYTES)]),
            fetch: NzbFetch::default(),
        };
        Ok((source, size, name))
    }

    /// The first bytes of the file, read by `inspect` (up to 64 KiB).
    pub fn head(&self) -> Bytes {
        self.head.clone()
    }

    /// Sets how many connections and pipelined commands download articles.
    pub fn with_fetch(mut self, fetch: NzbFetch) -> Self {
        self.fetch = fetch.normalized();
        self
    }
}

#[async_trait]
impl ByteSource for NzbByteSource {
    async fn open(&self, offset: u64) -> Result<OpenedStream, SourceError> {
        if offset > self.size {
            return Err(SourceError::Unexpected(
                "NZB offset exceeds file size".into(),
            ));
        }
        // Fail fast (auth, unreachable server) before handing out a stream.
        let mut config = self.config.clone();
        // A download connection that stops answering holds up every batch
        // behind it (bytes are handed out in order): give up on it quickly.
        config.io_timeout_secs = config.io_timeout_secs.min(DOWNLOAD_IO_TIMEOUT_SECS);
        let pool = Arc::new(ConnPool {
            config,
            fallbacks: Arc::clone(&self.fallbacks),
            name: self.name.clone(),
            idle: Mutex::new(Vec::new()),
            split: self.fetch.split.clone(),
        });
        let mut first = pool.take().await.map_err(map_nntp_error)?;
        // Resume at the segment that holds `offset` instead of downloading
        // (and discarding) everything before it. Checked against the real
        // yEnc offset of that segment; unusual NZBs with uneven parts fall
        // back to reading from the start.
        let mut start = 0usize;
        let guess = offset
            .checked_div(self.part_len)
            .map_or(0, |i| usize::try_from(i).unwrap_or(usize::MAX))
            .min(self.segments.len());
        if guess > 0 && guess < self.segments.len() {
            let segment = &self.segments[guess];
            let body = first
                .conn
                .body_with_retries(&pool.config, &segment.message_id)
                .await;
            let part = finish_article(body, &pool.fallbacks, segment, Some(&pool.name)).await?;
            if part.offset == guess as u64 * self.part_len {
                start = guess;
            }
        } else if guess == self.segments.len() && offset == self.size {
            start = guess;
        }
        pool.put(first).await;
        let trimmer = pool.start_trimmer();

        // Batches of consecutive segments, fetched by up to `connections`
        // tasks at once; `buffered` hands them out in NZB order.
        let batches: Vec<Vec<Segment>> = self.segments[start..]
            .chunks(self.fetch.pipeline)
            .map(<[Segment]>::to_vec)
            .collect();
        let fetch_pool = Arc::clone(&pool);
        let parts: BoxStream<'static, Result<reborn_yenc::DecodedPart, SourceError>> =
            stream::iter(batches)
                .map(move |batch| {
                    let pool = Arc::clone(&fetch_pool);
                    async move { fetch_batch(&pool, batch).await }
                })
                .buffered(self.fetch.connections)
                .map_ok(|parts| stream::iter(parts.into_iter().map(Ok)))
                .try_flatten()
                .boxed();

        let state = State {
            parts,
            pool,
            _trimmer: trimmer,
            total: self.segments.len(),
            index: start,
            expected_offset: start as u64 * self.part_len,
            // The whole-file CRC can only be checked when reading from 0
            // (each part is still checked against its own CRC).
            check_file_crc: start == 0,
            requested_offset: offset,
            size: self.size,
            crc: Hasher::new(),
            expected_crc: None,
            pending: None,
        };
        let stream = stream::try_unfold(state, |mut state| async move {
            loop {
                if let Some(mut pending) = state.pending.take() {
                    if pending.len() > CHUNK {
                        let chunk = pending.split_to(CHUNK);
                        state.pending = Some(pending);
                        return Ok(Some((chunk, state)));
                    }
                    return Ok(Some((pending, state)));
                }
                if state.index == state.total {
                    state.pool.quit_all().await;
                    return Ok(None);
                }
                let part = match state.parts.next().await {
                    Some(part) => part?,
                    None => return Err(SourceError::Changed),
                };
                let end = state
                    .expected_offset
                    .checked_add(part.data.len() as u64)
                    .ok_or(SourceError::Changed)?;
                let is_last = state.index + 1 == state.total;
                // Do not compare `part.name`: strong per-article obfuscation
                // assigns a different random yEnc `name=` to every segment.
                if part.offset != state.expected_offset
                    || part.file_size != state.size
                    || part.data.is_empty()
                    || end > state.size
                    || is_last != (end == state.size)
                {
                    return Err(SourceError::Changed);
                }
                let part_start = state.expected_offset;
                state.crc.update(&part.data);
                if let Some(crc) = part.file_crc32 {
                    if state.expected_crc.is_some_and(|previous| previous != crc) {
                        return Err(SourceError::Changed);
                    }
                    state.expected_crc = Some(crc);
                }
                if is_last
                    && state.check_file_crc
                    && state
                        .expected_crc
                        .is_some_and(|crc| state.crc.clone().finalize() != crc)
                {
                    return Err(SourceError::Changed);
                }
                state.expected_offset = end;
                state.index += 1;

                let skip = state
                    .requested_offset
                    .saturating_sub(part_start)
                    .min(part.data.len() as u64);
                if skip == part.data.len() as u64 {
                    continue;
                }
                state.pending = Some(Bytes::from(part.data).slice(skip as usize..));
            }
        });
        Ok(OpenedStream {
            stream: Box::pin(stream),
            start_offset: offset,
            validators: Validators {
                size: Some(self.size),
                ..Validators::default()
            },
            range_supported: true,
            name_hints: NameHints {
                content_disposition: Some(self.name.clone()),
                ..NameHints::default()
            },
        })
    }

    async fn open_range(&self, start: u64, end: u64) -> Result<OpenedStream, SourceError> {
        if start > self.size {
            return Err(SourceError::Unexpected(
                "NZB offset exceeds file size".into(),
            ));
        }
        let end = end.min(self.size);
        let validators = Validators {
            size: Some(self.size),
            ..Validators::default()
        };
        let name_hints = NameHints {
            content_disposition: Some(self.name.clone()),
            ..NameHints::default()
        };
        if start >= end {
            return Ok(OpenedStream {
                stream: stream::empty().boxed(),
                start_offset: start,
                validators,
                range_supported: true,
                name_hints,
            });
        }
        let mut config = self.config.clone();
        config.io_timeout_secs = config.io_timeout_secs.min(DOWNLOAD_IO_TIMEOUT_SECS);
        let pool = Arc::new(ConnPool {
            config,
            fallbacks: Arc::clone(&self.fallbacks),
            name: self.name.clone(),
            idle: Mutex::new(Vec::new()),
            split: self.fetch.split.clone(),
        });

        let guess = start
            .checked_div(self.part_len)
            .map_or(0, |i| usize::try_from(i).unwrap_or(usize::MAX))
            .min(self.segments.len() - 1);
        let first_part = fetch_batch(&pool, vec![self.segments[guess].clone()])
            .await?
            .into_iter()
            .next()
            .ok_or(SourceError::Changed)?;
        let (seg_idx, expected_offset, cached) =
            if first_part.offset == guess as u64 * self.part_len && first_part.offset <= start {
                (guess, first_part.offset, Some(first_part))
            } else {
                (0, 0, (guess == 0).then_some(first_part))
            };

        let segments = Arc::clone(&self.segments);
        let size = self.size;
        let trimmer = pool.start_trimmer();
        // A RAR member may request almost a whole volume. Yield each article
        // as it arrives so a late hole neither buffers nor discards the prefix.
        let stream = stream::try_unfold(
            (seg_idx, expected_offset, cached, trimmer),
            move |(mut seg_idx, mut expected_offset, mut cached, trimmer)| {
                let pool = Arc::clone(&pool);
                let segments = Arc::clone(&segments);
                async move {
                    if expected_offset >= end {
                        pool.quit_all().await;
                        return Ok(None);
                    }
                    loop {
                        let part = match cached.take() {
                            Some(part) => part,
                            None => {
                                let seg = segments.get(seg_idx).ok_or(SourceError::Changed)?;
                                fetch_batch(&pool, vec![seg.clone()])
                                    .await?
                                    .into_iter()
                                    .next()
                                    .ok_or(SourceError::Changed)?
                            }
                        };
                        let part_end = expected_offset
                            .checked_add(part.data.len() as u64)
                            .ok_or(SourceError::Changed)?;
                        if part.offset != expected_offset
                            || part.file_size != size
                            || part.data.is_empty()
                            || part_end > size
                        {
                            return Err(SourceError::Changed);
                        }
                        seg_idx += 1;
                        if part_end > start {
                            let take_start = start.saturating_sub(expected_offset) as usize;
                            let take_end = (end.min(part_end) - expected_offset) as usize;
                            let bytes = Bytes::from(part.data).slice(take_start..take_end);
                            return Ok(Some((bytes, (seg_idx, part_end, cached, trimmer))));
                        }
                        expected_offset = part_end;
                    }
                }
            },
        );
        Ok(OpenedStream {
            stream: stream.boxed(),
            start_offset: start,
            validators,
            range_supported: true,
            name_hints,
        })
    }
}

struct State {
    parts: BoxStream<'static, Result<reborn_yenc::DecodedPart, SourceError>>,
    pool: Arc<ConnPool>,
    _trimmer: Option<AbortOnDrop>,
    total: usize,
    index: usize,
    expected_offset: u64,
    check_file_crc: bool,
    requested_offset: u64,
    size: u64,
    crc: Hasher,
    expected_crc: Option<u32>,
    pending: Option<Bytes>,
}

/// Read timeout of download connections, in seconds.
const DOWNLOAD_IO_TIMEOUT_SECS: u64 = 20;

struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// A download connection and, with a split, the account connection token it
/// holds (returned only after the socket is closed: declared after `conn`).
struct Pooled {
    conn: NntpConnection,
    _token: Option<LimitPermit>,
}

/// Download connections of one opened stream. Concurrency is bounded by
/// `buffered(connections)` and, with a split, by `split.download`; every
/// open connection holds one of `split.connections`, so download and posting
/// together never exceed the account's limit.
struct ConnPool {
    config: NntpConfig,
    fallbacks: Arc<Vec<NntpConfig>>,
    name: String,
    idle: Mutex<Vec<Pooled>>,
    split: Option<Arc<ConnectionSplit>>,
}

impl ConnPool {
    /// Return idle connections when the download share shrinks, even while
    /// the reader stops polling and the posters are waiting for those tokens.
    fn start_trimmer(self: &Arc<Self>) -> Option<AbortOnDrop> {
        self.split.as_ref().map(|_| {
            let pool = Arc::downgrade(self);
            AbortOnDrop(tokio::spawn(async move {
                loop {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    let Some(pool) = pool.upgrade() else { return };
                    pool.trim().await;
                }
            }))
        })
    }

    async fn token(&self) -> Option<LimitPermit> {
        match &self.split {
            Some(split) => Some(split.connections.acquire().await),
            None => None,
        }
    }

    async fn take(&self) -> Result<Pooled, NntpError> {
        let idle = self.idle.lock().unwrap().pop();
        match idle {
            Some(pooled) => Ok(pooled),
            None => {
                let token = self.token().await;
                let conn = NntpConnection::connect(&self.config).await?;
                Ok(Pooled {
                    conn,
                    _token: token,
                })
            }
        }
    }

    /// Replaces the connection of `pooled` keeping its token (the old socket
    /// is closed first, so the count never goes over the limit).
    async fn reconnect(&self, pooled: &mut Pooled) -> Result<(), NntpError> {
        pooled.conn.close().await;
        pooled.conn = NntpConnection::connect(&self.config).await?;
        Ok(())
    }

    async fn put(&self, pooled: Pooled) {
        self.idle.lock().unwrap().push(pooled);
        self.trim().await;
    }

    /// Closes idle connections beyond the split's current download share.
    async fn trim(&self) {
        let Some(split) = &self.split else { return };
        let excess: Vec<Pooled> = {
            let mut idle = self.idle.lock().unwrap();
            let busy = split.download.in_use();
            let keep = split.download_connections().saturating_sub(busy);
            let n = idle.len().saturating_sub(keep);
            idle.drain(..n).collect()
        };
        futures::future::join_all(excess.into_iter().map(|p| async move {
            p.conn.quit().await;
            drop(p._token);
        }))
        .await;
    }

    async fn quit_all(&self) {
        let conns = std::mem::take(&mut *self.idle.lock().unwrap());
        futures::future::join_all(conns.into_iter().map(|p| async move {
            p.conn.quit().await;
            drop(p._token);
        }))
        .await;
    }
}

/// Downloads one batch of consecutive segments over a single connection with
/// pipelined `BODY` commands. A dropped connection is replaced and the batch
/// retried; articles the server reports missing are asked for again on a
/// fresh connection after 1, 2 and 4 s (a server can return 430 while it
/// fetches the article on demand).
async fn fetch_batch(
    pool: &ConnPool,
    batch: Vec<Segment>,
) -> Result<Vec<reborn_yenc::DecodedPart>, SourceError> {
    const ATTEMPTS: u32 = 3;
    let ids: Vec<&str> = batch.iter().map(|s| s.message_id.as_str()).collect();
    let _slot = match &pool.split {
        Some(split) => Some(split.download.acquire().await),
        None => None,
    };
    let mut attempt = 0;
    loop {
        attempt += 1;
        let mut pooled = match pool.take().await {
            Ok(pooled) => pooled,
            Err(e) if e.is_transient() && attempt < ATTEMPTS => {
                tokio::time::sleep(Duration::from_millis(500 * u64::from(attempt))).await;
                continue;
            }
            Err(e) => return Err(map_nntp_error(e)),
        };
        let bodies = match pooled.conn.body_pipelined(&ids).await {
            Ok(bodies) => bodies,
            Err(e) if e.is_transient() && attempt < ATTEMPTS => {
                // Unusable connection: dropped here (token included).
                tracing::debug!(error = %e, attempt, "NZB batch failed, retrying on a new connection");
                drop(pooled);
                tokio::time::sleep(Duration::from_millis(500 * u64::from(attempt))).await;
                continue;
            }
            Err(e) => return Err(map_nntp_error(e)),
        };
        let mut parts = Vec::with_capacity(batch.len());
        for (segment, body) in batch.iter().zip(bodies) {
            let mut body = body;
            for delay in [1, 2, 4] {
                if !matches!(body, Err(NntpError::NotFound)) {
                    break;
                }
                tokio::time::sleep(Duration::from_secs(delay)).await;
                pool.reconnect(&mut pooled).await.map_err(map_nntp_error)?;
                body = pooled.conn.body(&segment.message_id).await;
            }
            // On error `pooled` is dropped: it may be mid-response.
            parts.push(finish_article(body, &pool.fallbacks, segment, Some(&pool.name)).await?);
        }
        pool.put(pooled).await;
        return Ok(parts);
    }
}

/// Stages the available yEnc parts at their original offsets. Unavailable
/// and corrupt articles leave zero-filled holes for the PAR2 verifier.
/// With no trusted size and no readable article, returns `None`.
pub(crate) async fn stage_for_repair(
    config: &NntpConfig,
    fallbacks: &[NntpConfig],
    file: &NzbFile,
    fetch: &NzbFetch,
    path: &Path,
    expected_size: Option<u64>,
) -> Result<Option<u64>, SourceError> {
    const MAX_DATA_BYTES: u64 = 128 * 1024 * 1024 * 1024;
    const MAX_PARITY_BYTES: u64 = 4 * 1024 * 1024 * 1024;
    let max_size = if expected_size.is_some() {
        MAX_DATA_BYTES
    } else {
        MAX_PARITY_BYTES
    };
    if expected_size.is_some_and(|size| size > max_size) {
        return Err(SourceError::Unsupported(
            "PAR2 source file is too large".into(),
        ));
    }

    let mut config = config.clone();
    config.io_timeout_secs = config.io_timeout_secs.min(DOWNLOAD_IO_TIMEOUT_SECS);
    let fetch = fetch.clone().normalized();
    let pool = ConnPool {
        config,
        fallbacks: Arc::new(fallbacks.to_vec()),
        name: String::new(),
        idle: Mutex::new(Vec::new()),
        split: fetch.split,
    };
    let mut out = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .await
        .map_err(repair_disk_error)?;
    let mut segments = file.segments.clone();
    segments.sort_by_key(|s| s.number);
    let batches = segments.chunks(fetch.pipeline).map(<[Segment]>::to_vec);
    let mut batches = stream::iter(batches)
        .map(|batch| stage_batch(&pool, batch))
        .buffered(fetch.connections);
    let mut size = expected_size;
    let mut end = 0;
    while let Some(batch) = batches.next().await {
        for part in batch? {
            let Some(part_end) = part.offset.checked_add(part.data.len() as u64) else {
                continue;
            };
            if part.file_size > max_size
                || part.offset < end
                || part_end > part.file_size
                || size.is_some_and(|size| size != part.file_size)
            {
                continue;
            }
            size = Some(part.file_size);
            out.seek(std::io::SeekFrom::Start(part.offset))
                .await
                .map_err(repair_disk_error)?;
            out.write_all(&part.data).await.map_err(repair_disk_error)?;
            end = part_end;
        }
    }
    if let Some(size) = size {
        out.flush().await.map_err(repair_disk_error)?;
        out.set_len(size).await.map_err(repair_disk_error)?;
    }
    pool.quit_all().await;
    Ok(size)
}

async fn stage_batch(
    pool: &ConnPool,
    batch: Vec<Segment>,
) -> Result<Vec<reborn_yenc::DecodedPart>, SourceError> {
    let _slot = match &pool.split {
        Some(split) => Some(split.download.acquire().await),
        None => None,
    };
    let ids: Vec<_> = batch.iter().map(|s| s.message_id.as_str()).collect();
    let mut primary = pool.take().await.map_err(map_nntp_error)?;
    let bodies = primary
        .conn
        .body_pipelined(&ids)
        .await
        .map_err(map_nntp_error)?;
    let mut parts = Vec::with_capacity(batch.len());
    let mut missing = Vec::new();
    for (segment, body) in batch.iter().zip(bodies) {
        match body {
            Ok(body) => match decode_segment(segment, &body) {
                Ok(part) => parts.push(part),
                Err(_) => missing.push(segment),
            },
            Err(NntpError::NotFound) => missing.push(segment),
            Err(e) => return Err(map_nntp_error(e)),
        }
    }
    pool.put(primary).await;

    // Try the same download accounts in order, batching holes so an entirely
    // absent volume does not cost one connection or several seconds per article.
    for cfg in pool.fallbacks.iter() {
        if missing.is_empty() {
            break;
        }
        let Ok(mut conn) = NntpConnection::connect(cfg).await else {
            continue;
        };
        let ids: Vec<_> = missing.iter().map(|s| s.message_id.as_str()).collect();
        let bodies = conn.body_pipelined(&ids).await;
        conn.quit().await;
        if let Ok(bodies) = bodies {
            missing = missing
                .into_iter()
                .zip(bodies)
                .filter_map(|(segment, body)| {
                    if let Some(part) = body.ok().and_then(|b| decode_segment(segment, &b).ok()) {
                        parts.push(part);
                        None
                    } else {
                        Some(segment)
                    }
                })
                .collect();
        }
    }
    parts.sort_by_key(|part| part.offset);
    Ok(parts)
}

pub(crate) fn repair_disk_error(error: std::io::Error) -> SourceError {
    SourceError::Unexpected(format!("PAR2 temporary storage: {error}"))
}

/// Resolves a missing body against the other download accounts in order.
/// Those servers can also return 430 while fetching the article on demand.
async fn finish_article(
    body: Result<Vec<u8>, NntpError>,
    fallbacks: &[NntpConfig],
    segment: &Segment,
    name: Option<&str>,
) -> Result<reborn_yenc::DecodedPart, SourceError> {
    match body {
        Ok(body) => return decode_segment(segment, &body),
        Err(NntpError::NotFound) => {}
        Err(e) => return Err(map_nntp_error(e)),
    }
    for cfg in fallbacks {
        let Ok(mut conn) = NntpConnection::connect(cfg).await else {
            continue;
        };
        let body = conn.body_with_retries(cfg, &segment.message_id).await;
        conn.quit().await;
        if let Ok(body) = body {
            tracing::debug!("article found on a fallback download account");
            return decode_segment(segment, &body);
        }
    }
    let location = match name.filter(|name| name.len() <= 255) {
        Some(name) => format!("{}, segment {}", reborn_core::redact(name), segment.number),
        None => format!("segment {}", segment.number),
    };
    Err(SourceError::Gone(format!(
        "NZB article missing ({location})"
    )))
}

fn quoted_subject_name(subject: &str) -> Option<String> {
    let start = subject.find('"')? + 1;
    let end = subject[start..].find('"')? + start;
    let name = &subject[start..end];
    let name = name.trim();
    (!name.is_empty() && !name.chars().any(char::is_control)).then(|| name.to_owned())
}

fn map_nntp_error(e: NntpError) -> SourceError {
    if e.is_account_problem() {
        return SourceError::Auth(reborn_core::redact(&e.to_string()));
    }
    match e {
        NntpError::Timeout => SourceError::Temporary("NNTP request timed out".into()),
        NntpError::Io(e) => SourceError::Network(reborn_core::redact(&e.to_string())),
        e if e.is_transient() => SourceError::Temporary(reborn_core::redact(&e.to_string())),
        // Unexpected replies or protocol violations do not fix themselves by
        // asking again.
        e => SourceError::Unexpected(reborn_core::redact(&e.to_string())),
    }
}

fn decode_segment(segment: &Segment, body: &[u8]) -> Result<reborn_yenc::DecodedPart, SourceError> {
    let part = reborn_yenc::decode_part(body)
        .map_err(|e| SourceError::Unexpected(format!("corrupt NZB segment: {e}")))?;
    if part.part.is_some_and(|number| number != segment.number) {
        return Err(SourceError::Changed);
    }
    Ok(part)
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::TryStreamExt;
    use reborn_core::Secret;
    use reborn_nntp::Article;
    use reborn_testkit::nntp_server::{MockNntp, MockNntpConfig};
    use reborn_transfer::{
        CheckpointStore, Engine, EngineConfig, FileInput, Limits, Progress, TransferControl,
        transfer_job, verify,
    };

    #[tokio::test]
    async fn retries_an_article_that_becomes_available_after_first_read() {
        let server = MockNntp::start(MockNntpConfig::default()).await;
        let cfg = NntpConfig::new("127.0.0.1", server.addr.port(), false)
            .with_credentials("user", Secret::new("pass"));
        let id = "delayed@mock.example";
        let mut reader = NntpConnection::connect(&cfg).await.unwrap();
        assert!(matches!(reader.body(id).await, Err(NntpError::NotFound)));
        let sender_cfg = cfg.clone();
        let sender = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            let mut connection = NntpConnection::connect(&sender_cfg).await.unwrap();
            let article = Article::new(
                "poster@mock.example",
                &["alt.binaries.test".into()],
                "delayed",
                id,
                b"eventually available\r\n".to_vec(),
            )
            .unwrap();
            connection.post(&article).await.unwrap();
            connection.quit().await;
        });
        assert_eq!(
            reader.body_with_retries(&cfg, id).await.unwrap(),
            b"eventually available\r\n"
        );
        sender.await.unwrap();
    }

    /// Posts `data` as yEnc parts of `part` bytes and returns its NZB entry.
    async fn seed(config: &NntpConfig, data: &[u8], part: usize, tag: &str) -> NzbFile {
        let group = vec!["alt.binaries.test".to_string()];
        let parts = data.len().div_ceil(part);
        let mut connection = NntpConnection::connect(config).await.unwrap();
        let mut segments = Vec::new();
        for (i, chunk) in data.chunks(part).enumerate() {
            let id = format!("{tag}-{i}@mock.example");
            let mut body = Vec::new();
            reborn_yenc::encode_part(
                chunk,
                &reborn_yenc::PartHeader {
                    name: "original.mkv",
                    part: i as u32 + 1,
                    total: parts as u32,
                    file_size: data.len() as u64,
                    offset: (i * part) as u64,
                    file_crc32: (i + 1 == parts).then(|| crc32fast::hash(data)),
                    line_len: 128,
                },
                &mut body,
            )
            .unwrap();
            segments.push(Segment {
                number: i as u32 + 1,
                bytes: body.len() as u64,
                message_id: id.clone(),
            });
            let article =
                Article::new("poster@mock.example", &group, "original.mkv", &id, body).unwrap();
            connection.post(&article).await.unwrap();
        }
        connection.quit().await;
        NzbFile {
            poster: "poster@mock.example".into(),
            date: 1,
            subject: "\"original.mkv\" yEnc".into(),
            groups: group,
            segments,
        }
    }

    #[tokio::test]
    async fn archive_range_retries_a_missing_article_on_the_fallback() {
        use std::sync::atomic::Ordering;

        let primary = MockNntp::start(MockNntpConfig::default()).await;
        let fallback = MockNntp::start(MockNntpConfig::default()).await;
        let config = |server: &MockNntp| {
            NntpConfig::new("127.0.0.1", server.addr.port(), false)
                .with_credentials("user", Secret::new("pass"))
        };
        let data: Vec<u8> = (0..30_000u32).map(|i| (i % 251) as u8).collect();
        let mut file = seed(&config(&primary), &data, 10_000, "archive").await;
        file.subject = "\"archive.part02.rar\" yEnc".into();
        let id = file.segments[1].message_id.clone();
        let article = primary.article(&id).unwrap();
        primary.remove_article(&id);
        let (source, _, _) =
            NzbByteSource::inspect_with_fallbacks(config(&primary), vec![config(&fallback)], file)
                .await
                .unwrap();

        let make_available = async {
            tokio::time::timeout(Duration::from_secs(12), async {
                while fallback.state.connections_total.load(Ordering::SeqCst) == 0 {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("the fallback was queried");
            tokio::time::sleep(Duration::from_millis(200)).await;
            fallback.state.articles.lock().unwrap().insert(id, article);
        };
        let (opened, ()) = tokio::join!(source.open_range(10_234, 19_876), make_available);
        let chunks: Vec<Bytes> = opened.unwrap().stream.try_collect().await.unwrap();
        assert_eq!(chunks.concat(), data[10_234..19_876]);
        assert!(fallback.state.connections_total.load(Ordering::SeqCst) >= 2);
    }

    /// Regression (0.1.6 against usenet.farm): moving connections from the
    /// posters to the download opened the new ones before the old ones were
    /// closed, going over the account limit; the provider silently dropped
    /// connections and the job stalled. A server that refuses anything over
    /// the limit must never see it, however often the split changes.
    #[tokio::test]
    async fn adaptive_split_never_exceeds_the_account_connection_limit() {
        const LIMIT: usize = 6;
        let server = MockNntp::start(MockNntpConfig {
            max_connections: LIMIT,
            body_delay: std::time::Duration::from_millis(15),
            ..MockNntpConfig::default()
        })
        .await;
        let config = NntpConfig::new("127.0.0.1", server.addr.port(), false)
            .with_credentials("user", Secret::new("pass"));
        let data: Vec<u8> = (0..1_500_000u32).map(|i| (i * 7 % 251) as u8).collect();
        let file = seed(&config, &data, 8_000, "limit").await;
        // Seeding connection gone before measuring.
        while server
            .state
            .connections_active
            .load(std::sync::atomic::Ordering::SeqCst)
            > 0
        {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        server
            .state
            .max_concurrent_connections
            .store(0, std::sync::atomic::Ordering::SeqCst);

        let split =
            ConnectionSplit::adaptive(LIMIT).with_window(std::time::Duration::from_millis(40));
        let (source, size, name) = NzbByteSource::inspect(config.clone(), file).await.unwrap();
        let engine = Engine::new(
            EngineConfig {
                newsgroups: vec!["alt.binaries.test".into()],
                nntp_connections: LIMIT,
                segment_size: 16 * 1024,
                split: Some(Arc::clone(&split)),
                ..EngineConfig::default()
            },
            config.clone(),
            CheckpointStore::open_in_memory().unwrap(),
            Arc::new(Limits::unlimited()),
        )
        .unwrap();
        let result = transfer_job(
            &engine,
            "limit-test",
            vec![FileInput {
                file_id: "limit-file".into(),
                job_id: "limit-test".into(),
                original_name: name,
                path: Vec::new(),
                file_index: 0,
                file_count: 1,
                size,
                source: Arc::new(source.with_fetch(NzbFetch::with_split(Arc::clone(&split)))),
            }],
            &TransferControl::new(),
            &[Arc::new(Progress::default())],
        )
        .await;
        assert!(result.is_ok(), "{:?}", result.err());
        assert!(split.changes() >= 2, "the split must have moved: {split:?}");
        let peak = server
            .state
            .max_concurrent_connections
            .load(std::sync::atomic::Ordering::SeqCst);
        assert!(peak <= LIMIT, "peak {peak} connections, limit {LIMIT}");
        let reposted = verify::download_file(&config, &result.unwrap().nzb.files[0], None)
            .await
            .unwrap();
        let mut sha = reborn_core::ResumableSha256::new();
        sha.update(&data);
        assert_eq!(reposted.sha256, sha.finalize_hex());
    }

    /// Regression (0.1.7 against usenet.farm): an article missing in the
    /// middle of a file was treated as a dropped stream, so the engine
    /// re-read the file from the start again and again (26 times in 8
    /// minutes) instead of failing the job for good.
    #[tokio::test]
    async fn an_article_missing_mid_file_fails_the_job_without_reopening() {
        let server = MockNntp::start(MockNntpConfig::default()).await;
        let config = NntpConfig::new("127.0.0.1", server.addr.port(), false)
            .with_credentials("user", Secret::new("pass"));
        let data: Vec<u8> = (0..200_000u32).map(|i| (i * 13 % 251) as u8).collect();
        let file = seed(&config, &data, 10_000, "gap").await;
        let (source, size, name) = NzbByteSource::inspect(config.clone(), file.clone())
            .await
            .unwrap();
        server.remove_article(&file.segments[12].message_id);
        let engine = Engine::new(
            EngineConfig {
                newsgroups: vec!["alt.binaries.test".into()],
                segment_size: 16 * 1024,
                max_source_reopens: 5,
                backoff_base: std::time::Duration::from_millis(10),
                ..EngineConfig::default()
            },
            config.clone(),
            CheckpointStore::open_in_memory().unwrap(),
            Arc::new(Limits::unlimited()),
        )
        .unwrap();
        let started = std::time::Instant::now();
        let connections_before = server
            .state
            .connections_total
            .load(std::sync::atomic::Ordering::SeqCst);
        let Err(e) = transfer_job(
            &engine,
            "gap-test",
            vec![FileInput {
                file_id: "gap-file".into(),
                job_id: "gap-test".into(),
                original_name: name,
                path: Vec::new(),
                file_index: 0,
                file_count: 1,
                size,
                source: Arc::new(source),
            }],
            &TransferControl::new(),
            &[Arc::new(Progress::default())],
        )
        .await
        else {
            panic!("a file with a missing article cannot be republished");
        };
        assert!(e.is_permanent(), "{e:?}");
        assert!(!e.is_retryable(), "{e:?}");
        assert!(e.to_string().contains("original.mkv, segment 13"), "{e}");
        // One pass (with the 1+2+4 s re-asks for the missing article), not
        // one per reopen.
        assert!(started.elapsed() < std::time::Duration::from_secs(15));
        let opened = server
            .state
            .connections_total
            .load(std::sync::atomic::Ordering::SeqCst)
            - connections_before;
        assert!(opened <= 8, "the source was reopened: {opened} connections");
    }

    /// Resuming at an offset starts at the segment that holds it: before,
    /// every reopen downloaded (and threw away) the whole file up to there.
    #[tokio::test]
    async fn opening_at_an_offset_skips_the_segments_before_it() {
        let server = MockNntp::start(MockNntpConfig::default()).await;
        let config = NntpConfig::new("127.0.0.1", server.addr.port(), false)
            .with_credentials("user", Secret::new("pass"));
        let data: Vec<u8> = (0..100_000u32).map(|i| (i * 31 % 251) as u8).collect();
        let file = seed(&config, &data, 10_000, "resume").await;
        let (source, size, _) = NzbByteSource::inspect(config, file).await.unwrap();
        assert_eq!(size, data.len() as u64);
        for offset in [0u64, 9_999, 10_000, 73_456, 99_999, 100_000] {
            let before = server
                .state
                .bodies_served
                .load(std::sync::atomic::Ordering::SeqCst);
            let mut stream = source.open(offset).await.unwrap().stream;
            let mut got = Vec::new();
            while let Some(chunk) = stream.next().await {
                got.extend_from_slice(&chunk.unwrap());
            }
            assert_eq!(got, data[offset as usize..], "offset {offset}");
            let served = server
                .state
                .bodies_served
                .load(std::sync::atomic::Ordering::SeqCst)
                - before;
            let needed = 10 - offset / 10_000;
            // The segments from `offset` on, plus the one that checks it.
            assert!(
                served <= needed + 1,
                "offset {offset}: {served} bodies for {needed}"
            );
        }
    }

    #[tokio::test]
    async fn missing_articles_are_a_permanent_failure() {
        let server = MockNntp::start(MockNntpConfig::default()).await;
        let config = NntpConfig::new("127.0.0.1", server.addr.port(), false)
            .with_credentials("user", Secret::new("pass"));
        let file = NzbFile {
            poster: "poster@mock.example".into(),
            date: 1,
            subject: "\"expired.mkv\" yEnc".into(),
            groups: vec!["alt.binaries.test".into()],
            segments: vec![Segment {
                number: 1,
                bytes: 1_000,
                message_id: "expired@mock.example".into(),
            }],
        };
        let Err(e) = NzbByteSource::inspect(config, file).await else {
            panic!("an NZB whose articles are missing must not resolve");
        };
        assert!(matches!(e, SourceError::Gone(_)), "{e:?}");
        assert!(e.to_string().contains("expired.mkv, segment 1"), "{e}");
        assert!(!e.is_transient());
        // The coordinator is told not to requeue it.
        let e = crate::runner::WorkerError::Source(e);
        assert!(e.is_permanent() && !e.is_account_problem());
    }

    #[tokio::test]
    async fn republishes_external_articles_with_new_names_and_identical_bytes() {
        let server = MockNntp::start(MockNntpConfig::default()).await;
        let config = NntpConfig::new("127.0.0.1", server.addr.port(), false)
            .with_credentials("user", Secret::new("pass"));
        let data = b"sample content".repeat(12_000);
        let group = vec!["alt.binaries.test".to_string()];
        let mut connection = NntpConnection::connect(&config).await.unwrap();
        let mut segments = Vec::new();
        const PART: usize = 10_000;
        let parts = data.len().div_ceil(PART);
        for (i, chunk) in data.chunks(PART).enumerate() {
            let id = format!("source-{i}@mock.example");
            let mut body = Vec::new();
            reborn_yenc::encode_part(
                chunk,
                &reborn_yenc::PartHeader {
                    name: "original.mkv",
                    part: i as u32 + 1,
                    total: parts as u32,
                    file_size: data.len() as u64,
                    offset: (i * PART) as u64,
                    file_crc32: (i + 1 == parts).then(|| crc32fast::hash(&data)),
                    line_len: 128,
                },
                &mut body,
            )
            .unwrap();
            segments.push(Segment {
                number: i as u32 + 1,
                bytes: body.len() as u64,
                message_id: id.clone(),
            });
            let article =
                Article::new("poster@mock.example", &group, "original.mkv", &id, body).unwrap();
            connection.post(&article).await.unwrap();
        }
        connection.quit().await;
        let file = NzbFile {
            poster: "poster@mock.example".into(),
            date: 1,
            subject: "\"original.mkv\" yEnc".into(),
            groups: group.clone(),
            segments,
        };
        // Pipelined, parallel download sharing 4 connections with the posters.
        let split = ConnectionSplit::fixed(4, 2);
        let (source, size, name) = NzbByteSource::inspect(config.clone(), file.clone())
            .await
            .unwrap();
        let source = source.with_fetch(NzbFetch {
            connections: 3,
            pipeline: 3,
            split: None,
        });
        let offset = 90_000;
        let opened = source.open(offset as u64).await.unwrap();
        assert_eq!(opened.start_offset, offset as u64);
        let actual: Vec<Bytes> = opened.stream.try_collect().await.unwrap();
        assert_eq!(actual.concat(), data[offset..]);
        let engine = Engine::new(
            EngineConfig {
                newsgroups: group,
                nntp_connections: 4,
                split: Some(Arc::clone(&split)),
                ..EngineConfig::default()
            },
            config.clone(),
            CheckpointStore::open_in_memory().unwrap(),
            Arc::new(Limits::unlimited()),
        )
        .unwrap();
        let result = transfer_job(
            &engine,
            "source-test",
            vec![FileInput {
                file_id: "file-test".into(),
                job_id: "source-test".into(),
                original_name: name.clone(),
                path: Vec::new(),
                file_index: 0,
                file_count: 1,
                size,
                source: Arc::new(source.with_fetch(NzbFetch::with_split(Arc::clone(&split)))),
            }],
            &TransferControl::new(),
            &[Arc::new(Progress::default())],
        )
        .await
        .unwrap();
        assert!(
            server
                .state
                .max_concurrent_connections
                .load(std::sync::atomic::Ordering::SeqCst)
                <= 5,
            "download + posting must stay within the split (+1 for the test's reader)"
        );
        let original = verify::download_file(&config, &file, None).await.unwrap();
        let reposted = verify::download_file(&config, &result.nzb.files[0], None)
            .await
            .unwrap();
        assert_eq!(reposted.sha256, original.sha256);
        assert_ne!(reposted.name, original.name);
        assert_ne!(
            result.nzb.files[0].segments[0].message_id,
            file.segments[0].message_id
        );
    }

    #[tokio::test]
    async fn reads_nzb_with_per_article_obfuscated_yenc_names() {
        let server = MockNntp::start(MockNntpConfig::default()).await;
        let config = NntpConfig::new("127.0.0.1", server.addr.port(), false)
            .with_credentials("user", Secret::new("pass"));
        let data: Vec<u8> = (0..45_000u32).map(|i| (i * 17 % 251) as u8).collect();
        let group = vec!["alt.binaries.test".to_string()];
        let mut connection = NntpConnection::connect(&config).await.unwrap();
        let mut segments = Vec::new();
        const PART: usize = 10_000;
        let parts = data.len().div_ceil(PART);
        for (i, chunk) in data.chunks(PART).enumerate() {
            let id = format!("obf-{i}@mock.example");
            let yenc_name = format!("rand_{i:04}.bin");
            let mut body = Vec::new();
            reborn_yenc::encode_part(
                chunk,
                &reborn_yenc::PartHeader {
                    name: &yenc_name,
                    part: i as u32 + 1,
                    total: parts as u32,
                    file_size: data.len() as u64,
                    offset: (i * PART) as u64,
                    file_crc32: (i + 1 == parts).then(|| crc32fast::hash(&data)),
                    line_len: 128,
                },
                &mut body,
            )
            .unwrap();
            segments.push(Segment {
                number: i as u32 + 1,
                bytes: body.len() as u64,
                message_id: id.clone(),
            });
            let article =
                Article::new("poster@mock.example", &group, &yenc_name, &id, body).unwrap();
            connection.post(&article).await.unwrap();
        }
        connection.quit().await;
        let file = NzbFile {
            poster: "poster@mock.example".into(),
            date: 1,
            subject: "\"obfuscated.mkv\" yEnc".into(),
            groups: group,
            segments,
        };
        let (source, size, name) = NzbByteSource::inspect(config, file).await.unwrap();
        assert_eq!(size, data.len() as u64);
        assert_eq!(name, "obfuscated.mkv");

        let full: Vec<Bytes> = source
            .open(0)
            .await
            .unwrap()
            .stream
            .try_collect()
            .await
            .unwrap();
        assert_eq!(full.concat(), data);

        let mid = 23_456usize;
        let ranged: Vec<Bytes> = source
            .open(mid as u64)
            .await
            .unwrap()
            .stream
            .try_collect()
            .await
            .unwrap();
        assert_eq!(ranged.concat(), data[mid..]);
    }

    #[tokio::test]
    async fn open_range_fetches_only_covering_segments() {
        use std::sync::atomic::Ordering;

        let server = MockNntp::start(MockNntpConfig::default()).await;
        let config = NntpConfig::new("127.0.0.1", server.addr.port(), false)
            .with_credentials("user", Secret::new("pass"));
        // 20 segments of 10 KiB each = 200 KiB total.
        let data: Vec<u8> = (0..200_000u32).map(|i| (i * 19 % 251) as u8).collect();
        let file = seed(&config, &data, 10_000, "bounded").await;
        let (source, size, _) = NzbByteSource::inspect(config, file).await.unwrap();
        assert_eq!(size, data.len() as u64);
        let source = source.with_fetch(NzbFetch {
            connections: 4,
            pipeline: 2,
            split: None,
        });

        let before = server.state.bodies_served.load(Ordering::SeqCst);
        // Three bounded windows (head, mid, tail) each straddling 2 segments -> 6 BODY calls max.
        for (start, end) in [(0usize, 12_000usize), (95_000, 105_000), (188_000, 200_000)] {
            let opened = source.open_range(start as u64, end as u64).await.unwrap();
            assert_eq!(opened.start_offset, start as u64);
            let actual: Vec<Bytes> = opened.stream.try_collect().await.unwrap();
            assert_eq!(actual.concat(), data[start..end], "range {start}..{end}");
        }
        let bodies = server.state.bodies_served.load(Ordering::SeqCst) - before;
        assert_eq!(
            bodies, 6,
            "bounded reads must fetch only the 6 covering segments, not prefetch the 20-segment NZB"
        );
    }
}

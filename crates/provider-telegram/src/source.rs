use crate::{TelegramApi, TgError, TgFileRef};
use async_trait::async_trait;
use bytes::Bytes;
use futures::{StreamExt, stream};
use reborn_providers::{ByteSource, NameHints, OpenedStream, SourceError, Validators};
use std::sync::Arc;
use std::time::Duration;

/// Bytes asked for in each request. Telegram accepts 1 MiB-aligned file reads.
pub const CHUNK: u64 = 1024 * 1024;
/// Keep up to 16 MiB in flight per stream to cover request latency.
const IN_FLIGHT: usize = 16;
/// Tries for one part before the stream fails.
const ATTEMPTS: u32 = 4;
/// Longest flood wait slept through inside a stream.
const MAX_FLOOD_SLEEP: u64 = 60;

/// One Telegram file as a ranged byte source.
pub struct TelegramByteSource {
    api: Arc<dyn TelegramApi>,
    file: TgFileRef,
}

impl TelegramByteSource {
    pub fn new(api: Arc<dyn TelegramApi>, file: TgFileRef) -> Self {
        Self { api, file }
    }

    fn stream(&self, start: u64, end: u64) -> OpenedStream {
        let end = end.min(self.file.size);
        let first = start - start % CHUNK;
        let offsets = (first..end).step_by(CHUNK as usize);
        let (api, file) = (self.api.clone(), self.file.clone());
        let parts = stream::iter(offsets)
            .map(move |off| {
                let (api, file) = (api.clone(), file.clone());
                async move { (off, read_with_retries(api.as_ref(), &file, off).await) }
            })
            .buffered(IN_FLIGHT)
            .map(move |(off, r)| {
                let bytes = r?;
                // trim to [start, end)
                let lo = start.saturating_sub(off).min(bytes.len() as u64) as usize;
                let hi = (end - off).min(bytes.len() as u64) as usize;
                if hi < lo {
                    return Err(SourceError::Unexpected("telegram short read".into()));
                }
                Ok(bytes.slice(lo..hi))
            })
            .filter(|r| futures::future::ready(!matches!(r, Ok(b) if b.is_empty())));
        OpenedStream {
            stream: parts.boxed(),
            start_offset: start,
            validators: Validators {
                size: Some(self.file.size),
                etag: Some(self.file.key()),
                last_modified: None,
            },
            range_supported: true,
            name_hints: NameHints {
                content_disposition: Some(self.file.name.clone()),
                url_path: None,
            },
        }
    }
}

async fn read_with_retries(
    api: &dyn TelegramApi,
    file: &TgFileRef,
    off: u64,
) -> Result<Bytes, SourceError> {
    let mut attempt = 0;
    loop {
        attempt += 1;
        match api.read_chunk(file, off).await {
            Ok(b) => {
                let expected = CHUNK.min(file.size - off) as usize;
                if b.len() != expected {
                    tracing::warn!(
                        offset = off,
                        got = b.len(),
                        expected,
                        dc = file.dc_id,
                        "telegram read: unexpected chunk size"
                    );
                    return Err(SourceError::Changed);
                }
                return Ok(b);
            }
            Err(TgError::Flood(s)) if attempt < ATTEMPTS && s <= MAX_FLOOD_SLEEP => {
                tokio::time::sleep(Duration::from_secs(s.max(1))).await;
            }
            Err(TgError::Network(_)) if attempt < ATTEMPTS => {
                tokio::time::sleep(Duration::from_millis(500 * u64::from(attempt))).await;
            }
            Err(e) => {
                tracing::warn!(offset = off, dc = file.dc_id, attempt, error = ?e, "telegram read failed");
                return Err(e.into());
            }
        }
    }
}

#[async_trait]
impl ByteSource for TelegramByteSource {
    async fn open(&self, offset: u64) -> Result<OpenedStream, SourceError> {
        self.open_range(offset, self.file.size).await
    }

    async fn open_range(&self, start: u64, end: u64) -> Result<OpenedStream, SourceError> {
        if start > self.file.size {
            return Err(SourceError::Unexpected("range past the end".into()));
        }
        Ok(self.stream(start, end.max(start)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SearchCursor, SearchPage, TgPeer};
    use futures::TryStreamExt;
    use std::sync::Mutex;

    struct Mem {
        data: Vec<u8>,
        fail_first: Mutex<u32>,
        delay: Duration,
    }

    #[async_trait]
    impl TelegramApi for Mem {
        async fn search(&self, _: &str, _: Option<&SearchCursor>) -> Result<SearchPage, TgError> {
            Ok(SearchPage::default())
        }
        async fn read_chunk(&self, _: &TgFileRef, off: u64) -> Result<Bytes, TgError> {
            assert_eq!(off % CHUNK, 0);
            {
                let mut f = self.fail_first.lock().unwrap();
                if *f > 0 {
                    *f -= 1;
                    return Err(TgError::Network("reset".into()));
                }
            }
            if !self.delay.is_zero() {
                let delay = if (off / CHUNK).is_multiple_of(IN_FLIGHT as u64) {
                    self.delay
                } else {
                    self.delay / 2
                };
                tokio::time::sleep(delay).await;
            }
            let end = (off + CHUNK).min(self.data.len() as u64);
            Ok(Bytes::copy_from_slice(
                &self.data[off as usize..end as usize],
            ))
        }
    }

    fn source(len: usize, fail: u32, delay: Duration) -> (TelegramByteSource, Vec<u8>) {
        let data: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
        let file = TgFileRef {
            peer: TgPeer::Chat { id: 1 },
            msg_id: 1,
            doc_id: 1,
            access_hash: 0,
            file_reference: vec![],
            dc_id: 2,
            size: len as u64,
            name: "x.mkv".into(),
            text: None,
        };
        let api = Arc::new(Mem {
            data: data.clone(),
            fail_first: Mutex::new(fail),
            delay,
        });
        (TelegramByteSource::new(api, file), data)
    }

    async fn read(s: &TelegramByteSource, a: u64, b: u64) -> Vec<u8> {
        let o = s.open_range(a, b).await.unwrap();
        assert_eq!(o.start_offset, a);
        let parts: Vec<Bytes> = o.stream.try_collect().await.unwrap();
        parts.concat()
    }

    #[tokio::test]
    async fn ranges() {
        let len = 3 * CHUNK as usize + 1234;
        let (s, data) = source(len, 0, Duration::ZERO);
        assert_eq!(read(&s, 0, len as u64).await, data);
        let (a, b) = (CHUNK - 10, 2 * CHUNK + 77);
        assert_eq!(read(&s, a, b).await, &data[a as usize..b as usize]);
        assert_eq!(read(&s, 5, 6).await, &data[5..6]);
        let tail = len as u64 - 3;
        assert_eq!(read(&s, tail, u64::MAX).await, &data[tail as usize..]);
        assert!(read(&s, len as u64, len as u64).await.is_empty());
        let o = s.open(0).await.unwrap();
        assert_eq!(o.validators.size, Some(len as u64));
    }

    #[tokio::test]
    async fn retries_network_errors() {
        let (s, data) = source(CHUNK as usize * 2, 2, Duration::ZERO);
        assert_eq!(read(&s, 0, data.len() as u64).await, data);
    }

    #[tokio::test(start_paused = true)]
    async fn pipelines_delayed_parts_and_delivers_them_in_order() {
        let len = 32 * CHUNK as usize;
        let delay = Duration::from_millis(250);
        let (s, data) = source(len, 0, delay);
        let started = tokio::time::Instant::now();
        assert_eq!(read(&s, 0, len as u64).await, data);
        assert_eq!(started.elapsed(), 2 * delay);
    }
}

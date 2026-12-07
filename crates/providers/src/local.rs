//! [`ByteSource`] over a file on the local disk (the «Subir» tab uploads
//! files the user picked, without any origin service).

use crate::{ByteSource, NameHints, OpenedStream, SourceError, Validators};
use async_trait::async_trait;
use bytes::Bytes;
use futures::StreamExt;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;
use tokio::io::{AsyncReadExt, AsyncSeekExt};

/// Read size per chunk: large enough for few syscalls, small enough to keep
/// the engine's buffer budget meaningful.
const CHUNK: usize = 1024 * 1024;

/// Streams a local file from any offset. Size and modification time are the
/// validators, so a file changed between runs restarts cleanly instead of
/// mixing old and new bytes.
#[derive(Debug, Clone)]
pub struct LocalFileSource {
    path: PathBuf,
}

/// Size and modification time (seconds since the epoch) of a local file.
pub fn local_file_validators(path: &Path) -> std::io::Result<(u64, Option<u64>)> {
    let meta = std::fs::metadata(path)?;
    if !meta.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs());
    Ok((meta.len(), mtime))
}

impl LocalFileSource {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

fn io_err(e: std::io::Error) -> SourceError {
    match e.kind() {
        std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied => {
            SourceError::Unavailable(format!("local file: {e}"))
        }
        _ => SourceError::Temporary(format!("local file: {e}")),
    }
}

#[async_trait]
impl ByteSource for LocalFileSource {
    async fn open(&self, offset: u64) -> Result<OpenedStream, SourceError> {
        let path = self.path.clone();
        let (size, mtime) = tokio::task::spawn_blocking(move || local_file_validators(&path))
            .await
            .map_err(|e| SourceError::Temporary(e.to_string()))?
            .map_err(io_err)?;
        if offset > size {
            return Err(SourceError::Changed);
        }
        let mut file = tokio::fs::File::open(&self.path).await.map_err(io_err)?;
        if offset > 0 {
            file.seek(std::io::SeekFrom::Start(offset))
                .await
                .map_err(io_err)?;
        }
        let remaining = size - offset;
        let stream =
            futures::stream::unfold((file, remaining), |(mut file, remaining)| async move {
                if remaining == 0 {
                    return None;
                }
                let want = remaining.min(CHUNK as u64) as usize;
                let mut buf = vec![0u8; want];
                match file.read(&mut buf).await {
                    // Shorter than its size at open: the file changed.
                    Ok(0) => Some((Err(SourceError::Changed), (file, 0))),
                    Ok(n) => {
                        buf.truncate(n);
                        Some((Ok(Bytes::from(buf)), (file, remaining - n as u64)))
                    }
                    Err(e) => Some((Err(io_err(e)), (file, 0))),
                }
            })
            .boxed();
        Ok(OpenedStream {
            stream,
            start_offset: offset,
            validators: Validators {
                size: Some(size),
                etag: None,
                last_modified: mtime.map(|m| m.to_string()),
            },
            range_supported: true,
            name_hints: NameHints {
                content_disposition: None,
                url_path: self
                    .path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned()),
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn read_all(src: &LocalFileSource, offset: u64) -> Vec<u8> {
        let opened = src.open(offset).await.unwrap();
        assert_eq!(opened.start_offset, offset);
        let chunks: Vec<_> = opened.stream.collect().await;
        chunks
            .into_iter()
            .flat_map(|c| c.unwrap().to_vec())
            .collect()
    }

    #[tokio::test]
    async fn streams_from_any_offset() {
        let dir = std::env::temp_dir().join(format!("reborn-local-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.bin");
        let data: Vec<u8> = (0..(CHUNK * 2 + 123)).map(|i| (i % 251) as u8).collect();
        std::fs::write(&path, &data).unwrap();
        let src = LocalFileSource::new(&path);
        assert_eq!(read_all(&src, 0).await, data);
        assert_eq!(read_all(&src, 1000).await, data[1000..]);
        assert_eq!(read_all(&src, data.len() as u64).await, Vec::<u8>::new());
        let opened = src.open(0).await.unwrap();
        assert_eq!(opened.validators.size, Some(data.len() as u64));
        assert!(opened.validators.last_modified.is_some());
        assert!(matches!(
            src.open(data.len() as u64 + 1).await,
            Err(SourceError::Changed)
        ));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn missing_file_is_unavailable() {
        let src = LocalFileSource::new("/definitely/not/here.mkv");
        assert!(matches!(
            src.open(0).await,
            Err(SourceError::Unavailable(_))
        ));
    }
}

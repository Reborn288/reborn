//! In-memory Telegram account for tests (worker, UI backends).

use crate::{CHUNK, SearchCursor, SearchPage, TelegramApi, TgError, TgFileRef, TgFound, TgPeer};
use async_trait::async_trait;
use bytes::Bytes;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};

/// A file of the mock account.
pub struct MockFile {
    pub found: TgFound,
    pub data: Vec<u8>,
}

/// Files the search finds by name; reads served from memory.
#[derive(Default)]
pub struct MockTelegram {
    files: Mutex<Vec<MockFile>>,
    /// The next reads that fail with a short flood wait.
    pub flood_next: AtomicU32,
    /// Reads served (requests of [`CHUNK`]).
    pub reads: AtomicU32,
}

impl MockTelegram {
    /// Adds a file sent in `chat` (`peer`) and returns its reference.
    pub fn add(&self, peer: TgPeer, chat: &str, name: &str, data: Vec<u8>) -> TgFileRef {
        self.add_with_text(peer, chat, name, None, data)
    }

    /// As [`Self::add`], with the text of the message.
    pub fn add_with_text(
        &self,
        peer: TgPeer,
        chat: &str,
        name: &str,
        text: Option<&str>,
        data: Vec<u8>,
    ) -> TgFileRef {
        let mut files = self.files.lock().unwrap();
        let msg_id = files.len() as i32 + 1;
        let file = TgFileRef {
            peer,
            msg_id,
            doc_id: 1000 + i64::from(msg_id),
            access_hash: 7,
            file_reference: vec![msg_id as u8],
            dc_id: 2,
            size: data.len() as u64,
            name: name.into(),
            text: text.map(str::to_string),
        };
        files.push(MockFile {
            found: TgFound {
                file: file.clone(),
                chat: chat.into(),
                date: 1_700_000_000 + i64::from(msg_id),
                mime: "application/octet-stream".into(),
                caption: text.and_then(|t| t.lines().next()).map(str::to_string),
            },
            data,
        });
        file
    }
}

#[async_trait]
impl TelegramApi for MockTelegram {
    async fn search(
        &self,
        query: &str,
        cursor: Option<&SearchCursor>,
    ) -> Result<SearchPage, TgError> {
        let q = query.to_lowercase();
        let skip = cursor
            .and_then(|c| c.documents.as_ref())
            .map_or(0, |o| o.id as usize);
        let files = self.files.lock().unwrap();
        let all: Vec<TgFound> = files
            .iter()
            .filter(|f| f.found.file.name.to_lowercase().contains(&q))
            .map(|f| f.found.clone())
            .collect();
        let page: Vec<_> = all.iter().skip(skip).take(2).cloned().collect();
        let next = (skip + page.len() < all.len()).then(|| SearchCursor {
            documents: Some(crate::types::Offset {
                rate: 0,
                peer: None,
                id: (skip + page.len()) as i32,
            }),
            videos: None,
        });
        Ok(SearchPage {
            results: page,
            next,
        })
    }

    async fn read_chunk(&self, file: &TgFileRef, offset: u64) -> Result<Bytes, TgError> {
        assert_eq!(offset % CHUNK, 0, "unaligned read");
        if self
            .flood_next
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok()
        {
            return Err(TgError::Flood(1));
        }
        self.reads.fetch_add(1, Ordering::SeqCst);
        let files = self.files.lock().unwrap();
        let f = files
            .iter()
            .find(|f| f.found.file.doc_id == file.doc_id)
            .ok_or(TgError::Gone)?;
        let start = (offset as usize).min(f.data.len());
        let end = (start + CHUNK as usize).min(f.data.len());
        Ok(Bytes::copy_from_slice(&f.data[start..end]))
    }
}

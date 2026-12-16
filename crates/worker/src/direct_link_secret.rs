//! Stores the canonical direct-link batch under its existing job digest.

use crate::secrets::{SecretError, SecretStore};
use reborn_core::Secret;

// Windows Credential Manager allows 2560 bytes when set_password encodes a
// value as UTF-16. Use the same portable storage format on all platforms.
const MAX_UTF16_UNITS: usize = 1280;
const PARTS_PREFIX: &str = "reborn-direct-links-v1:";

pub(crate) fn save(store: &dyn SecretStore, name: &str, links: &Secret) -> Result<(), SecretError> {
    let mut remaining = links.expose();
    let first = take_part(&mut remaining);
    if remaining.is_empty() {
        return store.set_job_secret(name, links);
    }

    // The digest in `name` identifies the exact payload. Concurrent or
    // interrupted attempts write identical parts and can safely retry.
    // Publish the manifest only after every part has been stored.
    store.set_job_secret(&part_name(name, 0), &Secret::new(first))?;
    let mut count = 1;
    while !remaining.is_empty() {
        store.set_job_secret(
            &part_name(name, count),
            &Secret::new(take_part(&mut remaining)),
        )?;
        count += 1;
    }
    store.set_job_secret(name, &Secret::new(format!("{PARTS_PREFIX}{count}")))
}

pub(crate) fn load(store: &dyn SecretStore, name: &str) -> Result<Option<Secret>, SecretError> {
    let Some(saved) = store.get(name)? else {
        return Ok(None);
    };
    let Some(count) = saved.expose().strip_prefix(PARTS_PREFIX) else {
        // Existing jobs saved the full list at this same key.
        return Ok(Some(saved));
    };
    let Ok(count @ 2..) = count.parse::<usize>() else {
        return Ok(None);
    };

    let mut parts = Vec::new();
    for index in 0..count {
        let Some(part) = store.get(&part_name(name, index))? else {
            return Ok(None);
        };
        parts.push(part);
    }
    Ok(Some(Secret::new(
        parts.iter().map(Secret::expose).collect::<String>(),
    )))
}

fn take_part<'a>(remaining: &mut &'a str) -> &'a str {
    let mut units = 0;
    let end = remaining
        .char_indices()
        .find_map(|(offset, ch)| {
            units += ch.len_utf16();
            (units > MAX_UTF16_UNITS).then_some(offset)
        })
        .unwrap_or(remaining.len());
    let (part, rest) = remaining.split_at(end);
    *remaining = rest;
    part
}

fn part_name(name: &str, index: usize) -> String {
    format!("{name}.part.{index}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secrets::MemorySecretStore;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Default)]
    struct LimitedStore {
        entries: MemorySecretStore,
        fail_at: AtomicUsize,
        writes: AtomicUsize,
    }

    impl SecretStore for LimitedStore {
        fn get(&self, name: &str) -> Result<Option<Secret>, SecretError> {
            self.entries.get(name)
        }

        fn set(&self, name: &str, value: &Secret) -> Result<(), SecretError> {
            let write = self.writes.fetch_add(1, Ordering::Relaxed) + 1;
            if value.expose().encode_utf16().count() > MAX_UTF16_UNITS
                || write == self.fail_at.load(Ordering::Relaxed)
            {
                return Err(SecretError::Backend("test write rejected".into()));
            }
            self.entries.set(name, value)
        }

        fn delete(&self, name: &str) -> Result<(), SecretError> {
            self.entries.delete(name)
        }

        fn describe(&self) -> &'static str {
            "size-limited mock keyring"
        }
    }

    #[test]
    fn preserves_legacy_single_entry_and_splits_large_utf16_batches() {
        let store = LimitedStore::default();
        let name = "direct.test";
        let legacy = Secret::new("https://example.test/old?signature=mock");
        store.set(name, &legacy).unwrap();
        assert_eq!(
            load(&store, name).unwrap().unwrap().expose(),
            legacy.expose()
        );

        let exact_limit = Secret::new("x".repeat(MAX_UTF16_UNITS));
        save(&store, name, &exact_limit).unwrap();
        assert_eq!(
            store.get(name).unwrap().unwrap().expose(),
            exact_limit.expose()
        );

        // Includes a single URL too large for one entry and a surrogate pair
        // which cannot fit at the end of the first chunk.
        let prefix = "https://example.test/long?signature=";
        let long = Secret::new(format!(
            "{prefix}{}🔒{}\nhttps://example.test/next?signature=mock",
            "x".repeat(MAX_UTF16_UNITS - prefix.len() - 1),
            "y".repeat(MAX_UTF16_UNITS),
        ));
        save(&store, name, &long).unwrap();
        assert!(
            store
                .get(name)
                .unwrap()
                .unwrap()
                .expose()
                .starts_with(PARTS_PREFIX)
        );
        assert_eq!(load(&store, name).unwrap().unwrap().expose(), long.expose());
        store.delete(&part_name(name, 1)).unwrap();
        assert!(load(&store, name).unwrap().is_none());
    }

    #[test]
    fn interrupted_write_is_invisible_and_retry_restores_the_whole_batch() {
        let store = LimitedStore::default();
        let name = "direct.interrupted";
        let links = Secret::new(format!(
            "https://example.test/file?token={}",
            "x".repeat(2000)
        ));
        store.fail_at.store(2, Ordering::Relaxed);
        assert!(save(&store, name, &links).is_err());
        assert!(load(&store, name).unwrap().is_none());
        assert!(store.get(&part_name(name, 0)).unwrap().is_some());

        save(&store, name, &links).unwrap();
        assert_eq!(
            load(&store, name).unwrap().unwrap().expose(),
            links.expose()
        );
    }
}

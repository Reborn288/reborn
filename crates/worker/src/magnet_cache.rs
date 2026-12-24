//! Whether AllDebrid already has a torrent. Its API only tells after adding the
//! magnet to the account, so the ones it does not have are removed again.
//! Magnets the user already had are never touched.

use reborn_provider_alldebrid::AllDebridClient;
use reborn_providers::SourceError;
use std::collections::{BTreeMap, HashSet};

/// Magnets sent in one request.
const BATCH: usize = 10;
/// `statusCode` of a magnet ready to download.
const READY: u32 = 4;

/// Checks the info hashes (40 hexadecimal digits). One that AllDebrid refuses
/// counts as not available.
pub async fn check(
    client: &AllDebridClient,
    hashes: &[String],
) -> Result<BTreeMap<String, bool>, SourceError> {
    let mut found = BTreeMap::new();
    let mut todo: Vec<String> = hashes.iter().map(|h| h.to_ascii_lowercase()).collect();
    todo.sort();
    todo.dedup();
    if todo.is_empty() {
        return Ok(found);
    }
    let mut own = HashSet::new();
    for magnet in client.magnets().await? {
        own.extend(magnet.id);
        if magnet.status_code == READY
            && let Some(hash) = magnet.hash.map(|h| h.to_ascii_lowercase())
            && todo.contains(&hash)
        {
            found.insert(hash, true);
        }
    }
    todo.retain(|hash| !found.contains_key(hash));
    for batch in todo.chunks(BATCH) {
        let magnets: Vec<_> = batch
            .iter()
            .map(|hash| format!("magnet:?xt=urn:btih:{hash}"))
            .collect();
        let replies = client.magnets_upload(&magnets).await?;
        for (i, reply) in replies.into_iter().enumerate() {
            let ready = reply.ready && reply.error.is_none();
            if !ready
                && let Some(id) = reply.id
                && !own.contains(&id)
                && let Err(error) = client.magnet_delete(id).await
            {
                tracing::warn!(%error, "could not remove a magnet that is not cached");
            }
            let hash = reply
                .hash
                .map(|h| h.to_ascii_lowercase())
                .filter(|h| batch.contains(h))
                .or_else(|| batch.get(i).cloned());
            if let Some(hash) = hash {
                found.insert(hash, ready);
            }
        }
        for hash in batch {
            found.entry(hash.clone()).or_insert(false);
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use reborn_core::Secret;
    use reborn_provider_alldebrid::AllDebridConfig;
    use reborn_providers::net_guard::NetPolicy;
    use reborn_testkit::alldebrid_mock::{AllDebridMock, MOCK_API_KEY, MockMagnet};

    fn magnet(id: u64, digit: char, status_code: u32) -> MockMagnet {
        MockMagnet {
            id,
            hash: digit.to_string().repeat(40),
            name: "x".into(),
            size: 1,
            status_code,
            files: serde_json::json!([]),
        }
    }

    #[tokio::test]
    async fn only_the_magnets_it_added_and_are_not_ready_are_removed() {
        let ad = AllDebridMock::start().await;
        ad.add_magnet(magnet(1, 'a', 4));
        ad.add_magnet(magnet(2, 'b', 1));
        ad.add_magnet(magnet(3, 'c', 1)); // the user's own, still downloading
        ad.state.account_magnets.lock().unwrap().push(3);
        let mut config = AllDebridConfig::new(Secret::new(MOCK_API_KEY));
        config.base_url = ad.base_url();
        config.policy = NetPolicy::LOCAL_TESTING;
        let client = AllDebridClient::new(config).unwrap();
        let hash = |c: char| c.to_string().repeat(40);
        let found = check(&client, &[hash('A'), hash('b'), hash('c'), hash('d')])
            .await
            .unwrap();
        assert!(found[&hash('a')]);
        assert!(!found[&hash('b')]);
        assert!(!found[&hash('c')]);
        assert!(!found[&hash('d')], "refused");
        assert_eq!(*ad.state.deleted_magnets.lock().unwrap(), vec![2]);
    }
}

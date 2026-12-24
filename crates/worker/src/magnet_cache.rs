//! Whether AllDebrid already has a torrent. Its API only tells after adding the
//! magnet to the account, so every one added to ask is removed again, ready or
//! not: the account's list holds 1000, and jobs stop when it is full.
//! Magnets the account already had are never touched.

use reborn_provider_alldebrid::{AllDebridClient, MAGNET_LIST_FULL};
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
    for batch in todo.chunks(BATCH) {
        check_batch(client, batch, &mut found).await?;
    }
    Ok(found)
}

async fn check_batch(
    client: &AllDebridClient,
    batch: &[String],
    found: &mut BTreeMap<String, bool>,
) -> Result<(), SourceError> {
    // no job opens a magnet from here until the ones added are gone
    let _alone = client.hold_magnets().await;
    let mut own = HashSet::new();
    for magnet in client.magnets().await? {
        own.extend(magnet.id);
        if magnet.status_code == READY
            && let Some(hash) = magnet.hash.map(|h| h.to_ascii_lowercase())
            && batch.contains(&hash)
        {
            found.insert(hash, true);
        }
    }
    let asked: Vec<&String> = batch.iter().filter(|h| !found.contains_key(*h)).collect();
    if asked.is_empty() {
        return Ok(());
    }
    let magnets: Vec<_> = asked
        .iter()
        .map(|hash| format!("magnet:?xt=urn:btih:{hash}"))
        .collect();
    let replies = match client.magnets_upload(&magnets).await {
        Ok(replies) => replies,
        Err(error) => {
            // the answer was lost, but some may have been added
            let added = client.magnets().await.unwrap_or_default();
            let ours = added.into_iter().filter(|m| {
                let hash = m.hash.as_ref().map(|h| h.to_ascii_lowercase());
                hash.is_some_and(|h| batch.contains(&h))
            });
            remove(client, ours.filter_map(|m| m.id), &own).await;
            return Err(error);
        }
    };
    remove(client, replies.iter().filter_map(|r| r.id), &own).await;
    let refused = |code: &str| {
        let mut errors = replies.iter().filter_map(|r| r.error.as_ref());
        errors.any(|e| e.code == code)
    };
    if refused(MAGNET_LIST_FULL) {
        // it says nothing about the torrent
        return Err(SourceError::Temporary(MAGNET_LIST_FULL.into()));
    }
    for (i, reply) in replies.into_iter().enumerate() {
        let hash = reply
            .hash
            .map(|h| h.to_ascii_lowercase())
            .filter(|h| batch.contains(h))
            .or_else(|| asked.get(i).map(|h| (*h).clone()));
        if let Some(hash) = hash {
            found.insert(hash, reply.ready && reply.error.is_none());
        }
    }
    for hash in asked {
        found.entry(hash.clone()).or_insert(false);
    }
    Ok(())
}

/// Removes the magnets that were not in the account before. One that resists
/// is tried once more.
async fn remove(client: &AllDebridClient, ids: impl Iterator<Item = u64>, own: &HashSet<u64>) {
    let added: HashSet<u64> = ids.filter(|id| !own.contains(id)).collect();
    for id in added {
        if client.magnet_delete(id).await.is_err()
            && let Err(error) = client.magnet_delete(id).await
        {
            tracing::warn!(%error, "could not remove a magnet added only to look at it");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reborn_core::Secret;
    use reborn_provider_alldebrid::AllDebridConfig;
    use reborn_providers::net_guard::NetPolicy;
    use reborn_testkit::alldebrid_mock::{AllDebridMock, MOCK_API_KEY, MockMagnet};

    fn magnet(id: u64, hash: String, status_code: u32) -> MockMagnet {
        MockMagnet {
            id,
            hash,
            name: "x".into(),
            size: 1,
            status_code,
            files: serde_json::json!([]),
        }
    }

    fn client(ad: &AllDebridMock) -> AllDebridClient {
        let mut config = AllDebridConfig::new(Secret::new(MOCK_API_KEY));
        config.base_url = ad.base_url();
        config.policy = NetPolicy::LOCAL_TESTING;
        AllDebridClient::new(config).unwrap()
    }

    fn deleted(ad: &AllDebridMock) -> Vec<u64> {
        let mut ids = ad.state.deleted_magnets.lock().unwrap().clone();
        ids.sort_unstable();
        ids
    }

    #[tokio::test]
    async fn every_magnet_added_to_ask_is_removed_and_the_users_are_not() {
        let hash = |c: char| c.to_string().repeat(40);
        let ad = AllDebridMock::start().await;
        ad.add_magnet(magnet(1, hash('a'), 4));
        ad.add_magnet(magnet(2, hash('b'), 1));
        ad.add_magnet(magnet(3, hash('c'), 1)); // the user's own, still downloading
        ad.add_magnet(magnet(4, hash('e'), 4)); // the user's own, ready
        ad.state.account_magnets.lock().unwrap().extend([3, 4]);
        let asked = [hash('A'), hash('b'), hash('c'), hash('d'), hash('e')];
        let found = check(&client(&ad), &asked).await.unwrap();
        assert!(found[&hash('a')]);
        assert!(!found[&hash('b')]);
        assert!(!found[&hash('c')]);
        assert!(!found[&hash('d')], "refused");
        assert!(found[&hash('e')]);
        assert_eq!(deleted(&ad), [1, 2]);
    }

    #[tokio::test]
    async fn a_whole_season_leaves_the_account_as_it_was() {
        let ad = AllDebridMock::start().await;
        let hashes: Vec<String> = (1..=35).map(|n| format!("{n:040x}")).collect();
        for (id, hash) in (1..).zip(&hashes) {
            ad.add_magnet(magnet(id, hash.clone(), 4));
        }
        let found = check(&client(&ad), &hashes).await.unwrap();
        assert!(found.len() == 35 && found.values().all(|ready| *ready));
        assert_eq!(deleted(&ad), (1..=35).collect::<Vec<u64>>());
    }

    #[tokio::test]
    async fn a_full_list_is_an_error_and_not_a_torrent_that_is_missing() {
        let ad = AllDebridMock::start().await;
        *ad.state.magnet_error.lock().unwrap() = Some(MAGNET_LIST_FULL.into());
        let error = check(&client(&ad), &["a".repeat(40)]).await.unwrap_err();
        assert!(matches!(&error, SourceError::Temporary(m) if m.starts_with(MAGNET_LIST_FULL)));
    }
}

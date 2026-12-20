//! AllDebrid soft bans. A banned account still answers, but every hoster link
//! comes back `LINK_DOWN`: without a check, the worker would report live links
//! as dead. When a link is reported down, a known-good magnet is uploaded; if
//! AllDebrid refuses it, the account (by its fingerprint) is marked banned and
//! the worker stops asking for hoster jobs. NZB jobs go on. Kept in memory: a
//! restart or a new key checks again.

use reborn_provider_alldebrid::{AccountCheck, AllDebridClient};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// A working account is not checked again for this long: the prefetch can
/// see several dead links in a row, and one upload answers for all of them.
const FINE_FOR: Duration = Duration::from_secs(15 * 60);

#[derive(Default)]
pub struct HosterBan {
    /// Banned account fingerprint → AllDebrid's answer.
    banned: Mutex<HashMap<String, String>>,
    /// Account fingerprint → when the check magnet was last accepted.
    fine_at: Mutex<HashMap<String, Instant>>,
    /// One check at a time.
    checking: tokio::sync::Mutex<()>,
}

impl HosterBan {
    pub fn is_banned(&self, account: &str) -> bool {
        self.banned.lock().unwrap().contains_key(account)
    }

    fn recently_fine(&self, account: &str) -> bool {
        self.fine_at
            .lock()
            .unwrap()
            .get(account)
            .is_some_and(|at| at.elapsed() < FINE_FOR)
    }

    /// Whether `account` is banned, uploading `magnet` with `client` unless
    /// the answer is already known. `Some(reason)` when banned; `None` when
    /// it works or AllDebrid gave no clear answer.
    pub async fn check(
        &self,
        account: &str,
        client: &AllDebridClient,
        magnet: &str,
    ) -> Option<String> {
        let _one = self.checking.lock().await;
        if let Some(reason) = self.banned.lock().unwrap().get(account) {
            return Some(reason.clone());
        }
        if self.recently_fine(account) {
            return None;
        }
        match client.check_account(magnet).await {
            AccountCheck::Fine => {
                self.fine_at
                    .lock()
                    .unwrap()
                    .insert(account.to_string(), Instant::now());
                None
            }
            AccountCheck::Banned(reason) => {
                self.banned
                    .lock()
                    .unwrap()
                    .insert(account.to_string(), reason.clone());
                Some(reason)
            }
            AccountCheck::Unknown(why) => {
                tracing::info!(%why, "could not check the AllDebrid account after a dead link");
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reborn_core::Secret;
    use reborn_provider_alldebrid::{ACCOUNT_CHECK_MAGNET, AllDebridConfig};
    use reborn_providers::net_guard::NetPolicy;
    use reborn_testkit::alldebrid_mock::{AllDebridMock, MOCK_API_KEY, MockMagnet};

    async fn client(ad: &AllDebridMock) -> AllDebridClient {
        let mut cfg = AllDebridConfig::new(Secret::new(MOCK_API_KEY));
        cfg.base_url = ad.base_url();
        cfg.policy = NetPolicy::LOCAL_TESTING;
        AllDebridClient::new(cfg).unwrap()
    }

    fn check_magnet(ad: &AllDebridMock) {
        ad.add_magnet(MockMagnet {
            id: 77,
            hash: "dd8255ecdc7ca55fb0bbf81323d87062db1f6d1c".into(),
            name: "Big Buck Bunny".into(),
            size: 276_445_467,
            status_code: 4,
            files: serde_json::json!([]),
        });
    }

    #[tokio::test]
    async fn a_working_account_is_checked_once_and_the_magnet_removed() {
        let ad = AllDebridMock::start().await;
        check_magnet(&ad);
        let c = client(&ad).await;
        let ban = HosterBan::default();
        assert_eq!(ban.check("ad1", &c, ACCOUNT_CHECK_MAGNET).await, None);
        assert_eq!(*ad.state.deleted_magnets.lock().unwrap(), [77]);
        let before = ad.state.requests.load(std::sync::atomic::Ordering::SeqCst);
        assert_eq!(ban.check("ad1", &c, ACCOUNT_CHECK_MAGNET).await, None);
        assert_eq!(
            ad.state.requests.load(std::sync::atomic::Ordering::SeqCst),
            before,
            "a recent answer is reused"
        );
        assert!(!ban.is_banned("ad1"));
    }

    #[tokio::test]
    async fn a_refused_magnet_bans_the_account_and_a_vague_answer_does_not() {
        let ad = AllDebridMock::start().await;
        check_magnet(&ad);
        let c = client(&ad).await;
        let ban = HosterBan::default();
        // maintenance: no clear answer, so no ban and no cached verdict
        *ad.state.magnet_error.lock().unwrap() = Some("MAINTENANCE".into());
        assert_eq!(ban.check("ad1", &c, ACCOUNT_CHECK_MAGNET).await, None);
        assert!(!ban.is_banned("ad1"));
        // a code this client does not know is the account's
        *ad.state.magnet_error.lock().unwrap() = Some("MAGNET_SOMETHING_NEW".into());
        let reason = ban.check("ad1", &c, ACCOUNT_CHECK_MAGNET).await.unwrap();
        assert!(reason.starts_with("MAGNET_SOMETHING_NEW"), "{reason}");
        assert!(ban.is_banned("ad1"));
        assert!(!ban.is_banned("ad2"), "only that account");
        // banned stays banned without asking again
        *ad.state.magnet_error.lock().unwrap() = None;
        assert!(ban.check("ad1", &c, ACCOUNT_CHECK_MAGNET).await.is_some());
    }

    #[tokio::test]
    async fn account_errors_ban() {
        for code in ["AUTH_USER_BANNED", "MAGNET_MUST_BE_PREMIUM", "NO_SERVER"] {
            let ad = AllDebridMock::start().await;
            *ad.state.magnet_error.lock().unwrap() = Some(code.into());
            let c = client(&ad).await;
            let ban = HosterBan::default();
            assert!(
                ban.check("ad", &c, ACCOUNT_CHECK_MAGNET).await.is_some(),
                "{code}"
            );
        }
    }
}

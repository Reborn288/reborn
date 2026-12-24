//! AllDebrid soft bans and suspensions. A banned account still answers, but
//! every hoster link comes back `LINK_DOWN`: without a check, the worker would
//! report live links as dead. When a link is reported down, the account is
//! checked (one request that adds nothing to it). A restricted account takes
//! no more hoster jobs until a restart; a suspended one stops the worker until
//! another API key is set, across restarts.
//!
//! An account that is not premium cannot download either: it is noticed before
//! taking any job, and work goes on by itself once it is premium. That is never
//! reported as a ban, which the coordinator would remember for good.

use reborn_provider_alldebrid::{AccountCheck, AccountInfo, AllDebridClient, needs_premium};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// A working account is not checked again for this long: the prefetch can
/// see several dead links in a row, and one check answers for all of them.
const FINE_FOR: Duration = Duration::from_secs(15 * 60);

/// Dead links in a row that force a new check within [`FINE_FOR`]: the
/// account may have been suspended since the last one.
const DEAD_STREAK: u32 = 3;

/// Shown to the user and recognised by the interface.
pub const SUSPENDED_MESSAGE: &str =
    "AllDebrid account suspended: the worker is stopped until you set another API key";

/// Shown to the user and recognised by the interface.
pub const NOT_PREMIUM_MESSAGE: &str =
    "the AllDebrid account is not premium: no jobs are taken until it is";

/// How often a premium account is looked at again.
const PREMIUM_CHECK: Duration = Duration::from_secs(60 * 60);
/// The same for one that is not, so paying resumes the work soon.
const NOT_PREMIUM_CHECK: Duration = Duration::from_secs(5 * 60);
/// After AllDebrid refused a link for not being premium, whatever the account
/// says (a used-up free trial).
const REFUSED_CHECK: Duration = Duration::from_secs(30 * 60);
/// After no answer.
const RETRY_CHECK: Duration = Duration::from_secs(60);

struct Premium {
    active: bool,
    until: Option<u64>,
    next_check: Instant,
}

#[derive(Default)]
pub struct HosterBan {
    /// Account fingerprint → what AllDebrid last said about it.
    premium: Mutex<HashMap<String, Premium>>,
    /// Banned account fingerprint → AllDebrid's answer.
    banned: Mutex<HashMap<String, String>>,
    /// Account fingerprint → when it last passed the check.
    fine_at: Mutex<HashMap<String, Instant>>,
    /// Fingerprints of suspended accounts, one per line in `store`.
    suspended: Mutex<HashSet<String>>,
    store: Option<PathBuf>,
    /// Dead links since the last one that resolved or the last check.
    dead_streak: Mutex<u32>,
    /// One check at a time.
    checking: tokio::sync::Mutex<()>,
}

impl HosterBan {
    /// Remembers suspended accounts in `store` (fingerprints, never keys).
    pub fn load(store: PathBuf) -> Self {
        let suspended = std::fs::read_to_string(&store)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect();
        Self {
            suspended: Mutex::new(suspended),
            store: Some(store),
            ..Self::default()
        }
    }

    pub fn is_banned(&self, account: &str) -> bool {
        self.banned.lock().unwrap().contains_key(account) || self.is_suspended(account)
    }

    /// Lets callers skip reading the key when nothing was ever suspended.
    pub fn any_suspended(&self) -> bool {
        !self.suspended.lock().unwrap().is_empty()
    }

    pub fn is_suspended(&self, account: &str) -> bool {
        self.suspended.lock().unwrap().contains(account)
    }

    pub fn suspend(&self, account: &str) {
        let mut set = self.suspended.lock().unwrap();
        if set.insert(account.to_string())
            && let Some(store) = &self.store
        {
            let lines: String = set.iter().map(|a| format!("{a}\n")).collect();
            if let Err(e) = std::fs::write(store, lines) {
                tracing::warn!(error = %e, "could not remember the suspended account");
            }
        }
    }

    /// Lets callers skip reading the key when every account is premium.
    pub fn any_not_premium(&self) -> bool {
        self.premium.lock().unwrap().values().any(|p| !p.active)
    }

    /// AllDebrid said this account is not premium (unknown = false).
    pub fn is_not_premium(&self, account: &str) -> bool {
        self.premium
            .lock()
            .unwrap()
            .get(account)
            .is_some_and(|p| !p.active)
    }

    /// Time to ask AllDebrid about this account (again).
    pub fn premium_check_due(&self, account: &str) -> bool {
        let map = self.premium.lock().unwrap();
        let Some(p) = map.get(account) else {
            return true;
        };
        let expired = p.active
            && p.until
                .is_some_and(|u| u > 0 && u <= reborn_core::now_unix().max(0) as u64)
            // at most once a minute, if it still says premium after that date
            && p.next_check <= Instant::now() + PREMIUM_CHECK - RETRY_CHECK;
        expired || p.next_check <= Instant::now()
    }

    /// Records AllDebrid's answer; true when it changes what was known.
    pub fn set_premium(&self, account: &str, info: &AccountInfo) -> bool {
        let every = if info.is_premium {
            PREMIUM_CHECK
        } else {
            NOT_PREMIUM_CHECK
        };
        let old = self.premium.lock().unwrap().insert(
            account.to_string(),
            Premium {
                active: info.is_premium,
                until: info.premium_until,
                next_check: Instant::now() + every,
            },
        );
        old.map_or(!info.is_premium, |o| o.active != info.is_premium)
    }

    /// AllDebrid gave no answer: what was known stays, premium by default.
    pub fn premium_unknown(&self, account: &str) {
        self.premium
            .lock()
            .unwrap()
            .entry(account.to_string())
            .and_modify(|p| p.next_check = Instant::now() + RETRY_CHECK)
            .or_insert(Premium {
                active: true,
                until: None,
                next_check: Instant::now() + RETRY_CHECK,
            });
    }

    /// AllDebrid refused a job's link for not being premium.
    pub fn refused_premium(&self, account: &str) {
        self.premium.lock().unwrap().insert(
            account.to_string(),
            Premium {
                active: false,
                until: None,
                next_check: Instant::now() + REFUSED_CHECK,
            },
        );
    }

    /// A hoster link resolved: the account is not refusing everything.
    pub fn link_ok(&self) {
        *self.dead_streak.lock().unwrap() = 0;
    }

    fn recently_fine(&self, account: &str) -> bool {
        self.fine_at
            .lock()
            .unwrap()
            .get(account)
            .is_some_and(|at| at.elapsed() < FINE_FOR)
    }

    /// Called for a link reported down: whether `account` is banned or
    /// suspended, asking AllDebrid with `client` unless the answer is already
    /// known. `Some(reason)` when it is; `None` when it works or AllDebrid
    /// gave no clear answer.
    pub async fn check(
        &self,
        account: &str,
        client: &AllDebridClient,
        magnet: &str,
    ) -> Option<String> {
        let _one = self.checking.lock().await;
        if self.is_suspended(account) {
            return Some(SUSPENDED_MESSAGE.into());
        }
        if self.is_not_premium(account) {
            return Some(NOT_PREMIUM_MESSAGE.into());
        }
        if let Some(reason) = self.banned.lock().unwrap().get(account) {
            return Some(reason.clone());
        }
        let streak = {
            let mut s = self.dead_streak.lock().unwrap();
            *s += 1;
            *s
        };
        if streak < DEAD_STREAK && self.recently_fine(account) {
            return None;
        }
        *self.dead_streak.lock().unwrap() = 0;
        match client.check_account(magnet).await {
            AccountCheck::Fine => {
                self.fine_at
                    .lock()
                    .unwrap()
                    .insert(account.to_string(), Instant::now());
                None
            }
            AccountCheck::Suspended(reason) => {
                self.suspend(account);
                Some(reason)
            }
            AccountCheck::Banned(reason) if needs_premium(&reason) => {
                self.refused_premium(account);
                Some(reason)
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
    use reborn_testkit::alldebrid_mock::{AllDebridMock, MOCK_API_KEY};

    async fn client(ad: &AllDebridMock) -> AllDebridClient {
        let mut cfg = AllDebridConfig::new(Secret::new(MOCK_API_KEY));
        cfg.base_url = ad.base_url();
        cfg.policy = NetPolicy::LOCAL_TESTING;
        AllDebridClient::new(cfg).unwrap()
    }

    #[tokio::test]
    async fn a_working_account_is_checked_once_and_nothing_is_added() {
        let ad = AllDebridMock::start().await;
        let c = client(&ad).await;
        let ban = HosterBan::default();
        assert_eq!(ban.check("ad1", &c, ACCOUNT_CHECK_MAGNET).await, None);
        assert!(ad.state.deleted_magnets.lock().unwrap().is_empty());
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
        let c = client(&ad).await;
        let ban = HosterBan::default();
        // maintenance: no clear answer, so no ban and no cached verdict
        *ad.state.magnet_error.lock().unwrap() = Some("MAINTENANCE".into());
        assert_eq!(ban.check("ad1", &c, ACCOUNT_CHECK_MAGNET).await, None);
        assert!(!ban.is_banned("ad1"));
        // the account's magnet list is full: it works again once emptied
        *ad.state.magnet_error.lock().unwrap() = Some("MAGNET_TOO_MANY".into());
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

    #[tokio::test]
    async fn an_account_without_premium_is_not_a_ban() {
        let ad = AllDebridMock::start().await;
        *ad.state.magnet_error.lock().unwrap() = Some("MAGNET_MUST_BE_PREMIUM".into());
        let c = client(&ad).await;
        let ban = HosterBan::default();
        assert!(ban.check("ad", &c, ACCOUNT_CHECK_MAGNET).await.is_some());
        assert!(ban.is_not_premium("ad"));
        assert!(!ban.is_banned("ad"), "it ends by paying");
        assert!(!ban.is_not_premium("other"));
        assert!(!ban.premium_check_due("ad"), "asked again later, not now");
        // and once it is premium, it works again
        let info = c.account().await.unwrap();
        assert!(ban.set_premium("ad", &info));
        assert!(!ban.any_not_premium());
    }

    #[tokio::test]
    async fn no_answer_does_not_stop_an_account() {
        let ban = HosterBan::default();
        assert!(ban.premium_check_due("ad"));
        ban.premium_unknown("ad");
        assert!(!ban.is_not_premium("ad"));
        assert!(!ban.premium_check_due("ad"));
    }

    fn requests(ad: &AllDebridMock) -> u64 {
        ad.state.requests.load(std::sync::atomic::Ordering::SeqCst)
    }

    #[tokio::test]
    async fn three_dead_links_in_a_row_check_again() {
        let ad = AllDebridMock::start().await;
        let c = client(&ad).await;
        let ban = HosterBan::default();
        assert_eq!(ban.check("ad1", &c, ACCOUNT_CHECK_MAGNET).await, None);
        // suspended right after a good check
        *ad.state.magnet_error.lock().unwrap() = Some("ACCOUNT_INVALID".into());
        let before = requests(&ad);
        assert_eq!(ban.check("ad1", &c, ACCOUNT_CHECK_MAGNET).await, None);
        assert_eq!(ban.check("ad1", &c, ACCOUNT_CHECK_MAGNET).await, None);
        assert_eq!(requests(&ad), before);
        assert!(ban.check("ad1", &c, ACCOUNT_CHECK_MAGNET).await.is_some());
        assert!(ban.is_suspended("ad1"));
    }

    #[tokio::test]
    async fn a_resolved_link_restarts_the_count() {
        let ad = AllDebridMock::start().await;
        let c = client(&ad).await;
        let ban = HosterBan::default();
        assert_eq!(ban.check("ad1", &c, ACCOUNT_CHECK_MAGNET).await, None);
        let before = requests(&ad);
        for _ in 0..3 {
            assert_eq!(ban.check("ad1", &c, ACCOUNT_CHECK_MAGNET).await, None);
            assert_eq!(ban.check("ad1", &c, ACCOUNT_CHECK_MAGNET).await, None);
            ban.link_ok();
        }
        assert_eq!(requests(&ad), before);
    }

    #[tokio::test]
    async fn a_suspension_is_remembered_and_only_for_that_key() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("suspended_accounts");
        let ad = AllDebridMock::start().await;
        *ad.state.magnet_error.lock().unwrap() = Some("ACCOUNT_INVALID".into());
        let c = client(&ad).await;
        let ban = HosterBan::load(store.clone());
        assert!(ban.check("ad1", &c, ACCOUNT_CHECK_MAGNET).await.is_some());
        let restarted = HosterBan::load(store);
        assert!(restarted.is_suspended("ad1"));
        assert!(!restarted.is_suspended("ad2"));
    }
}

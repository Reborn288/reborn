//! Global token-bucket rate limiter, adjustable at runtime.
//!
//! One instance per direction per worker (download, upload) is shared by all
//! connections and transfers, so the limit is global rather than per
//! connection. Consumers take tokens *before* using bandwidth; large requests
//! put the bucket into debt and the caller sleeps until it is repaid, which
//! keeps the long-run average at the configured rate.

use reborn_core::ByteRate;
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

pub struct RateLimiter {
    rate: AtomicU64,
    /// Bytes ever requested through this limiter (for speed displays).
    total: AtomicU64,
    state: Mutex<Bucket>,
}

struct Bucket {
    tokens: f64,
    last: Instant,
}

/// Maximum burst, in seconds of traffic at the configured rate.
const BURST_SECS: f64 = 0.25;
/// Longest single sleep, so rate changes take effect quickly.
const MAX_SLEEP: Duration = Duration::from_millis(100);

impl RateLimiter {
    pub fn new(rate: ByteRate) -> Self {
        Self {
            rate: AtomicU64::new(rate.0),
            total: AtomicU64::new(0),
            state: Mutex::new(Bucket {
                tokens: 0.0,
                last: Instant::now(),
            }),
        }
    }

    pub fn rate(&self) -> ByteRate {
        ByteRate(self.rate.load(Ordering::Relaxed))
    }

    /// Changes the limit immediately (in-flight waits pick it up within 100 ms).
    pub fn set_rate(&self, rate: ByteRate) {
        self.rate.store(rate.0, Ordering::Relaxed);
    }

    fn refill(&self, b: &mut Bucket, rate: f64) {
        let now = Instant::now();
        let elapsed = now.duration_since(b.last).as_secs_f64();
        b.last = now;
        b.tokens = (b.tokens + elapsed * rate).min(rate * BURST_SECS);
    }

    /// Bytes transferred through this limiter since it was created.
    pub fn total(&self) -> u64 {
        self.total.load(Ordering::Relaxed)
    }

    /// Waits until `n` bytes may be transferred.
    pub async fn acquire(&self, n: u64) {
        self.total.fetch_add(n, Ordering::Relaxed);
        let rate = self.rate.load(Ordering::Relaxed);
        if rate == 0 || n == 0 {
            return;
        }
        {
            let mut b = self.state.lock().unwrap();
            self.refill(&mut b, rate as f64);
            b.tokens -= n as f64;
        }
        loop {
            let rate = self.rate.load(Ordering::Relaxed);
            let wait = {
                let mut b = self.state.lock().unwrap();
                if rate == 0 {
                    b.tokens = 0.0;
                    return;
                }
                self.refill(&mut b, rate as f64);
                if b.tokens >= 0.0 {
                    return;
                }
                Duration::from_secs_f64(-b.tokens / rate as f64)
            };
            tokio::time::sleep(wait.min(MAX_SLEEP)).await;
        }
    }
}

/// The worker-wide limiters.
pub struct Limits {
    pub download: RateLimiter,
    pub upload: RateLimiter,
    /// Bytes posted per Usenet account (`account_key`), for per-account
    /// speed displays; the sum matches `upload.total()` for posts.
    uploaded_by_account: Mutex<HashMap<String, u64>>,
}

/// Identifies a Usenet account by server and login (two accounts at the same
/// provider differ by user name).
pub fn account_key(host: &str, username: Option<&str>) -> String {
    format!(
        "{}\u{1f}{}",
        host.to_ascii_lowercase(),
        username.unwrap_or("")
    )
}

impl Limits {
    pub fn new(download: ByteRate, upload: ByteRate) -> Self {
        Self {
            download: RateLimiter::new(download),
            upload: RateLimiter::new(upload),
            uploaded_by_account: Mutex::new(HashMap::new()),
        }
    }

    /// Counts `n` bytes posted through the account `key` (see `account_key`).
    pub fn note_upload(&self, key: &str, n: u64) {
        let mut map = self.uploaded_by_account.lock().unwrap();
        match map.get_mut(key) {
            Some(v) => *v += n,
            None => {
                map.insert(key.to_string(), n);
            }
        }
    }

    /// Bytes posted through the account `key` since the worker started.
    pub fn uploaded_by(&self, key: &str) -> u64 {
        self.uploaded_by_account
            .lock()
            .unwrap()
            .get(key)
            .copied()
            .unwrap_or(0)
    }

    pub fn unlimited() -> Self {
        Self::new(ByteRate::UNLIMITED, ByteRate::UNLIMITED)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_uploads_per_account() {
        let l = Limits::unlimited();
        let a = account_key("News.Example", Some("ana"));
        let b = account_key("news.example", Some("bea"));
        l.note_upload(&a, 700);
        l.note_upload(&b, 300);
        l.note_upload(&a, 50);
        assert_eq!(
            l.uploaded_by(&account_key("news.example", Some("ana"))),
            750
        );
        assert_eq!(l.uploaded_by(&b), 300);
        assert_eq!(l.uploaded_by(&account_key("other", None)), 0);
    }
    use std::sync::Arc;

    #[tokio::test]
    async fn enforces_average_rate_across_tasks() {
        let l = Arc::new(RateLimiter::new(ByteRate(1_000_000)));
        let start = Instant::now();
        let mut hs = vec![];
        for _ in 0..4 {
            let l = Arc::clone(&l);
            hs.push(tokio::spawn(async move {
                for _ in 0..10 {
                    l.acquire(25_000).await;
                }
            }));
        }
        for h in hs {
            h.await.unwrap();
        }
        // 1 MB total at 1 MB/s with 0.25 s burst allowance => ~0.75..1.2 s
        let t = start.elapsed().as_secs_f64();
        assert!((0.7..1.6).contains(&t), "took {t}s");
    }

    #[tokio::test]
    async fn rate_change_takes_effect_while_waiting() {
        let l = Arc::new(RateLimiter::new(ByteRate(1_000)));
        let l2 = Arc::clone(&l);
        let start = Instant::now();
        let h = tokio::spawn(async move { l2.acquire(1_000_000).await }); // would take ~1000 s
        tokio::time::sleep(Duration::from_millis(150)).await;
        l.set_rate(ByteRate::UNLIMITED);
        h.await.unwrap();
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[tokio::test]
    async fn unlimited_is_instant() {
        let l = RateLimiter::new(ByteRate::UNLIMITED);
        let s = Instant::now();
        l.acquire(u64::MAX / 2).await;
        assert!(s.elapsed() < Duration::from_millis(10));
    }
}

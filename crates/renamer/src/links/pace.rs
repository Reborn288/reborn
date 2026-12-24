//! Good manners with services that belong to somebody else, and patience with
//! the ones that are down. A long series asks each one hundreds of times: the
//! public ones are asked little by little, and whoever refuses, or fails
//! several times in a row, is left alone for a while. A dead service then
//! costs one wait and not one for each episode.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Between two questions to the same public service.
const EVERY: Duration = Duration::from_millis(250);
/// Failures in a row that mean it is down.
const FAILURES: u32 = 3;
/// How long one that is down is left alone.
const DOWN: Duration = Duration::from_secs(2 * 60);
/// The same for one that asked for it.
const REFUSED: Duration = Duration::from_secs(10 * 60);

/// How a question ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum End {
    Fine,
    Failed,
    Refused,
}

#[derive(Default)]
struct Turn {
    next: Option<Instant>,
    failures: u32,
    until: Option<Instant>,
}

impl Turn {
    fn resting(&self, now: Instant) -> bool {
        self.until.is_some_and(|until| now < until)
    }

    /// How long to wait before asking; `None`: it is being left alone.
    fn take(&mut self, now: Instant, every: Duration) -> Option<Duration> {
        if self.resting(now) {
            return None;
        }
        let at = self.next.map_or(now, |next| next.max(now));
        self.next = Some(at + every);
        Some(at - now)
    }

    fn ended(&mut self, now: Instant, end: End) {
        let rest = match end {
            End::Fine => {
                self.failures = 0;
                return;
            }
            End::Failed => {
                self.failures += 1;
                if self.failures < FAILURES {
                    return;
                }
                DOWN
            }
            End::Refused => REFUSED,
        };
        self.failures = 0;
        self.next = None;
        self.until = Some(now + rest);
    }
}

#[derive(Default)]
pub(super) struct Pace(Mutex<HashMap<String, Turn>>);

impl Pace {
    fn lock(&self) -> MutexGuard<'_, HashMap<String, Turn>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Waits for the turn of a public service. False: it is left alone now.
    pub(super) async fn turn(&self, name: &str) -> bool {
        let wait = self
            .lock()
            .entry(name.to_owned())
            .or_default()
            .take(Instant::now(), EVERY);
        let Some(wait) = wait else { return false };
        tokio::time::sleep(wait).await;
        // it may have refused another question meanwhile
        !self.resting(name)
    }

    pub(super) fn resting(&self, name: &str) -> bool {
        self.lock()
            .get(name)
            .is_some_and(|turn| turn.resting(Instant::now()))
    }

    pub(super) fn ended(&self, name: &str, end: End) {
        self.lock()
            .entry(name.to_owned())
            .or_default()
            .ended(Instant::now(), end);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn questions_are_spaced_out() {
        let (mut turn, now) = (Turn::default(), Instant::now());
        assert_eq!(turn.take(now, EVERY), Some(Duration::ZERO));
        assert_eq!(turn.take(now, EVERY), Some(EVERY));
        assert_eq!(turn.take(now, EVERY), Some(EVERY * 2));
        assert_eq!(turn.take(now + EVERY * 9, EVERY), Some(Duration::ZERO));
    }

    #[test]
    fn one_that_is_down_is_left_alone_and_asked_again_later() {
        let (mut turn, now) = (Turn::default(), Instant::now());
        turn.ended(now, End::Failed);
        turn.ended(now, End::Failed);
        turn.ended(now, End::Fine);
        turn.ended(now, End::Failed);
        turn.ended(now, End::Failed);
        assert!(turn.take(now, EVERY).is_some(), "not three in a row");
        turn.ended(now, End::Failed);
        assert_eq!(turn.take(now, EVERY), None);
        assert_eq!(turn.take(now + DOWN, EVERY), Some(Duration::ZERO));
    }

    #[test]
    fn one_that_refuses_is_obeyed_at_once() {
        let (mut turn, now) = (Turn::default(), Instant::now());
        turn.ended(now, End::Refused);
        assert_eq!(turn.take(now + DOWN, EVERY), None);
        assert!(turn.take(now + REFUSED, EVERY).is_some());
    }

    #[tokio::test]
    async fn each_service_goes_on_its_own() {
        let pace = Pace::default();
        pace.ended("one", End::Refused);
        assert!(!pace.turn("one").await);
        assert!(pace.turn("other").await);
    }
}

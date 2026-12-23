//! Tells the coordinator how a manual upload is going while it runs, so it
//! counts in the network's speed and in who is uploading now, like a job of
//! «Colaborar» does with its heartbeats. Informational only: a failure never
//! affects the upload, and what counts for the ranking is the publication.

use crate::coordinated::{CoordError, CoordinatorClient};
use crate::runner::RunObserver;
use reborn_protocol as proto;
use reborn_transfer::TransferControl;
use reborn_transfer::naming::sanitize_file_name;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use tokio_util::sync::{CancellationToken, DropGuard};

#[derive(Clone, Copy)]
pub(super) struct LiveTiming {
    /// How often to look whether it started, was paused or resumed.
    look: Duration,
    /// Between two reports with nothing new but the progress.
    every: Duration,
}

impl Default for LiveTiming {
    fn default() -> Self {
        Self {
            look: Duration::from_secs(5),
            every: Duration::from_secs(30),
        }
    }
}

/// Reports the upload `id` until the guard is dropped, and then once more to
/// say it ended. Nothing is sent while it waits for its turn, is being
/// checked against the catalog or is paused.
pub(super) fn report_while_running(
    client: Arc<CoordinatorClient>,
    id: &str,
    title: &str,
    observer: Arc<RunObserver>,
    control: TransferControl,
    timing: LiveTiming,
) -> DropGuard {
    let stop = CancellationToken::new();
    let guard = stop.clone().drop_guard();
    let id = id.to_string();
    let title = Some(sanitize_file_name(title)).filter(|t| !t.is_empty());
    tokio::spawn(async move {
        // What the coordinator already knows about: when, and bytes posted.
        let mut known = (Instant::now(), 0u64);
        let mut shown = false;
        // Last attempt, and whether it failed.
        let mut last: Option<(Instant, bool)> = None;
        loop {
            let ending = tokio::select! {
                biased;
                _ = stop.cancelled() => true,
                _ = tokio::time::sleep(timing.look) => false,
            };
            let t = observer.totals();
            let now = Instant::now();
            let uploading = !ending
                && t.total_bytes > 0
                && !observer.queued.load(Ordering::Relaxed)
                && !control.is_paused();
            if !uploading && !shown {
                if ending {
                    return;
                }
                known = (now, t.bytes_uploaded);
                continue;
            }
            let due = last.is_none_or(|(at, failed)| {
                now.duration_since(at) >= timing.every || (!failed && uploading != shown)
            });
            if !ending && !due {
                continue;
            }
            let request = proto::LiveUploadRequest {
                upload_id: id.clone(),
                title: title.clone(),
                bytes_total: t.total_bytes,
                bytes_confirmed: t.bytes_confirmed,
                bytes_uploaded: t.bytes_uploaded.saturating_sub(known.1),
                elapsed_secs: now.duration_since(known.0).as_secs_f64().round() as u64,
                ended: !uploading,
            };
            match client.live_upload(&request).await {
                Ok(true) => {
                    known = (now, t.bytes_uploaded);
                    shown = uploading;
                    last = Some((now, false));
                }
                // An older coordinator, or this computer was removed from it.
                Ok(false) | Err(CoordError::Unauthorized) => return,
                // The next report covers this time too.
                Err(error) => {
                    tracing::debug!(%error, "could not report a manual upload in progress");
                    last = Some((now, true));
                }
            }
            if ending {
                return;
            }
        }
    });
    guard
}

#[cfg(test)]
mod tests {
    use super::*;
    use reborn_testkit::coordinator_mock::CoordinatorMock;
    use reborn_transfer::Progress;

    const FAST: LiveTiming = LiveTiming {
        look: Duration::from_millis(10),
        every: Duration::from_millis(60),
    };

    async fn client(mock: &CoordinatorMock) -> Arc<CoordinatorClient> {
        let token = crate::coordinated::register(
            &mock.url,
            &reborn_core::Secret::new(mock.enrollment_token()),
            "test",
            true,
        )
        .await
        .unwrap()
        .worker_token;
        Arc::new(CoordinatorClient::new(&mock.url, reborn_core::Secret::new(token)).unwrap())
    }

    /// Waits until the reports satisfy `ready` and returns them.
    async fn wait(
        mock: &CoordinatorMock,
        ready: impl Fn(&[proto::LiveUploadRequest]) -> bool,
    ) -> Vec<proto::LiveUploadRequest> {
        for _ in 0..500 {
            let got = mock.live_uploads();
            if ready(&got) {
                return got;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("not reported: {:?}", mock.live_uploads());
    }

    fn observer() -> (Arc<RunObserver>, Arc<Progress>) {
        let progress = Arc::new(Progress::default());
        let observer = Arc::new(RunObserver::default());
        *observer.progress.lock().unwrap() = vec![Arc::clone(&progress)];
        observer.queued.store(true, Ordering::Relaxed);
        progress.total_bytes.store(1_000, Ordering::Relaxed);
        (observer, progress)
    }

    #[tokio::test]
    async fn reports_only_while_uploading_and_each_byte_once() {
        let mock = CoordinatorMock::start().await;
        mock.enable_local_uploads();
        let (observer, progress) = observer();
        let control = TransferControl::new();
        let guard = report_while_running(
            client(&mock).await,
            "abc",
            "Film",
            Arc::clone(&observer),
            control.clone(),
            FAST,
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(mock.live_uploads().is_empty(), "waiting for its turn");

        observer.queued.store(false, Ordering::Relaxed);
        progress.bytes_uploaded.store(300, Ordering::Relaxed);
        let got = wait(&mock, |r| r.len() >= 2).await;
        assert_eq!(
            (got[0].upload_id.as_str(), got[0].title.as_deref()),
            ("abc", Some("Film"))
        );
        assert!(!got[0].ended);

        control.pause();
        let got = wait(&mock, |r| r.last().is_some_and(|r| r.ended)).await;
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(mock.live_uploads().len(), got.len(), "silent while paused");

        control.resume();
        wait(&mock, |r| r.last().is_some_and(|r| !r.ended)).await;
        progress.bytes_uploaded.store(1_000, Ordering::Relaxed);
        drop(guard);
        let got = wait(&mock, |r| r.last().is_some_and(|r| r.ended)).await;
        // The bytes seen while it was still waiting are not news.
        let sum: u64 = got.iter().map(|r| r.bytes_uploaded).sum();
        assert!((700..=1_000).contains(&sum), "{sum}: {got:?}");
    }

    #[tokio::test]
    async fn an_older_coordinator_is_asked_once() {
        let mock = CoordinatorMock::start().await;
        let (observer, _progress) = observer();
        observer.queued.store(false, Ordering::Relaxed);
        let _guard = report_while_running(
            client(&mock).await,
            "abc",
            "Film",
            observer,
            TransferControl::new(),
            FAST,
        );
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(mock.live_upload_requests(), 1);
        assert!(mock.live_uploads().is_empty());
    }
}

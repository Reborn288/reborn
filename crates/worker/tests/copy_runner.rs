//! The copy loop against the three doubles: coordinator, Usenet and 1Fichier.

use reborn_core::Secret;
use reborn_nntp::NntpConfig;
use reborn_nzb::{Nzb, NzbFile, Segment};
use reborn_par2::{Par2Config, StreamingPar2};
use reborn_providers::net_guard::NetPolicy;
use reborn_testkit::coordinator_mock::CoordinatorMock;
use reborn_testkit::nntp_server::{MockNntp, MockNntpConfig, StoredArticle};
use reborn_testkit::onefichier_mock::OneFichierMock;
use reborn_testkit::synthetic;
use reborn_transfer::{Limits, TransferControl};
use reborn_worker::coordinated::CoordinatorClient;
use reborn_worker::copy::{CopyRunner, Ran};
use reborn_worker::nzb_source::NzbFetch;
use reborn_worker::onefichier::{OneFichier, Pace};
use reborn_worker::runner::WorkerError;
use sha2::Digest;
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

const PART: usize = 10_000;

struct Env {
    coordinator: CoordinatorMock,
    nntp: MockNntp,
    onefichier: OneFichierMock,
    runner: CopyRunner,
    stop: CancellationToken,
}

async fn env(usenet: MockNntpConfig) -> Env {
    let coordinator = CoordinatorMock::start().await;
    coordinator.enable_copy();
    let tls = usenet.tls;
    let nntp = MockNntp::start(usenet).await;
    let onefichier = OneFichierMock::start().await;
    let (_, token) = coordinator.register_worker("copier");
    let runner = CopyRunner {
        client: Arc::new(CoordinatorClient::new(&coordinator.url, Secret::new(token)).unwrap()),
        nntp: NntpConfig::new("127.0.0.1", nntp.addr.port(), tls)
            .with_credentials("user", Secret::new("pass")),
        fallbacks: Vec::new(),
        fetch: NzbFetch::SEQUENTIAL,
        onefichier: OneFichier::new(
            NetPolicy::LOCAL_TESTING,
            Arc::new(Limits::unlimited()),
            Arc::new(Pace::default()),
        )
        .unwrap()
        .with_base(&onefichier.api_base()),
        renew_every: Duration::from_millis(100),
        second: Duration::from_millis(50),
    };
    Env {
        coordinator,
        nntp,
        onefichier,
        runner,
        stop: CancellationToken::new(),
    }
}

impl Env {
    /// Puts `data` on the Usenet double and returns its NZB entry.
    fn post(&self, name: &str, data: &[u8]) -> NzbFile {
        let total = data.len().div_ceil(PART) as u32;
        let mut segments = Vec::new();
        for (i, chunk) in data.chunks(PART).enumerate() {
            let mut body = Vec::new();
            let header = reborn_yenc::PartHeader {
                name,
                part: i as u32 + 1,
                total,
                file_size: data.len() as u64,
                offset: (i * PART) as u64,
                file_crc32: None,
                line_len: 128,
            };
            reborn_yenc::encode_part(chunk, &header, &mut body).unwrap();
            let message_id = format!("{name}-{i}@mock.example");
            segments.push(Segment {
                number: i as u32 + 1,
                bytes: body.len() as u64,
                message_id: message_id.clone(),
            });
            let article = StoredArticle {
                headers: String::new(),
                body: Some(body),
                part_crc32: None,
                part_offset: None,
                part_len: None,
            };
            let mut articles = self.nntp.state.articles.lock().unwrap();
            articles.insert(message_id, article);
        }
        NzbFile {
            poster: "poster@mock.example".into(),
            date: 1,
            subject: format!("\"{name}\" yEnc (1/{total})"),
            groups: vec!["alt.binaries.test".into()],
            segments,
        }
    }

    /// Queues the copy of `name`, one of `files`.
    fn queue(&self, files: Vec<NzbFile>, name: &str, data: &[u8]) -> i64 {
        let nzb = Nzb {
            files,
            ..Default::default()
        };
        let sha256 = data_encoding::HEXLOWER.encode(&sha2::Sha256::digest(data));
        let xml = nzb.to_xml().unwrap();
        self.coordinator
            .enqueue_copy("nzb1", &xml, name, data.len() as i64, &sha256)
    }

    /// Waits until 1Fichier has seen the copy get somewhere.
    async fn until(&self, done: impl Fn(&OneFichierMock) -> bool) {
        let waiting = async {
            while !done(&self.onefichier) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let waited = tokio::time::timeout(Duration::from_secs(20), waiting).await;
        waited.expect("the copy never got there");
    }

    async fn run(&self) -> Result<bool, WorkerError> {
        tokio::time::timeout(Duration::from_secs(30), self.runner.run_once(&self.stop))
            .await
            .expect("the copy never ended")
    }
}

#[tokio::test]
async fn uploads_only_the_claimed_file_and_reports_its_link() {
    let e = env(MockNntpConfig::default()).await;
    let (first, second) = (
        synthetic::bytes(1, 0, 25_000),
        synthetic::bytes(2, 0, 31_234),
    );
    let files = vec![e.post("e01.mkv", &first), e.post("e02.mkv", &second)];
    let task = e.queue(files, "e02.mkv", &second);

    assert!(e.run().await.unwrap());

    assert_eq!(e.onefichier.uploads(), 1);
    assert_eq!(e.onefichier.blob("f1").unwrap(), second);
    let name = e.onefichier.name("f1").unwrap();
    assert!(name.ends_with(".mkv") && !name.contains("e02"), "{name}");
    let reports = e.coordinator.copy_reports();
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].0, task);
    assert_eq!(reports[0].1["staging_url"], "https://1fichier.com/?f1");
    assert_eq!(reports[0].1["remove_code"], "rmf1");
    assert_eq!(reports[0].1["size"], 31_234);
    assert!(e.coordinator.copy_fails().is_empty());

    assert!(!e.run().await.unwrap(), "nothing else to copy");
}

#[tokio::test]
async fn a_file_missing_an_article_is_never_uploaded() {
    let e = env(MockNntpConfig::default()).await;
    let data = synthetic::bytes(3, 0, 45_000);
    let file = e.post("film.mkv", &data);
    e.nntp.remove_article(&file.segments[3].message_id);
    let task = e.queue(vec![file], "film.mkv", &data);

    assert!(e.run().await.unwrap());

    assert_eq!(e.onefichier.uploads_started(), 0);
    let fails = e.coordinator.copy_fails();
    assert_eq!(fails.len(), 1);
    assert_eq!((fails[0].0, fails[0].2), (task, false), "{fails:?}");
}

#[tokio::test]
async fn a_missing_article_is_rebuilt_with_par2() {
    let e = env(MockNntpConfig::default()).await;
    let data = synthetic::bytes(4, 0, 90_000);
    let config = Par2Config {
        redundancy_percent: 50,
        max_ram_bytes: Some(32 * 1024 * 1024),
    };
    let size = data.len() as u64;
    let mut parity = StreamingPar2::new("film.mkv".into(), 1, size, PART as u64, config).unwrap();
    for chunk in data.chunks(PART) {
        parity.push_bytes(bytes::Bytes::copy_from_slice(chunk));
    }
    let mut files = vec![e.post("film.mkv", &data)];
    for volume in parity.finish().unwrap() {
        files.push(e.post(&volume.file_name, &volume.to_vec()));
    }
    e.nntp.remove_article(&files[0].segments[5].message_id);
    e.queue(files, "film.mkv", &data);

    assert!(e.run().await.unwrap());

    assert_eq!(e.onefichier.blob("f1").unwrap(), data);
    assert_eq!(e.coordinator.copy_reports().len(), 1);
}

#[tokio::test]
async fn content_that_is_not_the_catalogs_is_never_completed() {
    let e = env(MockNntpConfig::default()).await;
    let (posted, expected) = (
        synthetic::bytes(5, 0, 25_000),
        synthetic::bytes(6, 0, 25_000),
    );
    let file = e.post("film.mkv", &posted);
    let task = e.queue(vec![file], "film.mkv", &expected);

    assert!(e.run().await.unwrap());

    assert_eq!(e.onefichier.uploads(), 0);
    let fails = e.coordinator.copy_fails();
    assert_eq!(fails.len(), 1);
    assert_eq!((fails[0].0, fails[0].2), (task, false), "{fails:?}");
}

/// An NZB imported from outside: no hash, and the size of its articles.
fn queue_import(e: &Env, data: &[u8]) -> i64 {
    let nzb = Nzb {
        files: vec![e.post("film.mkv", data)],
        ..Default::default()
    };
    let articles = nzb.files[0].segments.iter().map(|s| s.bytes as i64).sum();
    let xml = nzb.to_xml().unwrap();
    e.coordinator
        .enqueue_copy("nzb1", &xml, "film.mkv", articles, "")
}

#[tokio::test]
async fn the_file_of_an_imported_nzb_is_copied_with_its_real_size() {
    let e = env(MockNntpConfig::default()).await;
    let data = synthetic::bytes(5, 0, 25_000);
    let task = queue_import(&e, &data);

    assert!(e.run().await.unwrap());

    assert_eq!(e.coordinator.copy_sizes(), [25_000]);
    assert_eq!(e.onefichier.blob("f1").unwrap(), data);
    let reports = e.coordinator.copy_reports();
    assert_eq!(
        (reports[0].0, &reports[0].1["size"]),
        (task, &25_000.into())
    );
}

/// Queues the second of these volumes of an imported NZB.
fn queue_volumes(e: &Env, volumes: &[Vec<u8>]) {
    let name = |i: usize| match i {
        0 => "x.rar".to_string(),
        i => format!("x.r{:02}", i - 1),
    };
    queue_set(e, volumes, "x.r00", name);
}

fn queue_set(e: &Env, volumes: &[Vec<u8>], approved: &str, name: impl Fn(usize) -> String) {
    let volumes = volumes.iter().enumerate();
    let mut files: Vec<NzbFile> = volumes.map(|(i, v)| e.post(&name(i), v)).collect();
    let articles = files.iter().flat_map(|f| &f.segments);
    let whole = articles.map(|s| s.bytes as i64).sum();
    files.reverse();
    let nzb = Nzb {
        files,
        ..Default::default()
    };
    let xml = nzb.to_xml().unwrap();
    e.coordinator
        .enqueue_copy("nzb1", &xml, approved, whole, "");
}

#[tokio::test]
async fn the_video_inside_imported_volumes_is_copied() {
    let e = env(MockNntpConfig::default()).await;
    let film = synthetic::bytes(5, 0, 90_000);
    let entry = |name, data| reborn_rar::writer::Entry { name, data };
    let entries = [
        entry("Film/sample.mkv", &film[..5_000]),
        entry("Film/Film 2020.mp4", &film),
        entry("Film/info.nfo", b"hello"),
    ];
    queue_volumes(&e, &reborn_rar::writer::rar4(&entries, 25_000));

    assert!(e.run().await.unwrap());

    assert_eq!(e.coordinator.copy_fails(), []);
    assert_eq!(e.onefichier.blob("f1").unwrap(), film);
    assert_eq!(e.coordinator.copy_sizes(), [90_000]);
    assert_eq!(e.coordinator.copy_names(), ["Film 2020.mp4"]);
}

#[tokio::test]
async fn volumes_without_one_main_video_to_read_are_not_copied() {
    let data = synthetic::bytes(5, 0, 60_000);
    let entry = |name| reborn_rar::writer::Entry { name, data: &data };
    let two = reborn_rar::writer::rar4(&[entry("e01.mkv"), entry("e02.mkv")], 25_000);
    let part = reborn_rar::writer::Entry {
        name: "cd2.avi",
        data: &data[..50_000],
    };
    let uneven = reborn_rar::writer::rar4(&[entry("cd1.avi"), part], 25_000);
    let locked = reborn_rar::writer::rar5(&[entry("film.mkv")], 25_000, Some("pw"), 4);
    let mut cut = reborn_rar::writer::rar4(&[entry("film.mkv")], 25_000);
    cut.pop();
    for volumes in [two, uneven, locked, cut] {
        let e = env(MockNntpConfig::default()).await;
        queue_volumes(&e, &volumes);

        assert!(e.run().await.unwrap());

        assert_eq!(e.onefichier.uploads(), 0);
        let fails = e.coordinator.copy_fails();
        assert!(fails.len() == 1 && !fails[0].2, "{fails:?}");
    }
}

#[tokio::test]
async fn an_imported_file_that_is_already_copied_is_not_uploaded() {
    let e = env(MockNntpConfig::default()).await;
    queue_import(&e, &synthetic::bytes(5, 0, 25_000));
    e.coordinator.know_copy(25_000);

    assert!(e.run().await.is_err(), "it waits before it asks again");

    assert_eq!(e.onefichier.uploads(), 0);
    assert!(e.coordinator.copy_fails().iter().all(|f| f.2), "no attempt");
}

#[tokio::test]
async fn a_blocked_ip_releases_the_task_and_asks_nothing_more() {
    let e = env(MockNntpConfig::default()).await;
    let data = synthetic::bytes(7, 0, 25_000);
    let file = e.post("film.mkv", &data);
    let task = e.queue(vec![file], "film.mkv", &data);
    e.onefichier.lock_ip(true);

    assert!(e.run().await.is_err(), "the caller has to wait");

    let fails = e.coordinator.copy_fails();
    assert_eq!(fails.len(), 1);
    assert_eq!((fails[0].0, fails[0].2), (task, true), "{fails:?}");
    assert!(e.runner.onefichier.paused());
    let asked = e.onefichier.requests();
    assert!(e.run().await.is_err());
    assert_eq!(e.onefichier.requests(), asked, "1Fichier is left alone");
}

/// The same as any other failure to connect: nothing was read of the file.
#[tokio::test]
async fn a_failing_usenet_handshake_releases_the_task() {
    let e = env(MockNntpConfig {
        tls: true, // with a certificate nobody trusts
        ..Default::default()
    })
    .await;
    let data = synthetic::bytes(12, 0, 25_000);
    let file = e.post("film.mkv", &data);
    let task = e.queue(vec![file], "film.mkv", &data);

    assert!(e.run().await.is_err(), "the caller has to wait");

    let fails = e.coordinator.copy_fails();
    assert_eq!(fails.len(), 1);
    assert_eq!((fails[0].0, fails[0].2), (task, true), "{fails:?}");
}

/// Otherwise a bad hour of 1Fichier would spend the attempts of every task.
#[tokio::test]
async fn an_outage_spends_one_attempt_and_pauses() {
    let e = env(MockNntpConfig::default()).await;
    let data = synthetic::bytes(11, 0, 25_000);
    let file = e.post("film.mkv", &data);
    let task = e.queue(vec![file], "film.mkv", &data);
    e.onefichier.fail_uploads(true);

    assert!(e.run().await.unwrap());

    let fails = e.coordinator.copy_fails();
    assert_eq!(fails.len(), 1);
    assert_eq!((fails[0].0, fails[0].2), (task, false), "{fails:?}");
    assert!(e.runner.onefichier.paused());
}

/// What a silent account has is unknown, so it is asked again. One that is
/// gone for good spends an attempt: released, the task would come back forever.
#[tokio::test]
async fn a_fallback_that_does_not_answer_is_asked_again_but_not_forever() {
    let (back, gone) = tokio::join!(silent_fallback(true), silent_fallback(false));
    let fails = back.coordinator.copy_fails();
    assert_eq!(back.onefichier.uploads(), 1, "{fails:?}");
    let fails = gone.coordinator.copy_fails();
    assert!(!fails[0].2, "{fails:?}");
}

/// Runs a copy with an article only the fallback has, which is down and
/// comes back or not.
async fn silent_fallback(comes_back: bool) -> Env {
    let mut e = env(MockNntpConfig::default()).await;
    e.runner.second = Duration::from_millis(500);
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = closed.local_addr().unwrap();
    drop(closed);
    e.runner.fallbacks = vec![
        NntpConfig::new("127.0.0.1", addr.port(), false)
            .with_credentials("user", Secret::new("pass")),
    ];
    let data = synthetic::bytes(11, 0, 50_000);
    let file = e.post("film.mkv", &data);
    let id = "film.mkv-2@mock.example";
    let article = e.nntp.state.articles.lock().unwrap().remove(id).unwrap();
    e.queue(vec![file], "film.mkv", &data);
    let fallback = async {
        if !comes_back {
            return None;
        }
        // Not before the first try has failed: Windows takes 2 s to refuse.
        tokio::time::sleep(Duration::from_millis(2200)).await;
        let nntp = MockNntp::start_on(&addr.to_string(), MockNntpConfig::default()).await;
        let mut articles = nntp.state.articles.lock().unwrap();
        articles.insert(id.into(), article);
        drop(articles);
        Some(nntp)
    };

    let (ran, _fallback) = tokio::join!(e.run(), fallback);

    assert!(ran.unwrap());
    e
}

#[tokio::test]
async fn a_lost_lease_drops_the_upload() {
    let e = env(MockNntpConfig {
        body_delay: Duration::from_millis(300),
        ..Default::default()
    })
    .await;
    let data = synthetic::bytes(8, 0, 150_000);
    let file = e.post("film.mkv", &data);
    let task = e.queue(vec![file], "film.mkv", &data);

    let lose = async {
        e.until(|onefichier| onefichier.uploads_started() == 1)
            .await;
        e.coordinator.lose_copy_lease(task);
    };
    let (out, ()) = tokio::join!(e.run(), lose);

    assert!(out.is_err());
    assert_eq!(
        e.onefichier.uploads(),
        0,
        "the upload went on without a lease"
    );
    assert!(e.coordinator.copy_reports().is_empty());
}

#[tokio::test]
async fn stopping_mid_upload_gives_the_task_back() {
    let e = env(MockNntpConfig {
        body_delay: Duration::from_millis(300),
        ..Default::default()
    })
    .await;
    let data = synthetic::bytes(9, 0, 150_000);
    let file = e.post("film.mkv", &data);
    let task = e.queue(vec![file], "film.mkv", &data);

    let stop = async {
        e.until(|onefichier| onefichier.uploads_started() == 1)
            .await;
        e.stop.cancel();
    };
    let (_, ()) = tokio::join!(e.run(), stop);

    assert_eq!(e.onefichier.uploads(), 0);
    let fails = e.coordinator.copy_fails();
    assert_eq!((fails[0].0, fails[0].2), (task, true), "{fails:?}");
}

#[tokio::test]
async fn a_restarting_coordinator_and_end_pl_do_not_waste_the_upload() {
    let e = env(MockNntpConfig {
        body_delay: Duration::from_millis(100),
        ..Default::default()
    })
    .await;
    let data = synthetic::bytes(10, 0, 50_000);
    let file = e.post("film.mkv", &data);
    e.queue(vec![file], "film.mkv", &data);
    e.onefichier.fail_end_pl(1);
    // The NZB, some renewals and, apart, the report.
    e.coordinator.restart_behind_proxy(4);
    e.coordinator.fail_copy_reports(2);

    assert!(e.run().await.unwrap());
    assert_eq!(e.onefichier.uploads(), 1, "the file was uploaded again");
    assert_eq!(e.coordinator.copy_reports().len(), 1);
    assert!(e.coordinator.copy_fails().is_empty());
}

fn slow_usenet() -> MockNntpConfig {
    MockNntpConfig {
        body_delay: Duration::from_millis(300),
        ..Default::default()
    }
}

/// A pause of the user, the end of the schedule and a spent quota.
#[tokio::test]
async fn a_pause_gives_the_task_back_and_is_not_a_failure() {
    let e = env(slow_usenet()).await;
    let data = synthetic::bytes(13, 0, 150_000);
    let file = e.post("film.mkv", &data);
    e.queue(vec![file], "film.mkv", &data);
    let control = TransferControl::new();
    let sent = &e.runner.onefichier.progress.bytes_uploaded;

    let pause = async {
        e.until(|_| sent.load(std::sync::atomic::Ordering::Relaxed) > 0)
            .await;
        control.pause();
    };
    let (ran, ()) = tokio::join!(e.runner.run(&e.stop, &control, None), pause);

    assert_eq!(ran.unwrap(), Ran::Tried);
    assert_eq!(e.onefichier.uploads(), 0);
    assert!(!e.runner.onefichier.paused(), "1Fichier is not to blame");
    assert!(e.coordinator.copy_fails()[0].2);
    let said = e.coordinator.copy_pauses();
    assert_eq!(
        said[0]["bytes"],
        sent.load(std::sync::atomic::Ordering::Relaxed)
    );
}

#[tokio::test]
async fn a_pause_does_not_waste_an_upload_already_sent() {
    let e = env(MockNntpConfig::default()).await;
    let data = synthetic::bytes(14, 0, 25_000);
    let file = e.post("film.mkv", &data);
    e.queue(vec![file], "film.mkv", &data);
    e.onefichier.answer_after(Duration::from_millis(1500));
    let control = TransferControl::new();
    let sent = &e.runner.onefichier.progress.bytes_uploaded;

    let pause = async {
        e.until(|_| sent.load(std::sync::atomic::Ordering::Relaxed) == 25_000)
            .await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        control.pause();
    };
    let (ran, ()) = tokio::join!(e.runner.run(&e.stop, &control, None), pause);

    assert_eq!(ran.unwrap(), Ran::Copied);
    assert_eq!(e.coordinator.copy_reports().len(), 1);
}

/// Neither when the coordinator is away for long nor when 1Fichier does not
/// tell the link: another worker would upload it all again.
#[tokio::test]
async fn a_finished_link_is_delivered_after_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    for end_pl in [false, true] {
        let mut e = env(MockNntpConfig::default()).await;
        e.runner.second = Duration::from_millis(1);
        let data = synthetic::bytes(15, 0, 25_000);
        let file = e.post("film.mkv", &data);
        e.queue(vec![file], "film.mkv", &data);
        if end_pl {
            e.onefichier.fail_end_pl(5);
        } else {
            e.coordinator.fail_copy_reports(5);
        }
        let keep = dir.path().join("link.json");
        let control = TransferControl::new();

        let ran = e.runner.run(&e.stop, &control, Some(&keep)).await;
        assert!(ran.is_err(), "the caller has to wait");
        assert!(e.coordinator.copy_fails().is_empty());
        assert!(e.coordinator.copy_reports().is_empty());
        assert!(keep.exists());

        // The worker starts again.
        let limits = Arc::new(Limits::unlimited());
        e.runner.onefichier =
            OneFichier::new(NetPolicy::LOCAL_TESTING, limits, Arc::new(Pace::default()))
                .unwrap()
                .with_base(&e.onefichier.api_base());
        assert!(e.runner.deliver_kept(&e.stop, &keep).await);
        assert_eq!(e.onefichier.uploads(), 1, "uploaded again");
        assert_eq!(e.coordinator.copy_reports().len(), 1);
        assert!(!keep.exists());
        let ran = e.runner.run(&e.stop, &control, Some(&keep)).await;
        assert_eq!(ran.unwrap(), Ran::Nothing);
    }
}

/// Deleting a catalog entry deletes its copy, and a proxy answers the same
/// for a while when the coordinator restarts.
#[tokio::test]
async fn a_link_nobody_wants_does_not_stop_the_copies_for_long() {
    let e = env(MockNntpConfig::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let keep = dir.path().join("link.json");
    let now = jiff::Timestamp::now().as_second();
    for (age, done) in [(60, false), (3600, true)] {
        let link = serde_json::json!({
            "task_id": 1, "lease_token": "x", "size": 1, "end": "http://127.0.0.1/", "at": now - age,
            "uploaded": { "download": "d", "remove_code": "r", "whirlpool": "w" },
        });
        std::fs::write(&keep, link.to_string()).unwrap();
        e.coordinator.restart_behind_proxy(2);
        assert_eq!(e.runner.deliver_kept(&e.stop, &keep).await, done);
    }
}

/// Copies were switched off while 1Fichier stored the file.
#[tokio::test]
async fn losing_the_lease_does_not_waste_an_upload_already_sent() {
    let e = env(MockNntpConfig::default()).await;
    let data = synthetic::bytes(17, 0, 25_000);
    let file = e.post("film.mkv", &data);
    let task = e.queue(vec![file], "film.mkv", &data);
    e.onefichier.answer_after(Duration::from_millis(1500));
    let sent = &e.runner.onefichier.progress.bytes_uploaded;

    let lose = async {
        e.until(|_| sent.load(std::sync::atomic::Ordering::Relaxed) == 25_000)
            .await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        e.coordinator.lose_copy_lease(task);
    };
    let (ran, ()) = tokio::join!(e.run(), lose);

    // It went on to offer the link; this double refuses late ones.
    assert!(ran.unwrap());
    assert_eq!(e.onefichier.uploads(), 1);
}

#[tokio::test]
async fn a_hang_of_usenet_does_not_pause_1fichier() {
    let mut e = env(MockNntpConfig {
        body_delay: Duration::from_secs(5),
        ..Default::default()
    })
    .await;
    e.runner.onefichier = e.runner.onefichier.with_stall(Duration::from_secs(2));
    let data = synthetic::bytes(16, 0, 50_000);
    let file = e.post("film.mkv", &data);
    e.queue(vec![file], "film.mkv", &data);

    assert!(e.run().await.unwrap());

    let fails = e.coordinator.copy_fails();
    assert!(fails[0].1.contains("Usenet"), "{fails:?}");
    assert!(!e.runner.onefichier.paused());
}

#[tokio::test]
async fn plain_pieces_are_joined_only_if_the_last_one_is_there() {
    let film = synthetic::bytes(5, 0, 90_000);
    let pieces: Vec<Vec<u8>> = film.chunks(25_000).map(<[u8]>::to_vec).collect();
    let run = async |pieces: &[Vec<u8>], base: &str| {
        let e = env(MockNntpConfig::default()).await;
        let name = |i: usize| format!("{base}.{:03}", i + 1);
        queue_set(&e, pieces, &name(0), name);
        assert!(e.run().await.unwrap());
        e
    };
    let e = run(&pieces, "film.mkv").await;
    assert_eq!(e.onefichier.blob("f1").unwrap(), film);
    // Without its last piece, one that is alone, and archives nobody opens here.
    for (pieces, base) in [
        (&pieces[..3], "film.mkv"),
        (&pieces[..1], "film.mkv"),
        (&pieces[..], "film.7z"),
        (&pieces[..], "a1b2c3"),
    ] {
        let e = run(pieces, base).await;
        assert_eq!(e.onefichier.uploads(), 0, "{base}");
        assert_eq!(e.coordinator.copy_fails().len(), 1, "{base}");
    }
}

#[tokio::test]
async fn a_name_the_coordinator_cannot_take_spends_an_attempt() {
    let e = env(MockNntpConfig::default()).await;
    let name = format!("{}.mkv", "x".repeat(1000));
    let data = &synthetic::bytes(5, 0, 60_000);
    let entries = [reborn_rar::writer::Entry { name: &name, data }];
    queue_volumes(&e, &reborn_rar::writer::rar4(&entries, 25_000));

    assert!(e.run().await.unwrap());

    assert_eq!(e.onefichier.uploads(), 0);
    let fails = e.coordinator.copy_fails();
    assert!(fails.len() == 1 && !fails[0].2, "{fails:?}");
}

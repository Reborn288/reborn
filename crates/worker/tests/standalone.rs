use reborn_core::{ByteSize, Secret};
use reborn_nzb::Nzb;
use reborn_providers::net_guard::NetPolicy;
use reborn_testkit::alldebrid_mock::{AllDebridMock, MOCK_API_KEY, MockLink};
use reborn_testkit::http_origin::{FileSpec, HttpOrigin};
use reborn_testkit::nntp_server::{MockNntp, MockNntpConfig};
use reborn_testkit::synthetic;
use reborn_transfer::TransferControl;
use reborn_worker::runner::Overrides;
use reborn_worker::schedule::Availability;
use reborn_worker::secrets::{MemorySecretStore, SecretStore, names};
use reborn_worker::*;
use std::sync::Arc;
use std::time::Duration;

struct Env {
    _dir: tempfile::TempDir,
    ad: AllDebridMock,
    origin: HttpOrigin,
    nntp: MockNntp,
    ctx: WorkerContext,
}

#[derive(Default)]
struct WindowsCappedStore(MemorySecretStore);

impl SecretStore for WindowsCappedStore {
    fn get(&self, name: &str) -> Result<Option<Secret>, reborn_worker::secrets::SecretError> {
        self.0.get(name)
    }
    fn set(&self, name: &str, value: &Secret) -> Result<(), reborn_worker::secrets::SecretError> {
        if value.expose().encode_utf16().count() > 1280 {
            return Err(reborn_worker::secrets::SecretError::Backend(
                "test keyring entry exceeds the Windows UTF-16 limit".into(),
            ));
        }
        self.0.set(name, value)
    }
    fn delete(&self, name: &str) -> Result<(), reborn_worker::secrets::SecretError> {
        self.0.delete(name)
    }
    fn describe(&self) -> &'static str {
        "Windows capped test store"
    }
}

async fn env(schedule: schedule::SchedulePolicy) -> Env {
    env_with_secrets(schedule, Arc::new(MemorySecretStore::default())).await
}

async fn env_with_secrets(
    schedule: schedule::SchedulePolicy,
    secrets: Arc<dyn SecretStore>,
) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let ad = AllDebridMock::start().await;
    let origin = HttpOrigin::start().await;
    let nntp = MockNntp::start(MockNntpConfig::default()).await;
    let mut cfg = WorkerConfig::default();
    cfg.usenet_profiles.push(UsenetProfile {
        name: "main".into(),
        host: "127.0.0.1".into(),
        port: nntp.addr.port(),
        tls: false,
        username: Some("user".into()),
        max_connections: 3,
        newsgroups: vec!["alt.binaries.test".into()],
        segment_size: ByteSize(100_000),
        ca_pem: None,
        role: None,
        enabled: true,
    });
    cfg.active_usenet_profile = Some("main".into());
    cfg.schedule = schedule;
    cfg.limits.buffer_budget = ByteSize(4 * 1024 * 1024);
    secrets
        .set(names::ALLDEBRID_API_KEY, &Secret::new(MOCK_API_KEY))
        .unwrap();
    secrets
        .set(&names::usenet_password("main"), &Secret::new("pass"))
        .unwrap();
    secrets
        .set(&names::usenet_password("reader"), &Secret::new("pass"))
        .unwrap();
    let mut ctx = WorkerContext::open(Paths::under(dir.path()), cfg, secrets).unwrap();
    ctx.overrides = Overrides {
        alldebrid_base_url: Some(ad.base_url()),
        telegram: None,
        ip_check_url: None,
        onefichier_api_base: None,
        policy: NetPolicy::LOCAL_TESTING,
        retry_base: Duration::from_millis(10),
        schedule_tick: Duration::from_millis(50),
    };
    Env {
        _dir: dir,
        ad,
        origin,
        nntp,
        ctx,
    }
}

/// Adds a download-only account on the same mock server (under another host
/// name): NZB articles are never read with an upload account.
fn add_download_account(e: &mut Env) {
    let mut reader = e.ctx.config.usenet_profiles[0].clone();
    reader.name = "reader".into();
    // Another server name: the same account as the upload one never downloads.
    reader.host = "localhost".into();
    reader.role = Some(reborn_worker::config::UsenetRole::Download);
    reader.newsgroups.clear();
    e.ctx.config.usenet_profiles.push(reader);
}

#[tokio::test]
async fn nzbs_are_never_read_with_an_upload_account() {
    let e = env(Default::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("release.nzb");
    let nzb = Nzb {
        files: vec![reborn_nzb::NzbFile {
            poster: "poster@mock.example".into(),
            date: 1,
            subject: "\"Some.Movie.2021.mkv\" yEnc (1/1)".into(),
            groups: vec!["alt.binaries.test".into()],
            segments: vec![reborn_nzb::Segment {
                number: 1,
                bytes: 1000,
                message_id: "missing@mock.example".into(),
            }],
        }],
        ..Default::default()
    };
    std::fs::write(&path, nzb.to_xml().unwrap()).unwrap();
    assert!(e.ctx.config.download_profiles().is_empty());
    let Err(error) = e.ctx.list_remote_nzb(&path).await else {
        panic!("an NZB was read without a download account");
    };
    assert!(matches!(error, WorkerError::NotConfigured(_)), "{error:?}");
    assert!(!e.ctx.source_capabilities().0);
}

#[tokio::test]
async fn link_to_nzb_on_disk() {
    let e = env(Default::default()).await;
    let url = e.origin.add("f", FileSpec::new(777_777, 3));
    e.ad.add_link(
        "https://hoster.example/abc",
        MockLink {
            filename: "Holiday.mp4".into(),
            size: 777_777,
            download_urls: vec![url],
            delayed_polls: 0,
            error: None,
        },
    );
    assert!(runner::check_alldebrid(&e.ctx).await.unwrap().is_premium);
    let chk = runner::check_usenet(&e.ctx).await.unwrap();
    assert_eq!(chk.posting_allowed, Some(true));

    let r = e
        .ctx
        .run_link(
            "https://hoster.example/abc",
            &TransferControl::new(),
            None,
            3,
        )
        .await
        .unwrap();
    let xml = std::fs::read_to_string(&r.nzb_path).unwrap();
    assert!(!xml.contains("Holiday"));
    let manifest = std::fs::read_to_string(&r.manifest_path).unwrap();
    assert!(manifest.contains("Holiday.mp4"));
    let nzb = Nzb::parse(xml.as_bytes()).unwrap();
    let nntp = e.ctx.nntp_config(e.ctx.profile().unwrap()).unwrap();
    let d = reborn_transfer::verify::download_file(&nntp, &nzb.files[0], None)
        .await
        .unwrap();
    assert_eq!(d.sha256, synthetic::sha256_hex(3, 777_777));
    // usage was accounted and persisted
    let usage = std::fs::read_to_string(e.ctx.paths.counters_file()).unwrap();
    assert!(usage.contains("uploaded_today"));
    // second run of the same link is idempotent (same job, no new posts)
    let posts = e.nntp.article_count();
    let r2 = e
        .ctx
        .run_link(
            "https://hoster.example/abc",
            &TransferControl::new(),
            None,
            3,
        )
        .await
        .unwrap();
    assert_eq!(r2.job_id, r.job_id);
    assert_eq!(e.nntp.article_count(), posts);
}

#[tokio::test]
async fn quota_pauses_transfer_until_reset() {
    let policy = schedule::SchedulePolicy {
        daily_download_limit: Some(ByteSize(300_000)),
        ..Default::default()
    };
    let e = env(policy).await;
    let mut spec = FileSpec::new(1_000_000, 4);
    spec.throttle_bps = 2_000_000;
    let url = e.origin.add("q", spec);
    e.ad.add_link(
        "https://hoster.example/q",
        MockLink {
            filename: "q.bin".into(),
            size: 1_000_000,
            download_urls: vec![url],
            delayed_polls: 0,
            error: None,
        },
    );
    let ctx = Arc::new(e.ctx);
    let c2 = Arc::clone(&ctx);
    let ctl = TransferControl::new();
    let ctl2 = ctl.clone();
    let h = tokio::spawn(async move {
        c2.run_link("https://hoster.example/q", &ctl2, None, 3)
            .await
    });
    // wait until the quota pauses the transfer
    let mut paused = false;
    for _ in 0..200 {
        tokio::time::sleep(Duration::from_millis(20)).await;
        if ctl.is_paused() {
            paused = true;
            break;
        }
    }
    assert!(paused, "quota must pause the transfer");
    assert!(matches!(
        ctx.availability().await,
        Availability::QuotaReached { .. }
    ));
    // simulate the new day: reset counters → supervisor resumes
    ctx.scheduler.lock().await.counters.day = None;
    ctx.scheduler.lock().await.policy.daily_download_limit = None;
    let r = tokio::time::timeout(Duration::from_secs(20), h)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(
        r.outcome.files[0].record.sha256.as_deref(),
        Some(synthetic::sha256_hex(4, 1_000_000).as_str())
    );
    drop(e.nntp);
}

#[tokio::test]
async fn missing_configuration_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = WorkerContext::open(
        Paths::under(dir.path()),
        WorkerConfig::default(),
        Arc::new(MemorySecretStore::default()),
    )
    .unwrap();
    assert!(matches!(
        ctx.alldebrid(),
        Err(WorkerError::NotConfigured(_))
    ));
    assert!(matches!(ctx.profile(), Err(WorkerError::NotConfigured(_))));
}

#[tokio::test]
async fn bad_alldebrid_key_stops_worker() {
    let e = env(Default::default()).await;
    e.ctx
        .secrets
        .set(names::ALLDEBRID_API_KEY, &Secret::new("bad"))
        .unwrap();
    let err = e
        .ctx
        .run_link("https://hoster.example/x", &TransferControl::new(), None, 3)
        .await
        .unwrap_err();
    assert!(err.is_account_problem(), "{err:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_transfer_at_a_time_by_default() {
    let e = env(Default::default()).await;
    assert_eq!(e.ctx.config.limits.max_concurrent_jobs, 1);
    for (i, link) in ["https://hoster.example/s1", "https://hoster.example/s2"]
        .iter()
        .enumerate()
    {
        let mut spec = FileSpec::new(800_000, 50 + i as u64);
        spec.throttle_bps = 1_000_000;
        let url = e.origin.add(&format!("s{i}"), spec);
        e.ad.add_link(
            link,
            MockLink {
                filename: format!("s{i}.bin"),
                size: 800_000,
                download_urls: vec![url],
                delayed_polls: 0,
                error: None,
            },
        );
    }
    let ctx = Arc::new(e.ctx);
    let (o1, o2) = (
        Arc::new(runner::RunObserver::default()),
        Arc::new(runner::RunObserver::default()),
    );
    let (c1, c2) = (Arc::clone(&ctx), Arc::clone(&ctx));
    let (p1, p2) = (Arc::clone(&o1), Arc::clone(&o2));
    let h1 = tokio::spawn(async move {
        c1.run_link(
            "https://hoster.example/s1",
            &TransferControl::new(),
            Some(p1),
            3,
        )
        .await
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    let h2 = tokio::spawn(async move {
        c2.run_link(
            "https://hoster.example/s2",
            &TransferControl::new(),
            Some(p2),
            3,
        )
        .await
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        o2.queued.load(std::sync::atomic::Ordering::Relaxed),
        "second transfer waits for a free slot"
    );
    assert_eq!(o2.totals().bytes_downloaded, 0);
    h1.await.unwrap().unwrap();
    h2.await.unwrap().unwrap();
    assert!(!o2.queued.load(std::sync::atomic::Ordering::Relaxed));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn changed_source_is_restarted_once_with_fresh_ids() {
    let e = env(Default::default()).await;
    let size = 1_500_000;
    let mut spec = FileSpec::new(size, 61);
    spec.throttle_bps = 1_000_000;
    spec.etag = None;
    let url = e.origin.add("ch", spec);
    e.ad.add_link(
        "https://hoster.example/ch",
        MockLink {
            filename: "ch.bin".into(),
            size,
            download_urls: vec![url],
            delayed_polls: 0,
            error: None,
        },
    );
    let ctx = Arc::new(e.ctx);
    let ctl = TransferControl::new();
    let obs = Arc::new(runner::RunObserver::default());
    let (c2, ctl2, o2) = (Arc::clone(&ctx), ctl.clone(), Arc::clone(&obs));
    let h = tokio::spawn(async move {
        c2.run_link("https://hoster.example/ch", &ctl2, Some(o2), 1)
            .await
    });
    while obs.totals().segments_confirmed < 4 {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    ctl.cancel();
    assert!(h.await.unwrap().is_err());
    // same size, different content on the server
    e.origin.update("ch", |s| {
        s.seed = 62;
        s.throttle_bps = 0;
    });
    let r = ctx
        .run_link(
            "https://hoster.example/ch",
            &TransferControl::new(),
            None,
            3,
        )
        .await
        .unwrap();
    assert_eq!(
        r.outcome.files[0].record.sha256.as_deref(),
        Some(synthetic::sha256_hex(62, size).as_str())
    );
    assert_eq!(r.outcome.files[0].record.resets, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wrong_announced_size_uses_the_server_size() {
    // AllDebrid metadata says 42 bytes; the download server has the real file.
    let e = env(Default::default()).await;
    let size = 650_000;
    let url = e.origin.add("ws", FileSpec::new(size, 71));
    e.ad.add_link(
        "https://hoster.example/ws",
        MockLink {
            filename: "ws.bin".into(),
            size: 42,
            download_urls: vec![url],
            delayed_polls: 0,
            error: None,
        },
    );
    let obs = Arc::new(runner::RunObserver::default());
    let r = e
        .ctx
        .run_link(
            "https://hoster.example/ws",
            &TransferControl::new(),
            Some(Arc::clone(&obs)),
            3,
        )
        .await
        .unwrap();
    let rec = &r.outcome.files[0].record;
    assert_eq!(rec.size, size);
    assert_eq!(
        rec.sha256.as_deref(),
        Some(synthetic::sha256_hex(71, size).as_str())
    );
    // every NNTP connection was closed and counted back down
    assert_eq!(obs.totals().connections_open, 0);
    // the coordinator is told the corrected size
    assert_eq!(
        obs.files.lock().unwrap().clone(),
        vec![("ws.bin".to_string(), Some(size))]
    );
    // the posted file is downloadable and intact
    let xml = std::fs::read_to_string(&r.nzb_path).unwrap();
    let nzb = Nzb::parse(xml.as_bytes()).unwrap();
    let nntp = e.ctx.nntp_config(e.ctx.profile().unwrap()).unwrap();
    let d = reborn_transfer::verify::download_file(&nntp, &nzb.files[0], None)
        .await
        .unwrap();
    assert_eq!(d.sha256, synthetic::sha256_hex(71, size));
}

#[tokio::test]
async fn local_files_to_nzb_in_memory_and_named_manifest() {
    use reborn_worker::local_upload::{LocalFile, LocalJob, LocalUploadState, LocalUploads};
    let e = env(Default::default()).await;
    let src = tempfile::tempdir().unwrap();
    let video = src.path().join("dark.s02e08.1080p.mkv");
    std::fs::write(&video, synthetic::bytes(7, 0, 345_678)).unwrap();
    let subs = src.path().join("dark.s02e08.es.srt");
    std::fs::write(&subs, b"1\n00:00:01,000 --> 00:00:02,000\nHola\n").unwrap();
    let folder = vec!["Dark (2017)".to_string(), "Temporada 2".to_string()];
    let job = LocalJob {
        title: "Dark (2017) - S02E08 - Fin y principio".into(),
        files: vec![
            LocalFile {
                path: video.clone(),
                name: "Dark (2017) - S02E08 - Fin y principio.mkv".into(),
                folder: folder.clone(),
                remote: None,
                media_info: None,
            },
            LocalFile {
                path: subs.clone(),
                name: "Dark (2017) - S02E08 - Fin y principio.spa.srt".into(),
                folder: folder.clone(),
                remote: None,
                media_info: None,
            },
        ],
        account: None,
        metadata: None,
        fresh: None,
        remote: None,
    };

    let r = e
        .ctx
        .run_local(&job, &TransferControl::new(), None, 3)
        .await
        .unwrap();
    assert_eq!(
        r.manifest_path.file_name().unwrap(),
        "Dark (2017) - S02E08 - Fin y principio.manifest.json"
    );
    // published names stay random: the NZB never carries the title
    let xml = &r.nzb_xml;
    assert!(!xml.contains("Dark") && !xml.contains("dark"));
    let manifest: reborn_transfer::naming::Manifest =
        serde_json::from_slice(&std::fs::read(&r.manifest_path).unwrap()).unwrap();
    assert_eq!(manifest.files.len(), 2);
    assert_eq!(
        manifest.files[0].original_name,
        "Dark (2017) - S02E08 - Fin y principio.mkv"
    );
    assert_eq!(manifest.files[0].path, folder);
    assert_eq!(manifest.files[0].sha256, synthetic::sha256_hex(7, 345_678));
    let nzb = Nzb::parse(xml.as_bytes()).unwrap();
    let nntp = e.ctx.nntp_config(e.ctx.profile().unwrap()).unwrap();
    let video_entry = nzb
        .files
        .iter()
        .find(|f| f.subject.contains(&manifest.files[0].publish_name))
        .unwrap();
    let d = reborn_transfer::verify::download_file(&nntp, video_entry, None)
        .await
        .unwrap();
    assert_eq!(d.sha256, synthetic::sha256_hex(7, 345_678));

    // the same files again: same job, nothing posted twice
    let posts = e.nntp.article_count();
    let r2 = e
        .ctx
        .run_local(&job, &TransferControl::new(), None, 3)
        .await
        .unwrap();
    assert_eq!(r2.job_id, r.job_id);
    assert_eq!(r2.manifest_path, r.manifest_path);
    assert_eq!(e.nntp.article_count(), posts);

    // Interrupt a durable queued job before it can acquire a transfer slot.
    // Reopening the queue resumes the job with the same completed checkpoints.
    let ctx = Arc::new(e.ctx);
    let queue_path = ctx.paths.data_dir.join("local_uploads.json");
    let slot = ctx.job_slots.acquire().await.unwrap();
    let uploads = Arc::new(LocalUploads::open(&queue_path).unwrap());
    let id = uploads.start(Arc::clone(&ctx), job.clone()).unwrap();
    assert_eq!(id, r.job_id);
    uploads.preserve_for_restart();
    assert!(uploads.wait_stopped(Duration::from_secs(5)).await);
    drop(uploads);
    drop(slot);
    let uploads = Arc::new(LocalUploads::open(&queue_path).unwrap());
    assert_eq!(uploads.list()[0].state, LocalUploadState::Queued);
    uploads.resume_pending(ctx.clone());
    assert!(uploads.wait_idle(Duration::from_secs(30)).await);
    assert_eq!(e.nntp.article_count(), posts);
    let list = uploads.list();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].state, LocalUploadState::Done, "{:?}", list[0].error);
    assert_eq!(list[0].total_bytes, 345_678 + 37);
    assert!(
        list[0]
            .manifest_path
            .as_deref()
            .unwrap()
            .ends_with("Fin y principio.manifest.json")
    );
    assert!(list[0].nzb_available);
    let xml = uploads.nzb(&id).unwrap();
    Nzb::parse(xml.as_bytes()).unwrap();
    let durable_queue = std::fs::read_to_string(queue_path).unwrap();
    assert!(!durable_queue.contains("<nzb"));
    assert!(
        ctx.output_dir().read_dir().unwrap().all(|entry| entry
            .unwrap()
            .path()
            .extension()
            .unwrap()
            != "nzb")
    );
    assert!(uploads.dismiss(&id));
    assert!(uploads.list().is_empty());

    // with one chosen account: its own job, posted with that account
    let mut chosen = job.clone();
    chosen.account = Some("main".into());
    let id2 = uploads.start(Arc::clone(&ctx), chosen.clone()).unwrap();
    assert_ne!(id2, id);
    assert!(uploads.wait_idle(Duration::from_secs(30)).await);
    let list = uploads.list();
    assert_eq!(list[0].state, LocalUploadState::Done, "{:?}", list[0].error);
    assert_eq!(list[0].account.as_deref(), Some("main"));
    // an account that is not an upload account is refused before starting
    chosen.account = Some("missing".into());
    assert!(matches!(
        uploads.start(Arc::clone(&ctx), chosen),
        Err(WorkerError::NotConfigured(_))
    ));
}

#[tokio::test]
async fn local_upload_needs_an_upload_account() {
    use reborn_worker::local_upload::{LocalFile, LocalJob, LocalUploads};
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("a.mkv");
    std::fs::write(&f, b"data").unwrap();
    let ctx = WorkerContext::open(
        Paths::under(dir.path()),
        WorkerConfig::default(),
        Arc::new(MemorySecretStore::default()),
    )
    .unwrap();
    let job = LocalJob {
        title: "A".into(),
        files: vec![LocalFile {
            path: f,
            name: "A.mkv".into(),
            folder: vec![],
            remote: None,
            media_info: None,
        }],
        account: None,
        metadata: None,
        fresh: None,
        remote: None,
    };
    let err = Arc::new(LocalUploads::default())
        .start(Arc::new(ctx), job)
        .unwrap_err();
    assert!(matches!(err, WorkerError::NotConfigured(_)));
}

#[tokio::test]
async fn coordinated_worker_leaves_jobs_queued_when_upload_accounts_are_disabled() {
    use reborn_testkit::coordinator_mock::CoordinatorMock;
    use reborn_worker::coordinated::{
        CoordinatorClient, LoopTiming, UpdateHooks, run_loop_with_updates,
    };
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio_util::sync::CancellationToken;

    let coordinator = CoordinatorMock::start().await;
    coordinator.enqueue("https://hoster.example/queued");
    let (_, token) = coordinator.register_worker("desktop");
    let client = Arc::new(CoordinatorClient::new(&coordinator.url, Secret::new(token)).unwrap());
    let mut e = env(Default::default()).await;
    e.ctx.config.usenet_profiles[0].enabled = false;
    let parked = Arc::new(AtomicBool::new(false));
    let stop = CancellationToken::new();
    let task = tokio::spawn(run_loop_with_updates(
        Arc::new(e.ctx),
        client.clone(),
        stop.clone(),
        LoopTiming::default(),
        None,
        UpdateHooks {
            parked: Some(parked.clone()),
            ..Default::default()
        },
    ));

    tokio::time::timeout(Duration::from_secs(5), async {
        while !parked.load(Ordering::Acquire) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let overview = client.overview().await.unwrap();
    assert_eq!(overview.jobs_pending, 1);
    assert_eq!(overview.jobs_active, 0);
    stop.cancel();
    task.await.unwrap().unwrap();
}

/// A joined worker that can only download from Usenet, with one file to copy
/// to 1Fichier waiting in the queue.
struct CopyLoop {
    coordinator: reborn_testkit::coordinator_mock::CoordinatorMock,
    onefichier: reborn_testkit::onefichier_mock::OneFichierMock,
    parked: Arc<std::sync::atomic::AtomicBool>,
    stop: tokio_util::sync::CancellationToken,
    task: tokio::task::JoinHandle<Result<reborn_worker::coordinated::LoopExit, WorkerError>>,
    _dir: tempfile::TempDir,
    _nntp: MockNntp,
}

impl CopyLoop {
    /// Starts the loop after `prepare` changed the worker or 1Fichier.
    async fn start(
        prepare: impl FnOnce(&mut Env, &reborn_testkit::onefichier_mock::OneFichierMock),
    ) -> Self {
        use reborn_nntp::{Article, NntpConnection};
        use reborn_worker::coordinated::*;

        let coordinator = reborn_testkit::coordinator_mock::CoordinatorMock::start().await;
        let onefichier = reborn_testkit::onefichier_mock::OneFichierMock::start().await;
        coordinator.enable_copy();
        let mut e = env(Default::default()).await;

        let data = synthetic::bytes(51, 0, 9_000);
        let mut body = Vec::new();
        let header = reborn_yenc::PartHeader {
            name: "film.mkv",
            part: 1,
            total: 1,
            file_size: data.len() as u64,
            offset: 0,
            file_crc32: None,
            line_len: 128,
        };
        reborn_yenc::encode_part(&data, &header, &mut body).unwrap();
        let groups = vec!["alt.binaries.test".to_owned()];
        let segment = reborn_nzb::Segment {
            number: 1,
            bytes: body.len() as u64,
            message_id: "film@mock.example".into(),
        };
        let nntp = e.ctx.nntp_config(e.ctx.profile().unwrap()).unwrap();
        let mut posting = NntpConnection::connect(&nntp).await.unwrap();
        let article = Article::new("p@mock.example", &groups, "x", &segment.message_id, body);
        posting.post(&article.unwrap()).await.unwrap();
        posting.quit().await;
        let nzb = Nzb {
            files: vec![reborn_nzb::NzbFile {
                poster: "p@mock.example".into(),
                date: 1,
                subject: "\"film.mkv\" yEnc (1/1)".into(),
                groups,
                segments: vec![segment],
            }],
            ..Default::default()
        };
        let sha256 = data_encoding::HEXLOWER.encode(&<sha2::Sha256 as sha2::Digest>::digest(&data));
        coordinator.enqueue_copy("n", &nzb.to_xml().unwrap(), "film.mkv", 9_000, &sha256);

        add_download_account(&mut e);
        e.ctx.config.usenet_profiles[0].enabled = false;
        e.ctx.config.coordinator.copy_to_1fichier = true;
        e.ctx.overrides.onefichier_api_base = Some(onefichier.api_base());
        prepare(&mut e, &onefichier);
        let (_, token) = coordinator.register_worker("copier");
        let client = CoordinatorClient::new(&coordinator.url, Secret::new(token)).unwrap();
        let parked = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop = tokio_util::sync::CancellationToken::new();
        let running = run_loop_with_updates(
            Arc::new(e.ctx),
            Arc::new(client),
            stop.clone(),
            LoopTiming {
                idle_poll: Duration::from_millis(50),
                ..Default::default()
            },
            None,
            UpdateHooks {
                parked: Some(parked.clone()),
                ..Default::default()
            },
        );
        let task = tokio::spawn(running);
        Self {
            coordinator,
            onefichier,
            parked,
            stop,
            task,
            _dir: e._dir,
            _nntp: e.nntp,
        }
    }

    async fn until(&self, what: &str, done: impl Fn(&Self) -> bool) {
        let waiting = async {
            while !done(self) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let waited = tokio::time::timeout(Duration::from_secs(30), waiting).await;
        waited.unwrap_or_else(|_| panic!("never happened: {what}"));
    }

    fn parked(&self) -> bool {
        self.parked.load(std::sync::atomic::Ordering::Acquire)
    }

    async fn end(self) {
        self.stop.cancel();
        self.task.await.unwrap().unwrap();
    }
}

/// The updater restarts a parked worker: never in the middle of a copy, but
/// always once there is none.
#[tokio::test]
async fn a_download_only_worker_copies_and_then_parks() {
    let l = CopyLoop::start(|_, _| ()).await;
    l.until("an upload", |l| l.onefichier.uploads_started() == 1)
        .await;
    assert!(!l.parked(), "parked in the middle of a copy");
    l.until("a report", |l| l.coordinator.copy_reports().len() == 1)
        .await;
    l.until("parked", CopyLoop::parked).await;
    l.end().await;
}

#[tokio::test]
async fn trouble_with_1fichier_parks_the_worker_and_takes_no_more_copies() {
    use reborn_testkit::onefichier_mock::OneFichierMock;
    for trouble in [OneFichierMock::lock_ip, OneFichierMock::fail_uploads] {
        let l = CopyLoop::start(|_, onefichier| trouble(onefichier, true)).await;
        l.until("a failure", |l| l.coordinator.copy_fails().len() == 1)
            .await;
        l.until("parked", CopyLoop::parked).await;
        tokio::time::sleep(Duration::from_millis(400)).await;
        let claims = l.coordinator.copy_claims();
        assert_eq!(claims, 1, "asked for work it cannot do");
        l.end().await;
    }
}

fn with_upload_account(e: &mut Env) {
    e.ctx.config.usenet_profiles[0].enabled = true;
}

#[tokio::test]
async fn a_worker_that_also_uploads_to_usenet_copies_when_there_is_no_job() {
    let l = CopyLoop::start(|e, _| with_upload_account(e)).await;
    l.until("a report", |l| l.coordinator.copy_reports().len() == 1)
        .await;
    l.end().await;
}

/// Its other jobs do not need the download account.
#[tokio::test]
async fn a_rejected_download_login_only_stops_the_copies_of_who_has_other_jobs() {
    let l = CopyLoop::start(|e, _| {
        with_upload_account(e);
        let password = names::usenet_password("reader");
        e.ctx.secrets.set(&password, &Secret::new("wrong")).unwrap();
    })
    .await;
    l.until("a failure", |l| l.coordinator.copy_fails().len() == 1)
        .await;
    let claims = l.coordinator.claims().len();
    l.until("more claims", |l| l.coordinator.claims().len() > claims + 2)
        .await;
    assert_eq!(l.coordinator.copy_claims(), 1, "it cannot copy");
    l.end().await;
}

#[tokio::test]
async fn a_failed_copy_makes_who_has_other_jobs_wait_before_the_next() {
    let l = CopyLoop::start(|e, _| {
        with_upload_account(e);
        // Nobody listens where the articles are read.
        let mut profiles = e.ctx.config.usenet_profiles.iter_mut();
        profiles.find(|p| p.name == "reader").unwrap().port = 1;
    })
    .await;
    l.until("a failure", |l| l.coordinator.copy_fails().len() == 1)
        .await;
    let claims = l.coordinator.claims().len();
    l.until("more claims", |l| l.coordinator.claims().len() > claims + 2)
        .await;
    assert_eq!(
        l.coordinator.copy_claims(),
        1,
        "it asks for other jobs only"
    );
    l.end().await;
}

#[tokio::test]
async fn nobody_copies_behind_a_proxy_or_with_alldebrid_only() {
    let proxy = |e: &mut Env| {
        // As when it is turned on with the loop running.
        let mut network = e.ctx.network.write().unwrap();
        network.enabled = true;
        network.alldebrid.enabled = true;
    };
    let alldebrid = |e: &mut Env| e.ctx.config.source = Some(config::SourceKind::Alldebrid);
    for prepare in [proxy as fn(&mut Env), alldebrid] {
        let l = CopyLoop::start(|e, _| prepare(e)).await;
        l.until("parked", CopyLoop::parked).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(l.coordinator.copy_claims(), 0);
        l.end().await;
    }
}

#[tokio::test]
async fn quitting_gives_the_copy_back() {
    let slot = Arc::new(std::sync::Mutex::new(None));
    let keep = Arc::clone(&slot);
    let l = CopyLoop::start(move |e, _| {
        // Slow enough to be caught in the middle.
        e.ctx.config.limits.upload = reborn_core::ByteRate(1_000);
        *keep.lock().unwrap() = Some(Arc::clone(&e.ctx.copy_slot));
    })
    .await;
    l.until("an upload", |l| l.onefichier.uploads_started() == 1)
        .await;
    let slot = slot.lock().unwrap().take().unwrap();
    slot.give_back().await;
    assert_eq!(l.coordinator.copy_pauses().len(), 1);
    assert_eq!(l.onefichier.uploads(), 0);
    l.end().await;
}

/// 1Fichier may take minutes to answer, and the program does not wait so long.
#[tokio::test]
async fn quitting_with_the_file_sent_gives_the_copy_back_too() {
    let slot = Arc::new(std::sync::Mutex::new(None));
    let keep = Arc::clone(&slot);
    let l = CopyLoop::start(move |e, onefichier| {
        onefichier.answer_after(Duration::from_secs(60));
        *keep.lock().unwrap() = Some(Arc::clone(&e.ctx.copy_slot));
    })
    .await;
    l.until("an upload", |l| l.onefichier.uploads_started() == 1)
        .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let slot = slot.lock().unwrap().take().unwrap();
    slot.give_back().await;
    assert_eq!(l.coordinator.copy_pauses().len(), 1);
    l.end().await;
}

/// As with any other job: the user has to know, and nothing is retried.
#[tokio::test]
async fn a_rejected_usenet_login_stops_the_copies() {
    let l = CopyLoop::start(|e, _| {
        let password = names::usenet_password("reader");
        e.ctx.secrets.set(&password, &Secret::new("wrong")).unwrap();
    })
    .await;
    let ended = tokio::time::timeout(Duration::from_secs(10), l.task).await;
    let ended = ended.expect("the loop goes on").unwrap();
    assert!(ended.is_err_and(|e| e.is_account_problem()));
    let fails = l.coordinator.copy_fails();
    assert_eq!(fails.len(), 1);
    assert!(fails[0].2, "the task is not to blame: {fails:?}");
}

#[tokio::test]
async fn a_copy_counts_in_the_quota_and_stops_when_it_is_spent() {
    let l = CopyLoop::start(|e, _| {
        e.ctx.config.schedule.daily_upload_limit = Some(ByteSize(10_000));
        let policy = e.ctx.config.schedule.clone();
        e.ctx.scheduler = Arc::new(tokio::sync::Mutex::new(
            reborn_worker::schedule::Scheduler::new(
                policy,
                reborn_worker::schedule::UsageCounters::default(),
            ),
        ));
    })
    .await;
    l.until("copied", |l| l.coordinator.copy_reports().len() == 1)
        .await;
    // What is left is less than another one like it.
    let before = l.coordinator.copy_claims();
    let another = l.coordinator.enqueue_copy("m", "", "film.mkv", 9_000, "");
    l.until("asked again", |l| l.coordinator.copy_claims() > before + 1)
        .await;
    assert!(l.coordinator.copy_fails().is_empty(), "took {another}");
    l.end().await;
}

#[tokio::test]
async fn a_finished_link_is_delivered_while_the_worker_is_paused() {
    let kept = Arc::new(std::sync::Mutex::new(std::path::PathBuf::new()));
    let file = Arc::clone(&kept);
    let l = CopyLoop::start(move |e, _| {
        e.ctx.scheduler.try_lock().unwrap().counters.manual_pause = true;
        let path = e.ctx.paths.copy_link_file();
        // Its lease is not the task's: the coordinator answers that it is over.
        let link = serde_json::json!({
            "task_id": 1, "lease_token": "x", "size": 1, "end": "http://127.0.0.1/",
            "at": jiff::Timestamp::now().as_second(),
            "uploaded": { "download": "d", "remove_code": "r", "whirlpool": "w" },
        });
        config::write_private(&path, link.to_string().as_bytes()).unwrap();
        *file.lock().unwrap() = path;
    })
    .await;
    l.until("delivered", |_| !kept.lock().unwrap().exists())
        .await;
    assert_eq!(l.coordinator.copy_claims(), 0, "it is paused");
    l.end().await;
}

#[tokio::test]
async fn nothing_is_copied_unless_the_user_turns_it_on() {
    let l = CopyLoop::start(|e, _| e.ctx.config.coordinator.copy_to_1fichier = false).await;
    l.until("parked", CopyLoop::parked).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(l.coordinator.copy_claims(), 0);
    l.end().await;
}

#[tokio::test]
async fn local_upload_checks_duplicates_and_delivers_from_memory() {
    use reborn_protocol::LocalPublicationConfidence;
    use reborn_testkit::coordinator_mock::CoordinatorMock;
    use reborn_worker::local_upload::{
        LocalFile, LocalJob, LocalMediaKind, LocalMediaMetadata, LocalPublicationStatus,
        LocalUploadState, LocalUploads,
    };

    let coordinator = CoordinatorMock::start().await;
    let (worker_id, token) = coordinator.register_worker("desktop");
    let mut e = env(Default::default()).await;
    e.ctx.config.coordinator.enabled = true;
    e.ctx.config.coordinator.url = Some(coordinator.url.clone());
    e.ctx.config.coordinator.worker_id = Some(worker_id);
    e.ctx
        .secrets
        .set(names::COORDINATOR_TOKEN, &Secret::new(token))
        .unwrap();
    let ctx = Arc::new(e.ctx);
    let uploads = Arc::new(LocalUploads::default());
    let src = tempfile::tempdir().unwrap();
    let bytes = synthetic::bytes(41, 0, 333_444);
    let path = src.path().join("input.mkv");
    std::fs::write(&path, &bytes).unwrap();
    let metadata = LocalMediaMetadata {
        kind: LocalMediaKind::Tv,
        tmdb_id: Some(70523),
        tvdb_id: Some(334824),
        season: Some(2),
        episodes: vec![8],
        audio_languages: vec!["spa".into(), "eng".into()],
        quality: Some("1080p".into()),
    };
    let job = LocalJob {
        title: "Dark (2017) - S02E08".into(),
        files: vec![LocalFile {
            path,
            name: "Dark - S02E08.mkv".into(),
            folder: vec!["Dark (2017)".into(), "Temporada 2".into()],
            remote: None,
            media_info: Some(reborn_protocol::FileMediaInfo {
                width: 3840,
                height: 2160,
                video_codec: "h265".into(),
                hdr_format: "HDR10+".into(),
                audio: vec![],
                subtitles: vec![],
                duration_secs: Some(60),
                container_title: String::new(),
                container_ext: "mkv".into(),
            }),
        }],
        account: None,
        metadata: Some(metadata.clone()),
        fresh: None,
        remote: None,
    };

    // Both endpoints are absent on the older coordinator.
    let id = uploads.start(ctx.clone(), job.clone()).unwrap();
    assert!(uploads.wait_idle(Duration::from_secs(30)).await);
    let first = &uploads.list()[0];
    assert_eq!(first.state, LocalUploadState::Done);
    assert_eq!(first.coordinator, Some(LocalPublicationStatus::Unsupported));
    assert!(
        first
            .warnings
            .iter()
            .any(|w| w == "duplicate_check_unsupported")
    );
    let xml = uploads.nzb(&id).unwrap();
    Nzb::parse(xml.as_bytes()).unwrap();
    assert!(coordinator.local_publications().is_empty());

    // Re-queueing can deliver the NZB after the coordinator is upgraded.
    coordinator.enable_local_uploads();
    let posts = e.nntp.article_count();
    assert_eq!(uploads.start(ctx.clone(), job.clone()).unwrap(), id);
    assert!(uploads.wait_idle(Duration::from_secs(30)).await);
    let delivered = &uploads.list()[0];
    assert_eq!(
        delivered.coordinator,
        Some(LocalPublicationStatus::Submitted)
    );
    assert!(uploads.nzb(&id).is_none());
    assert_eq!(e.nntp.article_count(), posts);
    let publications = coordinator.local_publications();
    assert_eq!(publications.len(), 1);
    let publication = &publications[0];
    assert_eq!(publication.metadata, Some(metadata));
    // the MediaInfo analysis made before the upload is what is reported
    assert_eq!(
        publication.manifest.files[0]
            .media_info
            .as_ref()
            .map(|m| m.hdr_format.as_str()),
        Some("HDR10+")
    );
    assert_eq!(
        publication.confidence,
        LocalPublicationConfidence::Unverified
    );
    assert_eq!(publication.manifest.job_id, id);
    assert_eq!(publication.manifest.files[0].path, job.files[0].folder);
    assert!(
        !serde_json::to_string(publication)
            .unwrap()
            .contains(src.path().to_str().unwrap())
    );
    assert_eq!(publication.nzb_xml, xml);

    // «Subir de nuevo desde cero»: a new id, so the checkpoints are not reused
    // and every article is posted again; the coordinator gets a new NZB.
    let fresh_id = uploads
        .start(ctx.clone(), uploads.fresh_job(&id).unwrap())
        .unwrap();
    assert_ne!(fresh_id, id);
    assert!(uploads.wait_idle(Duration::from_secs(30)).await);
    let fresh = &uploads.list()[0];
    assert_eq!(fresh.id, fresh_id);
    assert_eq!(fresh.state, LocalUploadState::Done);
    assert_eq!(fresh.coordinator, Some(LocalPublicationStatus::Submitted));
    assert_eq!(uploads.list().len(), 2, "the previous upload stays listed");
    assert!(e.nntp.article_count() > posts);
    let publications = coordinator.local_publications();
    assert_eq!(publications.len(), 2);
    assert_eq!(publications[1].manifest.job_id, fresh_id);
    assert_ne!(publications[1].nzb_xml, xml);
    let posts = e.nntp.article_count();

    // A copy in a different path cannot reuse the first job's checkpoints.
    // The sample check still finds the healthy copy, before posting to Usenet.
    let mut sample = reborn_core::SampleHasher::new(bytes.len() as u64);
    sample.update(0, &bytes);
    coordinator.seed_local_duplicate(bytes.len() as u64, sample.finalize_hex().unwrap());
    let mut copy = job;
    copy.files[0].path = src.path().join("copy.mkv");
    std::fs::write(&copy.files[0].path, bytes).unwrap();
    let copy_id = uploads.start(ctx.clone(), copy).unwrap();
    assert_ne!(copy_id, id);
    assert!(uploads.wait_idle(Duration::from_secs(30)).await);
    assert_eq!(uploads.list()[0].state, LocalUploadState::Duplicate);
    assert_eq!(e.nntp.article_count(), posts);
    assert_eq!(coordinator.local_publications().len(), 2);
    assert!(
        ctx.output_dir().read_dir().unwrap().all(|entry| entry
            .unwrap()
            .path()
            .extension()
            .unwrap()
            != "nzb")
    );

    // Asked explicitly, a fresh upload republishes even a known duplicate.
    let again = uploads
        .start(ctx.clone(), uploads.fresh_job(&copy_id).unwrap())
        .unwrap();
    assert!(uploads.wait_idle(Duration::from_secs(30)).await);
    let again = uploads.list().into_iter().find(|u| u.id == again).unwrap();
    assert_eq!(again.state, LocalUploadState::Done);
    assert!(e.nntp.article_count() > posts);
    assert_eq!(coordinator.local_publications().len(), 3);
}

/// A coordinator too busy to answer the duplicate check must not let a known
/// copy through: the check is retried, and when it still fails, it is asked
/// again before publishing so the catalog does not get a second copy.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn local_upload_retries_duplicate_check_and_rechecks_before_publishing() {
    use reborn_testkit::coordinator_mock::CoordinatorMock;
    use reborn_worker::local_upload::{LocalFile, LocalJob, LocalUploadState, LocalUploads};

    let coordinator = CoordinatorMock::start().await;
    coordinator.enable_local_uploads();
    let (worker_id, token) = coordinator.register_worker("desktop");
    let mut e = env(Default::default()).await;
    e.ctx.config.coordinator.enabled = true;
    e.ctx.config.coordinator.url = Some(coordinator.url.clone());
    e.ctx.config.coordinator.worker_id = Some(worker_id);
    e.ctx
        .secrets
        .set(names::COORDINATOR_TOKEN, &Secret::new(token))
        .unwrap();
    let ctx = Arc::new(e.ctx);
    let uploads = Arc::new(LocalUploads::default());
    let src = tempfile::tempdir().unwrap();
    let bytes = synthetic::bytes(43, 0, 222_333);
    let mut sample = reborn_core::SampleHasher::new(bytes.len() as u64);
    sample.update(0, &bytes);
    coordinator.seed_local_duplicate(bytes.len() as u64, sample.finalize_hex().unwrap());
    let job_for = |name: &str| {
        let path = src.path().join(name);
        std::fs::write(&path, &bytes).unwrap();
        LocalJob {
            title: format!("Copia {name}"),
            files: vec![LocalFile {
                path,
                name: name.into(),
                folder: vec![],
                remote: None,
                media_info: None,
            }],
            account: None,
            metadata: None,
            fresh: None,
            remote: None,
        }
    };

    // One failed answer: the retry still finds the copy before posting.
    coordinator.fail_duplicate_checks(1);
    let posts = e.nntp.article_count();
    let first = uploads.start(ctx.clone(), job_for("a.mkv")).unwrap();
    assert!(uploads.wait_idle(Duration::from_secs(60)).await);
    let first = uploads.list().into_iter().find(|u| u.id == first).unwrap();
    assert_eq!(first.state, LocalUploadState::Duplicate);
    assert_eq!(e.nntp.article_count(), posts);

    // Every attempt before the upload fails: it is posted, but asked again
    // before publishing, so the coordinator does not get a second copy.
    coordinator.fail_duplicate_checks(3);
    let second = uploads.start(ctx.clone(), job_for("b.mkv")).unwrap();
    assert!(uploads.wait_idle(Duration::from_secs(60)).await);
    let second = uploads.list().into_iter().find(|u| u.id == second).unwrap();
    assert_eq!(second.state, LocalUploadState::Done);
    assert!(e.nntp.article_count() > posts);
    assert_eq!(second.coordinator, None);
    assert_eq!(second.warnings, vec!["duplicate_after_upload".to_string()]);
    assert!(coordinator.local_publications().is_empty());
}

#[tokio::test]
async fn retries_local_publications_after_restart_without_touching_usenet() {
    use reborn_testkit::coordinator_mock::CoordinatorMock;
    use reborn_worker::local_upload::{
        LocalFile, LocalJob, LocalPublicationStatus, LocalUploadState, LocalUploads,
    };
    use std::sync::atomic::Ordering;

    let coordinator = CoordinatorMock::start().await;
    coordinator.enable_local_uploads();
    coordinator.set_local_publications_unavailable(true);
    let (worker_id, token) = coordinator.register_worker("desktop");
    let mut e = env(Default::default()).await;
    e.ctx.config.coordinator.enabled = true;
    e.ctx.config.coordinator.url = Some(coordinator.url.clone());
    e.ctx.config.coordinator.worker_id = Some(worker_id);
    e.ctx.config.par2 = reborn_transfer::Par2Config {
        redundancy_percent: 5,
        max_ram_bytes: Some(4 * 1024 * 1024),
    };
    e.ctx.config.usenet_profiles[0]
        .newsgroups
        .push("alt.binaries.reborn".into());
    e.ctx
        .secrets
        .set(names::COORDINATOR_TOKEN, &Secret::new(token))
        .unwrap();
    let ctx = Arc::new(e.ctx);
    let dir = tempfile::tempdir().unwrap();
    let queue_path = dir.path().join("uploads.json");
    let uploads = Arc::new(LocalUploads::open(&queue_path).unwrap());
    let mut pending = Vec::new();
    for (i, title) in ["Legacy upload", "Pending upload"].into_iter().enumerate() {
        let path = dir.path().join(format!("{title}.mkv"));
        std::fs::write(&path, synthetic::bytes(i as u64, 0, 2_345_678)).unwrap();
        let id = uploads
            .start(
                ctx.clone(),
                LocalJob {
                    title: title.into(),
                    files: vec![LocalFile {
                        path: path.clone(),
                        name: format!("{title}.mkv"),
                        folder: vec![],
                        remote: None,
                        media_info: None,
                    }],
                    account: None,
                    metadata: None,
                    fresh: None,
                    remote: None,
                },
            )
            .unwrap();
        assert!(uploads.wait_idle(Duration::from_secs(30)).await);
        let view = &uploads.list()[0];
        assert_eq!(view.id, id);
        assert_eq!(view.state, LocalUploadState::Done);
        assert_eq!(view.coordinator, Some(LocalPublicationStatus::Failed));
        assert!(view.publication_retry_available);
        let xml = uploads.nzb(&id).unwrap();
        assert!(
            Nzb::parse(xml.as_bytes()).unwrap().files.len() > 1,
            "test covers PAR2"
        );
        pending.push((id, xml, view.finished_at));
        std::fs::remove_file(path).unwrap();
    }
    let post_count = e.nntp.article_count();
    let posted_bytes = e.nntp.state.bytes_received.load(Ordering::Relaxed);
    assert!(coordinator.local_publications().is_empty());
    drop(uploads);

    // Simulate older history, for which only the manifest and checkpoints exist.
    let pending_path = |id: &str| {
        dir.path()
            .join("uploads.publications")
            .join(format!("{id}.json"))
    };
    std::fs::remove_file(pending_path(&pending[0].0)).unwrap();
    let uploads = LocalUploads::open(&queue_path).unwrap();
    assert!(uploads.list().iter().all(|view| !view.nzb_available));
    assert_eq!(
        uploads
            .retry_publication(ctx.clone(), &pending[0].0)
            .await
            .unwrap(),
        LocalPublicationStatus::Failed
    );
    coordinator.set_local_publications_unavailable(false);
    assert_eq!(
        uploads
            .retry_publication(ctx.clone(), &pending[0].0)
            .await
            .unwrap(),
        LocalPublicationStatus::Submitted
    );
    // The durable request also survives checkpoint retention.
    let cutoff = reborn_core::now_unix() + reborn_transfer::PRUNE_IN_PROGRESS_AFTER_SECS as i64 + 1;
    assert_eq!(ctx.store.prune(cutoff).unwrap().jobs, 2);
    for _ in 0..2 {
        assert_eq!(
            uploads
                .retry_publication(ctx.clone(), &pending[1].0)
                .await
                .unwrap(),
            LocalPublicationStatus::Submitted
        );
    }
    assert_eq!(e.nntp.article_count(), post_count);
    assert_eq!(
        e.nntp.state.bytes_received.load(Ordering::Relaxed),
        posted_bytes
    );
    drop(uploads);
    let restored = LocalUploads::open(&queue_path).unwrap();
    let publications = coordinator.local_publications();
    assert_eq!(publications.len(), 2);
    for ((id, xml, finished_at), request) in pending.iter().zip(publications) {
        assert_eq!(&request.manifest.job_id, id);
        assert_eq!(&request.nzb_xml, xml);
        let view = restored
            .list()
            .into_iter()
            .find(|view| &view.id == id)
            .unwrap();
        assert_eq!(view.state, LocalUploadState::Done);
        assert_eq!(&view.finished_at, finished_at);
        assert_eq!(view.coordinator, Some(LocalPublicationStatus::Submitted));
        assert!(!view.publication_retry_available);
        assert!(!pending_path(id).exists());
    }
}

/// «Subir» and «Colaborar» pause separately: the worker's manual pause does
/// not hold local uploads, and an upload's own pause holds only that upload.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn local_uploads_have_their_own_pause() {
    use reborn_worker::local_upload::{LocalFile, LocalJob, LocalUploadState, LocalUploads};
    let e = env(Default::default()).await;
    let src = tempfile::tempdir().unwrap();
    let file = |name: &str, seed: u64| {
        let path = src.path().join(name);
        std::fs::write(&path, synthetic::bytes(seed, 0, 1_000_000)).unwrap();
        LocalJob {
            title: name.into(),
            files: vec![LocalFile {
                path,
                name: format!("{name}.mkv"),
                folder: vec![],
                remote: None,
                media_info: None,
            }],
            account: None,
            metadata: None,
            fresh: None,
            remote: None,
        }
    };
    let ctx = Arc::new(e.ctx);
    let uploads = Arc::new(LocalUploads::default());

    // «Colaborar» paused: the local upload still runs to the end.
    ctx.scheduler.lock().await.set_manual_pause(true);
    assert_eq!(ctx.availability().await, Availability::Paused);
    let first = uploads.start(Arc::clone(&ctx), file("first", 11)).unwrap();
    assert!(uploads.wait_idle(Duration::from_secs(30)).await);
    let view = uploads.list().into_iter().find(|u| u.id == first).unwrap();
    assert_eq!(view.state, LocalUploadState::Done, "{:?}", view.error);
    // what was posted is counted for its account (per-account speed)
    let account = ctx.config.upload_profiles()[0].clone();
    let key = reborn_transfer::account_key(&account.host, account.username.as_deref());
    assert!(ctx.limits.uploaded_by(&key) >= 1_000_000);
    assert_eq!(ctx.limits.uploaded_by(&key), ctx.limits.upload.total());
    ctx.scheduler.lock().await.set_manual_pause(false);

    // Its own pause holds it (set while queued, before any article), and
    // resuming lets it finish.
    let slot = ctx.job_slots.acquire().await.unwrap();
    let second = uploads.start(Arc::clone(&ctx), file("second", 12)).unwrap();
    assert!(uploads.set_paused(&second, true));
    assert!(uploads.list().iter().any(|u| u.id == second && u.paused));
    drop(slot);
    tokio::time::sleep(Duration::from_millis(600)).await;
    let held = uploads.list().into_iter().find(|u| u.id == second).unwrap();
    assert_eq!(held.state, LocalUploadState::Running);
    assert!(held.progress.bytes_confirmed < 1_000_000);
    assert!(uploads.set_paused(&second, false));
    assert!(uploads.wait_idle(Duration::from_secs(30)).await);
    let view = uploads.list().into_iter().find(|u| u.id == second).unwrap();
    assert_eq!(view.state, LocalUploadState::Done, "{:?}", view.error);
    assert!(!view.paused);
    // a finished upload cannot be paused
    assert!(!uploads.set_paused(&second, true));
}

/// «Subir» from an AllDebrid magnet: the videos and subtitles are listed
/// (archives left out) and streamed to Usenet with the normalized names,
/// finding each file again even if the link lists them in another order.
#[tokio::test]
async fn remote_link_files_are_streamed_with_normalized_names() {
    use reborn_testkit::alldebrid_mock::MockMagnet;
    use reborn_worker::local_remote::RemoteOrigin;
    use reborn_worker::local_upload::{LocalFile, LocalJob};
    let e = env(Default::default()).await;
    for (name, size, seed) in [("a", 456_789u64, 5u64), ("b", 1_234, 6), ("c", 9_000, 7)] {
        let url = e.origin.add(name, FileSpec::new(size, seed));
        e.ad.add_link(
            &format!("https://ad.example/l/{name}"),
            MockLink {
                filename: name.into(),
                size,
                download_urls: vec![url],
                delayed_polls: 0,
                error: None,
            },
        );
    }
    let hash = "ab".repeat(20);
    let magnet = |files: serde_json::Value| MockMagnet {
        id: 42,
        hash: hash.clone(),
        name: "Movie.2020.1080p".into(),
        size: 467_023,
        status_code: 4,
        files,
    };
    let video = serde_json::json!({"n": "Movie.2020.1080p.mkv", "s": 456_789, "l": "https://ad.example/l/a"});
    let subs = serde_json::json!({"n": "Subs", "e": [{"n": "Movie.2020.es.srt", "s": 1_234, "l": "https://ad.example/l/b"}]});
    let rar =
        serde_json::json!({"n": "Extras.part01.rar", "s": 9_000, "l": "https://ad.example/l/c"});
    e.ad.add_magnet(magnet(serde_json::json!([
        {"n": "Movie.2020.1080p", "e": [video.clone(), subs.clone(), rar.clone()]}
    ])));
    let link = format!("magnet:?xt=urn:btih:{hash}");

    let listing = e.ctx.list_remote_link(&link, None).await.unwrap();
    assert_eq!(listing.archives, 1);
    let names: Vec<&str> = listing.files.iter().map(|f| f.file.name.as_str()).collect();
    assert_eq!(names, ["Movie.2020.1080p.mkv", "Movie.2020.es.srt"]);
    assert_eq!(listing.files[1].file.path, ["Movie.2020.1080p", "Subs"]);
    assert!(matches!(listing.origin, RemoteOrigin::AllDebrid { .. }));

    let job = LocalJob {
        title: "Movie (2020)".into(),
        files: vec![
            LocalFile {
                path: Default::default(),
                name: "Movie (2020) 1080p.mkv".into(),
                folder: vec![],
                remote: Some(listing.files[0].file.clone()),
                media_info: None,
            },
            LocalFile {
                path: Default::default(),
                name: "Movie (2020) 1080p.spa.srt".into(),
                folder: vec![],
                remote: Some(listing.files[1].file.clone()),
                media_info: None,
            },
        ],
        account: None,
        metadata: None,
        fresh: None,
        remote: Some(listing.origin.clone()),
    };

    // the link now lists its files in another order
    e.ad.add_magnet(magnet(serde_json::json!([
        {"n": "Movie.2020.1080p", "e": [rar, subs, video]}
    ])));
    let r = e
        .ctx
        .run_local(&job, &TransferControl::new(), None, 3)
        .await
        .unwrap();
    assert!(!r.nzb_xml.contains("Movie"));
    let manifest: reborn_transfer::naming::Manifest =
        serde_json::from_slice(&std::fs::read(&r.manifest_path).unwrap()).unwrap();
    assert_eq!(manifest.files[0].original_name, "Movie (2020) 1080p.mkv");
    assert_eq!(manifest.files[0].sha256, synthetic::sha256_hex(5, 456_789));
    assert_eq!(manifest.files[1].sha256, synthetic::sha256_hex(6, 1_234));

    // the same link again: same job, nothing posted twice
    let posts = e.nntp.article_count();
    let r2 = e
        .ctx
        .run_local(&job, &TransferControl::new(), None, 3)
        .await
        .unwrap();
    assert_eq!(r2.job_id, r.job_id);
    assert_eq!(e.nntp.article_count(), posts);

    // a file that is no longer in the link is not uploaded
    let mut gone = job.clone();
    let missing = gone.files[0].remote.as_mut().unwrap();
    missing.name = "Other.mkv".into();
    missing.source_file_id = Some("not-in-the-link".into());
    let err = e
        .ctx
        .run_local(&gone, &TransferControl::new(), None, 1)
        .await
        .unwrap_err();
    assert_eq!(err.to_string(), "remote_file_missing");
}

/// Separate hoster links can supply the volumes of one RAR set.
#[tokio::test]
async fn remote_hoster_links_are_uploaded_as_one_rar_set() {
    use reborn_rar::writer::{Entry, rar5};
    use reborn_worker::local_upload::{LocalFile, LocalJob};

    let e = env(Default::default()).await;
    let video = synthetic::bytes(17, 0, 470_003);
    let volumes = rar5(
        &[Entry {
            name: "Travel.2005.mkv",
            data: &video,
        }],
        160_000,
        None,
        0,
    );
    assert_eq!(volumes.len(), 3);
    let links: Vec<_> = volumes
        .into_iter()
        .enumerate()
        .map(|(i, data)| {
            let size = data.len() as u64;
            let url = e
                .origin
                .add(&format!("part{i}"), FileSpec::from_bytes(data));
            let link = format!("https://hoster.example/?volume-{i}");
            e.ad.add_link(
                &link,
                MockLink {
                    filename: format!("Travel.Part{}.rar", i + 1),
                    size,
                    download_urls: vec![url],
                    delayed_polls: 0,
                    error: None,
                },
            );
            link
        })
        .collect();

    // Both a missing last volume (found in the RAR) and a gap in the names
    // should be reported as missing volumes.
    for input in [links[0].clone(), format!("{}\n{}", links[0], links[2])] {
        let listing = e.ctx.list_remote_link(&input, None).await.unwrap();
        assert!(listing.files.is_empty());
        assert_eq!((listing.archives, listing.locked), (0, 0));
        assert_eq!(listing.incomplete.len(), 1);
        assert!(listing.incomplete[0].starts_with("Travel"));
    }

    let pasted = format!("{}\r\n{}\n{}  {}", links[2], links[0], links[1], links[0]);
    let listing = e.ctx.list_remote_link(&pasted, None).await.unwrap();
    assert!(listing.incomplete.is_empty());
    assert_eq!((listing.archives, listing.locked), (0, 0));
    assert_eq!(listing.files.len(), 1);
    let file = &listing.files[0].file;
    assert_eq!(file.name, "Travel.2005.mkv");
    assert_eq!(file.size, video.len() as u64);
    assert_eq!(file.archive.as_ref().unwrap().volumes.len(), links.len());
    assert_eq!(
        e.ctx
            .list_remote_link(&links.join("\n"), None)
            .await
            .unwrap()
            .origin
            .key(),
        listing.origin.key()
    );

    // watching it before uploading: seeking to the middle reads across volumes
    let preview = e.ctx.open_preview(&listing.origin, file).await.unwrap();
    let (start, end) = (150_000u64, 330_000u64);
    let opened = preview.open_range(start, end).await.unwrap();
    let mut got = Vec::new();
    let mut stream = opened.stream;
    while let Some(chunk) = futures::StreamExt::next(&mut stream).await {
        got.extend_from_slice(&chunk.unwrap());
        if opened.start_offset + got.len() as u64 >= end {
            break;
        }
    }
    let skip = (start - opened.start_offset) as usize;
    assert_eq!(
        got[skip..skip + (end - start) as usize],
        video[start as usize..end as usize]
    );
    // the browser of the web interface is not offered
    let browser = reborn_worker::local_remote::RemoteOrigin::Browser { files: vec![] };
    assert_eq!(
        e.ctx
            .open_preview(&browser, file)
            .await
            .err()
            .unwrap()
            .to_string(),
        "preview_unavailable"
    );

    let job = LocalJob {
        title: "Travel".into(),
        files: vec![LocalFile {
            path: Default::default(),
            name: file.name.clone(),
            folder: vec![],
            remote: Some(file.clone()),
            media_info: None,
        }],
        account: None,
        metadata: None,
        fresh: None,
        remote: Some(listing.origin),
    };
    // Upload uses the persisted origin and its own resolution of the links.
    let job = serde_json::from_slice(&serde_json::to_vec(&job).unwrap()).unwrap();
    let done = e
        .ctx
        .run_local(&job, &TransferControl::new(), None, 3)
        .await
        .unwrap();
    let manifest: reborn_transfer::naming::Manifest =
        serde_json::from_slice(&std::fs::read(&done.manifest_path).unwrap()).unwrap();
    assert_eq!(manifest.files[0].sha256, synthetic::sha256_hex(17, 470_003));
}

#[tokio::test]
async fn remote_direct_file_is_uploaded_without_alldebrid_or_ranges() {
    use reborn_worker::local_upload::{LocalFile, LocalJob};

    let e = env(Default::default()).await;
    e.ctx.secrets.delete(names::ALLDEBRID_API_KEY).unwrap();
    let name = "Travel (2005).mkv";
    let size = 340_003;
    let mut spec = FileSpec::new(size, 23);
    spec.range_support = false;
    spec.content_disposition = Some(format!("attachment; filename=\"{name}\""));
    let url = e.origin.add("download", spec);
    let link = format!("{url}?token=mock-signed-download");
    let listing = e.ctx.list_remote_direct(&link, None).await.unwrap();
    assert_eq!(listing.origin.kind(), "direct");
    assert_eq!(listing.files.len(), 1);
    let file = &listing.files[0].file;
    assert_eq!(file.name, name);
    assert_eq!(file.size, size);

    let job = LocalJob {
        title: "Travel".into(),
        files: vec![LocalFile {
            path: Default::default(),
            name: name.into(),
            folder: vec![],
            remote: Some(file.clone()),
            media_info: None,
        }],
        account: None,
        metadata: None,
        fresh: None,
        remote: Some(listing.origin),
    };
    let job_json = serde_json::to_string(&job).unwrap();
    assert!(!job_json.contains(&url));
    assert!(!job_json.contains("mock-signed-download"));
    let job = serde_json::from_str(&job_json).unwrap();
    let done = e
        .ctx
        .run_local(&job, &TransferControl::new(), None, 3)
        .await
        .unwrap();
    let manifest: reborn_transfer::naming::Manifest =
        serde_json::from_slice(&std::fs::read(&done.manifest_path).unwrap()).unwrap();
    let expected = synthetic::sha256_hex(23, size);
    assert_eq!(manifest.files[0].sha256, expected);
    let nzb = Nzb::parse(done.nzb_xml.as_bytes()).unwrap();
    let nntp = e.ctx.nntp_config(e.ctx.profile().unwrap()).unwrap();
    let downloaded = reborn_transfer::verify::download_file(&nntp, &nzb.files[0], None)
        .await
        .unwrap();
    assert_eq!(downloaded.sha256, expected);
    assert_eq!(e.ad.unlock_count(&link), 0);
}

#[tokio::test]
async fn remote_direct_rejects_html_and_respects_the_network_policy() {
    let mut e = env(Default::default()).await;
    let mut spec = FileSpec::from_bytes(b"<html>file landing page</html>".as_slice());
    spec.content_type = "text/html";
    let url = e.origin.add("page", spec);
    let result = e.ctx.list_remote_direct(&url, None).await.unwrap_err();
    assert_eq!(result.to_string(), "direct_link_not_file");

    e.ctx.overrides.policy = NetPolicy::STRICT;
    let result = e
        .ctx
        .list_remote_direct("https://127.0.0.1/download.mkv", None)
        .await
        .unwrap_err();
    assert_eq!(result.to_string(), "direct_link_invalid");
    assert_eq!(e.nntp.article_count(), 0);
}

#[tokio::test]
async fn remote_direct_rar_volumes_are_streamed_as_one_file() {
    use reborn_rar::writer::{Entry, rar5};
    use reborn_worker::local_remote::RemoteOrigin;
    use reborn_worker::local_upload::{LocalFile, LocalJob};

    let e = env_with_secrets(Default::default(), Arc::new(WindowsCappedStore::default())).await;
    e.ctx.secrets.delete(names::ALLDEBRID_API_KEY).unwrap();
    let size = 310_003;
    let video = synthetic::bytes(24, 0, size);
    let links: Vec<_> = rar5(
        &[Entry {
            name: "Travel (2005).mkv",
            data: &video,
        }],
        160_000,
        None,
        0,
    )
    .into_iter()
    .enumerate()
    .map(|(i, data)| {
        let name = format!("Travel.part{}.rar", i + 1);
        let url = e.origin.add(&name, FileSpec::from_bytes(data));
        format!("{url}?token={}", "x".repeat(800))
    })
    .collect();

    let first = e.ctx.list_remote_direct(&links[0], None).await.unwrap();
    assert_eq!(first.incomplete, ["Travel.part1.rar"]);
    assert!(first.files.is_empty());

    e.origin
        .update("Travel.part1.rar", |spec| spec.range_support = false);
    let result = e.ctx.list_remote_direct(&links[0], None).await.unwrap_err();
    assert_eq!(result.to_string(), "direct_ranges_required");
    e.origin
        .update("Travel.part1.rar", |spec| spec.range_support = true);

    let listing = e
        .ctx
        .list_remote_direct(&links.join("\n"), None)
        .await
        .unwrap();
    let RemoteOrigin::Direct { digest } = &listing.origin else {
        panic!("expected direct archive origin");
    };
    assert!(
        e.ctx
            .secrets
            .get(&format!("direct.{digest}.part.1"))
            .unwrap()
            .is_some()
    );
    assert!(listing.incomplete.is_empty());
    assert_eq!(listing.files.len(), 1);
    let file = &listing.files[0].file;
    assert_eq!(file.archive.as_ref().unwrap().volumes.len(), links.len());
    let job = LocalJob {
        title: "Travel".into(),
        files: vec![LocalFile {
            path: Default::default(),
            name: file.name.clone(),
            folder: vec![],
            remote: Some(file.clone()),
            media_info: None,
        }],
        account: None,
        metadata: None,
        fresh: None,
        remote: Some(listing.origin),
    };
    let done = e
        .ctx
        .run_local(&job, &TransferControl::new(), None, 3)
        .await
        .unwrap();
    let manifest: reborn_transfer::naming::Manifest =
        serde_json::from_slice(&std::fs::read(&done.manifest_path).unwrap()).unwrap();
    assert_eq!(
        manifest.files[0].sha256,
        synthetic::sha256_hex(24, size as u64)
    );
}

#[tokio::test]
async fn remote_direct_without_ranges_downloads_only_after_consent() {
    use reborn_rar::writer::{Entry, rar5};
    use reborn_worker::local_upload::{LocalFile, LocalJob};

    let e = env(Default::default()).await;
    e.ctx.secrets.delete(names::ALLDEBRID_API_KEY).unwrap();
    let video_size = 280_003;
    let video = synthetic::bytes(25, 0, video_size);
    let password = "test-archive-password";
    let volumes = rar5(
        &[Entry {
            name: "Travel (2005).mkv",
            data: &video,
        }],
        150_000,
        Some(password),
        4,
    );
    assert_eq!(volumes.len(), 2);
    let mut links = Vec::new();
    for (i, data) in volumes.iter().enumerate() {
        let name = format!("Travel.part{}.rar", i + 1);
        let mut spec = FileSpec::from_bytes(data.clone());
        spec.range_support = i > 0;
        spec.reject_ranges = i == 0;
        links.push(e.origin.add(&name, spec));
    }
    let input = links.join("\n");

    let mut unsupported = FileSpec::from_bytes(b"unsupported archive".as_slice());
    unsupported.range_support = false;
    let unsupported = e.origin.add("Unsupported.tar", unsupported);
    let listing = e.ctx.list_remote_direct(&unsupported, None).await.unwrap();
    assert_eq!(listing.archives, 1);
    assert!(listing.files.is_empty());

    let error = e.ctx.list_remote_direct(&input, None).await.unwrap_err();
    assert_eq!(error.to_string(), "direct_ranges_required");
    let cache = e.ctx.paths.data_dir.join("direct-downloads");
    assert!(!cache.exists());
    assert_eq!(e.nntp.article_count(), 0);

    let (listings, downloaded_path) = e
        .ctx
        .list_remote_direct_with_fallback(&input, None, true)
        .await
        .unwrap();
    let path = downloaded_path.expect("approved download folder");
    assert!(path.starts_with(&cache));
    assert_eq!(
        listings.iter().map(|listing| listing.locked).sum::<usize>(),
        1
    );
    assert!(listings.iter().all(|listing| listing.files.is_empty()));
    assert_eq!(e.nntp.article_count(), 0, "adding links must not publish");
    for (i, data) in volumes.iter().enumerate() {
        assert_eq!(
            &std::fs::read(path.join(format!("Travel.part{}.rar", i + 1))).unwrap(),
            data
        );
    }

    // The password retry opens the saved volumes, even if the URLs expire.
    e.origin.state.files.lock().unwrap().clear();
    let listings = e
        .ctx
        .list_disk_archives(std::slice::from_ref(&path), Some(password))
        .await
        .unwrap();
    assert_eq!(listings.len(), 1);
    let listing = &listings[0];
    assert_eq!(listing.files.len(), 1);
    let file = &listing.files[0].file;
    let job = LocalJob {
        title: "Travel".into(),
        files: vec![LocalFile {
            path: Default::default(),
            name: file.name.clone(),
            folder: vec![],
            remote: Some(file.clone()),
            media_info: None,
        }],
        account: None,
        metadata: None,
        fresh: None,
        remote: Some(listing.origin.clone()),
    };
    let done = e
        .ctx
        .run_local(&job, &TransferControl::new(), None, 3)
        .await
        .unwrap();
    let nzb = Nzb::parse(done.nzb_xml.as_bytes()).unwrap();
    let nntp = e.ctx.nntp_config(e.ctx.profile().unwrap()).unwrap();
    let downloaded = reborn_transfer::verify::download_file(&nntp, &nzb.files[0], None)
        .await
        .unwrap();
    assert_eq!(
        downloaded.sha256,
        synthetic::sha256_hex(25, video_size as u64)
    );
}

#[tokio::test]
async fn remote_seven_zip_volumes_are_extracted_only_after_consent() {
    use reborn_worker::local_remote::{DirectDownloadControl, RemoteOrigin};
    use reborn_worker::local_upload::{LocalFile, LocalJob};
    use sevenz_rust2::{ArchiveEntry, ArchiveWriter};

    let e = env_with_secrets(Default::default(), Arc::new(WindowsCappedStore::default())).await;
    let name = "Travel (2005).mkv";
    let video = synthetic::bytes(24, 0, 60_000);
    let mut archive = ArchiveWriter::new(std::io::Cursor::new(Vec::new())).unwrap();
    archive
        .push_archive_entry(ArchiveEntry::new_file(name), Some(video.as_slice()))
        .unwrap();
    archive
        .push_archive_entry(
            ArchiveEntry::new_file("extras.nfo"),
            Some(b"ignored".as_slice()),
        )
        .unwrap();
    let archive = archive.finish().unwrap().into_inner();
    let mut direct_links = Vec::new();
    let mut alldebrid_links = Vec::new();
    for (i, volume) in archive.chunks(archive.len().div_ceil(13)).enumerate() {
        let filename = format!("Travel.7z.{:03}", i + 1);
        let url = e
            .origin
            .add(&filename, FileSpec::from_bytes(volume.to_vec()));
        let host_link = format!("https://hoster.example/{}", i + 1);
        e.ad.add_link(
            &host_link,
            MockLink {
                filename,
                size: volume.len() as u64,
                download_urls: vec![url.clone()],
                delayed_polls: 0,
                error: None,
            },
        );
        direct_links.push(format!("{url}?token={}", "x".repeat(220)));
        alldebrid_links.push(host_link);
    }
    assert_eq!(direct_links.len(), 13);
    let cache = e.ctx.paths.data_dir.join("direct-downloads");
    let missing = e
        .ctx
        .list_remote_direct(&direct_links[1..].join("\n"), None)
        .await
        .unwrap();
    assert_eq!(missing.incomplete, ["Travel.7z"]);
    assert_eq!(missing.archives, 0);
    let direct = direct_links
        .iter()
        .rev()
        .cloned()
        .collect::<Vec<_>>()
        .join("\n");
    let alldebrid = alldebrid_links.join("\n");
    assert_eq!(
        e.ctx
            .list_remote_direct(&direct, None)
            .await
            .unwrap_err()
            .to_string(),
        "archive_7z_download_required"
    );
    assert_eq!(
        e.ctx
            .list_remote_link(&alldebrid, None)
            .await
            .unwrap_err()
            .to_string(),
        "archive_7z_download_required"
    );
    assert!(!cache.exists());

    let (listings, path) = e
        .ctx
        .list_remote_direct_with_fallback(&direct_links[..12].join("\n"), None, true)
        .await
        .unwrap();
    assert_eq!(
        listings
            .iter()
            .flat_map(|l| &l.incomplete)
            .collect::<Vec<_>>(),
        ["Travel.7z"]
    );
    assert!(listings.iter().all(|l| l.files.is_empty()));
    assert!(path.is_some());

    for (listings, path) in [
        e.ctx
            .list_remote_direct_with_fallback(&direct, None, true)
            .await
            .unwrap(),
        e.ctx
            .list_remote_link_controlled(&alldebrid, None, true, &DirectDownloadControl::default())
            .await
            .unwrap(),
    ] {
        let stage = path.unwrap();
        let listing = listings.iter().find(|l| !l.files.is_empty()).unwrap();
        let RemoteOrigin::Disk { root } = &listing.origin else {
            panic!("extracted source must be local")
        };
        assert!(root.starts_with(&stage));
        assert_eq!(listing.files.len(), 1);
        let file = &listing.files[0].file;
        assert_eq!(file.name, name);
        assert_eq!(std::fs::read(root.join(name)).unwrap(), video);
        assert!(!root.join("extras.nfo").exists());
        let left: Vec<_> = std::fs::read_dir(&stage)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(left, ["extracted"], "the volumes are no longer needed");
        assert_eq!(
            e.ctx.list_disk_archives(&[stage], None).await.unwrap()[0].origin,
            listing.origin
        );
    }
    assert_eq!(e.nntp.article_count(), 0, "adding links must not publish");

    let (listings, _) = e
        .ctx
        .list_remote_direct_with_fallback(&direct, None, true)
        .await
        .unwrap();
    let listing = listings.into_iter().find(|l| !l.files.is_empty()).unwrap();
    let file = listing.files[0].file.clone();
    let job = LocalJob {
        title: "Travel".into(),
        files: vec![LocalFile {
            path: Default::default(),
            name: file.name.clone(),
            folder: vec![],
            remote: Some(file),
            media_info: None,
        }],
        account: None,
        metadata: None,
        fresh: None,
        remote: Some(listing.origin),
    };
    let done = e
        .ctx
        .run_local(&job, &TransferControl::new(), None, 3)
        .await
        .unwrap();
    let manifest: reborn_transfer::naming::Manifest =
        serde_json::from_slice(&std::fs::read(&done.manifest_path).unwrap()).unwrap();
    assert_eq!(
        manifest.files[0].sha256,
        synthetic::sha256_hex(24, video.len() as u64)
    );

    // One submission may contain both a multipart 7z requiring approval
    // and a ranged video whose signed URL batch must survive reopening.
    let ranged_size = 70_000;
    let ranged = e.origin.add("Ranged.mkv", FileSpec::new(ranged_size, 47));
    let mixed = format!("{direct}\n{ranged}?token={}", "z".repeat(800));
    let (listings, stage) = e
        .ctx
        .list_remote_direct_with_fallback(&mixed, None, true)
        .await
        .unwrap();
    assert!(stage.is_some());
    let disk = listings
        .iter()
        .find(|l| matches!(l.origin, RemoteOrigin::Disk { .. }))
        .unwrap();
    assert_eq!(disk.files.len(), 1);
    assert_eq!(disk.files[0].file.name, name);
    let listing = listings
        .iter()
        .find(|l| matches!(l.origin, RemoteOrigin::Direct { .. }))
        .unwrap();
    assert_eq!(listing.files.len(), 1);
    let file = &listing.files[0].file;
    let job = LocalJob {
        title: "Ranged".into(),
        files: vec![LocalFile {
            path: Default::default(),
            name: file.name.clone(),
            folder: vec![],
            remote: Some(file.clone()),
            media_info: None,
        }],
        account: None,
        metadata: None,
        fresh: None,
        remote: Some(listing.origin.clone()),
    };
    let done = e
        .ctx
        .run_local(&job, &TransferControl::new(), None, 3)
        .await
        .unwrap();
    assert_eq!(
        done.outcome.manifest.files[0].sha256,
        synthetic::sha256_hex(47, ranged_size)
    );
}

#[tokio::test]
async fn remote_direct_zip_streams_or_saves_after_consent() {
    use reborn_worker::local_remote::{ArchiveKind, RemoteOrigin};
    use reborn_worker::local_upload::{LocalFile, LocalJob};
    use std::io::{Cursor, Write};
    use zip::CompressionMethod;
    use zip::write::SimpleFileOptions;

    let e = env(Default::default()).await;
    e.ctx.secrets.delete(names::ALLDEBRID_API_KEY).unwrap();
    let size = 280_003;
    let file_name = "Travel (2005).mkv";
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file(
        format!("Travel/{file_name}"),
        SimpleFileOptions::default()
            .compression_method(CompressionMethod::Stored)
            .large_file(true),
    )
    .unwrap();
    zip.write_all(&synthetic::bytes(27, 0, size)).unwrap();
    zip.start_file(
        "Travel/Compressed.mkv",
        SimpleFileOptions::default().compression_method(CompressionMethod::Deflated),
    )
    .unwrap();
    zip.write_all(b"compressed member").unwrap();
    let archive = zip.finish().unwrap().into_inner();
    let mut spec = FileSpec::from_bytes(archive.clone());
    spec.content_disposition = Some("attachment; filename=Travel.zip".into());
    spec.content_type = "application/zip";
    let link = e.origin.add("archive", spec);

    let ranged = e.ctx.list_remote_direct(&link, None).await.unwrap();
    assert!(matches!(ranged.origin, RemoteOrigin::Direct { .. }));
    assert_eq!(ranged.files.len(), 1);
    assert_eq!(ranged.archives, 1, "the deflated member was skipped");
    let cache = e.ctx.paths.data_dir.join("direct-downloads");
    assert!(!cache.exists());

    // This origin advertises ranges but sends 200 with the whole archive.
    e.origin.update("archive", |spec| {
        spec.range_support = false;
        spec.advertise_ranges = true;
    });
    let error = e.ctx.list_remote_direct(&link, None).await.unwrap_err();
    assert_eq!(error.to_string(), "direct_ranges_required");
    assert!(!cache.exists());
    assert_eq!(e.nntp.article_count(), 0);

    let (listings, path) = e
        .ctx
        .list_remote_direct_with_fallback(&link, None, true)
        .await
        .unwrap();
    let path = path.expect("downloaded ZIP folder");
    assert_eq!(std::fs::read(path.join("Travel.zip")).unwrap(), archive);
    assert_eq!(std::fs::read_dir(&path).unwrap().count(), 1);
    let saved = listings
        .into_iter()
        .find(|listing| listing.origin == RemoteOrigin::Disk { root: path.clone() })
        .unwrap();
    assert_eq!(saved.archives, 1);
    assert_eq!(saved.files.len(), 1);
    assert_eq!(
        e.nntp.article_count(),
        0,
        "preparing links does not publish"
    );

    for (listing, title) in [(ranged, "Ranged ZIP"), (saved, "Saved ZIP")] {
        let file = &listing.files[0].file;
        assert_eq!(file.archive_kind(), Some(ArchiveKind::Zip));
        assert_eq!(file.name, file_name);
        assert_eq!(file.size, size as u64);
        if matches!(listing.origin, RemoteOrigin::Direct { .. }) {
            e.origin.update("archive", |spec| spec.range_support = true);
        } else {
            // The on-disk ZIP must be usable when the URL is gone.
            e.origin.state.files.lock().unwrap().clear();
        }
        let job = LocalJob {
            title: title.into(),
            files: vec![LocalFile {
                path: Default::default(),
                name: file_name.into(),
                folder: vec![],
                remote: Some(file.clone()),
                media_info: None,
            }],
            account: None,
            metadata: None,
            fresh: None,
            remote: Some(listing.origin),
        };
        let job = serde_json::from_slice(&serde_json::to_vec(&job).unwrap()).unwrap();
        let result = e
            .ctx
            .run_local(&job, &TransferControl::new(), None, 3)
            .await
            .unwrap();
        let nzb = Nzb::parse(result.nzb_xml.as_bytes()).unwrap();
        let nntp = e.ctx.nntp_config(e.ctx.profile().unwrap()).unwrap();
        let uploaded = reborn_transfer::verify::download_file(&nntp, &nzb.files[0], None)
            .await
            .unwrap();
        assert_eq!(uploaded.sha256, synthetic::sha256_hex(27, size as u64));
    }
}

#[tokio::test]
async fn remote_direct_download_reports_progress_and_cleans_up_on_cancel() {
    use reborn_worker::local_remote::DirectDownloadControl;
    use tokio_util::sync::CancellationToken;

    let e = env(Default::default()).await;
    let total = 3_000_000;
    let mut spec = FileSpec::new(total, 29);
    spec.range_support = false;
    spec.throttle_bps = 320_000;
    let link = e.origin.add("Travel.zip", spec);
    let token = CancellationToken::new();
    let reports = Arc::new(std::sync::Mutex::new(Vec::new()));
    let control = DirectDownloadControl::new(token.clone(), {
        let reports = Arc::clone(&reports);
        move |progress| {
            reports.lock().unwrap().push(progress);
            if progress.downloaded_bytes > 0 {
                token.cancel();
            }
        }
    });
    let result = tokio::time::timeout(
        Duration::from_secs(8),
        e.ctx
            .list_remote_direct_controlled(&link, None, true, &control),
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(result.to_string(), "download_cancelled");
    let reports = reports.lock().unwrap();
    assert_eq!(reports[0].downloaded_bytes, 0);
    let progress = reports.last().unwrap();
    assert_eq!(progress.total_bytes, total);
    assert!((1..total).contains(&progress.downloaded_bytes));
    assert!(progress.bytes_per_second > 0);
    let cache = e.ctx.paths.data_dir.join("direct-downloads");
    assert!(std::fs::read_dir(cache).unwrap().next().is_none());
    assert_eq!(e.nntp.article_count(), 0);
}

#[tokio::test]
async fn remote_direct_full_download_cleans_up_an_interrupted_archive() {
    let e = env(Default::default()).await;
    let mut spec = FileSpec::new(300_000, 28);
    spec.range_support = false;
    spec.throttle_bps = 2_000_000;
    spec.fail_after_bytes = Some(64 * 1024);
    spec.failures_remaining = 100;
    let link = e.origin.add("Travel.part1.rar", spec);

    assert!(
        e.ctx
            .list_remote_direct_with_fallback(&link, None, true)
            .await
            .is_err()
    );
    let cache = e.ctx.paths.data_dir.join("direct-downloads");
    assert!(std::fs::read_dir(cache).unwrap().next().is_none());
    assert_eq!(e.nntp.article_count(), 0);
}

/// «Subir» from an NZB: its articles are downloaded from the Usenet account
/// and posted again with new names; nothing touches the disk.
#[tokio::test]
async fn nzb_contents_are_uploaded_again() {
    use reborn_worker::local_remote::RemoteOrigin;
    use reborn_worker::local_upload::{LocalFile, LocalJob};
    let mut e = env(Default::default()).await;
    // an NZB to start from: a local file uploaded with an obfuscated name
    let src = tempfile::tempdir().unwrap();
    let video = src.path().join("x.mkv");
    std::fs::write(&video, synthetic::bytes(9, 0, 333_333)).unwrap();
    let first = LocalJob {
        title: "first".into(),
        files: vec![LocalFile {
            path: video,
            name: "Some.Movie.2021.mkv".into(),
            folder: vec![],
            remote: None,
            media_info: None,
        }],
        account: None,
        metadata: None,
        fresh: None,
        remote: None,
    };
    let r = e
        .ctx
        .run_local(&first, &TransferControl::new(), None, 3)
        .await
        .unwrap();
    let nzb_path = src.path().join("release.nzb");
    std::fs::write(&nzb_path, &r.nzb_xml).unwrap();

    add_download_account(&mut e);
    let listing = e.ctx.list_remote_nzb(&nzb_path).await.unwrap();
    // PAR2 volumes of the NZB are not listed
    assert_eq!(listing.files.len(), 1, "{:?}", listing.files);
    assert_eq!(listing.files[0].file.size, 333_333);
    assert!(listing.files[0].file.name.ends_with(".mkv"));
    let RemoteOrigin::Nzb { sha256, .. } = &listing.origin else {
        panic!("not an NZB origin");
    };
    assert_eq!(sha256.len(), 64);

    let job = LocalJob {
        title: "Some Movie (2021)".into(),
        files: vec![LocalFile {
            path: Default::default(),
            name: "Some Movie (2021).mkv".into(),
            folder: vec![],
            remote: Some(listing.files[0].file.clone()),
            media_info: None,
        }],
        account: None,
        metadata: None,
        fresh: None,
        remote: Some(listing.origin.clone()),
    };
    let posts = e.nntp.article_count();
    let again = e
        .ctx
        .run_local(&job, &TransferControl::new(), None, 3)
        .await
        .unwrap();
    assert!(e.nntp.article_count() > posts, "posted again");
    assert_ne!(again.job_id, r.job_id);
    let manifest: reborn_transfer::naming::Manifest =
        serde_json::from_slice(&std::fs::read(&again.manifest_path).unwrap()).unwrap();
    assert_eq!(manifest.files[0].original_name, "Some Movie (2021).mkv");
    assert_eq!(manifest.files[0].sha256, synthetic::sha256_hex(9, 333_333));

    // a changed NZB is not the job that was queued
    std::fs::write(&nzb_path, format!("{}\n", r.nzb_xml)).unwrap();
    assert_eq!(job.job_id().unwrap_err().to_string(), "nzb_changed");
}

#[tokio::test]
async fn catalog_versions_are_watched_from_their_nzb() {
    use reborn_worker::local_upload::{LocalFile, LocalJob};
    let mut e = env(Default::default()).await;
    // a version already published: its NZB is what the catalogue hands over
    let src = tempfile::tempdir().unwrap();
    let video = synthetic::bytes(11, 0, 444_444);
    let path = src.path().join("x.mkv");
    std::fs::write(&path, &video).unwrap();
    let job = LocalJob {
        title: "published".into(),
        files: vec![LocalFile {
            path,
            name: "Alien.1979.2160p.mkv".into(),
            folder: vec![],
            remote: None,
            media_info: None,
        }],
        account: None,
        metadata: None,
        fresh: None,
        remote: None,
    };
    let r = e
        .ctx
        .run_local(&job, &TransferControl::new(), None, 3)
        .await
        .unwrap();
    // without a download account nothing is read
    assert!(
        e.ctx
            .open_catalog_preview(&r.nzb_xml, "Alien")
            .await
            .is_err()
    );
    add_download_account(&mut e);
    let (source, size, name) = e
        .ctx
        .open_catalog_preview(&r.nzb_xml, "Alien 2160p")
        .await
        .unwrap();
    assert_eq!(size, 444_444);
    assert_eq!(name, "Alien 2160p.mkv");
    let (start, end) = (200_000u64, 300_000u64);
    let opened = source.open_range(start, end).await.unwrap();
    let mut got = Vec::new();
    let mut stream = opened.stream;
    while let Some(chunk) = futures::StreamExt::next(&mut stream).await {
        got.extend_from_slice(&chunk.unwrap());
        if opened.start_offset + got.len() as u64 >= end {
            break;
        }
    }
    let skip = (start - opened.start_offset) as usize;
    assert_eq!(
        got[skip..skip + (end - start) as usize],
        video[start as usize..end as usize]
    );
    // the NZB is not kept once opened
    let kept = std::fs::read_dir(e.ctx.paths.data_dir.join("preview"))
        .unwrap()
        .count();
    assert_eq!(kept, 0);
    // as many connections as the download account allows
    assert_eq!(e.ctx.preview_connections(), 3);
}

#[tokio::test]
async fn nzb_upload_repairs_a_missing_rar_article_after_listing() {
    use reborn_nntp::{Article, NntpConnection};
    use reborn_nzb::{NzbFile, Segment};
    use reborn_par2::{Par2Config, StreamingPar2};
    use reborn_rar::writer::{Entry, rar5};
    use reborn_worker::local_upload::{LocalFile, LocalJob};

    const PART: usize = 12_000;
    let mut e = env(Default::default()).await;
    let video = synthetic::bytes(33, 0, 420_007);
    let volumes = rar5(
        &[Entry {
            name: "Travel.mkv",
            data: &video,
        }],
        180_000,
        None,
        4,
    );
    assert!(volumes.len() > 2);
    let protected = &volumes[1];
    let mut parity = StreamingPar2::new(
        "Travel.part02.rar".into(),
        1,
        protected.len() as u64,
        (PART * 2) as u64,
        Par2Config {
            redundancy_percent: 50,
            max_ram_bytes: Some(32 * 1024 * 1024),
        },
    )
    .unwrap();
    for data in protected.chunks(PART * 2) {
        parity.push_bytes(bytes::Bytes::copy_from_slice(data));
    }
    let mut source: Vec<_> = volumes
        .into_iter()
        .enumerate()
        .map(|(i, data)| (format!("Travel.part{:02}.rar", i + 1), data))
        .collect();
    // Critical packets are also carried in recovery volumes. The index
    // article is deliberately unavailable, like an expired NZB extra.
    source.extend(parity.finish().unwrap().into_iter().map(|vol| {
        let data = vol.to_vec();
        (vol.file_name, data)
    }));

    let nntp = e.ctx.nntp_config(e.ctx.profile().unwrap()).unwrap();
    let mut posting = NntpConnection::connect(&nntp).await.unwrap();
    let groups = vec!["alt.binaries.test".to_owned()];
    let mut nzb = Nzb {
        meta: vec![],
        files: vec![],
    };
    for (index, (name, data)) in source.iter().enumerate() {
        let parts = data.len().div_ceil(PART);
        let mut segments = Vec::new();
        for (i, chunk) in data.chunks(PART).enumerate() {
            let id = format!("par2-{index}-{i}@mock.example");
            let mut body = Vec::new();
            reborn_yenc::encode_part(
                chunk,
                &reborn_yenc::PartHeader {
                    name,
                    part: i as u32 + 1,
                    total: parts as u32,
                    file_size: data.len() as u64,
                    offset: (i * PART) as u64,
                    file_crc32: None,
                    line_len: 128,
                },
                &mut body,
            )
            .unwrap();
            segments.push(Segment {
                number: i as u32 + 1,
                bytes: body.len() as u64,
                message_id: id.clone(),
            });
            let article = Article::new("poster@mock.example", &groups, name, &id, body).unwrap();
            posting.post(&article).await.unwrap();
        }
        nzb.files.push(NzbFile {
            poster: "poster@mock.example".into(),
            date: 1,
            subject: format!("\"{name}\" yEnc"),
            groups: groups.clone(),
            segments,
        });
    }
    posting.quit().await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Travel.nzb");
    std::fs::write(&path, nzb.to_xml().unwrap()).unwrap();
    add_download_account(&mut e);
    let listing = e.ctx.list_remote_nzb(&path).await.unwrap();
    assert_eq!(listing.files.len(), 1);
    assert!(listing.files[0].file.archive.is_some());
    e.nntp.remove_article(&nzb.files[1].segments[7].message_id);
    for file in &nzb.files {
        if reborn_nzb::published_file_name(&file.subject) == "Travel.part02.par2" {
            for segment in &file.segments {
                e.nntp.remove_article(&segment.message_id);
            }
        }
    }

    let job = LocalJob {
        title: "Travel".into(),
        files: vec![LocalFile {
            path: Default::default(),
            name: "Travel.mkv".into(),
            folder: vec![],
            remote: Some(listing.files[0].file.clone()),
            media_info: None,
        }],
        account: None,
        metadata: None,
        fresh: None,
        remote: Some(listing.origin),
    };
    let before = e.nntp.article_count();
    // Generous: Windows runners need more than 30 s.
    let result = tokio::time::timeout(
        Duration::from_secs(120),
        e.ctx.run_local(&job, &TransferControl::new(), None, 2),
    )
    .await
    .unwrap()
    .unwrap();
    let uploaded = Nzb::parse(result.nzb_xml.as_bytes()).unwrap();
    assert_eq!(
        e.nntp.article_count() - before,
        uploaded
            .files
            .iter()
            .map(|file| file.segments.len())
            .sum::<usize>(),
        "only the segments of the finished upload were posted"
    );
    let video_file = &uploaded.files[0];
    let verified = reborn_transfer::verify::download_file(&nntp, video_file, None)
        .await
        .unwrap();
    assert_eq!(
        verified.sha256,
        synthetic::sha256_hex(33, video.len() as u64)
    );
    assert!(
        e.nntp
            .article(&nzb.files[1].segments[7].message_id)
            .is_none()
    );
}

/// An NZB of an encrypted RAR 5 set (headers too, like the posts with a
/// password in the NZB): its video is listed with its real name, read from
/// the volumes and re-uploaded as one file.
#[tokio::test]
async fn encrypted_rar_volumes_in_an_nzb_are_uploaded_as_one_file() {
    use reborn_rar::writer::{Entry, rar5};
    use reborn_worker::local_upload::{LocalFile, LocalJob};
    let mut e = env(Default::default()).await;
    let video = synthetic::bytes(11, 0, 200_003);
    let subs = b"1\n00:00:01,000 --> 00:00:02,000\nHola\n".to_vec();
    let volumes = rar5(
        &[
            Entry {
                name: "Tierra S02/Tierra.S02E01.mkv",
                data: &video,
            },
            Entry {
                name: "Tierra S02/Tierra.S02E01.es.srt",
                data: &subs,
            },
        ],
        70_000,
        Some("pjdo-test"),
        4,
    );
    assert!(volumes.len() >= 3);
    // post each volume, then build the NZB a poster would share: volume
    // names in the subjects and the password in the head
    let src = tempfile::tempdir().unwrap();
    let mut nzb = reborn_nzb::Nzb {
        meta: vec![("password".into(), "pjdo-test".into())],
        files: Vec::new(),
    };
    for (i, v) in volumes.iter().enumerate() {
        let path = src.path().join(format!("v{i}"));
        std::fs::write(&path, v).unwrap();
        let job = LocalJob {
            title: format!("v{i}"),
            files: vec![LocalFile {
                path,
                name: format!("v{i}.bin"),
                folder: vec![],
                remote: None,
                media_info: None,
            }],
            account: None,
            metadata: None,
            fresh: None,
            remote: None,
        };
        let r = e
            .ctx
            .run_local(&job, &TransferControl::new(), None, 3)
            .await
            .unwrap();
        let posted = reborn_nzb::Nzb::parse(r.nzb_xml.as_bytes()).unwrap();
        let mut file = posted
            .files
            .into_iter()
            .find(|f| !reborn_nzb::published_file_name(&f.subject).ends_with(".par2"))
            .unwrap();
        file.subject = format!(
            "[{}/{}] - \"Pxz57.part{}.rar\" yEnc (1/{}) {}",
            i + 1,
            volumes.len(),
            i + 1,
            file.segments.len(),
            v.len()
        );
        nzb.files.push(file);
    }
    let nzb_path = src.path().join("Tierra.nzb");
    std::fs::write(&nzb_path, nzb.to_xml().unwrap()).unwrap();

    add_download_account(&mut e);
    let listing = e.ctx.list_remote_nzb(&nzb_path).await.unwrap();
    assert_eq!((listing.archives, listing.locked), (0, 0));
    let names: Vec<&str> = listing.files.iter().map(|f| f.file.name.as_str()).collect();
    assert_eq!(names, ["Tierra.S02E01.mkv", "Tierra.S02E01.es.srt"]);
    let mkv = &listing.files[0].file;
    assert_eq!(mkv.size, video.len() as u64);
    assert_eq!(mkv.path, ["Tierra S02"]);
    assert_eq!(mkv.archive.as_ref().unwrap().volumes.len(), volumes.len());

    let job = LocalJob {
        title: "Tierra".into(),
        files: listing
            .files
            .iter()
            .map(|f| LocalFile {
                path: Default::default(),
                name: f.file.name.clone(),
                folder: vec![],
                remote: Some(f.file.clone()),
                media_info: None,
            })
            .collect(),
        account: None,
        metadata: None,
        fresh: None,
        remote: Some(listing.origin.clone()),
    };
    let done = e
        .ctx
        .run_local(&job, &TransferControl::new(), None, 3)
        .await
        .unwrap();
    let manifest: reborn_transfer::naming::Manifest =
        serde_json::from_slice(&std::fs::read(&done.manifest_path).unwrap()).unwrap();
    assert_eq!(manifest.files[0].sha256, synthetic::sha256_hex(11, 200_003));
    assert_eq!(manifest.files[1].size, subs.len() as u64);

    // without the password in the NZB the set is only counted as locked
    let mut plain = nzb.clone();
    plain.meta.clear();
    std::fs::write(&nzb_path, plain.to_xml().unwrap()).unwrap();
    let listing = e.ctx.list_remote_nzb(&nzb_path).await.unwrap();
    assert_eq!((listing.files.len(), listing.locked), (0, 1));
}

/// Archives on this computer: RAR 4 volumes and a plain `.001` split are
/// listed from their folder and uploaded as single files.
#[tokio::test]
async fn archives_on_disk_are_uploaded_as_single_files() {
    use reborn_rar::writer::{Entry, rar4};
    use reborn_worker::local_remote::{ArchiveKind, RemoteOrigin};
    use reborn_worker::local_upload::{LocalFile, LocalJob};
    let e = env(Default::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let movie = synthetic::bytes(12, 0, 90_000);
    let disc = vec![0u8; 4_000];
    for (i, v) in rar4(
        &[
            Entry {
                name: "Old.Movie.1999.avi",
                data: &movie,
            },
            // not playable: left out and named in the listing
            Entry {
                name: "Old.Movie.1999.iso",
                data: &disc,
            },
            // the usual extras are left out without a word
            Entry {
                name: "Old.Movie.1999.nfo",
                data: b"release notes",
            },
        ],
        40_000,
    )
    .iter()
    .enumerate()
    {
        let name = if i == 0 {
            "old.rar".to_string()
        } else {
            format!("old.r{:02}", i - 1)
        };
        std::fs::write(dir.path().join(name), v).unwrap();
    }
    let show = synthetic::bytes(13, 0, 50_000);
    let split = dir.path().join("Split");
    std::fs::create_dir(&split).unwrap();
    for (i, c) in show.chunks(20_000).enumerate() {
        std::fs::write(split.join(format!("Show.S01E01.mkv.{:03}", i + 1)), c).unwrap();
    }
    std::fs::write(dir.path().join("notes.7z"), b"7z").unwrap();

    let listings = e
        .ctx
        .list_disk_archives(&[dir.path().to_path_buf()], None)
        .await
        .unwrap();
    assert_eq!(listings.len(), 1);
    let listing = &listings[0];
    assert_eq!(
        listing.origin,
        RemoteOrigin::Disk {
            root: dir.path().to_path_buf()
        }
    );
    assert_eq!(listing.archives, 1, "the .7z");
    assert_eq!(listing.skipped, ["Old.Movie.1999.iso"]);
    let mut files: Vec<_> = listing.files.iter().map(|f| f.file.clone()).collect();
    files.sort_by(|a, b| a.name.cmp(&b.name));
    assert_eq!(files[0].name, "Old.Movie.1999.avi");
    assert_eq!(files[0].archive_kind(), Some(ArchiveKind::Rar));
    assert_eq!(files[1].name, "Show.S01E01.mkv");
    assert_eq!(files[1].archive_kind(), Some(ArchiveKind::Split));
    assert_eq!(files[1].path, ["Split"]);

    for (f, seed, size) in [(&files[0], 12, 90_000u64), (&files[1], 13, 50_000)] {
        let job = LocalJob {
            title: f.name.clone(),
            files: vec![LocalFile {
                path: Default::default(),
                name: f.name.clone(),
                folder: vec![],
                remote: Some(f.clone()),
                media_info: None,
            }],
            account: None,
            metadata: None,
            fresh: None,
            remote: Some(listing.origin.clone()),
        };
        let done = e
            .ctx
            .run_local(&job, &TransferControl::new(), None, 3)
            .await
            .unwrap();
        let manifest: reborn_transfer::naming::Manifest =
            serde_json::from_slice(&std::fs::read(&done.manifest_path).unwrap()).unwrap();
        assert_eq!(manifest.files[0].sha256, synthetic::sha256_hex(seed, size));
    }

    // a volume that changed size is no longer the job that was listed
    std::fs::write(split.join("Show.S01E01.mkv.002"), b"short").unwrap();
    let job = LocalJob {
        title: "x".into(),
        files: vec![LocalFile {
            path: Default::default(),
            name: "x.mkv".into(),
            folder: vec![],
            remote: Some(files[1].clone()),
            media_info: None,
        }],
        account: None,
        metadata: None,
        fresh: None,
        remote: Some(listing.origin.clone()),
    };
    let err = e
        .ctx
        .run_local(&job, &TransferControl::new(), None, 1)
        .await
        .unwrap_err();
    assert_eq!(err.to_string(), "remote_file_missing");
}

#[tokio::test]
async fn telegram_files_are_listed_and_uploaded() {
    use reborn_provider_telegram::TgPeer;
    use reborn_provider_telegram::mock::MockTelegram;
    use reborn_worker::local_remote::{ArchiveKind, RemoteOrigin};
    use reborn_worker::local_upload::{LocalFile, LocalJob};
    use reborn_worker::runner::TelegramDouble;
    use std::sync::atomic::Ordering;

    let mut e = env(Default::default()).await;
    let tg = Arc::new(MockTelegram::default());
    let group = TgPeer::Channel {
        id: 10,
        access_hash: 1,
    };
    let other = TgPeer::User {
        id: 20,
        access_hash: 2,
    };
    // bigger than one Telegram part, so several reads are stitched
    let movie = synthetic::bytes(21, 0, 1_300_000);
    let show = synthetic::bytes(22, 0, 70_000);
    tg.add(group.clone(), "Cine", "La.Pelicula.2024.1080p.mkv", movie);
    tg.add(
        group.clone(),
        "Cine",
        "La.Pelicula.2024.nfo",
        b"notes".to_vec(),
    );
    for (i, c) in show.chunks(30_000).enumerate() {
        tg.add(
            other.clone(),
            "Amigo",
            &format!("La.Pelicula.Serie.S01E01.mkv.{:03}", i + 1),
            c.to_vec(),
        );
    }
    tg.add(
        other.clone(),
        "Amigo",
        "La.Pelicula.extras.7z",
        b"7z".to_vec(),
    );
    e.ctx.overrides.telegram = Some(TelegramDouble(tg.clone()));

    // search: paged (two results per page in the mock)
    let mut found = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let page = e
            .ctx
            .telegram_search("la.pelicula", cursor.as_deref())
            .await
            .unwrap();
        found.extend(page.results);
        match page.next {
            Some(c) => cursor = Some(c),
            None => break,
        }
    }
    assert_eq!(found.len(), 6);

    let listing = e
        .ctx
        .list_remote_telegram(found.iter().map(|f| f.file.clone()).collect(), None)
        .await
        .unwrap();
    assert!(matches!(listing.origin, RemoteOrigin::Telegram { .. }));
    assert_eq!(listing.archives, 1, "the .7z is left out");
    assert_eq!(listing.skipped, ["La.Pelicula.2024.nfo"]);
    let mut files: Vec<_> = listing.files.iter().map(|f| f.file.clone()).collect();
    files.sort_by(|a, b| a.name.cmp(&b.name));
    assert_eq!(files.len(), 2);
    assert_eq!(files[0].name, "La.Pelicula.2024.1080p.mkv");
    assert_eq!(files[0].archive_kind(), None);
    assert_eq!(files[1].name, "La.Pelicula.Serie.S01E01.mkv");
    assert_eq!(files[1].archive_kind(), Some(ArchiveKind::Split));

    // a short flood wait in the middle is waited out
    tg.flood_next.store(1, Ordering::SeqCst);
    for (f, seed, size) in [(&files[0], 21, 1_300_000u64), (&files[1], 22, 70_000)] {
        let job = LocalJob {
            title: f.name.clone(),
            files: vec![LocalFile {
                path: Default::default(),
                name: f.name.clone(),
                folder: vec![],
                remote: Some(f.clone()),
                media_info: None,
            }],
            account: None,
            metadata: None,
            fresh: None,
            remote: Some(listing.origin.clone()),
        };
        let done = e
            .ctx
            .run_local(&job, &TransferControl::new(), None, 3)
            .await
            .unwrap();
        let manifest: reborn_transfer::naming::Manifest =
            serde_json::from_slice(&std::fs::read(&done.manifest_path).unwrap()).unwrap();
        assert_eq!(manifest.files[0].sha256, synthetic::sha256_hex(seed, size));
    }
    assert!(tg.reads.load(Ordering::SeqCst) >= 3);

    // a file that is not the one listed any more is refused
    let mut changed = files[0].clone();
    changed.size += 1;
    let job = LocalJob {
        title: "x".into(),
        files: vec![LocalFile {
            path: Default::default(),
            name: changed.name.clone(),
            folder: vec![],
            remote: Some(changed),
            media_info: None,
        }],
        account: None,
        metadata: None,
        fresh: None,
        remote: Some(listing.origin.clone()),
    };
    assert!(
        e.ctx
            .run_local(&job, &TransferControl::new(), None, 1)
            .await
            .is_err()
    );
}

/// Web clients disable host poweroff by default while keeping «pause after».
#[tokio::test]
async fn web_service_disables_poweroff_by_default() {
    use reborn_worker::secrets::{EnvSecretStore, LayeredStore, MemorySecretStore};
    use reborn_worker::service::LocalService;
    use reborn_worker::{AfterAction, AfterPlan, AfterScope};

    let e = env(Default::default()).await;
    let store = Arc::new(LayeredStore {
        env: EnvSecretStore,
        keyring: None,
        session: MemorySecretStore::default(),
    });
    let svc = LocalService::from_context(e.ctx, store, true).unwrap();

    // Nothing in progress to wait for: refused instead of acting later.
    assert_eq!(
        svc.set_after_current(Some(AfterAction::Pause)).await,
        Err("nothing_uploading".into())
    );
    assert!(
        svc.set_after_current(Some(AfterAction::Poweroff))
            .await
            .is_err()
    );
    assert!(
        svc.set_upload_after(Some(AfterPlan {
            action: AfterAction::Pause,
            scope: AfterScope::Current,
        }))
        .await
        .is_ok()
    );
    assert!(
        svc.set_upload_after(Some(AfterPlan {
            action: AfterAction::Poweroff,
            scope: AfterScope::Queue,
        }))
        .await
        .is_err()
    );
    assert!(svc.poweroff_now().await.is_err());
}

/// «Subir» scheduled pause/poweroff honors both `current` and `queue` scopes,
/// and `cancel_poweroff` aborts an active countdown before it fires.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn local_upload_after_action_current_and_queue() {
    use reborn_worker::local_upload::{LocalFile, LocalJob, LocalUploadState};
    use reborn_worker::secrets::{EnvSecretStore, LayeredStore, MemorySecretStore};
    use reborn_worker::service::LocalService;
    use reborn_worker::{AfterAction, AfterPlan, AfterScope};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let e = env(Default::default()).await;
    let store = Arc::new(LayeredStore {
        env: EnvSecretStore,
        keyring: None,
        session: MemorySecretStore::default(),
    });
    let svc = LocalService::from_context_with_poweroff(e.ctx, store, false, true).unwrap();
    let poweroffs = Arc::new(AtomicUsize::new(0));
    let p_count = Arc::clone(&poweroffs);
    svc.set_poweroff_hook(Duration::from_millis(80), move || {
        p_count.fetch_add(1, Ordering::SeqCst);
        Ok(())
    });

    let src = tempfile::tempdir().unwrap();
    let make_job = |name: &str, seed: u64| {
        let path = src.path().join(name);
        std::fs::write(&path, synthetic::bytes(seed, 0, 500_000)).unwrap();
        LocalJob {
            title: name.into(),
            files: vec![LocalFile {
                path,
                name: format!("{name}.mkv"),
                folder: vec![],
                remote: None,
                media_info: None,
            }],
            account: None,
            metadata: None,
            fresh: None,
            remote: None,
        }
    };

    // Schedule «poweroff after queue», upload 1 file, and verify countdown triggers poweroff.
    svc.set_upload_after(Some(AfterPlan {
        action: AfterAction::Poweroff,
        scope: AfterScope::Queue,
    }))
    .await
    .unwrap();
    let id = svc.upload_local(make_job("one", 41)).await.unwrap();
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if svc
                .local_uploads()
                .iter()
                .any(|u| u.id == id && u.state == LocalUploadState::Done)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while poweroffs.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(poweroffs.load(Ordering::SeqCst), 1);

    // Setting a longer countdown and cancelling it prevents poweroff.
    svc.set_poweroff_hook(Duration::from_secs(30), {
        let p_count = Arc::clone(&poweroffs);
        move || {
            p_count.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    });
    svc.set_upload_after(Some(AfterPlan {
        action: AfterAction::Poweroff,
        scope: AfterScope::Current,
    }))
    .await
    .unwrap();
    let id2 = svc.upload_local(make_job("two", 42)).await.unwrap();
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if svc
                .local_uploads()
                .iter()
                .any(|u| u.id == id2 && u.state == LocalUploadState::Done)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .unwrap();
    // Wait until countdown becomes visible, then cancel it.
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let ov = serde_json::to_value(svc.overview().await.unwrap()).unwrap();
            if ov.get("poweroff_at").is_some_and(|v| !v.is_null()) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    svc.cancel_poweroff().await.unwrap();
    let ov = serde_json::to_value(svc.overview().await.unwrap()).unwrap();
    assert!(ov.get("poweroff_at").is_none_or(|v| v.is_null()));
    assert_eq!(poweroffs.load(Ordering::SeqCst), 1);
}

/// Coordinated worker stops cleanly after `max_jobs` without claiming a second job.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn coordinated_worker_respects_max_jobs() {
    use reborn_testkit::coordinator_mock::CoordinatorMock;
    use reborn_worker::coordinated::{
        CoordinatorClient, LoopTiming, UpdateHooks, run_loop_with_updates,
    };
    use tokio_util::sync::CancellationToken;

    let coord = CoordinatorMock::start().await;
    let mut e = env(Default::default()).await;
    let url1 = e.origin.add("f1", FileSpec::new(250_000, 1));
    let url2 = e.origin.add("f2", FileSpec::new(250_000, 2));
    e.ad.add_link(
        "https://hoster.example/job-1",
        MockLink {
            filename: "Job1.mkv".into(),
            size: 250_000,
            download_urls: vec![url1],
            delayed_polls: 0,
            error: None,
        },
    );
    e.ad.add_link(
        "https://hoster.example/job-2",
        MockLink {
            filename: "Job2.mkv".into(),
            size: 250_000,
            download_urls: vec![url2],
            delayed_polls: 0,
            error: None,
        },
    );
    coord.enqueue("https://hoster.example/job-1");
    coord.enqueue("https://hoster.example/job-2");
    let (wid, token) = coord.register_worker("w-max");

    e.ctx.config.coordinator.enabled = true;
    e.ctx.config.coordinator.url = Some(coord.url.clone());
    e.ctx.config.coordinator.worker_id = Some(wid);
    e.ctx.config.nick = Some("tester".into());

    let client = Arc::new(CoordinatorClient::new(&coord.url, Secret::new(token)).unwrap());
    let stop = CancellationToken::new();
    let exit = tokio::time::timeout(
        Duration::from_secs(30),
        run_loop_with_updates(
            Arc::new(e.ctx),
            client,
            stop,
            LoopTiming::default(),
            None,
            UpdateHooks {
                max_jobs: Some(1),
                ..Default::default()
            },
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(exit, reborn_worker::coordinated::LoopExit::Stopped);
    assert_eq!(coord.completed().len(), 1);
}

/// Time-scheduled pause/poweroff supports `exact`, `finish_current` (including
/// when idle or parked by recurring `SchedulePolicy`), and `window` deadline
/// validation, while respecting `can_poweroff = false` on web clients.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn scheduled_stop_modes_and_validation() {
    use reborn_worker::secrets::{EnvSecretStore, LayeredStore, MemorySecretStore};
    use reborn_worker::service::LocalService;
    use reborn_worker::{AfterAction, ScheduledStop, ScheduledStopMode};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let now = jiff::Timestamp::now().as_second();

    // 1. Web client rejects scheduled poweroff, allows scheduled pause, rejects bad window.
    let e_web = env(Default::default()).await;
    let web_store = Arc::new(LayeredStore {
        env: EnvSecretStore,
        keyring: None,
        session: MemorySecretStore::default(),
    });
    let web_svc = LocalService::from_context(e_web.ctx, web_store, true).unwrap();
    assert!(
        web_svc
            .set_scheduled_stop(Some(ScheduledStop {
                action: AfterAction::Poweroff,
                at: now + 60,
                mode: ScheduledStopMode::FinishCurrent,
            }))
            .await
            .is_err()
    );
    assert!(
        web_svc
            .set_scheduled_stop(Some(ScheduledStop {
                action: AfterAction::Pause,
                at: now + 60,
                mode: ScheduledStopMode::Window {
                    deadline_at: now + 60,
                },
            }))
            .await
            .is_err()
    );
    assert!(
        web_svc
            .set_scheduled_stop(Some(ScheduledStop {
                action: AfterAction::Pause,
                at: now + 60,
                mode: ScheduledStopMode::FinishCurrent,
            }))
            .await
            .is_ok()
    );
    web_svc.set_scheduled_stop(None).await.unwrap();

    // 2. Desktop client: FinishCurrent when idle fires right away at `at` and triggers poweroff.
    let e = env(Default::default()).await;
    let store = Arc::new(LayeredStore {
        env: EnvSecretStore,
        keyring: None,
        session: MemorySecretStore::default(),
    });
    let svc = LocalService::from_context_with_poweroff(e.ctx, store, false, true).unwrap();
    let poweroffs = Arc::new(AtomicUsize::new(0));
    svc.set_poweroff_hook(Duration::from_millis(50), {
        let p = Arc::clone(&poweroffs);
        move || {
            p.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    });
    svc.set_scheduled_stop(Some(ScheduledStop {
        action: AfterAction::Poweroff,
        at: now,
        mode: ScheduledStopMode::FinishCurrent,
    }))
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while poweroffs.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(poweroffs.load(Ordering::SeqCst), 1);
    let ov = serde_json::to_value(svc.overview().await.unwrap()).unwrap();
    assert_eq!(ov["usage"]["manual_pause"], serde_json::Value::Bool(true));
    assert!(ov.get("scheduled_stop").is_none_or(|v| v.is_null()));

    // 3. Exact mode pauses immediately without waiting for active work.
    svc.set_manual_pause(false).await.unwrap();
    svc.set_scheduled_stop(Some(ScheduledStop {
        action: AfterAction::Pause,
        at: now,
        mode: ScheduledStopMode::Exact,
    }))
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let ov = serde_json::to_value(svc.overview().await.unwrap()).unwrap();
            if ov["usage"]["manual_pause"] == serde_json::Value::Bool(true) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(poweroffs.load(Ordering::SeqCst), 1);

    // 4. Failed poweroff_now keeps the service open and usable.
    svc.set_poweroff_hook(
        Duration::from_millis(50),
        || Err("permission denied".into()),
    );
    assert!(svc.poweroff_now().await.is_err());
    // Service must still accept commands (not permanently closed).
    assert!(svc.set_manual_pause(false).await.is_ok());

    // 5. Cancelling a scheduled Window after it armed `upload_after` also disarms
    // `upload_after` so a subsequent local upload completion does NOT power off.
    let src = tempfile::tempdir().unwrap();
    let p = src.path().join("win");
    std::fs::write(&p, synthetic::bytes(99, 0, 1_000_000)).unwrap();
    let job = reborn_worker::local_upload::LocalJob {
        title: "win".into(),
        files: vec![reborn_worker::local_upload::LocalFile {
            path: p,
            name: "win.mkv".into(),
            folder: vec![],
            remote: None,
            media_info: None,
        }],
        account: None,
        metadata: None,
        fresh: None,
        remote: None,
    };
    svc.set_poweroff_hook(Duration::from_millis(20), {
        let p = Arc::clone(&poweroffs);
        move || {
            p.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    });
    let id = svc.upload_local(job).await.unwrap();
    let _ = svc.local_upload_pause(&id, false).await;
    svc.set_scheduled_stop(Some(ScheduledStop {
        action: AfterAction::Poweroff,
        at: jiff::Timestamp::now().as_second(),
        mode: ScheduledStopMode::Window {
            deadline_at: jiff::Timestamp::now().as_second() + 60,
        },
    }))
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(60)).await;
    // Cancel the window: derived `upload_after` must be disarmed too.
    svc.set_scheduled_stop(None).await.unwrap();
    let ov = serde_json::to_value(svc.overview().await.unwrap()).unwrap();
    assert!(ov.get("upload_after").is_none_or(|v| v.is_null()));
    assert!(ov.get("scheduled_stop").is_none_or(|v| v.is_null()));
    // Wait for upload to finish and confirm poweroff did NOT fire.
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if svc.local_uploads().iter().any(|u| {
                u.id == id && u.state == reborn_worker::local_upload::LocalUploadState::Done
            }) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(poweroffs.load(Ordering::SeqCst), 1);
}

/// A service for the stop tests, on the data folder of `paths`, counting the
/// power-offs instead of doing them.
struct StopRig {
    svc: Arc<reborn_worker::service::LocalService>,
    poweroffs: Arc<std::sync::atomic::AtomicUsize>,
}

impl StopRig {
    fn open(ctx: WorkerContext, countdown: Duration) -> Self {
        use reborn_worker::secrets::{EnvSecretStore, LayeredStore, MemorySecretStore};
        let store = Arc::new(LayeredStore {
            env: EnvSecretStore,
            keyring: None,
            session: MemorySecretStore::default(),
        });
        let svc = Arc::new(
            reborn_worker::service::LocalService::from_context_with_poweroff(
                ctx, store, false, true,
            )
            .unwrap(),
        );
        let poweroffs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let n = Arc::clone(&poweroffs);
        svc.set_poweroff_hook(countdown, move || {
            n.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        });
        Self { svc, poweroffs }
    }

    fn count(&self) -> usize {
        self.poweroffs.load(std::sync::atomic::Ordering::SeqCst)
    }

    async fn view(&self) -> serde_json::Value {
        serde_json::to_value(self.svc.overview().await.unwrap()).unwrap()
    }

    async fn until(&self, what: &str, ok: impl Fn(&Self, &serde_json::Value) -> bool) {
        for _ in 0..600 {
            if ok(self, &self.view().await) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("never happened: {what}: {}", self.view().await);
    }
}

fn local_job(
    dir: &std::path::Path,
    name: &str,
    size: usize,
) -> reborn_worker::local_upload::LocalJob {
    let path = dir.join(name);
    std::fs::write(&path, synthetic::bytes(7, 0, size)).unwrap();
    reborn_worker::local_upload::LocalJob {
        title: name.into(),
        files: vec![reborn_worker::local_upload::LocalFile {
            path,
            name: format!("{name}.mkv"),
            folder: vec![],
            remote: None,
            media_info: None,
        }],
        account: None,
        metadata: None,
        fresh: None,
        remote: None,
    }
}

fn now_secs() -> i64 {
    jiff::Timestamp::now().as_second()
}

fn poweroff_at(at: i64) -> reborn_worker::ScheduledStop {
    reborn_worker::ScheduledStop {
        action: reborn_worker::AfterAction::Poweroff,
        at,
        mode: reborn_worker::ScheduledStopMode::FinishCurrent,
    }
}

/// Resuming or adding work during the countdown keeps the computer on, and
/// cancelling it resumes what it had paused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_countdown_stops_when_work_goes_on() {
    let e = env(Default::default()).await;
    let rig = StopRig::open(e.ctx, Duration::from_millis(1500));
    let counting = |_: &StopRig, v: &serde_json::Value| !v["poweroff_at"].is_null();
    let src = tempfile::tempdir().unwrap();

    rig.svc
        .set_scheduled_stop(Some(poweroff_at(now_secs())))
        .await
        .unwrap();
    rig.until("countdown", counting).await;
    assert_eq!(rig.view().await["usage"]["manual_pause"], true);
    rig.svc.set_manual_pause(false).await.unwrap();
    assert!(rig.view().await["poweroff_at"].is_null());

    rig.svc
        .set_scheduled_stop(Some(poweroff_at(now_secs())))
        .await
        .unwrap();
    rig.until("second countdown", counting).await;
    rig.svc
        .upload_local(local_job(src.path(), "new", 200_000))
        .await
        .unwrap();
    let v = rig.view().await;
    assert!(v["poweroff_at"].is_null());
    assert_eq!(v["usage"]["manual_pause"], false, "what it paused goes on");

    rig.svc.set_scheduled_stop(None).await.unwrap();
    rig.until("the upload ends", |r, _| {
        r.svc
            .local_uploads()
            .iter()
            .all(|u| u.finished_at.is_some())
    })
    .await;
    rig.svc
        .set_scheduled_stop(Some(poweroff_at(now_secs())))
        .await
        .unwrap();
    rig.until("third countdown", counting).await;
    rig.svc.cancel_poweroff().await.unwrap();
    assert_eq!(rig.view().await["usage"]["manual_pause"], false);
    tokio::time::sleep(Duration::from_millis(1800)).await;
    assert_eq!(rig.count(), 0);
}

/// A failed upload ends the wait too: the computer is not left on all night.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_upload_still_powers_off_but_a_cancelled_one_does_not() {
    use reborn_worker::{AfterAction, AfterPlan, AfterScope};
    let e = env(Default::default()).await;
    let rig = StopRig::open(e.ctx, Duration::from_millis(50));
    let src = tempfile::tempdir().unwrap();
    let plan = Some(AfterPlan {
        action: AfterAction::Poweroff,
        scope: AfterScope::Queue,
    });

    rig.svc.set_upload_after(plan).await.unwrap();
    let id = rig
        .svc
        .upload_local(local_job(src.path(), "cancelled", 30_000_000))
        .await
        .unwrap();
    assert!(rig.svc.local_upload_cancel(&id));
    assert!(rig.view().await["upload_after"].is_null());
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(rig.count(), 0);

    rig.svc.set_upload_after(plan).await.unwrap();
    let job = local_job(src.path(), "gone", 200_000);
    std::fs::write(src.path().join("gone"), b"changed").unwrap();
    let id = rig.svc.upload_local(job).await.unwrap();
    rig.until("power-off after the failure", |r, _| r.count() == 1)
        .await;
    let ended = rig
        .svc
        .local_uploads()
        .into_iter()
        .find(|u| u.id == id)
        .unwrap();
    assert_eq!(
        ended.state,
        reborn_worker::local_upload::LocalUploadState::Failed
    );
}

/// A scheduled stop is saved: it fires after reopening the app, and one missed
/// long ago is reported instead of powering off by surprise.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_scheduled_stop_survives_a_restart() {
    let e = env(Default::default()).await;
    let paths = e.ctx.paths.clone();
    let reopen = || {
        let ctx = WorkerContext::open(
            paths.clone(),
            WorkerConfig::default(),
            Arc::new(reborn_worker::secrets::MemorySecretStore::default()),
        )
        .unwrap();
        StopRig::open(ctx, Duration::from_millis(50))
    };
    let file = paths.data_dir.join("scheduled_stop.json");

    let rig = StopRig::open(e.ctx, Duration::from_millis(50));
    let at = now_secs() + 3;
    rig.svc
        .set_scheduled_stop(Some(poweroff_at(at)))
        .await
        .unwrap();
    rig.svc.shutdown().await;
    assert!(file.exists());

    let rig = reopen();
    let _ = rig.svc.auto_start().await;
    assert_eq!(rig.view().await["scheduled_stop"]["at"], at);
    rig.until("power-off after reopening", |r, _| r.count() == 1)
        .await;
    assert!(!file.exists());
    // What the power-off paused goes on when the computer is on again.
    assert_eq!(rig.view().await["usage"]["manual_pause"], true);
    let rig = reopen();
    let _ = rig.svc.auto_start().await;
    assert_eq!(rig.view().await["usage"]["manual_pause"], false);

    let at = now_secs() - 3600;
    std::fs::write(&file, serde_json::to_vec(&poweroff_at(at)).unwrap()).unwrap();
    let rig = reopen();
    let _ = rig.svc.auto_start().await;
    rig.until("missed notice", |_, v| {
        v["after_notice"]["kind"] == "missed"
    })
    .await;
    assert_eq!(rig.view().await["after_notice"]["at"], at);
    assert!(!file.exists());
    rig.svc.dismiss_after_notice().await.unwrap();
    assert!(rig.view().await["after_notice"].is_null());
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(rig.count(), 0);

    // Cancelled: nothing is left behind for the next time.
    rig.svc
        .set_scheduled_stop(Some(poweroff_at(now_secs() + 60)))
        .await
        .unwrap();
    assert!(file.exists());
    rig.svc.set_scheduled_stop(None).await.unwrap();
    assert!(!file.exists());
}

/// A power-off the system refuses is shown, and the app keeps working.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refused_poweroff_is_reported() {
    let e = env(Default::default()).await;
    let rig = StopRig::open(e.ctx, Duration::from_millis(50));
    rig.svc
        .set_poweroff_hook(Duration::from_millis(50), || Err("not allowed".into()));
    rig.svc
        .set_scheduled_stop(Some(poweroff_at(now_secs())))
        .await
        .unwrap();
    rig.until("failure notice", |_, v| {
        v["after_notice"]["kind"] == "poweroff_failed"
    })
    .await;
    let v = rig.view().await;
    assert_eq!(v["after_notice"]["error"], "not allowed");
    assert!(v["poweroff_at"].is_null());
    rig.svc.set_manual_pause(false).await.unwrap();
    assert_eq!(rig.view().await["usage"]["manual_pause"], false);
}

/// With «Colaborar» running: the job in progress ends and is delivered, no
/// other one is claimed, and only then the computer powers off.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn collaborating_finishes_the_job_in_progress_and_stops() {
    use reborn_testkit::coordinator_mock::CoordinatorMock;
    use reborn_worker::AfterAction;

    for scheduled in [false, true] {
        let coord = CoordinatorMock::start().await;
        let mut e = env(Default::default()).await;
        for i in 1..=3u64 {
            let mut spec = FileSpec::new(1_500_000, i);
            spec.throttle_bps = 1_000_000;
            let url = e.origin.add(&format!("j{i}"), spec);
            let link = format!("https://hoster.example/stop-{i}");
            e.ad.add_link(
                &link,
                MockLink {
                    filename: format!("Job{i}.mkv"),
                    size: 1_500_000,
                    download_urls: vec![url],
                    delayed_polls: 0,
                    error: None,
                },
            );
            coord.enqueue(&link);
        }
        let (wid, token) = coord.register_worker("w-stop");
        e.ctx.config.coordinator.enabled = true;
        e.ctx.config.coordinator.url = Some(coord.url.clone());
        e.ctx.config.coordinator.worker_id = Some(wid);
        e.ctx.config.nick = Some("tester".into());
        e.ctx
            .secrets
            .set(names::COORDINATOR_TOKEN, &Secret::new(token))
            .unwrap();
        let rig = StopRig::open(e.ctx, Duration::from_millis(50));
        rig.svc.worker_start().await.unwrap();
        rig.until("a job in progress", |_, v| !v["worker_job"].is_null())
            .await;
        assert!(rig.svc.uploading_for_coordinator().await);
        if scheduled {
            rig.svc
                .set_scheduled_stop(Some(poweroff_at(now_secs())))
                .await
                .unwrap();
        } else {
            rig.svc
                .set_after_current(Some(AfterAction::Poweroff))
                .await
                .unwrap();
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(rig.count(), 0, "waits for the upload");
        rig.until("power-off", |r, _| r.count() == 1).await;
        assert_eq!(
            coord.completed().len(),
            1,
            "delivered, and no other claimed"
        );
        assert_eq!(rig.view().await["usage"]["manual_pause"], true);
        rig.svc.shutdown().await;
    }
}

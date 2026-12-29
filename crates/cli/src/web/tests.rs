use super::app;
use crate::web::auth::AuthState;
use axum::body::{Body, to_bytes};
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, StatusCode};
use reborn_core::{ByteRate, ByteSize, Secret};
use reborn_providers::net_guard::NetPolicy;
use reborn_testkit::alldebrid_mock::{AllDebridMock, MOCK_API_KEY, MockLink};
use reborn_testkit::coordinator_mock::CoordinatorMock;
use reborn_testkit::http_origin::{FileSpec, HttpOrigin};
use reborn_testkit::nntp_server::{MockNntp, MockNntpConfig};
use reborn_worker::secrets::{EnvSecretStore, LayeredStore, SecretStore, names};
use reborn_worker::service::LocalService;
use reborn_worker::{Paths, UsenetProfile, WorkerConfig, WorkerContext};
use serde_json::{Value, json};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tower::ServiceExt;

const HOST: &str = "127.0.0.1:8484";
const NNTP_PASSWORD: &str = "test-nntp-password";

async fn mock_nntp() -> MockNntp {
    MockNntp::start(MockNntpConfig {
        credentials: Some(("user".into(), NNTP_PASSWORD.into())),
        ..Default::default()
    })
    .await
}

struct Client {
    app: axum::Router,
    cookie: Option<String>,
    csrf: Option<String>,
}

impl Client {
    fn new(app: axum::Router) -> Self {
        Self {
            app,
            cookie: None,
            csrf: None,
        }
    }

    fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
        csrf: bool,
    ) -> Request<Body> {
        let mut builder = Request::builder()
            .method(method)
            .uri(path)
            .header("host", HOST);
        if let Some(cookie) = &self.cookie {
            builder = builder.header("cookie", cookie);
        }
        if csrf && let Some(token) = &self.csrf {
            builder = builder.header("x-csrf-token", token);
        }
        let body = if let Some(value) = body {
            builder = builder.header("content-type", "application/json");
            Body::from(value.to_string())
        } else {
            Body::empty()
        };
        let mut request = builder.body(body).unwrap();
        request.extensions_mut().insert(ConnectInfo(SocketAddr::new(
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            55_555,
        )));
        request
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
        csrf: bool,
    ) -> axum::response::Response {
        self.app
            .clone()
            .oneshot(self.request(method, path, body, csrf))
            .await
            .unwrap()
    }

    async fn json(response: axum::response::Response) -> (StatusCode, Value) {
        let status = response.status();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn bootstrap(&mut self) {
        let response = self.send(Method::GET, "/api/session", None, false).await;
        assert_eq!(response.status(), StatusCode::OK);
        if let Some(value) = response
            .headers()
            .get("set-cookie")
            .and_then(|v| v.to_str().ok())
        {
            self.cookie = Some(value.split(';').next().unwrap().to_owned());
        }
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        self.csrf = value.get("csrf").and_then(Value::as_str).map(str::to_owned);
        assert!(self.csrf.as_deref().is_some_and(|s| !s.is_empty()));
    }

    async fn command(&self, command: &str, args: Value) -> (StatusCode, Value) {
        Self::json(
            self.send(Method::POST, &format!("/api/{command}"), Some(args), true)
                .await,
        )
        .await
    }
}

/// The coordinator's worker protocol (the real coordinator lives in its own
/// repository, which runs the worker end to end against it).
async fn coordinator() -> CoordinatorMock {
    CoordinatorMock::start().await
}

/// `compose.worker.yaml` names the token file before enrollment creates it.
#[test]
fn only_the_missing_file_enrollment_creates_is_pending() {
    let home = tempfile::tempdir().unwrap();
    let config = Paths::under(home.path()).config_file;
    let file = config.with_file_name(names::COORDINATOR_TOKEN);
    assert!(crate::is_pending_token_file(&file, &config));
    assert!(!crate::is_pending_token_file(
        &home.path().join("elsewhere"),
        &config
    ));
    std::fs::write(&file, "wkr_mock").unwrap();
    assert!(!crate::is_pending_token_file(&file, &config));
}

#[tokio::test]
async fn cli_enrollment_without_keyring_persists_private_token_and_config() {
    let coord = coordinator().await;
    let temp = tempfile::tempdir().unwrap();
    let secrets = Arc::new(LayeredStore {
        env: EnvSecretStore,
        keyring: None,
        session: Default::default(),
    });
    let mut ctx = WorkerContext::open(
        Paths::under(temp.path()),
        WorkerConfig::default(),
        secrets.clone(),
    )
    .unwrap();
    let first_enrollment = Secret::new(coord.enrollment_token());
    crate::enroll_coordinator(
        &mut ctx,
        &secrets,
        &coord.url,
        "headless",
        &first_enrollment,
        false,
    )
    .await
    .unwrap();
    let token_path = temp.path().join(names::COORDINATOR_TOKEN);
    let first_token = Secret::new(std::fs::read_to_string(&token_path).unwrap());
    let first_config = std::fs::read(&ctx.paths.config_file).unwrap();
    let enrollment = Secret::new(coord.enrollment_token());

    let error = crate::enroll_coordinator(
        &mut ctx,
        &secrets,
        &coord.url,
        "headless",
        &enrollment,
        false,
    )
    .await
    .unwrap_err();
    assert!(error.contains("already exists"));
    assert!(error.contains("--force"));
    assert!(!error.contains(first_token.expose()));
    assert!(!error.contains(enrollment.expose()));
    assert!(std::fs::read_to_string(&token_path).unwrap() == first_token.expose());
    assert_eq!(std::fs::read(&ctx.paths.config_file).unwrap(), first_config);
    assert_eq!(coord.worker_count(), 1);

    // The failed attempt left the same enrollment token usable.
    crate::enroll_coordinator(
        &mut ctx,
        &secrets,
        &coord.url,
        "headless",
        &enrollment,
        true,
    )
    .await
    .unwrap();
    let token = Secret::new(std::fs::read_to_string(&token_path).unwrap());
    assert_ne!(token, first_token);
    assert!(token.expose().starts_with("wkr_"));
    assert_eq!(token.expose(), token.expose().trim());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&token_path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    let config = WorkerConfig::load(&ctx.paths.config_file).unwrap();
    assert!(config.coordinator.enabled);
    assert_eq!(config.coordinator.url.as_deref(), Some(coord.url.as_str()));
    assert!(config.coordinator.consent_at.is_some());
    let id = coord.authenticate(token.expose()).unwrap();
    assert_eq!(config.coordinator.worker_id, Some(id));
    assert!(
        !std::fs::read_to_string(&ctx.paths.config_file)
            .unwrap()
            .contains(token.expose())
    );
}

#[allow(clippy::field_reassign_with_default)]
async fn service(
    temp: &TempDir,
    alldebrid: &AllDebridMock,
    nntp: &MockNntp,
) -> (Arc<LocalService>, Arc<LayeredStore>) {
    let secrets = Arc::new(LayeredStore {
        env: EnvSecretStore,
        keyring: None,
        session: Default::default(),
    });
    secrets
        .session
        .set(names::ALLDEBRID_API_KEY, &Secret::new(MOCK_API_KEY))
        .unwrap();
    secrets
        .session
        .set(
            &names::usenet_password("source"),
            &Secret::new(NNTP_PASSWORD),
        )
        .unwrap();
    secrets
        .session
        .set(
            &names::usenet_password("destination"),
            &Secret::new(NNTP_PASSWORD),
        )
        .unwrap();

    let mut config = WorkerConfig::default();
    config.source = None;
    config.source_usenet_profile = Some("source".into());
    config.usenet_profiles = vec![
        UsenetProfile {
            name: "source".into(),
            // Another server name than the upload account: an upload
            // account never downloads, even under a second profile.
            host: "localhost".into(),
            port: nntp.addr.port(),
            tls: false,
            username: Some("user".into()),
            max_connections: 2,
            newsgroups: vec!["alt.binaries.test".into()],
            segment_size: ByteSize(16_384),
            ca_pem: None,
            role: None,
            enabled: true,
        },
        UsenetProfile {
            name: "destination".into(),
            host: "127.0.0.1".into(),
            port: nntp.addr.port(),
            tls: false,
            username: Some("user".into()),
            max_connections: 2,
            newsgroups: vec!["alt.binaries.test".into()],
            segment_size: ByteSize(16_384),
            ca_pem: None,
            role: None,
            enabled: true,
        },
    ];
    config.active_usenet_profile = Some("destination".into());
    config.limits.buffer_budget = ByteSize(4 * 1024 * 1024);
    config.limits.upload = ByteRate::UNLIMITED;
    config.output_dir = Some(temp.path().join("output"));

    let mut ctx = WorkerContext::open(Paths::under(temp.path()), config, secrets.clone()).unwrap();
    ctx.overrides.alldebrid_base_url = Some(alldebrid.base_url());
    ctx.overrides.policy = NetPolicy::LOCAL_TESTING;
    ctx.overrides.retry_base = Duration::from_millis(10);
    ctx.overrides.schedule_tick = Duration::from_millis(50);
    let service = Arc::new(LocalService::from_context(ctx, secrets.clone(), true).unwrap());
    (service, secrets)
}

fn router(service: Arc<LocalService>) -> axum::Router {
    let auth = AuthState::new(None, false, false, [HOST.to_owned()]).unwrap();
    app(service, auth)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn session_protects_routes_and_api_commands_use_simulated_services() {
    let temp = tempfile::tempdir().unwrap();
    let ad = AllDebridMock::start().await;
    let origin = HttpOrigin::start().await;
    let nntp = mock_nntp().await;
    let coord = coordinator().await;
    let (worker_id, worker_token) = coord.register_worker("web-worker");
    let (service, secrets) = service(&temp, &ad, &nntp).await;
    secrets
        .session
        .set(names::COORDINATOR_TOKEN, &Secret::new(worker_token.clone()))
        .unwrap();

    let hoster_link = "https://hoster.example/mock-file";
    let download = origin.add("mock-file", FileSpec::new(65_537, 414));
    ad.add_link(
        hoster_link,
        MockLink {
            filename: "mock-file.bin".into(),
            size: 65_537,
            download_urls: vec![download],
            delayed_polls: 0,
            error: None,
        },
    );
    coord.enqueue(hoster_link);

    let mut client = Client::new(router(Arc::clone(&service)));
    // The browser receives a session cookie and a CSRF token before commands.
    let missing_cookie = client
        .send(Method::POST, "/api/overview", Some(json!({})), false)
        .await;
    assert_eq!(missing_cookie.status(), StatusCode::UNAUTHORIZED);
    client.bootstrap().await;
    assert_eq!(
        client
            .send(Method::POST, "/api/overview", Some(json!({})), false)
            .await
            .status(),
        StatusCode::FORBIDDEN
    );

    let (status, catalog) = client
        .command("up_catalog_versions", json!({"queries": [], "offset": 0}))
        .await;
    assert_eq!((status, catalog), (StatusCode::OK, Value::Null));
    let (status, publications) = client
        .command("up_publication_status", json!({"jobIds": ["web-job"]}))
        .await;
    assert_eq!((status, publications), (StatusCode::OK, Value::Null));
    // the catalogue tab without a coordinator: nothing to show
    let (status, page) = client
        .command("catalog_browse", json!({"request": {"page": 0}}))
        .await;
    assert_eq!((status, page), (StatusCode::OK, Value::Null));
    let (status, facets) = client.command("catalog_facets", json!({})).await;
    assert_eq!((status, facets), (StatusCode::OK, Value::Null));

    let (status, overview) = client.command("overview", json!({})).await;
    assert_eq!(status, StatusCode::OK, "{overview}");
    assert_eq!(overview["keyring_available"], false);
    let (status, current) = client.command("get_config", json!({})).await;
    assert_eq!(status, StatusCode::OK, "{current}");
    let serialized = current.to_string();
    for secret in [MOCK_API_KEY, NNTP_PASSWORD, worker_token.as_str()] {
        assert!(
            !serialized.contains(secret),
            "configuration leaked a secret"
        );
    }

    let mut next = current;
    next["nick"] = json!("route-test");
    let (status, result) = client
        .command("save_config", json!({"config": next, "restart": false}))
        .await;
    assert_eq!(status, StatusCode::OK, "{result}");
    let (status, ad_check) = client.command("check_alldebrid", json!({})).await;
    assert_eq!(status, StatusCode::OK, "{ad_check}");
    let (status, source_check) = client
        .command("check_usenet", json!({"role":"source"}))
        .await;
    assert_eq!(status, StatusCode::OK, "{source_check}");
    assert_eq!(source_check["authenticated"], true);
    let (status, dest_check) = client
        .command("check_usenet", json!({"role":"destination"}))
        .await;
    assert_eq!(status, StatusCode::OK, "{dest_check}");
    assert_eq!(dest_check["posting_allowed"], true);

    // Empty token selects the headless existing-worker-token path. The local
    // coordinator speaks the real worker protocol; every service is a mock.
    let (status, joined) = client
        .command(
            "coordinator_join",
            json!({
                "url": coord.url, "token": "", "name": "web-worker", "consent": true,
            }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{joined}");
    assert!(joined.as_str().is_some());
    let saved = WorkerConfig::load(&Paths::under(temp.path()).config_file).unwrap();
    assert!(saved.coordinator.enabled);
    assert!(saved.coordinator.consent_at.is_some());
    assert_eq!(saved.coordinator.worker_id, None);

    coord.enable_catalog_browse();
    let nzb = "<?xml version=\"1.0\"?><nzb xmlns=\"http://www.newzbin.com/DTD/2003/nzb\"/>";
    let title = serde_json::from_value(json!({
        "kind": "movie", "tmdb_id": 348, "title": "Alien", "year": 1979,
        "version_count": 1, "matching_count": 1,
        "versions": [{
            "preview": "version-token", "matches": true, "mine": false, "files": 1,
            "episodes": [], "size_bytes": 100, "published_at": 20,
            "publication": {
                "visible_in_api": true, "verified": true,
                "identification_confirmed": true, "unavailable": false,
            },
        }],
    }))
    .unwrap();
    coord.seed_catalog_title(title, vec![(nzb.into(), "Alien/2160p".into())]);
    let (status, page) = client
        .command("catalog_browse", json!({"request": {"page": 0}}))
        .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let args = json!({"preview": page["titles"][0]["versions"][0]["preview"]});
    assert_eq!(
        client
            .send(
                Method::POST,
                "/api/catalog_download_nzb",
                Some(args.clone()),
                false
            )
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    let (status, file) = client.command("catalog_download_nzb", args).await;
    assert_eq!(status, StatusCode::OK, "{file}");
    assert_eq!(file, json!({"name": "Alien_2160p.nzb", "nzb_xml": nzb}));
    let (status, error) = client
        .command("catalog_download_nzb", json!({"preview": "expired"}))
        .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(error["error"], "preview_expired");

    // Changing the address keeps the token. Another coordinator does not
    // know it, so it is rejected and the saved address stays as it was.
    let other = coordinator().await;
    let (status, refused) = client
        .command("coordinator_set_url", json!({ "url": other.url }))
        .await;
    assert_ne!(status, StatusCode::OK, "{refused}");
    let saved = WorkerConfig::load(&Paths::under(temp.path()).config_file).unwrap();
    assert_eq!(saved.coordinator.url.as_deref(), Some(coord.url.as_str()));
    // The same coordinator under another name (a new domain) is accepted,
    // and the transfer below runs through the new address.
    let renamed = coord.url.replace("127.0.0.1", "localhost");
    assert_ne!(renamed, coord.url);
    let (status, changed) = client
        .command("coordinator_set_url", json!({ "url": renamed }))
        .await;
    assert_eq!(status, StatusCode::OK, "{changed}");
    let saved = WorkerConfig::load(&Paths::under(temp.path()).config_file).unwrap();
    assert_eq!(saved.coordinator.url.as_deref(), Some(renamed.as_str()));
    assert!(saved.coordinator.enabled);
    assert!(saved.coordinator.consent_at.is_some());
    let (status, overview) = client.command("overview", json!({})).await;
    assert_eq!(status, StatusCode::OK, "{overview}");
    assert_eq!(overview["coordinator_url"], json!(renamed));

    let (status, started) = client.command("worker_start", json!({})).await;
    assert_eq!(status, StatusCode::OK, "{started}");

    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        if coord.completed().len() == 1 {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "mock transfer did not finish"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        nntp.state
            .posts_accepted
            .load(std::sync::atomic::Ordering::SeqCst)
            > 0
    );

    let (status, stopped) = client.command("worker_stop", json!({})).await;
    assert_eq!(status, StatusCode::OK, "{stopped}");
    let (status, left) = client.command("coordinator_leave", json!({})).await;
    assert_eq!(status, StatusCode::OK, "{left}");
    assert_eq!(coord.authenticate(&worker_token), Some(worker_id));
    service.shutdown().await;
}

#[tokio::test]
async fn authenticated_session_requires_csrf_and_rejects_untrusted_host() {
    let temp = tempfile::tempdir().unwrap();
    let ad = AllDebridMock::start().await;
    let nntp = mock_nntp().await;
    let (service, _) = service(&temp, &ad, &nntp).await;
    let password = Secret::new("fake-test-password");
    let auth = AuthState::new(Some(&password), false, false, [HOST.to_owned()]).unwrap();
    let app = app(Arc::clone(&service), auth);
    let mut client = Client::new(app);

    client.bootstrap().await;
    let (status, session) =
        Client::json(client.send(Method::GET, "/api/session", None, false).await).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(session["authenticated"], false);
    assert_eq!(
        client.command("overview", json!({})).await.0,
        StatusCode::UNAUTHORIZED
    );

    let mut foreign = client.request(Method::GET, "/api/session", None, false);
    foreign
        .headers_mut()
        .insert("host", "attacker.invalid".parse().unwrap());
    assert_eq!(
        client.app.clone().oneshot(foreign).await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );
    service.shutdown().await;
}

/// Manual browser fixture for the bundled UI and its real HTTP command routes.
/// Run with `cargo test -p reborn-cli --features web web::tests::manual_browser_fixture -- --ignored --nocapture`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "manual fixture; uses only local mock services"]
async fn manual_browser_fixture() {
    let temp = tempfile::tempdir().unwrap();
    let ad = AllDebridMock::start().await;
    let origin = HttpOrigin::start().await;
    let mut origin_file = FileSpec::new(2_500_000, 89);
    origin_file.throttle_bps = 300_000;
    let download = origin.add("fixture-content", origin_file);
    let hoster_link = "https://hoster.example/browser-fixture";
    ad.add_link(
        hoster_link,
        MockLink {
            filename: "browser-fixture.bin".into(),
            size: 2_500_000,
            download_urls: vec![download],
            delayed_polls: 0,
            error: None,
        },
    );
    let nntp = mock_nntp().await;
    let coord = coordinator().await;
    let (worker_id, worker_token) = coord.register_worker("web-fixture-worker");
    coord.enqueue(hoster_link);

    // Keep a completely fresh config so the browser walks through the actual
    // three-step assistant. The credentials are dummy values in memory only.
    let secrets = Arc::new(LayeredStore {
        env: EnvSecretStore,
        keyring: None,
        session: Default::default(),
    });
    secrets
        .session
        .set(names::ALLDEBRID_API_KEY, &Secret::new(MOCK_API_KEY))
        .unwrap();
    secrets
        .session
        .set(
            &names::usenet_password("destino"),
            &Secret::new(NNTP_PASSWORD),
        )
        .unwrap();
    secrets
        .session
        .set(names::COORDINATOR_TOKEN, &Secret::new(worker_token))
        .unwrap();
    let mut ctx = WorkerContext::open(
        Paths::under(temp.path()),
        WorkerConfig::default(),
        secrets.clone(),
    )
    .unwrap();
    ctx.overrides.alldebrid_base_url = Some(ad.base_url());
    ctx.overrides.policy = NetPolicy::LOCAL_TESTING;
    ctx.overrides.retry_base = Duration::from_millis(10);
    ctx.overrides.schedule_tick = Duration::from_millis(50);
    let service = Arc::new(LocalService::from_context(ctx, secrets, true).unwrap());

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let host = address.to_string();
    let password = Secret::new("fixture-browser-password");
    let auth = AuthState::new(
        Some(&password),
        false,
        false,
        [host.clone(), format!("localhost:{}", address.port())],
    )
    .unwrap();
    let app = app(Arc::clone(&service), auth);
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });

    println!("Manual browser fixture: http://{address}/");
    println!("Dummy web password: fixture-browser-password");
    println!(
        "Mock coordinator: {} (registered worker id: {worker_id})",
        coord.url
    );
    println!(
        "Mock NNTP: 127.0.0.1:{} user=user (dummy password is seeded in memory)",
        nntp.addr.port()
    );
    println!("A 2.5 MB synthetic file is queued; the local origin is rate-limited to 300 KB/s.");
    println!(
        "Open the URL, sign in, complete the setup assistant, and watch the mock transfer. Press Ctrl-C to stop."
    );
    let _ = tokio::signal::ctrl_c().await;
    service.shutdown().await;
    server.abort();
}

/// No anonymous collaborators: without a nick the coordinated worker does not
/// start (and says why), and joined local uploads are not shared.
#[tokio::test]
async fn collaborating_requires_a_nick() {
    let temp = tempfile::tempdir().unwrap();
    let alldebrid = AllDebridMock::start().await;
    let nntp = mock_nntp().await;
    let coord = coordinator().await;
    let (service, _secrets) = service(&temp, &alldebrid, &nntp).await;
    let mut config = service.get_config().await.unwrap();
    assert_eq!(config.nick, None);
    config.coordinator.url = Some(coord.url.clone());
    config.coordinator.enabled = true;
    // saving settings still works without a nick
    service
        .save_config(config.clone(), Some(true))
        .await
        .unwrap();

    service.worker_start().await.unwrap();
    let ov = serde_json::to_value(service.overview().await.unwrap()).unwrap();
    assert_eq!(ov["worker_running"], false);
    assert_eq!(ov["worker_error"], reborn_worker::service::NICK_REQUIRED);

    let file = temp.path().join("movie.mkv");
    std::fs::write(&file, b"data").unwrap();
    let job = reborn_worker::local_upload::LocalJob {
        title: "Movie".into(),
        files: vec![reborn_worker::local_upload::LocalFile {
            path: file,
            name: "Movie.mkv".into(),
            folder: vec![],
            remote: None,
            media_info: None,
        }],
        account: None,
        metadata: None,
        fresh: None,
        remote: None,
    };
    assert_eq!(
        service.upload_local(job).await.unwrap_err(),
        "nick_required"
    );
}

#[tokio::test]
async fn web_api_supports_proxy_config_and_check_network_proxy() {
    let temp = TempDir::new().unwrap();
    let alldebrid = AllDebridMock::start().await;
    let nntp = mock_nntp().await;
    let (service, _secrets) = service(&temp, &alldebrid, &nntp).await;
    let auth = AuthState::new(None, false, false, vec![HOST.into()]).unwrap();
    let mut client = Client::new(app(service, auth));
    client.bootstrap().await;

    // Invalid proxy provider is rejected cleanly.
    let (status, _) = client
        .command("check_network_proxy", json!({ "provider": "usenet" }))
        .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);

    // Embedded credentials in a saved proxy URL are rejected by validation.
    let (status, mut cfg) = client.command("get_config", json!({})).await;
    assert_eq!(status, StatusCode::OK);
    cfg["network"] = json!({
        "enabled": true,
        "alldebrid": { "enabled": true, "url": "socks5h://u:p@10.64.0.1:1080" }
    });
    let (status, _) = client
        .command("save_config", json!({ "config": cfg, "restart": false }))
        .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);

    // Valid proxy configuration saves without restart and overview reports password flags.
    cfg["network"] = json!({
        "enabled": true,
        "alldebrid": { "enabled": true, "url": "socks5h://10.64.0.1:1080", "username": "mullvad" }
    });
    let (status, _) = client
        .command("save_config", json!({ "config": cfg, "restart": false }))
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, ov) = client.command("overview", json!({})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(ov["proxy_passwords_configured"]["alldebrid"], false);
    assert_eq!(ov["proxy_passwords_configured"]["direct"], false);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_web_serves_requests_and_metadata_keys() {
    use super::upload::WebState;
    use reborn_renamer::roots::UploadRoots;

    let temp = tempfile::tempdir().unwrap();
    let ad = AllDebridMock::start().await;
    let nntp = mock_nntp().await;
    let (service, _secrets) = service(&temp, &ad, &nntp).await;
    let auth = AuthState::new(None, false, false, [HOST.to_owned()]).unwrap();
    let state = Arc::new(WebState::new(
        Arc::clone(&service),
        UploadRoots::new(Vec::<std::path::PathBuf>::new()),
    ));
    let mut client = Client::new(super::app_with(state, auth));
    client.bootstrap().await;

    // «Peticiones»: known commands (without a request site they fail, but
    // never as an unknown command or for the shape of what the page sends)
    for (command, args) in [
        ("rq_me", json!({})),
        ("rq_list", json!({"query": {"tmdb": [], "offset": 0}})),
        ("rq_set_status", json!({"id": 1, "status": "in_progress"})),
        ("rq_titles", json!({"query": {"offset": 0}})),
        ("rq_title", json!({"kind": "series", "tmdbId": 82})),
        ("rq_episodes", json!({"tmdbId": 82, "season": 1})),
        (
            "rq_set_status_many",
            json!({"ids": [1, 2], "status": "in_progress"}),
        ),
        // what the page sends when no single episode is picked (a film)
        (
            "rq_set_status_many",
            json!({"ids": [1], "status": "in_progress", "tmdbId": null, "episodes": null}),
        ),
        (
            "rq_set_status_many",
            json!({
                "ids": [], "status": "done", "tmdbId": 82,
                "episodes": [{"season": 1, "episode": 2}],
            }),
        ),
        ("rq_catalog", json!({"q": "blade", "kind": null})),
        ("rq_reports", json!({"query": {"offset": 0}})),
        (
            "rq_report",
            json!({"report": {"untitled": true, "reason": "other", "detail": "x"}}),
        ),
        ("rq_report_vote", json!({"id": 1})),
        (
            "rq_report_status",
            json!({"id": 1, "status": "resolved", "note": "hecho"}),
        ),
    ] {
        let (_, body) = client.command(command, args).await;
        for refused in ["unknown command", "invalid arguments"] {
            assert!(!body.to_string().contains(refused), "{command}: {body}");
        }
    }
    // TMDB/TheTVDB keys: whether each one is saved, for the settings
    let (status, state) = client.command("mr_state", json!({"scope": "upload"})).await;
    assert_eq!(status, StatusCode::OK, "{state}");
    assert_eq!(state["keys"]["tmdb"], false);
}

/// A Stremio addon with one film, one series and one direct source of `video`.
async fn stremio_addon(video: String) -> (String, tokio::task::JoinHandle<()>) {
    use axum::{Json, Router, routing::get};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/clave-privada", listener.local_addr().unwrap());
    let poster = format!("{base}/poster.gif");
    let manifest = json!({
        "id": "demo", "name": "Demo", "types": ["movie", "series"],
        "resources": ["catalog", "meta", "stream"],
        "catalogs": [{"type": "movie", "id": "pelis", "name": "Pelis"}],
    });
    let metas = json!({"metas": [{"id": "tt1", "name": "La Película", "poster": poster}]});
    let videos = json!({"meta": {"videos": [
        {"id": "tt2:1:1", "title": "Piloto", "season": 1, "episode": 1},
    ]}});
    let streams = json!({"streams": [
        {"name": "1080p", "url": video,
         "behaviorHints": {"filename": "Otro.Nombre.mkv"}},
        {"name": "torrent", "infoHash": "abc"},
    ]});
    let json_route = |value: Value| get(move || async move { Json(value) });
    let routes = Router::new()
        .route("/manifest.json", json_route(manifest))
        .route("/catalog/movie/pelis.json", json_route(metas))
        .route("/meta/series/tt2.json", json_route(videos))
        .route("/stream/movie/tt1.json", json_route(streams))
        .route("/poster.gif", get(|| async { b"GIF89a....".to_vec() }));
    let app = Router::new().nest("/clave-privada", routes);
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("{base}/manifest.json"), task)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_web_adds_a_source_from_a_stremio_addon() {
    use super::upload::WebState;
    use reborn_renamer::roots::UploadRoots;

    let temp = tempfile::tempdir().unwrap();
    let ad = AllDebridMock::start().await;
    let nntp = mock_nntp().await;
    let origin = HttpOrigin::start().await;
    let video = origin.add("La.Pelicula.2024.1080p.mkv", FileSpec::new(256 * 1024, 7));
    let (manifest, addon) = stremio_addon(video.clone()).await;
    let (service, _secrets) = service(&temp, &ad, &nntp).await;
    // each router is one run of `reborn web` over the same data folder
    let router = || {
        let auth = AuthState::new(None, false, false, [HOST.to_owned()]).unwrap();
        let roots = UploadRoots::new(Vec::<std::path::PathBuf>::new());
        super::app_with(Arc::new(WebState::new(Arc::clone(&service), roots)), auth)
    };
    let mut client = Client::new(router());

    // only a signed-in session reaches it
    let connect = json!({"manifestUrl": manifest});
    let (status, _) = client.command("up_addon_connect", connect.clone()).await;
    assert_ne!(status, StatusCode::OK);
    client.bootstrap().await;

    let (status, body) = client
        .command(
            "up_addon_connect",
            json!({"manifestUrl": "https://x.example/"}),
        )
        .await;
    assert_ne!(status, StatusCode::OK);
    assert_eq!(body["error"], "addon_url_invalid");
    let (status, connected) = client.command("up_addon_connect", connect).await;
    assert_eq!(status, StatusCode::OK, "{connected}");
    assert_eq!(connected["addon"]["name"], "Demo");
    // the manifest URL may carry keys: never sent back to the browser
    assert!(!connected.to_string().contains("clave-privada"));

    let (status, titles) = client
        .command(
            "up_addon_catalog",
            json!({"kind": "movie", "catalogId": "pelis", "search": null}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{titles}");
    assert_eq!(titles[0]["id"], "tt1");
    assert!(!titles.to_string().contains("clave-privada"));
    let (_, poster) = client
        .command(
            "up_addon_poster",
            json!({"posterId": titles[0]["poster_id"]}),
        )
        .await;
    assert!(
        poster
            .as_str()
            .unwrap()
            .starts_with("data:image/gif;base64,")
    );
    let (status, episodes) = client
        .command("up_addon_episodes", json!({"id": "tt2"}))
        .await;
    assert_eq!(status, StatusCode::OK, "{episodes}");
    assert_eq!(episodes[0]["id"], "tt2:1:1");

    let (status, found) = client
        .command("up_addon_streams", json!({"kind": "movie", "id": "tt1"}))
        .await;
    assert_eq!(status, StatusCode::OK, "{found}");
    assert_eq!(found["unsupported"], 1);
    assert!(!found.to_string().contains(&video));
    let (status, report) = client
        .command(
            "up_add_addon_stream",
            json!({"streamId": found["streams"][0]["id"], "mode": "movies"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    let (_, state) = client.command("mr_state", json!({"scope": "upload"})).await;
    assert_eq!(
        state["items"][0]["original"], "La.Pelicula.2024.1080p.mkv",
        "{state}"
    );
    let (_, body) = client
        .command(
            "up_add_addon_stream",
            json!({"streamId": 999, "mode": "movies"}),
        )
        .await;
    assert_eq!(body["error"], "addon_selection_invalid");

    // without a keyring (Docker) the saved addon survives a restart
    #[cfg(unix)]
    {
        let id = connected["saved"]["id"].clone();
        let mut client = Client::new(router());
        client.bootstrap().await;
        let (_, saved) = client.command("up_addon_list", json!({})).await;
        assert_eq!(saved, json!([{"id": id, "name": "Demo"}]));
        let (status, opened) = client.command("up_addon_open", json!({"id": id})).await;
        assert_eq!(status, StatusCode::OK, "{opened}");
        let (status, _) = client.command("up_addon_remove", json!({"id": id})).await;
        assert_eq!(status, StatusCode::OK);
        let (_, saved) = client.command("up_addon_list", json!({})).await;
        assert_eq!(saved, json!([]));
    }
    addon.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn upload_routes_keep_paths_inside_the_upload_folders() {
    use super::upload::WebState;
    use reborn_renamer::roots::UploadRoots;

    let temp = tempfile::tempdir().unwrap();
    let ad = AllDebridMock::start().await;
    let nntp = mock_nntp().await;
    let (service, _secrets) = service(&temp, &ad, &nntp).await;
    let root = temp.path().join("subir");
    std::fs::create_dir_all(root.join("Pelis")).unwrap();
    std::fs::write(
        root.join("Pelis/La.Pelicula.2024.1080p.mkv"),
        vec![0u8; 4096],
    )
    .unwrap();
    let outside = temp.path().join("fuera");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("Otra.2023.mkv"), vec![0u8; 4096]).unwrap();
    let roots = UploadRoots::new([root.clone()]);
    let real_root = roots.roots()[0].clone();
    let auth = AuthState::new(None, false, false, [HOST.to_owned()]).unwrap();
    let state = Arc::new(WebState::new(Arc::clone(&service), roots));
    let mut client = Client::new(super::app_with(state, auth));
    client.bootstrap().await;

    // the roots, then a folder inside one
    let (status, top) = client.command("fs_browse", json!({})).await;
    assert_eq!(status, StatusCode::OK, "{top}");
    assert_eq!(
        top["entries"][0]["path"],
        json!(real_root.to_string_lossy())
    );
    let (status, pelis) = client
        .command("fs_browse", json!({"path": real_root.join("Pelis")}))
        .await;
    assert_eq!(status, StatusCode::OK, "{pelis}");
    assert_eq!(pelis["entries"][0]["name"], "La.Pelicula.2024.1080p.mkv");
    assert_eq!(pelis["parent"], json!(real_root.to_string_lossy()));

    // nothing outside the upload folders, not even through `..`
    for path in [
        outside.to_string_lossy().into_owned(),
        format!("{}/../fuera", root.display()),
        "/".into(),
    ] {
        let (status, body) = client.command("fs_browse", json!({"path": path})).await;
        assert_ne!(status, StatusCode::OK, "{path}: {body}");
    }
    let (status, body) = client
        .command(
            "mr_scan",
            json!({"paths": [outside.join("Otra.2023.mkv")], "mode": "auto", "scope": "upload"}),
        )
        .await;
    assert_ne!(status, StatusCode::OK);
    assert_eq!(body["error"], "path_outside_upload_folders");
    let (status, body) = client
        .command(
            "up_add_archives",
            json!({"paths": [outside], "mode": "auto"}),
        )
        .await;
    assert_eq!(body["error"], "path_outside_upload_folders", "{status}");

    // the renamer's own tab (which renames files) is not in the web
    let inside = real_root.join("Pelis");
    let (_, body) = client
        .command(
            "mr_scan",
            json!({"paths": [inside], "mode": "auto", "scope": "renamer"}),
        )
        .await;
    assert_eq!(body["error"], "invalid_scope");
    let (status, _) = client.command("mr_rename", json!({"ids": [1]})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // inside a root: added to the «Subir» list
    let (status, state) = client
        .command(
            "mr_scan",
            json!({"paths": [inside], "mode": "auto", "scope": "upload"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{state}");
    assert_eq!(state["items"].as_array().unwrap().len(), 1);
    assert_eq!(state["items"][0]["original"], "La.Pelicula.2024.1080p.mkv");

    // watching it before uploading: a URL with a token, seekable, that a
    // player opens without the session (only a signed-in session gets one)
    let id = state["items"][0]["id"].clone();
    let (status, preview) = client.command("up_preview", json!({"id": id})).await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(preview["kind"], "stream");
    let path = preview["path"].as_str().unwrap().to_owned();
    assert!(
        path.starts_with("/preview/") && path.ends_with(".mkv"),
        "{path}"
    );
    let player = Client::new(client.app.clone());
    let mut request = player.request(Method::GET, &path, None, false);
    request
        .headers_mut()
        .insert("range", "bytes=100-199".parse().unwrap());
    let response = player.app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(response.headers()["content-range"], "bytes 100-199/4096");
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert_eq!(bytes.len(), 100);
    let wrong = format!("/preview/{}/x.mkv", "0".repeat(64));
    let response = player.send(Method::GET, &wrong, None, false).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let (status, _) = player.command("up_preview", json!({"id": id})).await;
    assert_ne!(status, StatusCode::OK);
    let (status, body) = client.command("up_preview", json!({"id": 999})).await;
    assert_eq!(body["error"], "item_not_found", "{status}");

    // an NZB sent from the browser is kept under the data folder with a safe name
    let mut request = client.request(
        Method::POST,
        "/api/up_add_nzb_upload?name=..%2F..%2Fmal.nzb&mode=auto",
        None,
        true,
    );
    *request.body_mut() = Body::from("<nzb>no es un nzb</nzb>");
    let response = client.app.clone().oneshot(request).await.unwrap();
    assert_ne!(response.status(), StatusCode::OK);
    let saved: Vec<_> = walk(&service.data_dir().join("web-nzb"));
    assert_eq!(saved.len(), 1);
    assert!(saved[0].ends_with("mal.nzb"));
    assert!(saved[0].starts_with(service.data_dir().join("web-nzb")));

    // Telegram answers in the web too
    let (status, tg) = client.command("tg_status", json!({})).await;
    assert_eq!(status, StatusCode::OK, "{tg}");
    assert_eq!(tg["linked"], false);
}

fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if e.path().is_dir() {
            out.extend(walk(&e.path()));
        } else {
            out.push(e.path());
        }
    }
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_browser_is_an_origin_over_a_websocket() {
    use super::upload::WebState;
    use futures::{SinkExt, StreamExt};
    use reborn_renamer::roots::UploadRoots;
    use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};

    let temp = tempfile::tempdir().unwrap();
    let ad = AllDebridMock::start().await;
    let nntp = mock_nntp().await;
    let (service, _secrets) = service(&temp, &ad, &nntp).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let host = addr.to_string();
    let auth = AuthState::new(None, false, false, [host.clone(), HOST.to_owned()]).unwrap();
    let state = Arc::new(WebState::new(Arc::clone(&service), UploadRoots::default()));
    let router = super::app_with(state, auth);
    let server = router.clone();
    tokio::spawn(async move {
        axum::serve(
            listener,
            server.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });

    // a session, through the same router
    let session = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/session")
                .header("host", &host)
                .extension(ConnectInfo(addr))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let cookie = session.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let body = to_bytes(session.into_body(), usize::MAX).await.unwrap();
    let csrf = serde_json::from_slice::<Value>(&body).unwrap()["csrf"]
        .as_str()
        .unwrap()
        .to_owned();
    let ws_request = |csrf: &str| {
        let mut r = format!("ws://{host}/api/ws/browser-source?csrf={csrf}")
            .into_client_request()
            .unwrap();
        r.headers_mut().insert("cookie", cookie.parse().unwrap());
        r
    };

    // without the session's CSRF token: refused
    assert!(
        tokio_tungstenite::connect_async(ws_request("wrong"))
            .await
            .is_err()
    );

    // the browser tab: holds one file and serves the ranges asked for
    let data: Arc<Vec<u8>> = Arc::new((0..2_500_000u32).map(|i| (i % 253) as u8).collect());
    let fingerprint = "0123456789abcdef0123456789abcdef";
    let (mut ws, _) = tokio_tungstenite::connect_async(ws_request(&csrf))
        .await
        .unwrap();
    ws.send(Message::Text(
        json!({"type": "files", "fingerprints": [fingerprint]})
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    let served = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = Arc::clone(&served);
    let tab_data = Arc::clone(&data);
    let tab = tokio::spawn(async move {
        while let Some(Ok(msg)) = ws.next().await {
            let Message::Text(t) = msg else { continue };
            let req: Value = serde_json::from_str(&t).unwrap();
            assert_eq!(req["type"], "read");
            let (start, end) = (
                req["start"].as_u64().unwrap() as usize,
                req["end"].as_u64().unwrap() as usize,
            );
            let mut out = req["id"].as_u64().unwrap().to_be_bytes().to_vec();
            out.extend_from_slice(&tab_data[start..end]);
            ws.send(Message::Binary(out.into())).await.unwrap();
            counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    });

    // adding it to «Subir» reads its header through the tab
    let mut client = Client::new(router.clone());
    client.cookie = Some(cookie.clone());
    client.csrf = Some(csrf.clone());
    let file = json!({"name": "La.Pelicula.2024.1080p.mkv", "size": data.len(), "fingerprint": fingerprint});
    let (status, report) = client
        .command("up_add_browser", json!({"files": [file], "mode": "movies"}))
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["added"], 1, "{report}");
    assert_eq!(report["state"]["items"][0]["origin"], "browser");
    assert!(served.load(std::sync::atomic::Ordering::Relaxed) > 0);
    let (_, status_now) = client.command("browser_status", json!({})).await;
    assert_eq!(status_now["connected"], 1);
    assert_eq!(status_now["waiting"], json!([]));

    // invalid fingerprints are refused
    let bad = json!({"name": "x.mkv", "size": 10, "fingerprint": "nope"});
    let (status, body) = client
        .command("up_add_browser", json!({"files": [bad], "mode": "movies"}))
        .await;
    assert_ne!(status, StatusCode::OK);
    assert_eq!(body["error"], "browser_file_invalid");

    // the tab closes: no browser connected
    tab.abort();
    let _ = tab.await;
    for _ in 0..100 {
        let (_, s) = client.command("browser_status", json!({})).await;
        if s["connected"] == 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the closed tab is still counted as connected");
}

/// The web interface once blocked the TMDB posters the desktop app showed.
#[test]
fn the_web_allows_the_same_image_hosts_as_the_desktop_app() {
    fn image_sources(csp: &str) -> Vec<&str> {
        csp.split(';')
            .find_map(|d| d.trim().strip_prefix("img-src "))
            .expect("img-src")
            .split_whitespace()
            .collect()
    }
    let desktop: Value = serde_json::from_str(include_str!(
        "../../../../apps/desktop/src-tauri/tauri.conf.json"
    ))
    .unwrap();
    let desktop = desktop["app"]["security"]["csp"].as_str().unwrap();
    let mut headers = axum::http::HeaderMap::new();
    super::apply_security_headers(&mut headers);
    let web = headers["content-security-policy"].to_str().unwrap();
    assert!(image_sources(web).contains(&"https://image.tmdb.org"));
    assert_eq!(image_sources(web), image_sources(desktop));
    for csp in [web, desktop] {
        assert!(csp.contains("https://nebula.dns.army"));
    }
}

/// A link that has to be saved whole first: the page asks, and what it sends
/// once the user accepts starts the download, which can be cancelled.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_approved_download_starts_and_can_be_cancelled() {
    let temp = tempfile::tempdir().unwrap();
    let ad = AllDebridMock::start().await;
    let nntp = mock_nntp().await;
    let origin = HttpOrigin::start().await;
    let (service, _secrets) = service(&temp, &ad, &nntp).await;
    let mut client = Client::new(router(service));
    client.bootstrap().await;

    let mut spec = FileSpec::new(3_000_000, 29);
    spec.range_support = false;
    spec.throttle_bps = 320_000;
    let link = origin.add("Travel.zip", spec);
    let args = |allow: bool, download: Value| {
        json!({
            "link": link, "mode": "auto", "password": null, "direct": true,
            "allowDownload": allow, "download": download,
        })
    };
    let (_, body) = client
        .command("up_add_link", args(false, Value::Null))
        .await;
    assert_eq!(body["error"], "direct_ranges_required");

    let download = client.command(
        "up_add_link",
        args(true, json!({"id": "descarga-1", "progress": null})),
    );
    let cancel = async {
        for _ in 0..100 {
            let (_, cancelled) = client
                .command(
                    "up_cancel_direct_download",
                    json!({"downloadId": "descarga-1"}),
                )
                .await;
            if cancelled == true {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        false
    };
    let ((_, body), cancelled) = tokio::time::timeout(Duration::from_secs(15), async {
        tokio::join!(download, cancel)
    })
    .await
    .unwrap();
    assert_eq!(body["error"], "download_cancelled");
    assert!(cancelled);
}

/// Doubles of the public title and torrent services.
async fn link_services() -> (
    reborn_renamer::links::Endpoints,
    tokio::task::JoinHandle<()>,
) {
    use axum::{Json, Router, routing::get};

    let pack = "ab".repeat(20);
    let missing = "cd".repeat(20);
    let json_route = |value: Value| get(move || async move { Json(value) });
    let stream = |hash: &str, file: &str, idx: u32| {
        json!({"name": "Torrentio\n1080p", "infoHash": hash, "fileIdx": idx,
               "title": format!("Dark S01 Castellano\n{file}\n👤 5 💾 2 GB")})
    };
    let app = Router::new()
        .route(
            "/cinemeta/catalog/series/top/{search}",
            json_route(json!({"metas": [{"id": "tt5753856", "name": "Dark", "releaseInfo": "2017"}]})),
        )
        .route(
            "/cinemeta/meta/series/tt5753856.json",
            json_route(json!({"meta": {"id": "tt5753856", "name": "Dark", "videos": [
                {"season": 0, "episode": 1, "name": "Extra"},
                {"season": 1, "episode": 2, "name": "Mentiras", "released": "2017-12-01T00:00:00.000Z"},
                {"season": 1, "number": 1, "name": "Secretos"},
            ]}})),
        )
        // the real service answers with an unrelated film for this id
        .route(
            "/cinemeta/meta/movie/tt5753856.json",
            json_route(json!({"meta": {"id": "tt5753856", "name": "Otra"}})),
        )
        .route(
            "/torrentio/language=spanish/stream/series/tt5753856:1:1.json",
            json_route(json!({"streams": [
                stream(&pack, "Dark.S01E01.mkv", 0), stream(&missing, "Dark.S01E01.x265.mkv", 0),
            ]})),
        )
        .route(
            "/torrentio/language=spanish/stream/series/tt5753856:1:2.json",
            json_route(json!({"streams": [stream(&pack, "Dark.S01E02.mkv", 1)]})),
        )
        .route("/posters/tt5753856/img", get(|| async { b"GIF89a....".to_vec() }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let endpoints = reborn_renamer::links::Endpoints {
        cinemeta: format!("{base}/cinemeta"),
        posters: format!("{base}/posters"),
        torrentio: format!("{base}/torrentio"),
        peerflix: format!("{base}/down"),
        nebula: reborn_renamer::links::nebula::Endpoints {
            catalog: format!("{base}/down/"),
            key: format!("{base}/down"),
            archive: format!("{base}/down"),
            signer: "0123456789abcdef".into(),
        },
    };
    (endpoints, task)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_web_finds_links_and_sends_them_to_the_upload_list() {
    use super::upload::WebState;
    use reborn_renamer::links::LinksState;
    use reborn_renamer::roots::UploadRoots;
    use reborn_testkit::alldebrid_mock::MockMagnet;

    let temp = tempfile::tempdir().unwrap();
    let ad = AllDebridMock::start().await;
    let nntp = mock_nntp().await;
    let origin = HttpOrigin::start().await;
    let file = |n: u32| {
        let name = format!("Dark.S01E0{n}.mkv");
        let link = format!("https://alldebrid.com/f/e{n}");
        let url = origin.add(&name, FileSpec::new(100_000, u64::from(n)));
        ad.add_link(
            &link,
            MockLink {
                filename: name.clone(),
                size: 100_000,
                download_urls: vec![url],
                delayed_polls: 0,
                error: None,
            },
        );
        json!({"n": name, "s": 100_000, "l": link})
    };
    let magnet = |id, hash: &str, status_code, files| MockMagnet {
        id,
        hash: hash.repeat(20),
        name: "Dark S01".into(),
        size: 300_000,
        status_code,
        files,
    };
    ad.add_magnet(magnet(1, "ab", 4, json!([file(1), file(2), file(3)])));
    ad.add_magnet(magnet(2, "cd", 1, json!([])));

    let (service, _secrets) = service(&temp, &ad, &nntp).await;
    let (endpoints, services) = link_services().await;
    let mut state = WebState::new(service, UploadRoots::new(Vec::<std::path::PathBuf>::new()));
    state.links = LinksState::new(endpoints);
    let auth = AuthState::new(None, false, false, [HOST.to_owned()]).unwrap();
    let mut client = Client::new(super::app_with(Arc::new(state), auth));
    let search = json!({"query": "dark", "kind": "series"});
    let (status, _) = client.command("lk_search", search.clone()).await;
    assert_ne!(status, StatusCode::OK, "only for a signed-in session");
    client.bootstrap().await;

    let (status, titles) = client.command("lk_search", search).await;
    assert_eq!(status, StatusCode::OK, "{titles}");
    assert_eq!(titles[0]["id"], "tt5753856");
    let address = json!({"query": "https://www.imdb.com/title/tt5753856/", "kind": "movie"});
    let (_, by_id) = client.command("lk_search", address).await;
    assert_eq!(by_id[0]["name"], "Dark");
    assert_eq!(by_id[0]["kind"], "series");
    let id = json!({"id": "tt5753856", "kind": "series"});
    let (status, sheet) = client.command("lk_title", id).await;
    assert_eq!(status, StatusCode::OK, "{sheet}");
    assert_eq!(sheet["seasons"][0]["season"], 1);
    assert_eq!(sheet["seasons"][0]["episodes"][1]["date"], "2017-12-01");
    assert_eq!(sheet["seasons"][1]["season"], 0, "specials last");
    let (_, poster) = client
        .command("lk_poster", json!({"id": "tt5753856"}))
        .await;
    assert!(poster.as_str().unwrap().starts_with("data:image/gif"));

    let mut ids = Vec::new();
    for episode in [1, 2] {
        let query = json!({"query": {
            "id": "tt5753856", "kind": "series", "season": 1, "episode": episode,
            // TMDB begins its second season with the second episode
            "tmdb": [[episode, 1]],
            "providers": ["torrentio", "peerflix", "addons"],
        }});
        let (status, found) = client.command("lk_versions", query).await;
        assert_eq!(status, StatusCode::OK, "{found}");
        assert_eq!(found["failed"], json!(["Peerflix"]));
        assert!(!found.to_string().contains("abab"), "no hashes: {found}");
        ids.extend(found["versions"].as_array().unwrap().iter().map(|v| {
            assert_eq!(v["audio"], json!(["cast"]));
            v["id"].as_u64().unwrap()
        }));
    }
    assert_eq!(ids.len(), 3);
    let (status, ready) = client.command("lk_check", json!({"ids": ids})).await;
    assert_eq!(status, StatusCode::OK, "{ready}");
    let ready: Vec<u64> = ids
        .iter()
        .copied()
        .filter(|id| ready[id.to_string()] == true)
        .collect();
    assert_eq!(ready.len(), 2);
    let mut removed = ad.state.deleted_magnets.lock().unwrap().clone();
    removed.sort_unstable();
    assert_eq!(removed, [1, 2], "nothing stays in the account");

    // both episodes come from one pack; its third one is not touched
    let send = json!({"ids": ready, "kind": "series", "tmdbId": 70523});
    let (status, report) = client.command("lk_send", send).await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["added"], 2, "{report}");
    assert_eq!(report["failed"], json!([]));
    assert_eq!(ad.unlock_count("https://alldebrid.com/f/e3"), 0);
    let (_, list) = client.command("mr_state", json!({"scope": "upload"})).await;
    let mut names: Vec<_> = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["original"].as_str().unwrap().to_owned())
        .collect();
    names.sort();
    assert_eq!(names, ["Dark.S01E01.mkv", "Dark.S01E02.mkv"]);
    assert_eq!(report["unsure"], 0);
    for item in list["items"].as_array().unwrap() {
        let season = if item["original"] == "Dark.S01E02.mkv" {
            2
        } else {
            1
        };
        assert_eq!(item["season"], season, "{item}");
        assert_eq!(item["episodes"], json!([1]), "{item}");
    }

    // an address to play it elsewhere, and the magnet of each version
    let (status, direct) = client.command("lk_direct", json!({"id": ready[0]})).await;
    assert_eq!(status, StatusCode::OK, "{direct}");
    assert_eq!(direct["name"], "Dark.S01E01.mkv");
    assert_eq!(direct["size"], 100_000);
    assert!(
        direct["url"]
            .as_str()
            .unwrap()
            .starts_with("http://127.0.0.1")
    );
    let missing = ids.iter().find(|id| !ready.contains(id)).unwrap();
    let (_, body) = client.command("lk_direct", json!({"id": missing})).await;
    assert_eq!(body["error"], "links_not_cached");
    let (_, magnets) = client.command("lk_magnets", json!({"ids": ready})).await;
    let magnet = magnets[ready[0].to_string()].as_str().unwrap();
    assert_eq!(
        magnet,
        format!("magnet:?xt=urn:btih:{}&dn=Dark.S01E01.mkv", "ab".repeat(20))
    );

    // without its catalog Nebula says so, and only 1fichier is taken from it
    let query = json!({"query": {"id": "tt5753856", "kind": "series", "season": 1, "episode": 1,
        "tmdb_id": 70523, "tmdb": [[1, 1]], "providers": ["nebula"]}});
    let (_, found) = client.command("lk_versions", query).await;
    assert_eq!(found, json!({"versions": [], "failed": ["Nebula"]}));
    let (_, status) = client.command("lk_nebula", json!({})).await;
    assert_eq!(status["ready"], false);
    let other = json!({"reference": "abcd", "url": "https://example.com/?abc"});
    let (_, body) = client.command("lk_nebula_resolved", other).await;
    assert_eq!(body["error"], "links_nebula_answer");

    let (_, body) = client
        .command("lk_send", json!({"ids": [999], "kind": "movie"}))
        .await;
    assert_eq!(body["error"], "links_version_gone");
    // with everything down, each source is named and nothing breaks; the ones
    // that go on failing are left alone
    services.abort();
    let _ = services.await;
    let mut last = Value::Null;
    for _ in 0..4 {
        let query = json!({"query": {"id": "tt5753856", "kind": "series", "season": 1, "episode": 1,
            "tmdb_id": 70523, "tmdb": [[1, 1]],
            "providers": ["torrentio", "peerflix", "addons", "nebula"]}});
        let (status, found) = client.command("lk_versions", query).await;
        assert_eq!(status, StatusCode::OK, "{found}");
        assert_eq!(found["versions"], json!([]));
        last = found["failed"].clone();
    }
    assert_eq!(
        last,
        json!(["Torrentio:resting", "Peerflix:resting", "Nebula"])
    );
    let search = json!({"query": "dark", "kind": "series"});
    let (_, body) = client.command("lk_search", search).await;
    assert_eq!(body["error"], "links_titles_down");
    let (status, _) = client.command("overview", json!({})).await;
    assert_eq!(status, StatusCode::OK, "the rest of Reborn does not notice");
}

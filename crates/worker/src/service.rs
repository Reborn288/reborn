//! Local worker controls shared by the desktop and browser interfaces.

use crate::after::{AfterNotice, AfterStop};
use crate::config::{Paths, SourceKind, UsenetProfile};
use crate::local_remote::RemoteListing;
use crate::local_upload::{LocalJob, LocalPublicationStatus, LocalUploadView, LocalUploads};
use crate::power::{AfterAction, AfterPlan, ScheduledStop};
use crate::requests::{
    BulkOutcome, CatalogResults, NewReport, ReportOutcome, ReportPage, ReportQuery, RequestPage,
    RequestQuery, RequestsClient, RequestsMe, SeasonEpisode, SeasonEpisodes, TitleDetail,
    TitlePage, TitleQuery,
};
use crate::runner::{self, RunObserver, WorkerContext};
use crate::secrets::{LayeredStore, SecretStore, names};
use crate::staged_copies::CopyCleaner;
use crate::{WorkerConfig, coordinated};
use reborn_core::Secret;
use reborn_transfer::ProgressSnapshot;
use serde::Serialize;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::sync::{Mutex, RwLock};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

pub type Res<T> = Result<T, String>;

const DEFAULT_COORDINATOR: Option<&str> = option_env!("REBORN_DEFAULT_COORDINATOR");

pub struct LocalService {
    paths: Paths,
    secrets: Arc<LayeredStore>,
    web: bool,
    ctx: Arc<RwLock<Arc<WorkerContext>>>,
    operations: Mutex<Lifecycle>,
    worker_observer: Arc<Mutex<Option<Arc<RunObserver>>>>,
    worker_error: Arc<Mutex<Option<String>>>,
    worker_loop_running: Arc<AtomicBool>,
    worker_parked: Arc<AtomicBool>,
    updater: Arc<reborn_updater::Updater>,
    updater_stop: CancellationToken,
    local_uploads: Arc<LocalUploads>,
    copies: Arc<CopyCleaner>,
    after: Arc<AfterStop>,
}

#[derive(Default)]
struct Lifecycle {
    worker: Option<RunningWorker>,
    updater_started: bool,
    closed: bool,
}

struct RunningWorker {
    stop: CancellationToken,
    task: JoinHandle<()>,
    client: Arc<coordinated::CoordinatorClient>,
}

impl Lifecycle {
    fn running(&self) -> bool {
        self.worker
            .as_ref()
            .is_some_and(|w| !w.task.is_finished() && !w.stop.is_cancelled())
    }

    async fn stop(&mut self) {
        if let Some(worker) = &mut self.worker {
            worker.stop.cancel();
            // Keep the handle in place while awaiting so a cancelled caller
            // cannot leave a previous loop running behind a subsequent start.
            let _ = (&mut worker.task).await;
        }
        self.worker = None;
    }
}

fn err(e: impl std::fmt::Display) -> String {
    reborn_core::redact(&e.to_string())
}

impl LocalService {
    pub fn new() -> Res<Self> {
        Self::open(false, true)
    }

    pub fn web() -> Res<Self> {
        Self::open(true, false)
    }

    pub fn web_with_poweroff(allow_poweroff: bool) -> Res<Self> {
        Self::open(true, allow_poweroff)
    }

    /// `reborn upload` and `reborn telegram`: like the web interface, with a
    /// queue file of its own (a web interface may be running at the same time).
    pub fn cli() -> Res<Self> {
        let (ctx, secrets) = Self::context(true)?;
        Self::from_context_with_queue_and_poweroff(
            ctx,
            secrets,
            true,
            "local_uploads-cli.json",
            false,
        )
    }

    fn open(web: bool, can_poweroff: bool) -> Res<Self> {
        let (ctx, secrets) = Self::context(web)?;
        Self::from_context_with_poweroff(ctx, secrets, web, can_poweroff)
    }

    fn context(web: bool) -> Res<(WorkerContext, Arc<LayeredStore>)> {
        let paths = Paths::resolve().map_err(err)?;
        let config = WorkerConfig::load(&paths.config_file).map_err(err)?;
        let secrets = Arc::new(if web {
            LayeredStore::system()
        } else {
            LayeredStore::desktop()
        });
        let ctx = WorkerContext::open(paths, config, secrets.clone()).map_err(err)?;
        Ok((ctx, secrets))
    }

    /// Constructs the service with an existing context, including its provider overrides.
    pub fn from_context(ctx: WorkerContext, secrets: Arc<LayeredStore>, web: bool) -> Res<Self> {
        Self::from_context_with_poweroff(ctx, secrets, web, !web)
    }

    /// Constructs the service with an explicit `can_poweroff` policy.
    pub fn from_context_with_poweroff(
        ctx: WorkerContext,
        secrets: Arc<LayeredStore>,
        web: bool,
        can_poweroff: bool,
    ) -> Res<Self> {
        // The web interface keeps its own queue file: the desktop app may
        // share the data folder on the same computer.
        let queue = if web {
            "local_uploads-web.json"
        } else {
            "local_uploads.json"
        };
        Self::from_context_with_queue_and_poweroff(ctx, secrets, web, queue, can_poweroff)
    }

    /// As [`Self::from_context`], keeping the «Subir» queue in `queue` (a
    /// file name inside the data folder).
    pub fn from_context_with_queue(
        ctx: WorkerContext,
        secrets: Arc<LayeredStore>,
        web: bool,
        queue: &str,
    ) -> Res<Self> {
        Self::from_context_with_queue_and_poweroff(ctx, secrets, web, queue, !web)
    }

    fn from_context_with_queue_and_poweroff(
        ctx: WorkerContext,
        secrets: Arc<LayeredStore>,
        web: bool,
        queue: &str,
        can_poweroff: bool,
    ) -> Res<Self> {
        if web && let Some(url) = &ctx.config.coordinator.url {
            coordinator_url(url)?;
        }
        ctx.status.want_nick(ctx.config.nick.clone());
        let component = if web {
            reborn_updater::Component::Cli
        } else {
            reborn_updater::Component::Desktop
        };
        let updater = Arc::new(
            reborn_updater::Updater::new(reborn_updater::UpdaterConfig::for_component(
                component,
                crate::status::APP_VERSION,
                ctx.config.auto_update,
            ))
            .map_err(err)?,
        );
        let local_uploads =
            Arc::new(LocalUploads::open(ctx.paths.data_dir.join(queue)).map_err(err)?);
        let paths = ctx.paths.clone();
        let copies = CopyCleaner::new(paths.data_dir.clone(), Arc::clone(&local_uploads));
        let ctx_lock = Arc::new(RwLock::new(Arc::new(ctx)));
        let worker_observer: Arc<Mutex<Option<Arc<RunObserver>>>> = Arc::default();
        let worker_loop_running = Arc::new(AtomicBool::new(false));
        // Next to the queue, and like it one per kind of client.
        let stop_file = |name: &str| paths.data_dir.join(queue.replace("local_uploads", name));
        let after = AfterStop::new(
            can_poweroff,
            Arc::clone(&ctx_lock),
            Arc::clone(&worker_observer),
            Arc::clone(&worker_loop_running),
            Arc::clone(&local_uploads),
            stop_file("scheduled_stop"),
            stop_file("paused_by_poweroff"),
        );

        Ok(Self {
            paths,
            secrets,
            web,
            ctx: ctx_lock,
            operations: Mutex::default(),
            worker_observer,
            worker_error: Arc::default(),
            worker_loop_running,
            worker_parked: Arc::new(AtomicBool::new(false)),
            updater,
            updater_stop: CancellationToken::new(),
            local_uploads,
            copies,
            after,
        })
    }

    /// Overrides the host poweroff command and countdown delay (for tests).
    pub fn set_poweroff_hook(
        &self,
        delay: Duration,
        hook: impl Fn() -> Result<(), String> + Send + Sync + 'static,
    ) {
        self.after.set_hook(delay, Arc::new(hook));
    }

    pub fn secrets(&self) -> Arc<LayeredStore> {
        Arc::clone(&self.secrets)
    }

    pub fn data_dir(&self) -> &std::path::Path {
        &self.paths.data_dir
    }

    /// Removes the copies of «Subir» nothing needs. Whoever shows a list of
    /// files to upload has to register it ([`CopyCleaner::watch_list`]).
    pub fn copies(&self) -> Arc<CopyCleaner> {
        Arc::clone(&self.copies)
    }

    pub async fn auto_start(&self) -> Res<()> {
        let mut lifecycle = self.operations.lock().await;
        if lifecycle.closed {
            return Err("worker service is shutting down".into());
        }
        if !lifecycle.updater_started && !lifecycle.closed {
            lifecycle.updater_started = true;
            let loop_running = Arc::clone(&self.worker_loop_running);
            let parked = Arc::clone(&self.worker_parked);
            let local_uploads = Arc::clone(&self.local_uploads);
            let after = Arc::clone(&self.after);
            // Restart only when neither the coordinator jobs nor the uploads
            // of «Subir» have work in progress, so nobody loses progress, nor
            // a stop about to happen.
            self.updater.spawn_auto_loop(
                move || {
                    (!loop_running.load(Ordering::Acquire) || parked.load(Ordering::Acquire))
                        && local_uploads.is_idle()
                        && !after.blocks_restart()
                },
                self.updater_stop.clone(),
            );
        }
        self.after.restore().await;
        let ctx = self.ctx.read().await.clone();
        // Local uploads do not depend on coordinator readiness or its pull loop.
        self.local_uploads.resume_pending(ctx.clone());
        if self.readiness(&ctx)?.complete() {
            self.start_worker(&mut lifecycle, ctx).await?;
        }
        Ok(())
    }

    /// Before the program ends at once: a copy cannot be resumed, and leaving it
    /// to its lease would spend one of its attempts.
    pub async fn give_back_copy(&self) {
        let slot = Arc::clone(&self.ctx.read().await.copy_slot);
        slot.give_back().await;
    }

    pub async fn shutdown(&self) {
        let mut lifecycle = self.operations.lock().await;
        lifecycle.closed = true;
        self.after.close();
        self.local_uploads.preserve_for_restart();
        let _ = self
            .local_uploads
            .wait_stopped(std::time::Duration::from_secs(2))
            .await;
        self.updater_stop.cancel();
        lifecycle.stop().await;
    }

    /// Queues an upload of local files («Subir» tab). Needs only a Usenet
    /// upload account: no origin, and the worker loop need not be running.
    pub async fn upload_local(&self, job: LocalJob) -> Res<String> {
        let lifecycle = self.operations.lock().await;
        if lifecycle.closed {
            return Err("worker service is shutting down".into());
        }
        self.after.new_work().await;
        let ctx = self.ctx.read().await.clone();
        // Joined uploads are shared with the coordinator: never anonymously.
        let settings = &ctx.config.coordinator;
        if settings.enabled && settings.url.is_some() && ctx.config.nick.is_none() {
            return Err("nick_required".into());
        }
        self.local_uploads.start(ctx, job).map_err(err)
    }

    /// Queues the finished upload `id` again from scratch («Subir de nuevo
    /// desde cero»): new articles, without reusing its checkpoints.
    pub async fn upload_local_fresh(&self, id: &str) -> Res<String> {
        let job = self.local_uploads.fresh_job(id).map_err(err)?;
        self.upload_local(job).await
    }

    async fn requests_client(&self) -> Res<RequestsClient> {
        let ctx = self.ctx.read().await.clone();
        RequestsClient::for_context(&ctx).map_err(err)
    }

    /// Who the request site says this worker is (its nick).
    pub async fn requests_me(&self) -> Res<RequestsMe> {
        self.requests_client().await?.me().await.map_err(err)
    }

    /// Requests on the request site.
    pub async fn requests_list(&self, query: RequestQuery) -> Res<RequestPage> {
        self.requests_client()
            .await?
            .list(&query)
            .await
            .map_err(err)
    }

    /// Requests on the request site, grouped by title.
    pub async fn requests_titles(&self, query: TitleQuery) -> Res<TitlePage> {
        self.requests_client()
            .await?
            .titles(&query)
            .await
            .map_err(err)
    }

    /// One title on the request site, with TMDB's sheet.
    pub async fn requests_title(&self, kind: &str, tmdb_id: u64) -> Res<TitleDetail> {
        self.requests_client()
            .await?
            .title(kind, tmdb_id)
            .await
            .map_err(err)
    }

    /// A season's episodes and which Reborn has.
    pub async fn requests_episodes(&self, tmdb_id: u64, season: u32) -> Res<SeasonEpisodes> {
        self.requests_client()
            .await?
            .episodes(tmdb_id, season)
            .await
            .map_err(err)
    }

    /// Takes, lets go (`pending`), finishes or sends to «Revisar id»
    /// (`check_id`: Reborn has it under another id) several requests at once.
    /// `episodes` are single episodes of series `tmdb_id` asked for whole.
    pub async fn requests_set_status_many(
        &self,
        ids: Vec<u64>,
        status: &str,
        tmdb_id: Option<u64>,
        episodes: Vec<SeasonEpisode>,
    ) -> Res<BulkOutcome> {
        if !matches!(status, "in_progress" | "pending" | "done" | "check_id") {
            return Err("requests_forbidden".into());
        }
        let episodes = if tmdb_id.is_some() {
            episodes
        } else {
            Vec::new()
        };
        if ids.is_empty() && episodes.is_empty() {
            return Ok(BulkOutcome::default());
        }
        self.requests_client()
            .await?
            .set_status_many(&ids, status, tmdb_id, &episodes)
            .await
            .map_err(err)
    }

    /// Takes a request («En curso»), lets it go (`pending`) or marks it done.
    pub async fn requests_set_status(&self, id: u64, status: &str) -> Res<()> {
        if !matches!(status, "in_progress" | "pending" | "done") {
            return Err("requests_forbidden".into());
        }
        self.requests_client()
            .await?
            .set_status(id, status)
            .await
            .map_err(err)
    }

    /// Searches Reborn's catalog through the request site (for a report).
    pub async fn requests_catalog(&self, q: &str, kind: Option<&str>) -> Res<CatalogResults> {
        self.requests_client()
            .await?
            .catalog(q, kind)
            .await
            .map_err(err)
    }

    /// Reports on the request site.
    pub async fn requests_reports(&self, query: ReportQuery) -> Res<ReportPage> {
        self.requests_client()
            .await?
            .reports(&query)
            .await
            .map_err(err)
    }

    /// Sends a report (a version from the catalog, or one with no title).
    pub async fn requests_report(&self, report: NewReport) -> Res<ReportOutcome> {
        self.requests_client()
            .await?
            .report(&report)
            .await
            .map_err(err)
    }

    /// «A mí también» on a report.
    pub async fn requests_report_vote(&self, id: u64) -> Res<ReportOutcome> {
        self.requests_client()
            .await?
            .vote_report(id)
            .await
            .map_err(err)
    }

    /// Reviews (`in_review`), lets go (`open`), resolves or dismisses a report.
    pub async fn requests_report_status(
        &self,
        id: u64,
        status: &str,
        note: Option<String>,
    ) -> Res<()> {
        if !matches!(status, "open" | "in_review" | "resolved" | "dismissed") {
            return Err("requests_forbidden".into());
        }
        self.requests_client()
            .await?
            .set_report_status(id, status, note.as_deref())
            .await
            .map_err(err)
    }

    pub fn local_uploads(&self) -> Vec<LocalUploadView> {
        self.local_uploads.list()
    }

    pub async fn retry_local_publication(&self, id: &str) -> Res<LocalPublicationStatus> {
        let ctx = {
            let lifecycle = self.operations.lock().await;
            if lifecycle.closed {
                return Err("worker service is shutting down".into());
            }
            self.ctx.read().await.clone()
        };
        self.local_uploads
            .retry_publication(ctx, id)
            .await
            .map_err(err)
    }

    pub async fn uploader_catalog_versions(
        &self,
        request: reborn_protocol::CatalogVersionsRequest,
    ) -> Res<Option<reborn_protocol::CatalogVersionsResponse>> {
        self.uploader_query("catalog-versions", &request).await
    }

    pub async fn uploader_publication_status(
        &self,
        request: reborn_protocol::LocalPublicationStatusRequest,
    ) -> Res<Option<reborn_protocol::LocalPublicationStatusResponse>> {
        self.uploader_query("local-publication-status", &request)
            .await
    }

    async fn uploader_query<B: serde::Serialize, R: serde::de::DeserializeOwned>(
        &self,
        route: &str,
        request: &B,
    ) -> Res<Option<R>> {
        self.uploader_query_within(route, request, std::time::Duration::from_secs(8))
            .await
    }

    async fn uploader_query_within<B: serde::Serialize, R: serde::de::DeserializeOwned>(
        &self,
        route: &str,
        request: &B,
        timeout: std::time::Duration,
    ) -> Res<Option<R>> {
        let ctx = self.ctx.read().await.clone();
        if !ctx.config.coordinator.enabled {
            return Ok(None);
        }
        coordinated::client_for(&ctx)
            .map_err(err)?
            .uploader_query_within(route, request, timeout)
            .await
            .map_err(|e| match e {
                // Codes the app shows with its own text.
                coordinated::CoordError::Http(code) if code.starts_with("preview_") => code,
                e => err(e),
            })
    }

    /// One page of the catalogue tab; `None` when the coordinator has no
    /// catalogue tab (older) or this worker is not joined.
    pub async fn uploader_catalog_browse(
        &self,
        request: reborn_protocol::CatalogBrowseRequest,
    ) -> Res<Option<reborn_protocol::CatalogBrowseResponse>> {
        self.uploader_query_within(
            "catalog-browse",
            &request,
            std::time::Duration::from_secs(30),
        )
        .await
    }

    pub async fn uploader_catalog_facets(
        &self,
    ) -> Res<Option<reborn_protocol::CatalogFacetsResponse>> {
        self.uploader_query_within(
            "catalog-facets",
            &reborn_protocol::CatalogFacetsRequest::default(),
            std::time::Duration::from_secs(30),
        )
        .await
    }

    pub async fn uploader_catalog_title_versions(
        &self,
        request: reborn_protocol::CatalogTitleVersionsRequest,
    ) -> Res<Option<reborn_protocol::CatalogTitleVersionsResponse>> {
        self.uploader_query_within(
            "catalog-title-versions",
            &request,
            std::time::Duration::from_secs(30),
        )
        .await
    }

    /// Opens the main video of a catalogue version to watch it: its NZB
    /// comes from the coordinator and is read with the download account.
    /// Returns the source, its size and a name for the player.
    pub async fn open_catalog_preview(
        &self,
        preview: &str,
    ) -> Res<(
        std::sync::Arc<dyn reborn_providers::ByteSource>,
        u64,
        String,
    )> {
        let response = self.fetch_catalog_nzb(preview).await?;
        let ctx = self.ctx.read().await.clone();
        ctx.open_catalog_preview(&response.nzb_xml, &response.name)
            .await
            .map_err(err)
    }

    /// Gets the version's NZB and a safe filename for saving it locally.
    pub async fn download_catalog_nzb(
        &self,
        preview: &str,
    ) -> Res<reborn_protocol::CatalogPreviewResponse> {
        let mut response = self.fetch_catalog_nzb(preview).await?;
        let name = reborn_transfer::naming::sanitize_file_name(&response.name);
        response.name = if name.is_empty() {
            "reborn.nzb".into()
        } else if name.to_ascii_lowercase().ends_with(".nzb") {
            name
        } else {
            format!("{name}.nzb")
        };
        Ok(response)
    }

    async fn fetch_catalog_nzb(
        &self,
        preview: &str,
    ) -> Res<reborn_protocol::CatalogPreviewResponse> {
        self.uploader_query_within(
            "catalog-preview",
            &reborn_protocol::CatalogPreviewRequest {
                preview: preview.to_string(),
            },
            std::time::Duration::from_secs(60),
        )
        .await?
        .ok_or_else(|| "catalog_unsupported".to_string())
    }

    pub async fn stremio_client(&self) -> Res<crate::stremio::Client> {
        let ctx = self.ctx.read().await.clone();
        let proxy = ctx
            .proxy_for(crate::config::ProxyProvider::Direct)
            .map_err(|_| crate::stremio::AddonError::Unavailable.to_string())?;
        crate::stremio::Client::new(ctx.overrides.policy, proxy.as_ref())
            .map_err(|error| error.to_string())
    }

    /// Videos and subtitles of an AllDebrid link for «Subir» (headers read
    /// in streaming; nothing is downloaded to disk). `password` opens its
    /// encrypted archives.
    pub async fn list_remote_link(&self, link: &str, password: Option<&str>) -> Res<RemoteListing> {
        let ctx = self.ctx.read().await.clone();
        ctx.list_remote_link(link, password).await.map_err(err)
    }

    /// As [`Self::list_remote_link`], only the videos `wanted` accepts.
    pub async fn list_remote_link_only(
        &self,
        link: &str,
        wanted: &crate::local_remote::NameFilter<'_>,
    ) -> Res<RemoteListing> {
        let ctx = self.ctx.read().await.clone();
        ctx.list_remote_link_only(link, wanted).await.map_err(err)
    }

    /// Which torrents (info hashes) AllDebrid already has, so that they can
    /// be downloaded at once. See [`crate::magnet_cache`].
    pub async fn magnets_cached(
        &self,
        hashes: &[String],
    ) -> Res<std::collections::BTreeMap<String, bool>> {
        let ctx = self.ctx.read().await.clone();
        if ctx.account_suspended() {
            return Err("alldebrid_suspended".into());
        }
        let provider = ctx.alldebrid().map_err(err)?;
        let hashes = hashes.to_vec();
        // goes on even if who asked leaves (the web page is closed): what was
        // added to the account has to be removed
        let task =
            tokio::spawn(
                async move { crate::magnet_cache::check(provider.client(), &hashes).await },
            );
        task.await.map_err(err)?.map_err(err)
    }

    /// Where AllDebrid serves the file of one of its links.
    pub async fn alldebrid_url(&self, link: &str) -> Res<String> {
        let ctx = self.ctx.read().await.clone();
        if ctx.account_suspended() {
            return Err("alldebrid_suspended".into());
        }
        let provider = ctx.alldebrid().map_err(err)?;
        let (url, _) = provider
            .client()
            .download_url(link)
            .await
            .map_err(|e| err(crate::WorkerError::Source(e)))?;
        Ok(url.expose().to_owned())
    }

    /// An HTTP client for public downloads, with the proxy of direct links.
    pub async fn public_http(&self) -> Res<reqwest::Client> {
        let ctx = self.ctx.read().await.clone();
        let proxy = ctx
            .proxy_for(crate::config::ProxyProvider::Direct)
            .map_err(err)?;
        reborn_providers::net_guard::guarded_client_with_proxy(
            ctx.overrides.policy,
            reborn_providers::http::USER_AGENT,
            proxy.as_ref(),
        )
        .map_err(err)
    }

    pub async fn list_remote_link_controlled(
        &self,
        link: &str,
        password: Option<&str>,
        allow_download: bool,
        control: &crate::local_remote::DirectDownloadControl,
    ) -> Res<(Vec<RemoteListing>, Option<std::path::PathBuf>)> {
        let ctx = self.ctx.read().await.clone();
        ctx.list_remote_link_controlled(link, password, allow_download, control)
            .await
            .map_err(err)
    }

    /// Videos and subtitles streamed directly from a download URL.
    pub async fn list_remote_direct(
        &self,
        links: &str,
        password: Option<&str>,
    ) -> Res<RemoteListing> {
        let ctx = self.ctx.read().await.clone();
        ctx.list_remote_direct(links, password).await.map_err(err)
    }

    /// Direct links with optional full downloads of archive volumes approved
    /// by the user. The returned folder contains the completed volumes.
    pub async fn list_remote_direct_with_fallback(
        &self,
        links: &str,
        password: Option<&str>,
        allow_download: bool,
    ) -> Res<(Vec<RemoteListing>, Option<std::path::PathBuf>)> {
        let ctx = self.ctx.read().await.clone();
        ctx.list_remote_direct_with_fallback(links, password, allow_download)
            .await
            .map_err(err)
    }

    pub async fn list_remote_direct_controlled(
        &self,
        links: &str,
        password: Option<&str>,
        allow_download: bool,
        control: &crate::local_remote::DirectDownloadControl,
    ) -> Res<(Vec<RemoteListing>, Option<std::path::PathBuf>)> {
        let ctx = self.ctx.read().await.clone();
        ctx.list_remote_direct_controlled(links, password, allow_download, control)
            .await
            .map_err(err)
    }

    /// Videos and subtitles inside the archives (`.rar` sets, `.001`
    /// splits) under files or folders of this computer, for «Subir».
    pub async fn list_disk_archives(
        &self,
        paths: &[std::path::PathBuf],
        password: Option<&str>,
    ) -> Res<Vec<RemoteListing>> {
        let ctx = self.ctx.read().await.clone();
        ctx.list_disk_archives(paths, password).await.map_err(err)
    }

    /// One file of a remote origin, opened to watch it before uploading.
    pub async fn open_preview(
        &self,
        origin: &crate::local_remote::RemoteOrigin,
        file: &crate::local_remote::RemoteFileRef,
    ) -> Res<std::sync::Arc<dyn reborn_providers::ByteSource>> {
        let ctx = self.ctx.read().await.clone();
        ctx.open_preview(origin, file).await.map_err(err)
    }

    /// Videos and subtitles of an NZB file on this computer for «Subir».
    pub async fn list_remote_nzb(&self, path: &std::path::Path) -> Res<RemoteListing> {
        let ctx = self.ctx.read().await.clone();
        ctx.list_remote_nzb(path).await.map_err(err)
    }

    /// Telegram files chosen in a search, for «Subir».
    pub async fn list_remote_telegram(
        &self,
        files: Vec<reborn_provider_telegram::TgFileRef>,
        password: Option<&str>,
    ) -> Res<RemoteListing> {
        let ctx = self.ctx.read().await.clone();
        ctx.list_remote_telegram(files, password).await.map_err(err)
    }

    /// Lists files chosen in the browser of the web interface («Subir»).
    pub async fn list_remote_browser(
        &self,
        files: Vec<crate::browser_source::BrowserFileRef>,
        password: Option<&str>,
    ) -> Res<RemoteListing> {
        let ctx = self.ctx.read().await.clone();
        ctx.list_remote_browser(files, password).await.map_err(err)
    }

    /// The browsers connected as an origin and the reads waiting on them.
    pub async fn browser_hub(&self) -> Arc<crate::browser_source::BrowserHub> {
        Arc::clone(&self.ctx.read().await.browser)
    }

    pub async fn telegram_status(&self) -> Res<crate::telegram::TelegramStatus> {
        let ctx = self.ctx.read().await.clone();
        Ok(ctx.telegram_status().await)
    }

    /// Saves the `api_id`/`api_hash` of my.telegram.org (Ajustes).
    pub async fn telegram_set_api(&self, api_id: i32, api_hash: String) -> Res<()> {
        let ctx = self.ctx.read().await.clone();
        ctx.telegram_set_api(api_id, &api_hash).await.map_err(err)
    }

    /// Unlinks the account and forgets the API values.
    pub async fn telegram_forget(&self) -> Res<()> {
        let ctx = self.ctx.read().await.clone();
        ctx.telegram_forget_api().await.map_err(err)
    }

    /// Starts or continues (poll it) the QR login.
    pub async fn telegram_login_qr(&self) -> Res<crate::telegram::TelegramLogin> {
        let ctx = self.ctx.read().await.clone();
        ctx.telegram_login_qr().await.map_err(err)
    }

    pub async fn telegram_login_phone(&self, phone: String) -> Res<crate::telegram::TelegramLogin> {
        let ctx = self.ctx.read().await.clone();
        ctx.telegram_login_phone(&phone).await.map_err(err)
    }

    pub async fn telegram_login_code(&self, code: String) -> Res<crate::telegram::TelegramLogin> {
        let ctx = self.ctx.read().await.clone();
        ctx.telegram_login_code(&code).await.map_err(err)
    }

    pub async fn telegram_login_password(
        &self,
        password: String,
    ) -> Res<crate::telegram::TelegramLogin> {
        let ctx = self.ctx.read().await.clone();
        ctx.telegram_login_password(&password).await.map_err(err)
    }

    pub async fn telegram_login_cancel(&self) -> Res<()> {
        let ctx = self.ctx.read().await.clone();
        ctx.telegram_login_cancel().await;
        Ok(())
    }

    /// Closes the session on Telegram and forgets it (keeps the API values).
    pub async fn telegram_logout(&self) -> Res<()> {
        let ctx = self.ctx.read().await.clone();
        ctx.telegram_logout().await.map_err(err)
    }

    pub async fn telegram_search(
        &self,
        query: String,
        cursor: Option<String>,
    ) -> Res<crate::telegram::TelegramSearchPage> {
        let ctx = self.ctx.read().await.clone();
        ctx.telegram_search(&query, cursor.as_deref())
            .await
            .map_err(err)
    }

    pub fn local_upload_nzb(&self, id: &str) -> Option<String> {
        self.local_uploads.nzb(id)
    }

    pub async fn local_upload_pause(&self, id: &str, paused: bool) -> bool {
        if !paused {
            self.after.new_work().await;
        }
        self.local_uploads.set_paused(id, paused)
    }

    pub fn local_upload_cancel(&self, id: &str) -> bool {
        self.local_uploads.cancel(id)
    }

    pub fn local_upload_dismiss(&self, id: &str) -> bool {
        self.local_uploads.dismiss(id)
    }

    pub async fn update_status(&self) -> Res<reborn_updater::UpdateStatus> {
        Ok(self.updater.status())
    }

    pub async fn update_check(&self) -> Res<reborn_updater::UpdateStatus> {
        self.updater.check_now().await.map_err(err)
    }

    pub async fn update_apply(&self) -> Res<reborn_updater::UpdateStatus> {
        // A download that fails must not cost the copy in progress.
        self.updater.download_and_stage().await.map_err(err)?;
        self.give_back_copy().await;
        let ctx = self.ctx.read().await.clone();
        tokio::spawn(async move {
            // Still here: the program could not be replaced.
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
            ctx.copy_slot.reopen();
        });
        self.updater
            .prepare_and_schedule_restart(std::time::Duration::from_millis(350))
            .await
            .map_err(err)
    }

    /// Starts the coordinator pull loop if it is not running.
    async fn start_worker(&self, lifecycle: &mut Lifecycle, ctx: Arc<WorkerContext>) -> Res<()> {
        if lifecycle.closed {
            return Err("worker service is shutting down".into());
        }
        if lifecycle.running() {
            return Ok(());
        }
        // No anonymous collaborators: the coordinator must know who uploads.
        // Not an error for the caller (start-up, saving settings): the loop
        // just stays stopped and «Colaborar» shows why, with a way to fix it.
        if ctx.config.nick.is_none() {
            lifecycle.stop().await;
            *self.worker_error.lock().await = Some(NICK_REQUIRED.to_string());
            return Ok(());
        }
        lifecycle.stop().await;
        let client = Arc::new(coordinated::client_for(&ctx).map_err(err)?);
        let stop = CancellationToken::new();
        *self.worker_error.lock().await = None;
        let obs = Arc::clone(&self.worker_observer);
        let werr = Arc::clone(&self.worker_error);
        let loop_running = Arc::clone(&self.worker_loop_running);
        let parked = Arc::clone(&self.worker_parked);
        let task_stop = stop.clone();
        let after = Arc::clone(&self.after);
        let on_drained = Arc::new(move || {
            let after = Arc::clone(&after);
            Box::pin(async move { after.collaborate_drained().await })
                as std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>
        });
        let after = Arc::clone(&self.after);
        let ended_stop = stop.clone();
        let updates = coordinated::UpdateHooks {
            ready: Some(self.updater.update_ready_flag()),
            parked: Some(Arc::clone(&parked)),
            wake: Some(self.updater.wake_handle()),
            drain: Some(Arc::clone(&self.after.drain)),
            on_drained: Some(on_drained),
            max_jobs: None,
        };
        loop_running.store(true, Ordering::Release);
        let loop_client = Arc::clone(&client);
        let task = tokio::spawn(async move {
            struct RunningGuard(Arc<AtomicBool>, Arc<AtomicBool>);
            impl Drop for RunningGuard {
                fn drop(&mut self) {
                    self.1.store(false, Ordering::Release);
                    self.0.store(false, Ordering::Release);
                }
            }
            let _guard = RunningGuard(loop_running, parked);
            let result = coordinated::run_loop_with_updates(
                ctx,
                loop_client,
                task_stop,
                Default::default(),
                Some(Arc::clone(&obs)),
                updates,
            )
            .await;
            *obs.lock().await = None;
            if let Err(e) = result {
                *werr.lock().await = Some(err(e));
                // Nothing more will be uploaded: the stop chosen for the end
                // of this upload still has to happen.
                if !ended_stop.is_cancelled() {
                    drop(_guard);
                    after.collaborate_drained().await;
                }
            }
        });
        lifecycle.worker = Some(RunningWorker { stop, task, client });
        Ok(())
    }

    /// Restarts the loop after an account or coordinator change.
    async fn restart_worker(&self, lifecycle: &mut Lifecycle) -> Res<()> {
        let was_running = lifecycle.running();
        lifecycle.stop().await;
        let ctx = self.ctx.read().await.clone();
        if was_running || self.readiness(&ctx)?.complete() {
            self.start_worker(lifecycle, ctx).await?;
        }
        Ok(())
    }

    /// Rebuilds the context after a configuration change; live limits are
    /// applied to the shared limiters so running transfers pick them up.
    async fn reload(&self, config: WorkerConfig) -> Res<()> {
        let old = self.ctx.read().await.clone();
        let mut ctx =
            WorkerContext::open(self.paths.clone(), config, self.secrets.clone()).map_err(err)?;
        ctx.config.save(&self.paths.config_file).map_err(err)?;
        old.limits.download.set_rate(ctx.config.limits.download);
        old.limits.upload.set_rate(ctx.config.limits.upload);
        *old.network.write().unwrap() = ctx.config.network.clone();
        ctx.overrides = old.overrides.clone();
        // keep the same limiter / network objects so running transfers and loops
        // follow changes without restarting the worker or the app
        ctx.limits = Arc::clone(&old.limits);
        ctx.network = Arc::clone(&old.network);
        ctx.scheduler = Arc::clone(&old.scheduler);
        ctx.job_slots = Arc::clone(&old.job_slots); // takes effect on restart
        ctx.replica = Arc::clone(&old.replica);
        ctx.status = Arc::clone(&old.status);
        ctx.telegram = Arc::clone(&old.telegram);
        ctx.hoster_ban = Arc::clone(&old.hoster_ban);
        ctx.onefichier_pace = Arc::clone(&old.onefichier_pace);
        ctx.copy_slot = Arc::clone(&old.copy_slot);
        ctx.browser = Arc::clone(&old.browser);
        ctx.scheduler.lock().await.policy = ctx.config.schedule.clone();
        // a new nick is shared with the coordinator on the next contact
        ctx.status.want_nick(ctx.config.nick.clone());
        *self.ctx.write().await = Arc::new(ctx);
        Ok(())
    }

    /// What is configured, from the config and the secret store.
    fn readiness(&self, ctx: &WorkerContext) -> Res<Readiness> {
        let has = |name: &str| -> Res<bool> {
            match ctx.secrets.get(name) {
                Ok(secret) => Ok(secret.is_some()),
                // Allow the web UI to open while a mounted secret is missing
                // or unreadable. The account check reports its specific error.
                Err(_) if self.web => Ok(false),
                Err(e) => Err(err(e)),
            }
        };
        let profile_ready = |p: Option<&UsenetProfile>| -> Res<bool> {
            Ok(match p {
                Some(p) => p.username.is_none() || has(&names::usenet_password(&p.name))?,
                None => false,
            })
        };
        let alldebrid = has(names::ALLDEBRID_API_KEY)?;
        let destination = profile_ready(ctx.config.active_profile())?;
        let source_usenet = profile_ready(ctx.config.source_profile())?;
        let source = match ctx.config.source {
            Some(SourceKind::Alldebrid) => alldebrid,
            Some(SourceKind::Usenet) => source_usenet,
            None => alldebrid || source_usenet,
        };
        let joined = ctx.config.coordinator.enabled
            && ctx.config.coordinator.url.is_some()
            && (ctx.config.coordinator.worker_id.is_some()
                || ctx.config.coordinator.consent_at.is_some())
            && has(names::COORDINATOR_TOKEN)?;
        Ok(Readiness {
            alldebrid,
            source,
            source_usenet,
            destination,
            joined,
            copy: ctx.takes_copies(),
            no_upload_account: ctx.config.active_profile().is_none(),
        })
    }

    pub async fn overview(&self) -> Res<Overview> {
        let ctx = self.ctx.read().await.clone();
        let ready = self.readiness(&ctx)?;
        let avail = ctx.availability().await;
        let (usage, uploaded_24h) = {
            let s = ctx.scheduler.lock().await;
            (
                serde_json::to_value(&s.counters).map_err(err)?,
                s.counters.uploaded_24h(jiff::Timestamp::now()),
            )
        };
        let running = self.operations.lock().await.running();
        let observer = self.worker_observer.lock().await.clone();
        let job = observer.as_ref().map(|o| o.totals());
        let current_file = observer
            .as_ref()
            .and_then(|o| o.files.lock().unwrap().first().map(|(n, _)| n.clone()));
        let status = ctx.status.snapshot();
        // Refresh the premium expiry in the background, at most every 6 h.
        let stale = status
            .premium_checked_at
            .is_none_or(|t| reborn_core::now_unix() - t > PREMIUM_REFRESH_SECS);
        if ready.alldebrid && ctx.config.accepts_hoster_links() && stale {
            // mark as checked now so concurrent polls do not start more checks
            ctx.status
                .set_premium(status.premium.unwrap_or(false), status.premium_until);
            let c = Arc::clone(&ctx);
            tokio::spawn(async move {
                // only the expiry: no account check here
                c.refresh_premium().await;
            });
        }
        let after = self.after.view();
        Ok(Overview {
            alldebrid_configured: ready.alldebrid,
            account_suspended: ctx.account_suspended(),
            account_not_premium: ctx.account_not_premium(),
            nzb_jobs: ctx.takes_nzb_jobs(),
            proxy_passwords_configured: ProxyPasswordsView {
                alldebrid: matches!(
                    ctx.secrets.get(&names::proxy_password("alldebrid")),
                    Ok(Some(_))
                ),
                direct: matches!(
                    ctx.secrets.get(&names::proxy_password("direct")),
                    Ok(Some(_))
                ),
            },
            upload_from_link: ready.alldebrid,
            upload_from_nzb: ready.source_usenet,
            source: ctx.config.source,
            checker_profile: ctx
                .config
                .selected_checker_profile()
                .map(|p| p.name.clone()),
            source_configured: ready.source,
            destination_configured: ready.destination,
            coordinator_joined: ready.joined,
            copies: ready.joined && ready.copy,
            // The same lock is held to deliver a link left from before.
            copying: ctx.copy_slot.running.try_lock().is_err()
                && !ctx.paths.copy_link_file().exists(),
            keyring_available: self.secrets.keyring_available(),
            coordinator_url: ctx.config.coordinator.url.clone(),
            default_coordinator_url: DEFAULT_COORDINATOR,
            worker_running: running,
            worker_error: self.worker_error.lock().await.clone(),
            connections_open: job.map_or(0, |j| j.connections_open),
            worker_job: job,
            current_file,
            availability: serde_json::to_value(&avail).map_err(err)?,
            usage,
            uploaded_24h,
            language: ctx.config.language.clone(),
            setup_complete: ready.complete(),
            bytes_down_total: ctx.limits.download.total(),
            bytes_up_total: ctx.limits.upload.total(),
            connections_max: ctx
                .config
                .upload_profiles()
                .iter()
                .map(|p| p.connections())
                .sum(),
            usenet_accounts: ctx
                .config
                .usenet_profiles
                .iter()
                .map(|p| AccountView {
                    name: p.name.clone(),
                    host: p.host.clone(),
                    role: ctx.config.role_of(p),
                    enabled: p.enabled,
                    connections: p.connections(),
                    bytes_up_total: ctx.limits.uploaded_by(&reborn_transfer::account_key(
                        &p.host,
                        p.username.as_deref(),
                    )),
                    ready: p.username.is_none()
                        || matches!(
                            ctx.secrets.get(&names::usenet_password(&p.name)),
                            Ok(Some(_))
                        ),
                })
                .collect(),
            update_available: if self.web {
                None
            } else {
                crate::status::update_available(status.network.as_ref())
            },
            update_required_version: crate::status::update_required(
                status.update_required_version.as_deref(),
                status.network.as_ref(),
            ),
            update_status: self.updater.status(),
            status,
            app_version: crate::status::APP_VERSION,
            can_poweroff: self.after.can_poweroff,
            after_current: after.after_current,
            upload_after: after.upload_after,
            scheduled_stop: after.scheduled_stop,
            stopping: after.stopping,
            poweroff_at: after.poweroff_at,
            after_notice: after.notice,
        })
    }

    /// Collaborators, ranking and catalog progress. `None` when not joined to a
    /// coordinator or when the coordinator is older. The nick is shared first
    /// if the coordinator does not have it yet.
    pub async fn network_community(&self) -> Res<Option<reborn_protocol::CommunityOverview>> {
        let ctx = self.ctx.read().await.clone();
        if !ctx.config.coordinator.enabled {
            return Ok(None);
        }
        let client = coordinated::client_for(&ctx).map_err(err)?;
        if let Some(id) = coordinated::nick_identity(&ctx.config.coordinator)
            && let Err(e) = coordinated::sync_nick(&client, &ctx.status, id).await
        {
            tracing::debug!(error = %e, "nick not shared yet");
        }
        client.community().await.map_err(err)
    }

    pub async fn get_config(&self) -> Res<WorkerConfig> {
        Ok(self.ctx.read().await.config.clone())
    }

    /// Saves the configuration. With `restart`, the worker is restarted so it
    /// uses new accounts right away (it only reads them when it starts).
    pub async fn save_config(&self, config: WorkerConfig, restart: Option<bool>) -> Res<()> {
        let mut lifecycle = self.operations.lock().await;
        config.validate().map_err(err)?;
        if self.web
            && let Some(url) = &config.coordinator.url
        {
            coordinator_url(url)?;
        }
        let auto_update = config.auto_update;
        self.reload(config).await?;
        self.updater.set_auto_update(auto_update);
        if restart.unwrap_or(false) {
            self.restart_worker(&mut lifecycle).await?;
        }
        // New or edited accounts get their spool fingerprint in the background.
        let ctx = self.ctx.read().await.clone();
        tokio::spawn(async move {
            ctx.refresh_missing_usenet_fingerprints().await;
        });
        Ok(())
    }

    /// Stores a secret typed by the user. `kind`: "alldebrid" | "usenet" | "proxy".
    pub async fn set_secret(
        &self,
        kind: String,
        profile: Option<String>,
        value: String,
    ) -> Res<()> {
        let name = match kind.as_str() {
            "alldebrid" => names::ALLDEBRID_API_KEY.to_string(),
            "usenet" => names::usenet_password(profile.as_deref().ok_or("profile required")?),
            "proxy" => {
                let provider = profile
                    .as_deref()
                    .and_then(crate::config::ProxyProvider::parse)
                    .ok_or("proxy provider required (alldebrid | direct)")?;
                names::proxy_password(provider.as_str())
            }
            _ => return Err("unknown secret kind".into()),
        };
        let v = Secret::new(value.trim());
        if v.is_empty() {
            if kind == "proxy" {
                let _ = self.secrets.session.delete(&name);
                if self.secrets.keyring_available() {
                    let _ = self.secrets.delete(&name);
                }
                return Ok(());
            }
            return Err("empty value".into());
        }
        let result = match self.secrets.set(&name, &v) {
            Ok(()) => Ok(()),
            Err(_) => {
                // No keyring: keep it for this session only, never on disk.
                if !self.web {
                    self.secrets.session.set(&name, &v).map_err(err)?;
                }
                Err("no_keyring".into())
            }
        };
        // A new password may mean another account: measure it again.
        if kind == "usenet"
            && let Some(profile) = profile
        {
            let ctx = self.ctx.read().await;
            ctx.invalidate_usenet_fingerprint(&profile);
            // It may be the download account that stopped the copies.
            (ctx.copy_slot.rejected).store(false, std::sync::atomic::Ordering::Relaxed);
        }
        result
    }

    pub async fn check_network_proxy(&self, provider: String) -> Res<runner::ProxyCheck> {
        let provider = crate::config::ProxyProvider::parse(&provider)
            .ok_or_else(|| format!("unknown proxy provider '{provider}'"))?;
        let ctx = self.ctx.read().await.clone();
        runner::check_network_proxy(&ctx, provider)
            .await
            .map_err(err)
    }

    /// Whether the stored AllDebrid key's account is suspended (the desktop
    /// app notifies it even with the window closed).
    pub async fn account_suspended(&self) -> bool {
        self.ctx.read().await.account_suspended()
    }

    /// The same when it is not premium and that stops all the work.
    pub async fn stopped_without_premium(&self) -> bool {
        let ctx = self.ctx.read().await.clone();
        ctx.account_not_premium() && !ctx.takes_nzb_jobs()
    }

    pub async fn check_alldebrid(&self) -> Res<serde_json::Value> {
        let ctx = self.ctx.read().await.clone();
        let a = runner::check_alldebrid(&ctx).await.map_err(err)?;
        Ok(
            serde_json::json!({ "username": a.username, "premium": a.is_premium, "premium_until": a.premium_until }),
        )
    }

    /// Checks a Usenet account: the one named `profile`, or the main one of
    /// `role`: "destination" (default) or "source".
    pub async fn check_usenet(
        &self,
        role: Option<String>,
        profile: Option<String>,
    ) -> Res<reborn_nntp::ConnectionCheck> {
        let ctx = self.ctx.read().await.clone();
        let profile = match (profile.as_deref(), role.as_deref()) {
            (Some(name), _) => ctx
                .config
                .usenet_profiles
                .iter()
                .find(|p| p.name == name)
                .ok_or_else(|| format!("unknown Usenet profile '{name}'"))?,
            (None, Some("source")) => ctx.source_profile().map_err(err)?,
            (None, _) => ctx.profile().map_err(err)?,
        };
        runner::check_usenet_profile(&ctx, profile)
            .await
            .map_err(err)
    }

    pub async fn set_manual_pause(&self, paused: bool) -> Res<()> {
        self.after.user_paused_or_resumed();
        let ctx = self.ctx.read().await.clone();
        let mut s = ctx.scheduler.lock().await;
        s.set_manual_pause(paused);
        if !paused {
            s.skip_break();
        }
        s.save(&ctx.paths.counters_file()).map_err(err)
    }

    /// A job of «Colaborar» is in progress.
    pub async fn uploading_for_coordinator(&self) -> bool {
        self.worker_observer.lock().await.is_some()
    }

    /// Pauses or powers off once the upload of «Colaborar» in progress ends.
    pub async fn set_after_current(&self, action: Option<AfterAction>) -> Res<()> {
        self.after.set_after_current(action).await
    }

    /// The same for the uploads of «Subir».
    pub async fn set_upload_after(&self, plan: Option<AfterPlan>) -> Res<()> {
        self.after.set_upload_after(plan).await
    }

    /// Pauses or powers off at a given time (saved: it survives a restart).
    pub async fn set_scheduled_stop(&self, stop: Option<ScheduledStop>) -> Res<()> {
        self.after.set_scheduled_stop(stop).await
    }

    /// Cancels the stop under way and resumes what it had paused.
    pub async fn cancel_poweroff(&self) -> Res<()> {
        self.after.cancel_stop().await;
        Ok(())
    }

    /// When the computer powers off, while the countdown runs.
    pub fn poweroff_at(&self) -> Option<i64> {
        self.after.view().poweroff_at
    }

    pub async fn poweroff_now(&self) -> Res<()> {
        self.after.poweroff_now().await
    }

    pub async fn dismiss_after_notice(&self) -> Res<()> {
        self.after.dismiss_notice();
        Ok(())
    }

    /// Restarts the total upload cap (`stop_after_upload`) from zero.
    pub async fn reset_upload_cap(&self) -> Res<()> {
        let ctx = self.ctx.read().await.clone();
        let mut s = ctx.scheduler.lock().await;
        s.reset_upload_cap();
        s.save(&ctx.paths.counters_file()).map_err(err)
    }

    /// Joins the coordinator and starts working when the accounts are ready.
    pub async fn coordinator_join(
        &self,
        url: String,
        token: String,
        name: String,
        consent: bool,
    ) -> Res<String> {
        let mut lifecycle = self.operations.lock().await;
        if !consent {
            return Err(err(coordinated::CoordError::NoConsent));
        }
        if self.web {
            coordinator_url(&url)?;
        }
        let mut ctx = WorkerContext::open(
            self.paths.clone(),
            self.ctx.read().await.config.clone(),
            self.secrets.clone(),
        )
        .map_err(err)?;
        let id = if self.web && token.is_empty() {
            let token = self
                .secrets
                .get(names::COORDINATOR_TOKEN)
                .map_err(err)?
                .ok_or(
                    "set REBORN_COORDINATOR_TOKEN_FILE to a file containing your worker token",
                )?;
            coordinated::join_with_worker_token(&mut ctx, &url, token, consent)
                .await
                .map_err(err)?;
            String::new()
        } else {
            if !self.secrets.keyring_available() {
                return Err(
                    "no system keyring; enroll with `reborn coordinator join` and set \
                    REBORN_COORDINATOR_TOKEN_FILE to the generated worker token file"
                        .into(),
                );
            }
            coordinated::join(&mut ctx, &url, &Secret::new(token), &name, consent)
                .await
                .map_err(err)?
        };
        self.reload(ctx.config.clone()).await?;
        self.restart_worker(&mut lifecycle).await?;
        Ok(id)
    }

    /// Changes the coordinator address without leaving: the worker keeps its
    /// token and identity. A running loop switches to the new address in
    /// place, so a transfer in progress is not interrupted.
    pub async fn coordinator_set_url(&self, url: String) -> Res<()> {
        let lifecycle = self.operations.lock().await;
        coordinator_url(&url)?;
        let mut ctx = WorkerContext::open(
            self.paths.clone(),
            self.ctx.read().await.config.clone(),
            self.secrets.clone(),
        )
        .map_err(err)?;
        coordinated::change_url(&mut ctx, &url).await.map_err(err)?;
        self.reload(ctx.config.clone()).await?;
        if let Some(worker) = lifecycle.worker.as_ref() {
            worker.client.set_base(&url).map_err(err)?;
        }
        Ok(())
    }

    pub async fn coordinator_leave(&self) -> Res<()> {
        let mut lifecycle = self.operations.lock().await;
        lifecycle.stop().await;
        let mut ctx = WorkerContext::open(
            self.paths.clone(),
            self.ctx.read().await.config.clone(),
            self.secrets.clone(),
        )
        .map_err(err)?;
        coordinated::leave(&mut ctx).map_err(err)?;
        self.reload(ctx.config.clone()).await
    }

    pub async fn worker_start(&self) -> Res<()> {
        let mut lifecycle = self.operations.lock().await;
        let ctx = self.ctx.read().await.clone();
        self.start_worker(&mut lifecycle, ctx).await
    }

    pub async fn worker_stop(&self) -> Res<()> {
        self.operations.lock().await.stop().await;
        Ok(())
    }
}

/// Error text when collaborating without a nick (the app maps it to Settings).
pub const NICK_REQUIRED: &str = "nick required: set a nickname to collaborate";

fn coordinator_url(raw: &str) -> Res<()> {
    let url = url::Url::parse(raw.trim()).map_err(|_| "invalid coordinator URL")?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("coordinator URL must not contain credentials, a query or a fragment".into());
    }
    Ok(())
}

struct Readiness {
    alldebrid: bool,
    source: bool,
    /// A Usenet account to download NZB articles from is ready.
    source_usenet: bool,
    destination: bool,
    joined: bool,
    /// It copies Usenet files to 1Fichier.
    copy: bool,
    /// No Usenet upload account: the copy loop is the only worker mode.
    no_upload_account: bool,
}

impl Readiness {
    fn complete(&self) -> bool {
        self.joined
            && ((self.source && self.destination)
                || (self.copy && self.source_usenet && self.no_upload_account))
    }
}

#[derive(Serialize)]
pub struct Overview {
    alldebrid_configured: bool,
    /// The stored key's account is suspended: the worker takes no work.
    account_suspended: bool,
    /// The AllDebrid account is not premium: no hoster jobs until it is.
    account_not_premium: bool,
    /// NZB jobs can be taken (they do not need AllDebrid).
    nzb_jobs: bool,
    proxy_passwords_configured: ProxyPasswordsView,
    /// «Subir» can take an AllDebrid link (the account is configured).
    upload_from_link: bool,
    /// «Subir» can take an NZB (a Usenet account to download from is ready).
    upload_from_nzb: bool,
    source: Option<SourceKind>,
    checker_profile: Option<String>,
    source_configured: bool,
    destination_configured: bool,
    coordinator_joined: bool,
    /// It takes copies from Usenet to 1Fichier.
    copies: bool,
    /// The job in progress is one of those copies.
    copying: bool,
    keyring_available: bool,
    coordinator_url: Option<String>,
    default_coordinator_url: Option<&'static str>,
    worker_running: bool,
    worker_error: Option<String>,
    worker_job: Option<ProgressSnapshot>,
    /// Name of the file being transferred (local only, never sent).
    current_file: Option<String>,
    availability: serde_json::Value,
    usage: serde_json::Value,
    /// Uploaded from this computer in the last 24 hours.
    uploaded_24h: u64,
    language: String,
    setup_complete: bool,
    /// Bytes ever moved by this process (the UI derives speeds from deltas).
    bytes_down_total: u64,
    bytes_up_total: u64,
    connections_open: u64,
    connections_max: usize,
    status: crate::status::StatusSnapshot,
    app_version: &'static str,
    update_available: Option<String>,
    update_required_version: Option<String>,
    update_status: reborn_updater::UpdateStatus,
    /// Usenet accounts with what each is used for.
    usenet_accounts: Vec<AccountView>,
    can_poweroff: bool,
    after_current: Option<AfterAction>,
    upload_after: Option<AfterPlan>,
    scheduled_stop: Option<ScheduledStop>,
    /// The time to stop has come: waiting for what is being uploaded.
    stopping: Option<AfterAction>,
    poweroff_at: Option<i64>,
    after_notice: Option<AfterNotice>,
}

#[derive(Serialize)]
struct ProxyPasswordsView {
    alldebrid: bool,
    direct: bool,
}

#[derive(Serialize)]
struct AccountView {
    name: String,
    host: String,
    role: Option<crate::config::UsenetRole>,
    enabled: bool,
    /// Connections the app opens on it.
    connections: usize,
    /// Bytes posted through it since the worker started (per-account speed).
    bytes_up_total: u64,
    /// Password stored (or not needed).
    ready: bool,
}

/// How often the AllDebrid premium expiry is re-checked.
const PREMIUM_REFRESH_SECS: i64 = 6 * 3600;

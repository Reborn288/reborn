//! Local worker controls shared by the desktop and browser interfaces.

use crate::config::{Paths, SourceKind, UsenetProfile};
use crate::local_remote::RemoteListing;
use crate::local_upload::{LocalJob, LocalPublicationStatus, LocalUploadView, LocalUploads};
use crate::power::{AfterAction, AfterPlan, AfterScope, ScheduledStop, ScheduledStopMode};
use crate::requests::{
    BulkOutcome, CatalogResults, NewReport, ReportOutcome, ReportPage, ReportQuery, RequestPage,
    RequestQuery, RequestsClient, RequestsMe, SeasonEpisode, SeasonEpisodes, TitleDetail,
    TitlePage, TitleQuery,
};
use crate::runner::{self, RunObserver, WorkerContext};
use crate::secrets::{LayeredStore, SecretStore, names};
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
const POWEROFF_COUNTDOWN_SECS: u64 = 30;

type PoweroffFn = Arc<dyn Fn() -> Result<(), String> + Send + Sync>;

#[derive(Default)]
struct PoweroffSlot {
    id: u64,
    at: Option<i64>,
    cancel: Option<CancellationToken>,
}

#[derive(Default)]
struct ScheduledStopSlot {
    plan: Option<ScheduledStop>,
    cancel: Option<CancellationToken>,
    armed_by_schedule: bool,
}

#[derive(Default)]
struct AfterInner {
    collab_gen: u64,
    upload_gen: u64,
    next_poweroff_id: u64,
    after_current: Option<AfterAction>,
    upload_after: Option<AfterPlan>,
    scheduled_stop: ScheduledStopSlot,
    poweroff: PoweroffSlot,
}

struct AfterState {
    can_poweroff: bool,
    inner: std::sync::Mutex<AfterInner>,
    worker_drain: Arc<AtomicBool>,
    poweroff_active: Arc<AtomicBool>,
    poweroff_delay: std::sync::Mutex<Duration>,
    poweroff_fn: std::sync::Mutex<PoweroffFn>,
}

impl AfterState {
    fn new(can_poweroff: bool) -> Self {
        Self {
            can_poweroff,
            inner: std::sync::Mutex::new(AfterInner::default()),
            worker_drain: Arc::new(AtomicBool::new(false)),
            poweroff_active: Arc::new(AtomicBool::new(false)),
            poweroff_delay: std::sync::Mutex::new(Duration::from_secs(POWEROFF_COUNTDOWN_SECS)),
            poweroff_fn: std::sync::Mutex::new(Arc::new(crate::power::poweroff_host)),
        }
    }

    fn cancel_scheduled_stop(&self) {
        let mut g = self.inner.lock().unwrap();
        if let Some(tok) = g.scheduled_stop.cancel.take() {
            tok.cancel();
        }
        g.scheduled_stop.plan = None;
        if std::mem::take(&mut g.scheduled_stop.armed_by_schedule) {
            g.collab_gen += 1;
            g.upload_gen += 1;
            g.after_current = None;
            g.upload_after = None;
            self.worker_drain.store(false, Ordering::Release);
        }
    }

    fn finish_scheduled_stop_locked(g: &mut AfterInner) {
        if let Some(tok) = g.scheduled_stop.cancel.take() {
            tok.cancel();
        }
        g.scheduled_stop.plan = None;
        g.scheduled_stop.armed_by_schedule = false;
    }

    fn cancel_countdown(&self) {
        let mut g = self.inner.lock().unwrap();
        if let Some(tok) = g.poweroff.cancel.take() {
            tok.cancel();
        }
        g.poweroff.id = 0;
        g.poweroff.at = None;
        self.poweroff_active.store(false, Ordering::Release);
    }

    fn cancel_all(&self) {
        let mut g = self.inner.lock().unwrap();
        g.collab_gen += 1;
        g.upload_gen += 1;
        g.after_current = None;
        g.upload_after = None;
        self.worker_drain.store(false, Ordering::Release);
        if let Some(tok) = g.scheduled_stop.cancel.take() {
            tok.cancel();
        }
        g.scheduled_stop.plan = None;
        g.scheduled_stop.armed_by_schedule = false;
        if let Some(tok) = g.poweroff.cancel.take() {
            tok.cancel();
        }
        g.poweroff.id = 0;
        g.poweroff.at = None;
        self.poweroff_active.store(false, Ordering::Release);
    }

    fn schedule_poweroff_locked(
        self: &Arc<Self>,
        g: &mut AfterInner,
        local_uploads: Arc<LocalUploads>,
        updater_stop: CancellationToken,
    ) {
        if !self.can_poweroff {
            return;
        }
        let delay = *self.poweroff_delay.lock().unwrap();
        let target_ts = jiff::Timestamp::now().as_second() + delay.as_secs().max(1) as i64;
        let cancel = CancellationToken::new();
        g.next_poweroff_id += 1;
        let my_id = g.next_poweroff_id;
        if let Some(prev) = g.poweroff.cancel.take() {
            prev.cancel();
        }
        g.poweroff.id = my_id;
        g.poweroff.at = Some(target_ts);
        g.poweroff.cancel = Some(cancel.clone());
        self.poweroff_active.store(true, Ordering::Release);

        let state = Arc::clone(self);
        tokio::spawn(async move {
            tokio::select! {
                _ = cancel.cancelled() => return,
                _ = tokio::time::sleep(delay) => {}
            }
            {
                let mut g = state.inner.lock().unwrap();
                if cancel.is_cancelled() || g.poweroff.id != my_id {
                    return;
                }
                g.poweroff.id = 0;
                g.poweroff.at = None;
                g.poweroff.cancel = None;
                state.poweroff_active.store(false, Ordering::Release);
            }
            local_uploads.pause_all_active();
            let poweroff = state.poweroff_fn.lock().unwrap().clone();
            match poweroff() {
                Ok(()) => {
                    local_uploads.preserve_for_restart();
                    updater_stop.cancel();
                }
                Err(e) => {
                    tracing::error!(error = %reborn_core::redact(&e), "host poweroff failed");
                }
            }
        });
    }
}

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
    after: Arc<AfterState>,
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
        let ctx_lock = Arc::new(RwLock::new(Arc::new(ctx)));
        let worker_observer: Arc<Mutex<Option<Arc<RunObserver>>>> = Arc::default();
        let updater_stop = CancellationToken::new();
        let after = Arc::new(AfterState::new(can_poweroff));

        {
            let after_cb = Arc::clone(&after);
            let uploads_weak = Arc::downgrade(&local_uploads);
            let ctx_cb = Arc::clone(&ctx_lock);
            let obs_cb = Arc::clone(&worker_observer);
            let upd_stop = updater_stop.clone();
            local_uploads.set_on_finished(Arc::new(move |completed_ok, remaining| {
                if !completed_ok {
                    if remaining == 0 {
                        let mut g = after_cb.inner.lock().unwrap();
                        if g.upload_after.is_some() {
                            g.upload_after = None;
                            g.upload_gen += 1;
                        }
                    }
                    return;
                }
                let Some(uploads_cb) = uploads_weak.upgrade() else {
                    return;
                };
                let (plan, upload_gen) = {
                    let mut g = after_cb.inner.lock().unwrap();
                    let plan = match g.upload_after {
                        Some(p) if p.scope == AfterScope::Current || remaining == 0 => {
                            g.upload_after.take()
                        }
                        _ => None,
                    };
                    (plan, g.upload_gen)
                };
                let Some(plan) = plan else { return };
                if remaining > 0 {
                    uploads_cb.pause_all_active();
                }
                if plan.action == AfterAction::Poweroff {
                    let ctx_pause = Arc::clone(&ctx_cb);
                    let obs_check = Arc::clone(&obs_cb);
                    let after_pow = Arc::clone(&after_cb);
                    let uploads_pow = Arc::clone(&uploads_cb);
                    let upd_pow = upd_stop.clone();
                    tokio::spawn(async move {
                        let ctx = ctx_pause.read().await.clone();
                        let collab_running = obs_check.lock().await.is_some()
                            && ctx.availability().await.is_available();
                        if collab_running {
                            let mut g = after_pow.inner.lock().unwrap();
                            if g.upload_gen != upload_gen {
                                return;
                            }
                            g.after_current = Some(AfterAction::Poweroff);
                            after_pow.worker_drain.store(true, Ordering::Release);
                            return;
                        }
                        let mut s = ctx.scheduler.lock().await;
                        let should_pause = {
                            let mut g = after_pow.inner.lock().unwrap();
                            if g.upload_gen != upload_gen {
                                false
                            } else {
                                AfterState::finish_scheduled_stop_locked(&mut g);
                                after_pow.schedule_poweroff_locked(&mut g, uploads_pow, upd_pow);
                                true
                            }
                        };
                        if should_pause {
                            s.set_manual_pause(true);
                            let _ = s.save(&ctx.paths.counters_file());
                        }
                    });
                } else {
                    let mut g = after_cb.inner.lock().unwrap();
                    if g.upload_gen == upload_gen && g.after_current.is_none() {
                        AfterState::finish_scheduled_stop_locked(&mut g);
                    }
                }
            }));
        }

        Ok(Self {
            paths,
            secrets,
            web,
            ctx: ctx_lock,
            operations: Mutex::default(),
            worker_observer,
            worker_error: Arc::default(),
            worker_loop_running: Arc::new(AtomicBool::new(false)),
            worker_parked: Arc::new(AtomicBool::new(false)),
            updater,
            updater_stop,
            local_uploads,
            after,
        })
    }

    /// Overrides the host poweroff command and countdown delay (for tests).
    pub fn set_poweroff_hook(
        &self,
        delay: Duration,
        hook: impl Fn() -> Result<(), String> + Send + Sync + 'static,
    ) {
        *self.after.poweroff_delay.lock().unwrap() = delay;
        *self.after.poweroff_fn.lock().unwrap() = Arc::new(hook);
    }

    pub fn secrets(&self) -> Arc<LayeredStore> {
        Arc::clone(&self.secrets)
    }

    pub fn data_dir(&self) -> &std::path::Path {
        &self.paths.data_dir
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
            let poweroff_active = Arc::clone(&self.after.poweroff_active);
            // Restart only when neither the coordinator jobs nor the uploads
            // of «Subir» have work in progress, so nobody loses progress.
            self.updater.spawn_auto_loop(
                move || {
                    (!loop_running.load(Ordering::Acquire) || parked.load(Ordering::Acquire))
                        && local_uploads.is_idle()
                        && !poweroff_active.load(Ordering::Acquire)
                },
                self.updater_stop.clone(),
            );
        }
        let ctx = self.ctx.read().await.clone();
        // Local uploads do not depend on coordinator readiness or its pull loop.
        self.local_uploads.resume_pending(ctx.clone());
        if self.readiness(&ctx)?.complete() {
            self.start_worker(&mut lifecycle, ctx).await?;
        }
        Ok(())
    }

    pub async fn shutdown(&self) {
        let mut lifecycle = self.operations.lock().await;
        lifecycle.closed = true;
        self.after.cancel_scheduled_stop();
        self.after.cancel_countdown();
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

    pub fn local_upload_pause(&self, id: &str, paused: bool) -> bool {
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
        let after_cb = Arc::clone(&self.after);
        let ctx_cb = Arc::clone(&self.ctx);
        let uploads_cb = Arc::clone(&self.local_uploads);
        let upd_stop = self.updater_stop.clone();
        let on_drained = Arc::new(move || {
            let after_cb = Arc::clone(&after_cb);
            let ctx_cb = Arc::clone(&ctx_cb);
            let uploads_cb = Arc::clone(&uploads_cb);
            let upd_stop = upd_stop.clone();
            Box::pin(async move {
                let (action, collab_gen) = {
                    let mut g = after_cb.inner.lock().unwrap();
                    let action = g.after_current.take();
                    after_cb.worker_drain.store(false, Ordering::Release);
                    (action, g.collab_gen)
                };
                let Some(action) = action else { return };
                let ctx = ctx_cb.read().await.clone();
                let mut s = ctx.scheduler.lock().await;
                if after_cb.inner.lock().unwrap().collab_gen != collab_gen {
                    return;
                }
                s.set_manual_pause(true);
                let _ = s.save(&ctx.paths.counters_file());
                drop(s);
                if action == AfterAction::Poweroff {
                    {
                        let mut g = after_cb.inner.lock().unwrap();
                        if g.collab_gen != collab_gen {
                            return;
                        }
                        let scope = g.upload_after.map(|p| p.scope).unwrap_or(AfterScope::Queue);
                        g.upload_after = Some(AfterPlan {
                            action: AfterAction::Poweroff,
                            scope,
                        });
                    }
                    if uploads_cb.active_unpaused_count() == 0 {
                        let mut g = after_cb.inner.lock().unwrap();
                        if g.collab_gen == collab_gen && g.upload_after.is_some() {
                            g.upload_after = None;
                            AfterState::finish_scheduled_stop_locked(&mut g);
                            after_cb.schedule_poweroff_locked(&mut g, uploads_cb, upd_stop);
                        }
                    }
                } else {
                    let mut g = after_cb.inner.lock().unwrap();
                    if g.collab_gen == collab_gen && g.upload_after.is_none() {
                        AfterState::finish_scheduled_stop_locked(&mut g);
                    }
                }
            }) as std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>
        });
        let updates = coordinated::UpdateHooks {
            ready: Some(self.updater.update_ready_flag()),
            parked: Some(Arc::clone(&parked)),
            wake: Some(self.updater.wake_handle()),
            drain: Some(Arc::clone(&self.after.worker_drain)),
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
        })
    }

    pub async fn overview(&self) -> Res<Overview> {
        let ctx = self.ctx.read().await.clone();
        let ready = self.readiness(&ctx)?;
        let avail = ctx.availability().await;
        let usage = serde_json::to_value(&ctx.scheduler.lock().await.counters).map_err(err)?;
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
                if let Ok(ad) = c.alldebrid()
                    && let Ok(a) = ad.client().account().await
                {
                    c.status.set_premium(a.is_premium, a.premium_until);
                }
            });
        }
        let (after_current, upload_after, scheduled_stop, poweroff_at) = {
            let g = self.after.inner.lock().unwrap();
            (
                g.after_current,
                g.upload_after,
                g.scheduled_stop.plan,
                g.poweroff.at,
            )
        };
        Ok(Overview {
            alldebrid_configured: ready.alldebrid,
            account_suspended: ctx.account_suspended(),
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
            after_current,
            upload_after,
            scheduled_stop,
            poweroff_at,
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
            self.ctx
                .read()
                .await
                .invalidate_usenet_fingerprint(&profile);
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
        if paused {
            let mut g = self.after.inner.lock().unwrap();
            g.collab_gen += 1;
            g.after_current = None;
            self.after.worker_drain.store(false, Ordering::Release);
            if let Some(tok) = g.poweroff.cancel.take() {
                tok.cancel();
            }
            g.poweroff.id = 0;
            g.poweroff.at = None;
            self.after.poweroff_active.store(false, Ordering::Release);
        }
        let ctx = self.ctx.read().await.clone();
        let mut s = ctx.scheduler.lock().await;
        s.set_manual_pause(paused);
        if !paused {
            s.skip_break();
        }
        s.save(&ctx.paths.counters_file()).map_err(err)
    }

    pub async fn set_after_current(&self, action: Option<AfterAction>) -> Res<()> {
        if action == Some(AfterAction::Poweroff) && !self.after.can_poweroff {
            return Err("host poweroff is disabled on this client".into());
        }
        let mut g = self.after.inner.lock().unwrap();
        if action.is_none() {
            g.collab_gen += 1;
            if g.scheduled_stop.armed_by_schedule {
                if let Some(cancel) = g.scheduled_stop.cancel.take() {
                    cancel.cancel();
                }
                g.scheduled_stop.plan = None;
                g.scheduled_stop.armed_by_schedule = false;
                g.upload_gen += 1;
                g.upload_after = None;
            }
        }
        g.after_current = action;
        self.after
            .worker_drain
            .store(action.is_some(), Ordering::Release);
        Ok(())
    }

    pub async fn set_upload_after(&self, plan: Option<AfterPlan>) -> Res<()> {
        if plan.is_some_and(|p| p.action == AfterAction::Poweroff) && !self.after.can_poweroff {
            return Err("host poweroff is disabled on this client".into());
        }
        let mut g = self.after.inner.lock().unwrap();
        if plan.is_none() {
            g.upload_gen += 1;
            if g.scheduled_stop.armed_by_schedule {
                if let Some(cancel) = g.scheduled_stop.cancel.take() {
                    cancel.cancel();
                }
                g.scheduled_stop.plan = None;
                g.scheduled_stop.armed_by_schedule = false;
                g.collab_gen += 1;
                g.after_current = None;
                self.after.worker_drain.store(false, Ordering::Release);
            }
        }
        g.upload_after = plan;
        Ok(())
    }

    pub async fn set_scheduled_stop(&self, stop: Option<ScheduledStop>) -> Res<()> {
        if let Some(plan) = stop {
            if plan.action == AfterAction::Poweroff && !self.after.can_poweroff {
                return Err("host poweroff is disabled on this client".into());
            }
            if let ScheduledStopMode::Window { deadline_at } = plan.mode
                && deadline_at <= plan.at
            {
                return Err("deadline must be later than the scheduled start time".into());
            }
        }
        self.after.cancel_scheduled_stop();
        let Some(plan) = stop else {
            return Ok(());
        };
        let cancel = CancellationToken::new();
        {
            let mut g = self.after.inner.lock().unwrap();
            g.scheduled_stop.plan = Some(plan);
            g.scheduled_stop.cancel = Some(cancel.clone());
            g.scheduled_stop.armed_by_schedule = false;
        }
        let after = Arc::clone(&self.after);
        let ctx_lock = Arc::clone(&self.ctx);
        let uploads = Arc::clone(&self.local_uploads);
        let observer = Arc::clone(&self.worker_observer);
        let updater_stop = self.updater_stop.clone();
        tokio::spawn(async move {
            let wait_until = |target_ts: i64| -> Duration {
                let now = jiff::Timestamp::now().as_second();
                Duration::from_secs((target_ts - now).max(0) as u64)
            };
            let initial_wait = wait_until(plan.at);
            if !initial_wait.is_zero() {
                tokio::select! {
                    _ = cancel.cancelled() => return,
                    _ = tokio::time::sleep(initial_wait) => {}
                }
            }
            if cancel.is_cancelled() {
                return;
            }
            let execute_hard = |action: AfterAction| {
                let after = Arc::clone(&after);
                let ctx_lock = Arc::clone(&ctx_lock);
                let uploads = Arc::clone(&uploads);
                let updater_stop = updater_stop.clone();
                let cancel = cancel.clone();
                async move {
                    let ctx = ctx_lock.read().await.clone();
                    let mut s = ctx.scheduler.lock().await;
                    let committed = {
                        let mut g = after.inner.lock().unwrap();
                        if cancel.is_cancelled() {
                            false
                        } else {
                            g.collab_gen += 1;
                            g.upload_gen += 1;
                            g.after_current = None;
                            g.upload_after = None;
                            after.worker_drain.store(false, Ordering::Release);
                            AfterState::finish_scheduled_stop_locked(&mut g);
                            if action == AfterAction::Poweroff {
                                after.schedule_poweroff_locked(
                                    &mut g,
                                    Arc::clone(&uploads),
                                    updater_stop,
                                );
                            }
                            true
                        }
                    };
                    if committed {
                        s.set_manual_pause(true);
                        let _ = s.save(&ctx.paths.counters_file());
                        drop(s);
                        uploads.pause_all_active();
                    }
                }
            };
            if matches!(plan.mode, ScheduledStopMode::Exact) {
                execute_hard(plan.action).await;
                return;
            }
            {
                let mut g = after.inner.lock().unwrap();
                if cancel.is_cancelled() {
                    return;
                }
                g.scheduled_stop.armed_by_schedule = true;
                g.after_current = Some(plan.action);
                after.worker_drain.store(true, Ordering::Release);
                g.upload_after = Some(AfterPlan {
                    action: plan.action,
                    scope: AfterScope::Current,
                });
            }

            let ctx = ctx_lock.read().await.clone();
            let now = jiff::Timestamp::now();
            let (avail_collab, avail_local) = {
                let mut s = ctx.scheduler.lock().await;
                (
                    s.availability(now).is_available(),
                    s.availability_ignoring_pause(now).is_available(),
                )
            };
            let collab_active = avail_collab && observer.lock().await.is_some();
            let local_active = avail_local && uploads.active_unpaused_count() > 0;
            {
                let mut g = after.inner.lock().unwrap();
                if cancel.is_cancelled() {
                    return;
                }
                if !collab_active {
                    g.after_current = None;
                    after.worker_drain.store(false, Ordering::Release);
                }
                if !local_active {
                    g.upload_after = None;
                }
            }
            if !collab_active && !local_active {
                if !cancel.is_cancelled() && !after.poweroff_active.load(Ordering::Acquire) {
                    execute_hard(plan.action).await;
                }
                return;
            }
            match plan.mode {
                ScheduledStopMode::FinishCurrent => {
                    let mut g = after.inner.lock().unwrap();
                    if !cancel.is_cancelled() {
                        g.scheduled_stop.cancel = None;
                        g.scheduled_stop.plan = None;
                    }
                }
                ScheduledStopMode::Window { deadline_at } => {
                    let rem = wait_until(deadline_at);
                    if !rem.is_zero() {
                        tokio::select! {
                            _ = cancel.cancelled() => return,
                            _ = tokio::time::sleep(rem) => {}
                        }
                    }
                    if cancel.is_cancelled() {
                        return;
                    }
                    execute_hard(plan.action).await;
                }
                ScheduledStopMode::Exact => unreachable!(),
            }
        });
        Ok(())
    }

    pub async fn cancel_poweroff(&self) -> Res<()> {
        self.after.cancel_all();
        Ok(())
    }

    pub async fn poweroff_now(&self) -> Res<()> {
        if !self.after.can_poweroff {
            return Err("host poweroff is disabled on this client".into());
        }
        self.after.cancel_all();
        let _ = self.set_manual_pause(true).await;
        self.local_uploads.pause_all_active();
        let poweroff = self.after.poweroff_fn.lock().unwrap().clone();
        poweroff()?;
        self.shutdown().await;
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
}

impl Readiness {
    fn complete(&self) -> bool {
        self.source && self.destination && self.joined
    }
}

#[derive(Serialize)]
pub struct Overview {
    alldebrid_configured: bool,
    /// The stored key's account is suspended: the worker takes no work.
    account_suspended: bool,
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
    poweroff_at: Option<i64>,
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

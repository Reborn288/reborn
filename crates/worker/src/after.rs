//! «Cuando termine esta subida» and «Programar la parada»: pausing or powering
//! off the computer once the work in progress ends, or at a given time.
//!
//! Whatever starts it, a stop goes through the same steps: wait for what is
//! being uploaded, pause the rest and, to power off, a countdown that can be
//! cancelled. What a power-off paused goes on by itself when the computer is
//! on again, or when the power-off is cancelled.

use crate::config::write_private;
use crate::local_upload::LocalUploads;
use crate::power::{AfterAction, AfterPlan, AfterScope, ScheduledStop, ScheduledStopMode};
use crate::runner::{RunObserver, WorkerContext};
use crate::schedule::Availability;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;

const COUNTDOWN: Duration = Duration::from_secs(30);
/// How often the work in progress is looked at while waiting for it.
const TICK: Duration = Duration::from_millis(500);
/// Timers do not advance while a computer sleeps: the clock is read again at
/// least this often.
const CLOCK_CHECK: Duration = Duration::from_secs(20);
/// A stop later than this (computer asleep or app closed at that time) is
/// reported instead of done: nobody expects it any more.
const GRACE_SECS: i64 = 600;
/// How long the coordinated loop may take to say it is idle once its upload
/// ended (it delivers the result first, and the coordinator may not answer).
const ANSWER_LIMIT: Duration = Duration::from_secs(5 * 60);

type PoweroffFn = Arc<dyn Fn() -> Result<(), String> + Send + Sync>;
pub(crate) type Observer = Arc<tokio::sync::Mutex<Option<Arc<RunObserver>>>>;

/// Something about a stop the user has to know.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AfterNotice {
    /// The computer slept or the app was closed at the scheduled time.
    Missed {
        at: i64,
        action: AfterAction,
    },
    PoweroffFailed {
        error: String,
    },
    /// The system does not let the app power off (asked when choosing it).
    NoPermission {
        error: String,
    },
}

/// Which «Subir» uploads a stop waits for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WaitUploads {
    No,
    /// The ones already transferring.
    Running,
    /// The whole queue.
    Queue,
}

struct Waiting {
    action: AfterAction,
    cancel: CancellationToken,
}

struct Schedule {
    plan: ScheduledStop,
    cancel: CancellationToken,
}

struct Countdown {
    at: i64,
    cancel: CancellationToken,
}

/// What a stop paused, to undo it.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
struct Paused {
    collaborate: bool,
    uploads: Vec<String>,
}

#[derive(Default)]
struct Inner {
    after_current: Option<AfterAction>,
    upload_after: Option<AfterPlan>,
    schedule: Option<Schedule>,
    waiting: Option<Waiting>,
    countdown: Option<Countdown>,
    /// The system accepted the power-off.
    powering_off: bool,
    paused: Paused,
    notice: Option<AfterNotice>,
}

/// What the app shows (see `Overview`).
pub(crate) struct AfterView {
    pub after_current: Option<AfterAction>,
    pub upload_after: Option<AfterPlan>,
    pub scheduled_stop: Option<ScheduledStop>,
    pub stopping: Option<AfterAction>,
    pub poweroff_at: Option<i64>,
    pub notice: Option<AfterNotice>,
}

pub(crate) struct AfterStop {
    pub can_poweroff: bool,
    /// Asks the coordinated loop to stop claiming and report when idle.
    pub drain: Arc<AtomicBool>,
    ctx: Arc<RwLock<Arc<WorkerContext>>>,
    observer: Observer,
    /// The coordinated loop is alive.
    loop_running: Arc<AtomicBool>,
    uploads: Arc<LocalUploads>,
    schedule_file: PathBuf,
    paused_file: PathBuf,
    inner: Mutex<Inner>,
    countdown: Mutex<Duration>,
    poweroff: Mutex<PoweroffFn>,
    prepare: Mutex<PoweroffFn>,
}

fn now() -> i64 {
    jiff::Timestamp::now().as_second()
}

/// Work goes on by itself: neither paused nor stopped until another day.
fn working(a: &Availability) -> bool {
    matches!(a, Availability::Available | Availability::Resting { .. })
}

/// Waits until the clock says `at`; false when cancelled.
async fn wait_until(at: i64, cancel: &CancellationToken) -> bool {
    loop {
        let left = at - now();
        if left <= 0 {
            return !cancel.is_cancelled();
        }
        let nap = Duration::from_secs(left as u64).min(CLOCK_CHECK);
        tokio::select! {
            _ = cancel.cancelled() => return false,
            _ = tokio::time::sleep(nap) => {}
        }
    }
}

impl AfterStop {
    pub fn new(
        can_poweroff: bool,
        ctx: Arc<RwLock<Arc<WorkerContext>>>,
        observer: Observer,
        loop_running: Arc<AtomicBool>,
        uploads: Arc<LocalUploads>,
        schedule_file: PathBuf,
        paused_file: PathBuf,
    ) -> Arc<Self> {
        let this = Arc::new(Self {
            can_poweroff,
            drain: Arc::default(),
            ctx,
            observer,
            loop_running,
            uploads: Arc::clone(&uploads),
            schedule_file,
            paused_file,
            inner: Mutex::default(),
            countdown: Mutex::new(COUNTDOWN),
            poweroff: Mutex::new(Arc::new(crate::power::poweroff_host)),
            prepare: Mutex::new(Arc::new(crate::power::prepare_poweroff)),
        });
        // Weak: the uploads outlive this only through this same service.
        let weak = Arc::downgrade(&this);
        uploads.set_on_finished(Arc::new(move |by_itself, remaining| {
            if let Some(this) = weak.upgrade() {
                this.upload_finished(by_itself, remaining);
            }
        }));
        this
    }

    /// Replaces the system's power-off (tests).
    pub fn set_hook(&self, delay: Duration, hook: PoweroffFn) {
        *self.countdown.lock().unwrap() = delay;
        *self.poweroff.lock().unwrap() = hook;
        *self.prepare.lock().unwrap() = Arc::new(|| Ok(()));
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap()
    }

    pub fn view(&self) -> AfterView {
        let g = self.lock();
        AfterView {
            after_current: g.after_current,
            upload_after: g.upload_after,
            scheduled_stop: g.schedule.as_ref().map(|s| s.plan),
            stopping: g.waiting.as_ref().map(|w| w.action),
            poweroff_at: g.countdown.as_ref().map(|c| c.at),
            notice: g.notice.clone(),
        }
    }

    /// An automatic update must not restart the app now. A stop scheduled for
    /// later is saved and survives the restart.
    pub fn blocks_restart(&self) -> bool {
        let g = self.lock();
        g.waiting.is_some()
            || g.countdown.is_some()
            || g.powering_off
            || g.schedule
                .as_ref()
                .is_some_and(|s| s.plan.at - now() < GRACE_SECS)
    }

    fn allowed(&self, action: AfterAction) -> Result<(), String> {
        if action == AfterAction::Poweroff && !self.can_poweroff {
            return Err("host poweroff is disabled on this client".into());
        }
        Ok(())
    }

    /// Lets the system ask for its permission now, while someone is there to
    /// answer, and not when it is time to power off.
    fn ask_permission(self: &Arc<Self>, action: AfterAction) {
        if action != AfterAction::Poweroff {
            return;
        }
        let this = Arc::clone(self);
        let prepare = self.prepare.lock().unwrap().clone();
        tokio::task::spawn_blocking(move || {
            if let Err(e) = prepare() {
                this.lock().notice = Some(AfterNotice::NoPermission {
                    error: reborn_core::redact(&e),
                });
            }
        });
    }

    // ───────────── what the user chooses ─────────────

    /// «Cuando termine esta subida» of «Colaborar».
    pub async fn set_after_current(
        self: &Arc<Self>,
        action: Option<AfterAction>,
    ) -> Result<(), String> {
        let Some(action) = action else {
            self.lock().after_current = None;
            self.drain.store(false, Ordering::Release);
            self.cancel_stop().await;
            return Ok(());
        };
        self.allowed(action)?;
        let ctx = self.ctx.read().await.clone();
        if !self.loop_running.load(Ordering::Acquire) || !working(&ctx.availability().await) {
            return Err("nothing_uploading".into());
        }
        self.cancel_stop().await;
        {
            let mut g = self.lock();
            g.notice = None;
            g.after_current = Some(action);
            self.drain.store(true, Ordering::Release);
        }
        self.ask_permission(action);
        Ok(())
    }

    /// The same for the uploads of «Subir».
    pub async fn set_upload_after(self: &Arc<Self>, plan: Option<AfterPlan>) -> Result<(), String> {
        let Some(plan) = plan else {
            self.lock().upload_after = None;
            self.cancel_stop().await;
            return Ok(());
        };
        self.allowed(plan.action)?;
        {
            let mut g = self.lock();
            g.notice = None;
            g.upload_after = Some(plan);
        }
        self.ask_permission(plan.action);
        Ok(())
    }

    /// «Programar la parada». Saved, so it survives closing the app.
    pub async fn set_scheduled_stop(
        self: &Arc<Self>,
        plan: Option<ScheduledStop>,
    ) -> Result<(), String> {
        if let Some(plan) = &plan {
            self.allowed(plan.action)?;
            if let ScheduledStopMode::Window { deadline_at } = plan.mode
                && deadline_at <= plan.at
            {
                return Err("deadline must be later than the scheduled start time".into());
            }
        }
        if let Some(old) = self.lock().schedule.take() {
            old.cancel.cancel();
        }
        self.cancel_stop().await;
        let Some(plan) = plan else {
            self.forget_schedule();
            return Ok(());
        };
        let saved = serde_json::to_vec(&plan)
            .map_err(|e| e.to_string())
            .and_then(|b| write_private(&self.schedule_file, &b).map_err(|e| e.to_string()));
        if let Err(e) = saved {
            self.forget_schedule();
            return Err(reborn_core::redact(&format!("could not save it: {e}")));
        }
        self.lock().notice = None;
        self.start_schedule(plan);
        self.ask_permission(plan.action);
        Ok(())
    }

    /// The user paused or resumed «Colaborar»: their choice replaces any stop
    /// under way (one scheduled for later stays).
    pub fn user_paused_or_resumed(&self) {
        let mut g = self.lock();
        g.after_current = None;
        self.drain.store(false, Ordering::Release);
        self.clear_stop(&mut g);
        g.paused = Paused::default();
        drop(g);
        self.remove(&self.paused_file);
    }

    /// New work was added or resumed: a countdown under way stops, and what it
    /// paused goes on.
    pub async fn new_work(&self) {
        let counting = {
            let g = self.lock();
            g.countdown.is_some() || g.powering_off
        };
        if counting {
            self.cancel_stop().await;
        }
    }

    pub fn dismiss_notice(&self) {
        self.lock().notice = None;
    }

    /// Cancels the stop under way, if any, and resumes what it had paused.
    pub async fn cancel_stop(&self) {
        let paused = {
            let mut g = self.lock();
            if !self.clear_stop(&mut g) {
                return;
            }
            self.drain
                .store(g.after_current.is_some(), Ordering::Release);
            std::mem::take(&mut g.paused)
        };
        self.remove(&self.paused_file);
        self.resume(paused).await;
    }

    /// True when there was something to cancel.
    fn clear_stop(&self, g: &mut Inner) -> bool {
        let waiting = g.waiting.take().map(|w| w.cancel.cancel()).is_some();
        let counting = g.countdown.take().map(|c| c.cancel.cancel()).is_some();
        let off = std::mem::take(&mut g.powering_off);
        // The saved schedule is kept while its stop waits: closing the app
        // then does not lose it.
        if waiting && g.schedule.is_none() {
            self.forget_schedule();
        }
        waiting || counting || off
    }

    // ───────────── start and end of the app ─────────────

    /// Undoes the pauses of the last power-off and starts the saved schedule.
    pub async fn restore(self: &Arc<Self>) {
        if let Some(paused) = self.load::<Paused>(&self.paused_file) {
            self.remove(&self.paused_file);
            self.resume(paused).await;
        }
        if self.lock().schedule.is_some() {
            return;
        }
        let Some(plan) = self.load::<ScheduledStop>(&self.schedule_file) else {
            return;
        };
        if self.allowed(plan.action).is_err() {
            self.forget_schedule();
        } else {
            self.start_schedule(plan);
        }
    }

    /// The app closes: nothing fires any more, but the schedule stays saved,
    /// and so does what an unfinished stop had paused.
    pub fn close(&self) {
        let mut g = self.lock();
        let unfinished = g.waiting.is_some() || g.countdown.is_some();
        if unfinished {
            self.save_paused(&g.paused);
        }
        for token in [
            g.schedule.take().map(|s| s.cancel),
            g.waiting.take().map(|w| w.cancel),
            g.countdown.take().map(|c| c.cancel),
        ]
        .into_iter()
        .flatten()
        {
            token.cancel();
        }
    }

    fn load<T: serde::de::DeserializeOwned>(&self, path: &PathBuf) -> Option<T> {
        let bytes = std::fs::read(path).ok()?;
        serde_json::from_slice(&bytes)
            .inspect_err(|e| tracing::warn!(error = %e, "ignoring a damaged stop file"))
            .ok()
    }

    fn remove(&self, path: &PathBuf) {
        if let Err(e) = std::fs::remove_file(path)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(error = %e, "could not remove a stop file");
        }
    }

    /// Read when the app opens again, so everything goes on by itself.
    fn save_paused(&self, paused: &Paused) {
        if let Ok(bytes) = serde_json::to_vec(paused)
            && let Err(e) = write_private(&self.paused_file, &bytes)
        {
            tracing::warn!(error = %e, "could not save what to resume");
        }
    }

    fn forget_schedule(&self) {
        self.remove(&self.schedule_file);
    }

    // ───────────── events ─────────────

    /// The coordinated loop has nothing in progress, as `drain` asked, or it
    /// ended with an error.
    pub async fn collaborate_drained(self: &Arc<Self>) {
        let (action, waiting) = {
            let mut g = self.lock();
            self.drain.store(false, Ordering::Release);
            (g.after_current.take(), g.waiting.is_some())
        };
        if action.is_none() && !waiting {
            return;
        }
        self.pause_collaborate(action != Some(AfterAction::Pause) || waiting)
            .await;
        if action == Some(AfterAction::Poweroff) && !waiting {
            // «Subir» may still be busy: nothing is cut short.
            self.wait_and_stop(AfterAction::Poweroff, WaitUploads::Queue, None);
        }
    }

    /// An upload of «Subir» ended by itself (done or failed) or was cancelled
    /// by the user, with `remaining` still active.
    fn upload_finished(self: &Arc<Self>, by_itself: bool, remaining: usize) {
        let plan = {
            let mut g = self.lock();
            match g.upload_after {
                Some(_) if !by_itself => {
                    if remaining == 0 {
                        g.upload_after = None;
                    }
                    None
                }
                Some(p) if p.scope == AfterScope::Current || remaining == 0 => {
                    g.upload_after.take()
                }
                _ => None,
            }
        };
        let Some(plan) = plan else { return };
        let paused = self.uploads.pause_all_active();
        if plan.action == AfterAction::Poweroff {
            self.lock().paused.uploads.extend(paused);
            self.wait_and_stop(AfterAction::Poweroff, WaitUploads::No, None);
        }
    }

    // ───────────── the stop itself ─────────────

    fn start_schedule(self: &Arc<Self>, plan: ScheduledStop) {
        let cancel = CancellationToken::new();
        self.lock().schedule = Some(Schedule {
            plan,
            cancel: cancel.clone(),
        });
        let this = Arc::clone(self);
        tokio::spawn(async move {
            if !wait_until(plan.at, &cancel).await {
                return;
            }
            {
                let mut g = this.lock();
                if cancel.is_cancelled() {
                    return;
                }
                g.schedule = None;
                if now() - plan.at > GRACE_SECS {
                    // forgotten before anyone can see the notice
                    this.forget_schedule();
                    g.notice = Some(AfterNotice::Missed {
                        at: plan.at,
                        action: plan.action,
                    });
                    return;
                }
                // It replaces what was chosen for the end of an upload.
                g.after_current = None;
                g.upload_after = None;
            }
            let (uploads, deadline) = match plan.mode {
                ScheduledStopMode::Exact => (WaitUploads::No, Some(plan.at)),
                ScheduledStopMode::FinishCurrent => (WaitUploads::Running, None),
                ScheduledStopMode::Window { deadline_at } => {
                    (WaitUploads::Running, Some(deadline_at))
                }
            };
            // The uploads still waiting for their turn do not start.
            let paused = this.uploads.pause_waiting();
            this.lock().paused.uploads.extend(paused);
            this.wait_and_stop(plan.action, uploads, deadline);
        });
    }

    /// Stops as soon as the work in progress ends, or at `deadline`.
    fn wait_and_stop(
        self: &Arc<Self>,
        action: AfterAction,
        uploads: WaitUploads,
        deadline: Option<i64>,
    ) {
        let cancel = CancellationToken::new();
        {
            let mut g = self.lock();
            if let Some(old) = g.waiting.replace(Waiting {
                action,
                cancel: cancel.clone(),
            }) {
                old.cancel.cancel();
            }
        }
        // The loop answers once its job is delivered, or at once when idle.
        if self.loop_running.load(Ordering::Acquire) {
            self.drain.store(true, Ordering::Release);
        }
        let this = Arc::clone(self);
        tokio::spawn(async move {
            let mut asked = tokio::time::Instant::now();
            loop {
                let late = deadline.is_some_and(|d| now() >= d);
                let mut collaborating = this.collaborating().await;
                if this.observer.lock().await.is_some() {
                    asked = tokio::time::Instant::now();
                } else if asked.elapsed() > ANSWER_LIMIT {
                    collaborating = false;
                }
                if late || !(collaborating || this.uploading(uploads).await) {
                    this.stop_now(action, &cancel).await;
                    return;
                }
                if cancel.is_cancelled() {
                    return;
                }
                if !collaborating {
                    // Nothing in progress there: it takes no new work.
                    this.pause_collaborate(true).await;
                }
                tokio::select! {
                    _ = cancel.cancelled() => return,
                    _ = tokio::time::sleep(TICK) => {}
                }
            }
        });
    }

    /// A job of «Colaborar» is moving, or its result is being delivered.
    async fn collaborating(&self) -> bool {
        if !self.loop_running.load(Ordering::Acquire) {
            return false;
        }
        if self.observer.lock().await.is_none() {
            return self.drain.load(Ordering::Acquire);
        }
        let ctx = self.ctx.read().await.clone();
        working(&ctx.availability().await)
    }

    async fn uploading(&self, which: WaitUploads) -> bool {
        let n = match which {
            WaitUploads::No => 0,
            WaitUploads::Running => self.uploads.running_unpaused_count(),
            WaitUploads::Queue => self.uploads.active_unpaused_count(),
        };
        if n == 0 {
            return false;
        }
        // The pause of «Colaborar» does not stop these uploads.
        let ctx = self.ctx.read().await.clone();
        let mut s = ctx.scheduler.lock().await;
        working(&s.availability_ignoring_pause(jiff::Timestamp::now()))
    }

    /// Pauses «Colaborar»; `undo` remembers it to resume it later.
    async fn pause_collaborate(&self, undo: bool) {
        let ctx = self.ctx.read().await.clone();
        let mut s = ctx.scheduler.lock().await;
        if s.counters.manual_pause {
            return;
        }
        s.set_manual_pause(true);
        if undo {
            self.lock().paused.collaborate = true;
        }
        if let Err(e) = s.save(&ctx.paths.counters_file()) {
            tracing::warn!(error = %e, "could not save the pause");
        }
    }

    async fn resume(&self, paused: Paused) {
        for id in &paused.uploads {
            self.uploads.set_paused(id, false);
        }
        if paused.collaborate {
            let ctx = self.ctx.read().await.clone();
            let mut s = ctx.scheduler.lock().await;
            s.set_manual_pause(false);
            if let Err(e) = s.save(&ctx.paths.counters_file()) {
                tracing::warn!(error = %e, "could not save the resume");
            }
        }
    }

    async fn stop_now(self: &Arc<Self>, action: AfterAction, cancel: &CancellationToken) {
        if cancel.is_cancelled() {
            return;
        }
        self.pause_collaborate(true).await;
        let paused = self.uploads.pause_all_active();
        let late_cancel = {
            let mut g = self.lock();
            if cancel.is_cancelled() {
                // Cancelled in between: what was paused here goes on again.
                Some(Paused {
                    collaborate: std::mem::take(&mut g.paused.collaborate),
                    uploads: paused,
                })
            } else {
                g.paused.uploads.extend(paused);
                g.after_current = None;
                g.upload_after = None;
                g.waiting = None;
                self.drain.store(false, Ordering::Release);
                if g.schedule.is_none() {
                    self.forget_schedule();
                }
                if action == AfterAction::Poweroff {
                    self.start_countdown(&mut g);
                } else {
                    g.paused = Paused::default();
                }
                None
            }
        };
        if let Some(paused) = late_cancel {
            self.resume(paused).await;
        }
    }

    fn start_countdown(self: &Arc<Self>, g: &mut Inner) {
        let delay = *self.countdown.lock().unwrap();
        let cancel = CancellationToken::new();
        if let Some(old) = g.countdown.replace(Countdown {
            at: now() + delay.as_secs().max(1) as i64,
            cancel: cancel.clone(),
        }) {
            old.cancel.cancel();
        }
        let this = Arc::clone(self);
        tokio::spawn(async move {
            tokio::select! {
                _ = cancel.cancelled() => return,
                _ = tokio::time::sleep(delay) => {}
            }
            {
                let mut g = this.lock();
                if cancel.is_cancelled() {
                    return;
                }
                g.countdown = None;
                g.powering_off = true;
            }
            let _ = this.power_off().await;
        });
    }

    /// Powers off without waiting for the countdown.
    pub async fn poweroff_now(self: &Arc<Self>) -> Result<(), String> {
        self.allowed(AfterAction::Poweroff)?;
        {
            let mut g = self.lock();
            self.clear_stop(&mut g);
            g.after_current = None;
            g.upload_after = None;
            g.powering_off = true;
            self.drain.store(false, Ordering::Release);
        }
        self.pause_collaborate(true).await;
        self.power_off().await
    }

    async fn power_off(self: &Arc<Self>) -> Result<(), String> {
        let paused = {
            let more = self.uploads.pause_all_active();
            let mut g = self.lock();
            g.paused.uploads.extend(more);
            g.paused.clone()
        };
        self.save_paused(&paused);
        let run = self.poweroff.lock().unwrap().clone();
        let result = tokio::task::spawn_blocking(move || {
            reborn_transfer::checkpoint::flush_all();
            run()
        })
        .await
        .unwrap_or_else(|e| Err(e.to_string()));
        if let Err(e) = &result {
            let error = reborn_core::redact(e);
            tracing::error!(%error, "host poweroff failed");
            self.remove(&self.paused_file);
            let mut g = self.lock();
            g.powering_off = false;
            g.paused = Paused::default();
            g.notice = Some(AfterNotice::PoweroffFailed { error });
        }
        result
    }
}

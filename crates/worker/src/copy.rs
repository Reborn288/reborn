//! Copy loop (Usenet -> 1Fichier): claims a copy task, checks that every
//! article of the file is there (or rebuilds it with PAR2), uploads it as a
//! guest and reports the link.

use crate::config::write_private;
use crate::coordinated::{CoordError, CoordinatorClient};
use crate::local_remote::VIDEO_EXTENSIONS;
use crate::nzb_repair::NzbRepair;
use crate::nzb_source::NzbFetch;
use crate::onefichier::{OneFichier, UploadError, Uploaded};
use crate::runner::WorkerError;
use futures::TryStreamExt;
use reborn_core::ids::random_name_id;
use reborn_nntp::NntpConfig;
use reborn_nzb::{Nzb, published_file_name};
use reborn_providers::{ByteSource, OpenedStream, SourceError};
use reborn_rar::{Archive, RarError, SetKind, Volume, group_volumes, is_volume_name};
use reborn_transfer::TransferControl;
use reborn_transfer::naming::choose_publish_name;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, Deserialize)]
pub struct CopyAssignment {
    pub task_id: i64,
    pub lease_token: String,
    /// The file of the NZB to upload: it can hold several.
    pub publish_name: String,
    pub size: u64,
    /// `None` for an NZB imported from outside: `size` is then only what its
    /// articles add up to.
    pub sha256: Option<String>,
}

/// What the worker has left for one copy; `None` is no limit.
#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct CopyRoom {
    #[serde(rename = "copy_max_bytes", skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
    #[serde(rename = "copy_max_secs", skip_serializing_if = "Option::is_none")]
    pub secs: Option<u64>,
}

/// The copy in progress, for a program that is about to end.
#[derive(Default)]
pub struct CopySlot {
    quit: std::sync::Mutex<CancellationToken>,
    pub(crate) running: tokio::sync::Mutex<()>,
    /// The download account was rejected: no more copies until the loop
    /// starts again or a Usenet password is saved. Other jobs do not need it.
    pub(crate) rejected: AtomicBool,
    /// No other copy before this, after one that failed for a passing
    /// reason. Other jobs go on.
    pub(crate) rest_until: std::sync::Mutex<Option<std::time::Instant>>,
}

impl CopySlot {
    pub(crate) fn quit(&self) -> CancellationToken {
        self.quit.lock().unwrap().clone()
    }

    /// The program goes on after all.
    pub fn reopen(&self) {
        *self.quit.lock().unwrap() = CancellationToken::new();
    }

    /// Cuts the copy in progress and waits, not for long, until it is given
    /// back. No other starts until [`Self::reopen`].
    pub async fn give_back(&self) {
        self.quit().cancel();
        let _ = tokio::time::timeout(Duration::from_secs(5), self.running.lock()).await;
    }
}

/// Runs copy tasks against a coordinator.
pub struct CopyRunner {
    pub client: Arc<CoordinatorClient>,
    pub nntp: NntpConfig,
    /// Other download accounts, asked for the articles `nntp` lacks.
    pub fallbacks: Vec<NntpConfig>,
    pub fetch: NzbFetch,
    pub onefichier: OneFichier,
    pub renew_every: Duration,
    /// How long a second of the waits between tries lasts (tests shorten it).
    pub second: Duration,
}

/// Seconds before each try of a request the task cannot go on without.
const TRIES: [u32; 5] = [0, 1, 5, 15, 60];

/// Seconds a stopping worker waits for the answer to a whole upload. Short,
/// to give the task back before [`CopySlot::give_back`] or Docker (10 s) end.
const STOP_WAIT: u32 = 3;
/// How long an undelivered link is tried. Meanwhile nothing else is copied.
const KEEP_SECS: i64 = 24 * 3600;
/// Longest that a 404 may only mean that the coordinator restarts.
const RESTART_SECS: i64 = 30 * 60;

/// Answers to a size or a name that the coordinator cannot take.
const REFUSED: [&str; 3] = ["HTTP 400", "HTTP 413", "HTTP 422"];

/// The task is not ours any more, or this worker is not accepted. Any other
/// HTTP answer is worth another try, also a 404: a proxy gives it while the
/// coordinator restarts.
fn lost(e: &CoordError) -> bool {
    match e {
        CoordError::Http(m) => m == "HTTP 409" || m == "lease_lost",
        _ => true,
    }
}

/// What [`CopyRunner::run`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ran {
    /// There was no task.
    Nothing,
    /// It worked on one without finishing a new copy.
    Tried,
    Copied,
}

/// An uploaded file whose link the coordinator does not have yet.
#[derive(Serialize, Deserialize)]
struct Finished {
    task_id: i64,
    lease_token: String,
    size: u64,
    /// Where 1Fichier tells the link.
    end: String,
    uploaded: Option<Uploaded>,
    at: i64,
}

impl Finished {
    /// `Err` when the file is there but cannot be read now.
    fn load(path: &Path) -> std::io::Result<Option<Self>> {
        let json = match std::fs::read(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            read => read?,
        };
        let finished = serde_json::from_slice(&json).ok();
        let finished = finished.filter(|f: &Self| f.age() <= KEEP_SECS);
        if finished.is_none() {
            tracing::warn!("dropping the link of a copy: too old or damaged");
            std::fs::remove_file(path)?;
        }
        Ok(finished)
    }

    fn age(&self) -> i64 {
        jiff::Timestamp::now().as_second() - self.at
    }

    fn save(&self, path: Option<&Path>) {
        let Some(path) = path else { return };
        let json = serde_json::to_vec(self).expect("plain data");
        if let Err(e) = write_private(path, &json) {
            tracing::warn!(error = %e, "the link of the copy is only in memory");
        }
    }
}

/// What a copy uploads.
struct Found {
    source: Arc<dyn ByteSource>,
    size: u64,
    /// It had to be rebuilt, which is not to be done many times.
    repaired: bool,
    /// Its name when it is inside volumes.
    name: Option<String>,
}

impl From<RarError> for UploadError {
    fn from(e: RarError) -> Self {
        match e {
            RarError::Source(e) => e.into(),
            e => UploadError::Task(e.to_string()),
        }
    }
}

/// Ranges from here on are the film; shorter ones, the headers of the archive.
const LONG_RANGE: u64 = 1024 * 1024;
/// Read at most after the film in a volume. There is usually less, and once at
/// the end its connections close before those of the next volume open.
const MAX_REST: usize = 16 * 1024 * 1024;

/// A volume whose long ranges are read with all the connections: a range of an
/// NZB comes one article at a time, some 1 MB/s.
struct InParallel(Arc<dyn ByteSource>);

#[async_trait::async_trait]
impl ByteSource for InParallel {
    async fn open(&self, offset: u64) -> Result<OpenedStream, SourceError> {
        self.0.open(offset).await
    }

    async fn open_range(&self, start: u64, end: u64) -> Result<OpenedStream, SourceError> {
        if end.saturating_sub(start) < LONG_RANGE {
            return self.0.open_range(start, end).await;
        }
        let mut opened = self.0.open(start).await?;
        let left = end.saturating_sub(opened.start_offset);
        let state = (opened.stream, left);
        opened.stream = Box::pin(futures::stream::try_unfold(
            state,
            |(mut stream, left)| async move {
                if left == 0 {
                    return Ok(None);
                }
                let Some(mut chunk) = stream.try_next().await? else {
                    return Ok(None);
                };
                chunk.truncate(usize::try_from(left).unwrap_or(usize::MAX));
                let left = left - chunk.len() as u64;
                let mut spare = if left == 0 { MAX_REST } else { 0 };
                while spare > 0
                    && let Ok(Some(rest)) = stream.try_next().await
                {
                    spare = spare.saturating_sub(rest.len());
                }
                Ok(Some((chunk, (stream, left))))
            },
        ));
        Ok(opened)
    }
}

fn is_video(name: &str) -> bool {
    name.rsplit_once('.')
        .is_some_and(|(_, ext)| VIDEO_EXTENSIONS.contains(&&*ext.to_ascii_lowercase()))
}

/// The video that is over two thirds of `whole`, all that the NZB has for its
/// title. Any less may be one of two parts of the film.
fn main_video(
    archive: Archive,
    whole: u64,
) -> Result<(Arc<dyn ByteSource>, u64, String), UploadError> {
    let members = archive.members.iter().enumerate();
    let video = members
        .filter(|(_, m)| {
            is_video(m.file_name()) && m.size.saturating_mul(3) > whole.saturating_mul(2)
        })
        .max_by_key(|(_, m)| m.size);
    let (i, member) = video.ok_or_else(|| {
        UploadError::Task("the volumes do not have one main video of that title".into())
    })?;
    let (size, name) = (member.size, member.file_name().to_string());
    Ok((Arc::new(archive.source(i)?), size, name))
}

impl CopyRunner {
    /// [`Self::run`] with nobody to pause it and nowhere to keep a link.
    pub async fn run_once(&self, stop: &CancellationToken) -> Result<bool, WorkerError> {
        let ran = self.run(stop, &TransferControl::new(), None).await?;
        Ok(ran != Ran::Nothing)
    }

    /// Tries once to deliver the link left in `keep`. True when nothing is
    /// left there: until then no other copy may start. It moves no file, so
    /// it does not wait for the schedule nor for a free slot.
    pub async fn deliver_kept(&self, stop: &CancellationToken, keep: &Path) -> bool {
        let finished = match Finished::load(keep) {
            Ok(Some(finished)) => finished,
            Ok(None) => return true,
            Err(e) => {
                tracing::warn!(error = %e, "the link of a copy cannot be read");
                return false;
            }
        };
        let deliver = async {
            // Refused once the lease ends, but the link is still accepted
            // while nobody else takes the file.
            let _ = self
                .client
                .copy_renew(finished.task_id, &finished.lease_token, None)
                .await;
            self.deliver(finished, Some(keep), &TRIES[..1]).await
        };
        tokio::select! {
            out = deliver => if let Err(e) = out {
                let error = reborn_core::redact(e.message());
                tracing::warn!(%error, "finished copy not delivered");
            },
            _ = stop.cancelled() => {}
        }
        !keep.exists()
    }

    /// Claims one task, if there is one, and runs it.
    pub async fn run(
        &self,
        stop: &CancellationToken,
        control: &TransferControl,
        keep: Option<&Path>,
    ) -> Result<Ran, WorkerError> {
        let room = Some(CopyRoom::default());
        let claim = self.client.claim(false, false, false, None, room).await;
        let claim = claim.map_err(|e| WorkerError::Other(e.to_string()))?;
        match claim.copy {
            Some(a) => self.run_assigned(&a, stop, control, keep, async {}).await,
            None => Ok(Ran::Nothing),
        }
    }

    /// Runs a task to the end once it is its `turn`, with nothing left in
    /// `keep` (see [`Self::deliver_kept`]). An upload cannot be resumed, so a
    /// pause of `control` gives it back. An error when the caller has to wait
    /// before asking again, or stop if it is an account problem.
    pub async fn run_assigned<T>(
        &self,
        a: &CopyAssignment,
        stop: &CancellationToken,
        control: &TransferControl,
        keep: Option<&Path>,
        turn: impl Future<Output = T>,
    ) -> Result<Ran, WorkerError> {
        self.onefichier.whole.store(false, Ordering::Relaxed);
        let before = self.sent();
        let out = tokio::select! {
            out = async {
                let _turn = turn.await;
                self.run_assignment(a, keep).await
            } => out,
            // Not ours any more: there is nobody to tell.
            _ = self.hold_lease(a) => {
                return Err(WorkerError::Other("the copy lost its lease".into()));
            }
            why = self.cut(stop, control, keep) => {
                if keep.is_some_and(Path::exists) {
                    return Ok(Ran::Tried);
                }
                let sent = serde_json::json!({
                    "bytes": self.sent() - before,
                    "secs": self.onefichier.began.lock().unwrap().elapsed().as_secs(),
                });
                tracing::info!(task = a.task_id, why, "copy given back");
                self.fail(a, why, true, Some(sent)).await;
                return Ok(Ran::Tried);
            }
        };
        let Err(e) = out else {
            return Ok(Ran::Copied);
        };
        let release = !matches!(e, UploadError::Task(_));
        let message = reborn_core::redact(e.message());
        tracing::warn!(task = a.task_id, release, error = %message, "copy failed");
        // A finished upload is still ours to deliver.
        if !keep.is_some_and(Path::exists) {
            self.fail(a, &message, release, None).await;
        }
        match e {
            UploadError::Task(_) => Ok(Ran::Tried),
            UploadError::Worker(_) => Err(WorkerError::Other(message)),
            UploadError::Account(_) => Err(WorkerError::AccountProblem(message)),
        }
    }

    fn sent(&self) -> u64 {
        let progress = &self.onefichier.progress;
        progress.bytes_uploaded.load(Ordering::Relaxed)
    }

    async fn fail(
        &self,
        a: &CopyAssignment,
        error: &str,
        release: bool,
        paused: Option<serde_json::Value>,
    ) {
        let told = self
            .client
            .copy_fail(a.task_id, &a.lease_token, error, release, paused)
            .await;
        if let Err(e) = told {
            tracing::warn!(task = a.task_id, error = %e, "the coordinator does not know");
        }
    }

    /// Ends when the copy has to be cut, with the reason. One already sent to
    /// the end costs no more traffic: a pause lets it finish, and a stop
    /// gives it a moment.
    async fn cut(
        &self,
        stop: &CancellationToken,
        control: &TransferControl,
        keep: Option<&Path>,
    ) -> &'static str {
        let whole = || self.onefichier.whole.load(Ordering::Relaxed);
        let paused = async {
            control.paused().await;
            if whole() {
                std::future::pending::<()>().await;
            }
        };
        tokio::select! {
            _ = paused => "paused",
            _ = stop.cancelled() => {
                if whole() && !keep.is_some_and(Path::exists) {
                    tokio::time::sleep(self.second * STOP_WAIT).await;
                }
                "worker stopped"
            }
        }
    }

    /// Renews the lease while the task runs. Ends when it is lost, unless the
    /// file is already sent: the coordinator accepts a late link.
    async fn hold_lease(&self, a: &CopyAssignment) {
        loop {
            tokio::time::sleep(self.renew_every).await;
            let renewed = self
                .client
                .copy_renew(a.task_id, &a.lease_token, None)
                .await;
            let whole = self.onefichier.whole.load(Ordering::Relaxed);
            if renewed.is_err_and(|e| lost(&e)) && !whole {
                return;
            }
        }
    }

    /// The task's NZB. It may be gone for good, so in the end it spends an
    /// attempt, but slowly: an outage must not go through the whole queue.
    async fn nzb(&self, a: &CopyAssignment) -> Result<Vec<u8>, UploadError> {
        let mut last = String::new();
        for wait in TRIES {
            tokio::time::sleep(self.second * wait).await;
            match self.client.copy_nzb(a.task_id, &a.lease_token).await {
                Ok(xml) => return Ok(xml),
                Err(e) => {
                    last = e.to_string();
                    if lost(&e) {
                        break;
                    }
                }
            }
        }
        Err(UploadError::Task(format!("no nzb: {last}")))
    }

    /// Asks whether the file still has to be uploaded. It may have been
    /// repaired by now, so an outage of a moment does not throw it away.
    async fn ask_first(&self, a: &CopyAssignment, file: &Found) -> Result<(), UploadError> {
        let file = Some((file.size, file.name.as_deref()));
        let mut last = String::new();
        for wait in TRIES {
            tokio::time::sleep(self.second * wait).await;
            let told = self.client.copy_renew(a.task_id, &a.lease_token, file);
            let Err(e) = told.await else { return Ok(()) };
            last = e.to_string();
            // It will never take this size or name: not a fault of the worker.
            if matches!(&e, CoordError::Http(m) if REFUSED.contains(&&**m)) {
                return Err(UploadError::Task(format!("size or name refused: {last}")));
            }
            if lost(&e) {
                break;
            }
        }
        Err(UploadError::Worker(format!(
            "not to be uploaded now: {last}"
        )))
    }

    /// The file of the task. Of an imported NZB it may be inside volumes,
    /// which are read as the upload goes on, without extracting them to disk.
    async fn open(&self, a: &CopyAssignment, repair: &NzbRepair) -> Result<Found, UploadError> {
        let names = repair.files().iter();
        let names: Vec<_> = names
            .map(|f| published_file_name(&f.subject).to_string())
            .enumerate()
            .collect();
        let of_task = |i: &usize| names[*i].1 == a.publish_name;
        let set = if a.sha256.is_none() && is_volume_name(&a.publish_name) {
            let mut sets = group_volumes(&names).into_iter();
            sets.find(|set| set.volumes.iter().any(of_task))
        } else {
            None
        };
        if set.as_ref().is_some_and(|set| !set.complete) {
            return Err(UploadError::Task(RarError::MissingVolume.to_string()));
        }
        let indices = match &set {
            Some(set) => set.volumes.clone(),
            // One piece of an archive that cannot be read here is no film.
            None if a.sha256.is_none() && !is_video(&a.publish_name) => {
                return Err(UploadError::Task("not a video nor a set of volumes".into()));
            }
            None => (0..names.len()).find(of_task).into_iter().collect(),
        };
        if indices.is_empty() {
            return Err(UploadError::Task("the file is not in the nzb".into()));
        }
        let (mut opened, repaired) = repair
            .open_complete(&indices, self.fetch.clone(), self.second)
            .await?;
        let Some(set) = set else {
            let (source, size) = opened.remove(0);
            return Ok(Found {
                source,
                size,
                repaired,
                name: None,
            });
        };
        // Plain pieces do not tell how many they are: only the last is smaller.
        let (first, last) = (opened.first(), opened.last());
        if set.kind == SetKind::Split && last.map(|v| v.1) >= first.map(|v| v.1) {
            return Err(UploadError::Task(RarError::MissingVolume.to_string()));
        }
        let volumes = opened.into_iter();
        let volumes = volumes.map(|(s, size)| Volume::new(Arc::new(InParallel(s)), size));
        let archive = Archive::open(set.kind, volumes.collect(), None, &set.name).await;
        let video = archive.map_err(UploadError::from);
        let video = video.and_then(|archive| main_video(archive, a.size));
        let (source, size, name) = video.map_err(|e| if repaired { e.spent() } else { e })?;
        Ok(Found {
            source,
            size,
            repaired,
            name: Some(name),
        })
    }

    async fn run_assignment(
        &self,
        a: &CopyAssignment,
        keep: Option<&Path>,
    ) -> Result<(), UploadError> {
        let xml = self.nzb(a).await?;
        let nzb = Nzb::parse(&xml).map_err(|e| UploadError::Task(format!("bad nzb: {e}")))?;
        let repair = NzbRepair::new(self.nntp.clone(), self.fallbacks.clone(), nzb.files);
        let file = self.open(a, &repair).await?;
        let size = file.size;
        if a.sha256.is_some() && size != a.size {
            return Err(UploadError::Task(format!("size {size}, not {}", a.size)));
        }
        // The task ends here, before anything is uploaded, when 1Fichier
        // already has that file: of an imported NZB only now is it known.
        let spent = |e: UploadError| if file.repaired { e.spent() } else { e };
        self.ask_first(a, &file).await.map_err(spent)?;
        let name = file.name.as_deref().unwrap_or(&a.publish_name);
        let name = choose_publish_name(name, &random_name_id(), 0, 1);
        let end = self
            .onefichier
            .send(&*file.source, size, a.sha256.as_deref(), &name)
            .await
            .map_err(spent)?;
        let finished = Finished {
            task_id: a.task_id,
            lease_token: a.lease_token.clone(),
            size,
            end: end.into(),
            uploaded: None,
            at: jiff::Timestamp::now().as_second(),
        };
        let out = self.deliver(finished, keep, &TRIES).await;
        // Without a copy on disk there is no later.
        let kept = keep.is_some_and(Path::exists);
        out.map_err(|e| if kept { e } else { e.spent() })
    }

    /// Asks for the link of an uploaded file and reports it. `Worker`: it
    /// stays in `keep` for later; otherwise it is over.
    async fn deliver(
        &self,
        mut f: Finished,
        keep: Option<&Path>,
        tries: &[u32],
    ) -> Result<(), UploadError> {
        f.save(keep);
        let out = self.try_deliver(&mut f, keep, tries).await;
        if !matches!(out, Err(UploadError::Worker(_)))
            && let Some(path) = keep
        {
            let _ = std::fs::remove_file(path);
        }
        out
    }

    async fn try_deliver(
        &self,
        f: &mut Finished,
        keep: Option<&Path>,
        tries: &[u32],
    ) -> Result<(), UploadError> {
        let uploaded = match &f.uploaded {
            Some(uploaded) => uploaded.clone(),
            None => {
                let end = reqwest::Url::parse(&f.end)
                    .map_err(|_| UploadError::Task("bad saved address".into()))?;
                let uploaded = self.onefichier.link(&end, f.size).await?;
                f.uploaded = Some(uploaded.clone());
                f.save(keep);
                uploaded
            }
        };
        let report = serde_json::json!({
            "lease_token": f.lease_token,
            "staging_url": uploaded.download,
            "remove_code": uploaded.remove_code,
            "size": f.size,
            "whirlpool": uploaded.whirlpool,
        });
        // The coordinator takes the same report twice: a finished upload is
        // not repeated because it was away for a moment.
        for wait in tries {
            tokio::time::sleep(self.second * *wait).await;
            let Err(e) = self.client.copy_report(f.task_id, &report).await else {
                return Ok(());
            };
            let refused = match &e {
                CoordError::Http(m) if m == "HTTP 400" => true,
                // Not a restart any more: the task was deleted.
                CoordError::Http(m) if m == "HTTP 404" => f.age() > RESTART_SECS,
                e => lost(e),
            };
            if refused {
                return Err(UploadError::Task(e.to_string()));
            }
            tracing::warn!(task = f.task_id, error = %e, "copy not reported");
        }
        Err(UploadError::Worker("the link could not be reported".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use futures::{StreamExt, stream};
    use std::sync::Mutex;

    /// Writes down how it is read, and `end` when it is read whole: what comes
    /// after that is damaged.
    struct Volume(Bytes, Arc<Mutex<Vec<&'static str>>>);

    impl Volume {
        fn from(&self, start: u64, how: &'static str) -> OpenedStream {
            self.1.lock().unwrap().push(how);
            let log = Arc::clone(&self.1);
            let chunks: Vec<_> = self
                .0
                .slice(start as usize..)
                .chunks(700_000)
                .map(Bytes::copy_from_slice)
                .collect();
            let end = stream::poll_fn(move |_| {
                log.lock().unwrap().push("end");
                std::task::Poll::Ready(Some(Err(SourceError::Changed)))
            });
            OpenedStream {
                stream: stream::iter(chunks).map(Ok).chain(end).boxed(),
                start_offset: start,
                validators: Default::default(),
                range_supported: true,
                name_hints: Default::default(),
            }
        }
    }

    #[async_trait::async_trait]
    impl ByteSource for Volume {
        async fn open(&self, start: u64) -> Result<OpenedStream, SourceError> {
            Ok(self.from(start, "parallel"))
        }
        async fn open_range(&self, start: u64, _: u64) -> Result<OpenedStream, SourceError> {
            Ok(self.from(start, "one by one"))
        }
    }

    #[tokio::test]
    async fn the_film_in_a_volume_is_read_in_parallel_and_the_volume_to_its_end() {
        let data = Bytes::from(reborn_testkit::synthetic::bytes(1, 0, 3_000_000));
        let log = Arc::default();
        let volume = InParallel(Arc::new(Volume(data.clone(), Arc::clone(&log))));
        volume.open_range(0, 100).await.unwrap();
        let film = volume.open_range(50, 2_500_000).await.unwrap();
        let film: Vec<Bytes> = film.stream.try_collect().await.unwrap();
        assert_eq!(film.concat(), data[50..2_500_000]);
        assert_eq!(*log.lock().unwrap(), ["one by one", "parallel", "end"]);
    }
}

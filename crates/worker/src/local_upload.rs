//! Local uploads («Subir» tab): files on this computer → Usenet → NZB and
//! manifest on disk. No origin service and, for now, no coordinator: the
//! caller (the desktop app) has already normalized the names with the media
//! renamer, so the manifest and the NZB file carry the same names as the
//! renamer would give them. Publication itself is identical to every other
//! job (random names, container sanitizing, PAR2, checkpoints).

use crate::config::write_private;
use crate::runner::{JobResult, RunObserver, WorkerContext, WorkerError, stable_id};
use reborn_providers::{LocalFileSource, local_file_validators};
use reborn_transfer::engine::FileInput;
use reborn_transfer::naming::{Manifest, sanitize_file_name};
use reborn_transfer::{Progress, ProgressSnapshot, TransferControl, TransferError};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Automatic resumptions after retryable errors (network, server busy).
const MAX_ATTEMPTS: u32 = 5;
/// Finished uploads kept in the list (the oldest go first).
const MAX_FINISHED: usize = 200;

/// One file of a local upload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalFile {
    /// Absolute path on this computer. Never sent anywhere.
    pub path: PathBuf,
    /// Name recorded in the manifest (already normalized by the caller).
    pub name: String,
    /// Logical folders, e.g. `["Dark (2017)", "Temporada 2"]`.
    #[serde(default)]
    pub folder: Vec<String>,
}

/// What to upload: the files of one movie or episode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalJob {
    /// Normalized title, used for the NZB and manifest file names.
    pub title: String,
    pub files: Vec<LocalFile>,
    /// Upload account to post with (a profile name); `None` = every upload
    /// account, like coordinator jobs.
    #[serde(default)]
    pub account: Option<String>,
}

/// A local file checked before the upload: its size and modification time.
struct Checked {
    size: u64,
    mtime: Option<u64>,
}

fn invalid(msg: &str) -> WorkerError {
    WorkerError::Other(msg.to_string())
}

/// A name the manifest can hold: one plain path component.
fn valid_component(name: &str) -> bool {
    !name.trim().is_empty()
        && name.len() <= 255
        && !name.contains(['/', '\\'])
        && name != "."
        && name != ".."
        && !name.chars().any(char::is_control)
}

impl LocalJob {
    fn check(&self) -> Result<Vec<Checked>, WorkerError> {
        if self.files.is_empty() {
            return Err(invalid("local upload without files"));
        }
        if self.files.len() > 1000 {
            return Err(invalid("local upload with too many files"));
        }
        let mut names = std::collections::HashSet::new();
        self.files
            .iter()
            .map(|f| {
                if !f.path.is_absolute() {
                    return Err(invalid("local upload path is not absolute"));
                }
                if !valid_component(&f.name) || !f.folder.iter().all(|c| valid_component(c)) {
                    return Err(invalid("invalid name in local upload"));
                }
                if !names.insert((f.folder.clone(), f.name.clone())) {
                    return Err(invalid("duplicate name in local upload"));
                }
                let (size, mtime) = local_file_validators(&f.path)?;
                if size == 0 {
                    return Err(invalid("empty file in local upload"));
                }
                Ok(Checked { size, mtime })
            })
            .collect()
    }

    /// Stable id: the same files (path, size, modification time) get the
    /// same id, so an interrupted upload resumes from its checkpoints.
    fn id_of(&self, checked: &[Checked]) -> String {
        let mut parts: Vec<String> = vec!["local".into()];
        // checkpoints are per server: another account is another job
        if let Some(a) = &self.account {
            parts.push(format!("account:{a}"));
        }
        for (f, c) in self.files.iter().zip(checked) {
            parts.push(f.path.to_string_lossy().into_owned());
            parts.push(c.size.to_string());
            parts.push(c.mtime.map(|m| m.to_string()).unwrap_or_default());
        }
        let refs: Vec<&str> = parts.iter().map(String::as_str).collect();
        stable_id(&refs)
    }

    /// Checks the files and returns the job's stable id.
    pub fn job_id(&self) -> Result<String, WorkerError> {
        let checked = self.check()?;
        Ok(self.id_of(&checked))
    }
}

impl WorkerContext {
    /// Uploads local files with the configured Usenet upload account(s) and
    /// writes the NZB and manifest to the output folder, named after
    /// `job.title`. Shares the transfer slots, schedule and quotas with
    /// coordinator jobs.
    pub async fn run_local(
        &self,
        job: &LocalJob,
        control: &TransferControl,
        observer: Option<Arc<RunObserver>>,
        max_attempts: u32,
    ) -> Result<JobResult, WorkerError> {
        let r = self
            .run_local_inner(job, control, observer, max_attempts)
            .await;
        match &r {
            Ok(_) => self.status.clear_error(),
            Err(WorkerError::Transfer(TransferError::Cancelled)) => {}
            Err(_) if control.is_cancelled() => {}
            Err(e) => self.status.record_worker_error(e, false),
        }
        r
    }

    async fn run_local_inner(
        &self,
        job: &LocalJob,
        control: &TransferControl,
        observer: Option<Arc<RunObserver>>,
        max_attempts: u32,
    ) -> Result<JobResult, WorkerError> {
        let checked = job.check()?;
        let job_id = job.id_of(&checked);
        let count = job.files.len();
        let progress: Vec<Arc<Progress>> =
            (0..count).map(|_| Arc::new(Progress::default())).collect();
        if let Some(o) = &observer {
            *o.progress.lock().unwrap() = progress.clone();
            *o.files.lock().unwrap() = job
                .files
                .iter()
                .zip(&checked)
                .map(|(f, c)| (f.name.clone(), Some(c.size)))
                .collect();
            o.queued.store(true, Ordering::Relaxed);
        }
        // Respect the simultaneous-transfer limit (queued until a slot frees).
        let _slot = tokio::select! {
            p = Arc::clone(&self.job_slots).acquire_owned() => p.map_err(|_| WorkerError::Other("worker shutting down".into()))?,
            _ = control.token().cancelled() => return Err(WorkerError::Transfer(TransferError::Cancelled)),
        };
        let _transfer = tokio::select! {
            guard = self.replica.begin_transfer() => guard,
            _ = control.token().cancelled() => return Err(WorkerError::Transfer(TransferError::Cancelled)),
        };
        if let Some(o) = &observer {
            o.queued.store(false, Ordering::Relaxed);
        }
        let plan = self.plan_accounts_only(false, job.account.as_deref())?;
        let engine = self.engine(&plan, true)?;

        let accounted = Arc::new(std::sync::Mutex::new((0u64, 0u64)));
        let started = std::time::Instant::now();
        let supervisor =
            self.spawn_supervisor(control.clone(), progress.clone(), Arc::clone(&accounted));
        let result = async {
            let mut attempt = 0;
            loop {
                let inputs: Vec<FileInput> = job
                    .files
                    .iter()
                    .zip(&checked)
                    .enumerate()
                    .map(|(i, (f, c))| FileInput {
                        file_id: stable_id(&[
                            "file",
                            &job_id,
                            &i.to_string(),
                            &f.name,
                            &c.size.to_string(),
                        ]),
                        job_id: job_id.clone(),
                        file_index: i,
                        file_count: count,
                        original_name: f.name.clone(),
                        path: f.folder.clone(),
                        size: c.size,
                        source: Arc::new(LocalFileSource::new(&f.path)),
                    })
                    .collect();
                match reborn_transfer::job::transfer_job_with_observer(
                    &engine, &job_id, inputs, control, &progress, None,
                )
                .await
                {
                    Ok(o) => return Ok(o),
                    Err(e) if e.is_account_problem() => {
                        return Err(WorkerError::AccountProblem(e.to_string()));
                    }
                    Err(e)
                        if e.is_retryable()
                            && attempt + 1 < max_attempts
                            && !control.is_cancelled() =>
                    {
                        attempt += 1;
                        tracing::warn!(attempt, error = %e, "local upload interrupted; resuming from checkpoint");
                        self.status
                            .record_worker_error(&WorkerError::Transfer(e), true);
                        tokio::time::sleep(self.overrides.retry_base * attempt).await;
                    }
                    Err(e) => return Err(e.into()),
                }
            }
        }
        .await;
        supervisor.abort();
        self.settle_accounting(&progress, &accounted, started, result.is_ok())
            .await;
        let outcome = result?;
        let dir = self.output_dir();
        let xml = outcome
            .nzb
            .to_xml()
            .map_err(|e| WorkerError::Other(e.to_string()))?;
        let (nzb_path, manifest_path) =
            export_named(&dir, &job.title, &job_id, &xml, &outcome.manifest)?;
        Ok(JobResult {
            job_id,
            nzb_path,
            manifest_path,
            nzb_xml: xml,
            outcome,
        })
    }
}

/// Writes `<title>.nzb` and `<title>.manifest.json`. If those names belong
/// to another job, the short job id is added: `<title> [1a2b3c4d].nzb`.
fn export_named(
    dir: &Path,
    title: &str,
    job_id: &str,
    xml: &str,
    manifest: &Manifest,
) -> Result<(PathBuf, PathBuf), WorkerError> {
    std::fs::create_dir_all(dir)?;
    let mut base = sanitize_file_name(title);
    if base.is_empty() {
        base = job_id.to_string();
    }
    let paths = |b: &str| {
        (
            dir.join(format!("{b}.nzb")),
            dir.join(format!("{b}.manifest.json")),
        )
    };
    let ours = |manifest_path: &Path| {
        std::fs::read(manifest_path)
            .ok()
            .and_then(|b| serde_json::from_slice::<Manifest>(&b).ok())
            .is_some_and(|m| m.job_id == job_id)
    };
    let (mut nzb, mut man) = paths(&base);
    if (nzb.exists() || man.exists()) && !ours(&man) {
        (nzb, man) = paths(&format!("{base} [{}]", &job_id[..8.min(job_id.len())]));
    }
    write_private(&nzb, xml.as_bytes())?;
    write_private(&man, &serde_json::to_vec_pretty(manifest).unwrap())?;
    Ok((nzb, man))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LocalUploadState {
    Queued,
    Running,
    Done,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Serialize)]
pub struct LocalUploadFileView {
    pub name: String,
    pub folder: Vec<String>,
    pub size: u64,
}

/// What the UI shows of a local upload. Paths are local to this computer.
#[derive(Debug, Clone, Serialize)]
pub struct LocalUploadView {
    pub id: String,
    pub title: String,
    /// Upload account chosen (`None` = all of them).
    pub account: Option<String>,
    pub files: Vec<LocalUploadFileView>,
    pub total_bytes: u64,
    pub state: LocalUploadState,
    pub progress: ProgressSnapshot,
    pub nzb_path: Option<String>,
    pub manifest_path: Option<String>,
    pub error: Option<String>,
    pub warnings: Vec<String>,
    pub created_at: i64,
    pub finished_at: Option<i64>,
}

struct Entry {
    view: LocalUploadView,
    observer: Arc<RunObserver>,
    control: TransferControl,
}

impl Entry {
    fn active(&self) -> bool {
        matches!(
            self.view.state,
            LocalUploadState::Queued | LocalUploadState::Running
        )
    }

    fn snapshot(&self) -> LocalUploadView {
        let mut v = self.view.clone();
        if self.active() {
            v.progress = self.observer.totals();
            v.state = if self.observer.queued.load(Ordering::Relaxed) {
                LocalUploadState::Queued
            } else {
                LocalUploadState::Running
            };
        }
        v
    }
}

/// The list of local uploads of this session (in memory: an upload
/// interrupted by closing the app resumes from its checkpoints when the same
/// files are added again).
#[derive(Default)]
pub struct LocalUploads {
    entries: Mutex<Vec<Entry>>,
}

impl LocalUploads {
    /// Queues `job` on `ctx` and returns its id.
    pub fn start(
        self: &Arc<Self>,
        ctx: Arc<WorkerContext>,
        job: LocalJob,
    ) -> Result<String, WorkerError> {
        let uploads = ctx.config.upload_profiles();
        if uploads.is_empty() {
            return Err(WorkerError::NotConfigured("Usenet upload profile".into()));
        }
        if let Some(a) = &job.account
            && !uploads.iter().any(|p| &p.name == a)
        {
            return Err(WorkerError::NotConfigured(format!(
                "Usenet upload profile '{a}'"
            )));
        }
        let checked = job.check()?;
        let id = job.id_of(&checked);
        let mut entries = self.entries.lock().unwrap();
        if entries.iter().any(|e| e.view.id == id && e.active()) {
            return Err(invalid("already_uploading"));
        }
        entries.retain(|e| e.view.id != id);
        let observer = Arc::new(RunObserver::default());
        observer.queued.store(true, Ordering::Relaxed);
        let control = TransferControl::new();
        entries.push(Entry {
            view: LocalUploadView {
                id: id.clone(),
                title: job.title.clone(),
                account: job.account.clone(),
                files: job
                    .files
                    .iter()
                    .zip(&checked)
                    .map(|(f, c)| LocalUploadFileView {
                        name: f.name.clone(),
                        folder: f.folder.clone(),
                        size: c.size,
                    })
                    .collect(),
                total_bytes: checked.iter().map(|c| c.size).sum(),
                state: LocalUploadState::Queued,
                progress: ProgressSnapshot::default(),
                nzb_path: None,
                manifest_path: None,
                error: None,
                warnings: Vec::new(),
                created_at: jiff::Timestamp::now().as_second(),
                finished_at: None,
            },
            observer: Arc::clone(&observer),
            control: control.clone(),
        });
        drop(entries);
        let me = Arc::clone(self);
        let job_id = id.clone();
        tokio::spawn(async move {
            let r = ctx
                .run_local(&job, &control, Some(Arc::clone(&observer)), MAX_ATTEMPTS)
                .await;
            me.finish(&job_id, &observer, r);
        });
        Ok(id)
    }

    fn finish(&self, id: &str, observer: &RunObserver, r: Result<JobResult, WorkerError>) {
        let mut entries = self.entries.lock().unwrap();
        let Some(e) = entries.iter_mut().find(|e| e.view.id == id) else {
            return;
        };
        e.view.progress = observer.totals();
        e.view.finished_at = Some(jiff::Timestamp::now().as_second());
        match r {
            Ok(res) => {
                e.view.state = LocalUploadState::Done;
                e.view.nzb_path = Some(res.nzb_path.display().to_string());
                e.view.manifest_path = Some(res.manifest_path.display().to_string());
                e.view.warnings = res.outcome.warnings;
            }
            Err(WorkerError::Transfer(TransferError::Cancelled)) => {
                e.view.state = LocalUploadState::Cancelled;
            }
            Err(_) if e.control.is_cancelled() => e.view.state = LocalUploadState::Cancelled,
            Err(err) => {
                e.view.state = LocalUploadState::Failed;
                e.view.error = Some(reborn_core::redact(&err.to_string()));
            }
        }
        // keep the list bounded: drop the oldest finished uploads
        let finished = entries.iter().filter(|e| !e.active()).count();
        if finished > MAX_FINISHED {
            let mut extra = finished - MAX_FINISHED;
            entries.retain(|e| {
                if extra > 0 && !e.active() {
                    extra -= 1;
                    false
                } else {
                    true
                }
            });
        }
    }

    /// Newest first.
    pub fn list(&self) -> Vec<LocalUploadView> {
        let entries = self.entries.lock().unwrap();
        entries.iter().rev().map(Entry::snapshot).collect()
    }

    /// Cancels a queued or running upload (what was posted stays as
    /// checkpoints: adding the same files again resumes it).
    pub fn cancel(&self, id: &str) -> bool {
        let entries = self.entries.lock().unwrap();
        match entries.iter().find(|e| e.view.id == id && e.active()) {
            Some(e) => {
                e.control.cancel();
                true
            }
            None => false,
        }
    }

    /// Removes a finished upload from the list (its files stay on disk).
    pub fn dismiss(&self, id: &str) -> bool {
        let mut entries = self.entries.lock().unwrap();
        let before = entries.len();
        entries.retain(|e| e.view.id != id || e.active());
        entries.len() != before
    }

    pub fn cancel_all(&self) {
        for e in self.entries.lock().unwrap().iter() {
            e.control.cancel();
        }
    }

    /// Waits until no upload is queued or running (tests, shutdown).
    pub async fn wait_idle(&self, timeout: Duration) -> bool {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if !self.entries.lock().unwrap().iter().any(Entry::active) {
                return true;
            }
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
        let p = dir.join(name);
        std::fs::write(&p, bytes).unwrap();
        p
    }

    #[test]
    fn checks_names_and_paths() {
        let dir = tempfile::tempdir().unwrap();
        let a = file(dir.path(), "a.mkv", b"abc");
        let ok = LocalJob {
            title: "Dark (2017) S02E08".into(),
            files: vec![LocalFile {
                path: a.clone(),
                name: "Dark (2017) S02E08.mkv".into(),
                folder: vec!["Dark (2017)".into(), "Temporada 2".into()],
            }],
            account: None,
        };
        let id = ok.job_id().unwrap();
        assert_eq!(id, ok.job_id().unwrap(), "stable");
        // another account is another job (checkpoints are per server)
        let mut other = ok.clone();
        other.account = Some("main".into());
        assert_ne!(other.job_id().unwrap(), id);
        let bad = |f: fn(&mut LocalJob)| {
            let mut j = ok.clone();
            f(&mut j);
            j.job_id().is_err()
        };
        assert!(bad(|j| j.files.clear()));
        assert!(bad(|j| j.files[0].name = "../x.mkv".into()));
        assert!(bad(|j| j.files[0].folder = vec!["..".into()]));
        assert!(bad(|j| j.files[0].path = "relative.mkv".into()));
        assert!(bad(|j| j.files[0].path = "/nope/missing.mkv".into()));
        assert!(bad(|j| {
            let f = j.files[0].clone();
            j.files.push(f);
        }));
        // a different file content (size) gives a different id
        std::fs::write(&a, b"abcd").unwrap();
        assert_ne!(ok.job_id().unwrap(), id);
    }

    #[test]
    fn export_keeps_other_jobs_files() {
        let dir = tempfile::tempdir().unwrap();
        let m = |job: &str| Manifest {
            format: reborn_transfer::naming::MANIFEST_FORMAT.into(),
            job_id: job.into(),
            created_at: 0,
            files: vec![],
        };
        let (n1, _) = export_named(
            dir.path(),
            "Film: (2020)",
            "aaaaaaaaaaaa",
            "<nzb/>",
            &m("aaaaaaaaaaaa"),
        )
        .unwrap();
        assert_eq!(n1.file_name().unwrap(), "Film_ (2020).nzb");
        // the same job overwrites its own files
        let (again, _) = export_named(
            dir.path(),
            "Film: (2020)",
            "aaaaaaaaaaaa",
            "<nzb/>",
            &m("aaaaaaaaaaaa"),
        )
        .unwrap();
        assert_eq!(again, n1);
        // another job with the same title gets its own name
        let (n2, m2) = export_named(
            dir.path(),
            "Film: (2020)",
            "bbbbbbbbbbbb",
            "<nzb/>",
            &m("bbbbbbbbbbbb"),
        )
        .unwrap();
        assert_eq!(n2.file_name().unwrap(), "Film_ (2020) [bbbbbbbb].nzb");
        assert_eq!(
            m2.file_name().unwrap(),
            "Film_ (2020) [bbbbbbbb].manifest.json"
        );
    }
}

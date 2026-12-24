//! «Subir» tab: uploads files from this computer to the user's Usenet
//! account, with the names the media renamer gives them, and keeps only the
//! manifest in the output folder. The NZB stays in memory. Needs no origin (AllDebrid or NZB
//! account); joined coordinators receive the selected media metadata.
//!
//! The files are identified with the renamer operations on the `upload`
//! scope; these start, list, cancel, dismiss and retrieve in-memory NZBs.
//! The desktop app, the web interface and the CLI call the same functions.
//!
//! Besides local files, an item may come from a direct or AllDebrid link or an NZB
//! (`up_add_link`, `up_add_nzb`). The normal path streams to Usenet like
//! «Colaborar». With approval, archive volumes can be downloaded to disk first.

use crate::service::{RenamerState, Snapshot};
use crate::session::{ScanMode, Status, UploadPlan};
use reborn_worker::local_remote::{
    DirectDownloadControl, DirectDownloadProgress, RemoteListing, RemoteOrigin,
};
use reborn_worker::local_upload::{LocalFile, LocalJob, LocalUploadView};
use reborn_worker::service::{LocalService, Res};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

const SCOPE: Option<&str> = Some("upload");

#[derive(Serialize)]
pub struct StartReport {
    /// Items whose upload was queued (removed from the list).
    pub started: Vec<u32>,
    /// Items not queued, with a problem code.
    pub failed: Vec<(u32, String)>,
    state: Snapshot,
}

/// The job for one item: every file with its normalized name, in the
/// item's folders, posted with `account` (`None` = every upload account).
pub fn job_of(plan: UploadPlan, account: Option<String>) -> LocalJob {
    let (origin, mut remote) = match plan.remote {
        Some((origin, files)) => (Some(origin), files.into_iter().map(Some).collect()),
        None => (None, Vec::new()),
    };
    remote.resize(plan.files.len(), None);
    let mut media_info = plan.media_info;
    LocalJob {
        title: plan.title,
        account,
        files: plan
            .files
            .into_iter()
            .zip(remote)
            .map(|((path, name), remote)| LocalFile {
                // a remote file's stand-in path is never used
                path: if remote.is_some() {
                    PathBuf::new()
                } else {
                    path
                },
                name,
                folder: plan.folder.clone(),
                remote,
                // the analysis is of the first (main) file
                media_info: media_info.take(),
            })
            .collect(),
        metadata: Some(plan.metadata),
        fresh: None,
        remote: origin,
    }
}

#[derive(Serialize)]
pub struct AddReport {
    /// Items added to the list.
    pub added: usize,
    /// IDs added by this operation.
    pub added_ids: Vec<u32>,
    /// IDs whose source is the folder downloaded by this operation.
    pub downloaded_ids: Vec<u32>,
    /// Archives left out: compressed, incomplete or unreadable.
    pub archives: usize,
    /// Encrypted archives left out: password missing or wrong.
    pub locked: usize,
    /// Files left out because they are not video (a disc image…): names.
    pub skipped: Vec<String>,
    /// Archive sets that need additional volumes.
    pub incomplete: Vec<String>,
    /// Folder where a full archive download was saved after approval.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub downloaded_path: Option<PathBuf>,
    pub state: Snapshot,
}

#[derive(Default)]
struct Added {
    added_ids: Vec<u32>,
    downloaded_ids: Vec<u32>,
    archives: usize,
    locked: usize,
    skipped: Vec<String>,
    incomplete: Vec<String>,
    downloaded_path: Option<PathBuf>,
}

impl Added {
    async fn report(self, st: &RenamerState) -> Res<AddReport> {
        Ok(AddReport {
            added: self.added_ids.len(),
            added_ids: self.added_ids,
            downloaded_ids: self.downloaded_ids,
            archives: self.archives,
            locked: self.locked,
            skipped: self.skipped,
            incomplete: self.incomplete,
            downloaded_path: self.downloaded_path,
            state: st.snapshot_of(SCOPE).await?,
        })
    }
}

async fn add_listing(
    st: &RenamerState,
    listing: RemoteListing,
    mode: ScanMode,
    into: &mut Added,
) -> Res<()> {
    let session = Arc::clone(st.session(SCOPE)?);
    into.archives += listing.archives;
    into.locked += listing.locked;
    for name in &listing.incomplete {
        if into.incomplete.len() < reborn_worker::local_remote::MAX_INCOMPLETE_NAMES
            && !into.incomplete.contains(name)
        {
            into.incomplete.push(name.clone());
        }
    }
    for name in &listing.skipped {
        if into.skipped.len() < reborn_worker::local_remote::MAX_SKIPPED_NAMES
            && !into.skipped.contains(name)
        {
            into.skipped.push(name.clone());
        }
    }
    let downloaded = matches!(
        (&into.downloaded_path, &listing.origin),
        (Some(path), RemoteOrigin::Disk { root }) if root.starts_with(path)
    );
    let ids =
        tokio::task::spawn_blocking(move || session.blocking_lock().add_remote(&listing, mode))
            .await
            .map_err(|e| e.to_string())?;
    if downloaded {
        into.downloaded_ids.extend(ids.iter().copied());
    }
    into.added_ids.extend(ids);
    Ok(())
}

fn password_of(password: Option<String>) -> Option<String> {
    password.filter(|p| !p.is_empty())
}

#[derive(Default)]
pub struct DirectDownload {
    active: Mutex<Option<(String, CancellationToken)>>,
}

pub struct ActiveDownload<'a>(Option<&'a DirectDownload>);

impl DirectDownload {
    pub fn begin(&self, id: String) -> Res<(ActiveDownload<'_>, CancellationToken)> {
        let mut active = self.active.lock().unwrap();
        if active.is_some() {
            return Err("download_in_progress".into());
        }
        let token = CancellationToken::new();
        *active = Some((id, token.clone()));
        Ok((ActiveDownload(Some(self)), token))
    }

    pub fn cancel(&self, id: &str) -> bool {
        let active = self.active.lock().unwrap();
        if let Some((active_id, token)) = &*active
            && active_id == id
        {
            token.cancel();
            return true;
        }
        false
    }
}

impl ActiveDownload<'_> {
    pub fn finish(mut self) -> Res<()> {
        let active = self
            .0
            .take()
            .and_then(|state| state.active.lock().unwrap().take());
        if active.is_some_and(|(_, token)| token.is_cancelled()) {
            return Err("download_cancelled".into());
        }
        Ok(())
    }
}

impl Drop for ActiveDownload<'_> {
    fn drop(&mut self) {
        if let Some(state) = self.0
            && let Some((_, token)) = state.active.lock().unwrap().take()
        {
            token.cancel();
        }
    }
}

/// What to add from a direct or AllDebrid link, named as the page sends it.
#[derive(Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct LinkRequest {
    pub link: String,
    pub mode: ScanMode,
    #[serde(default)]
    pub password: Option<String>,
    /// A direct server, not AllDebrid.
    #[serde(default)]
    pub direct: Option<bool>,
    /// The user approved downloading the volumes to disk first.
    #[serde(default)]
    pub allow_download: Option<bool>,
}

/// A full download the user approved: its id (to cancel it) and where its
/// progress goes.
pub struct DownloadWatch {
    pub id: String,
    pub on_progress: Box<dyn Fn(DirectDownloadProgress) + Send + Sync>,
}

/// Adds the videos from one or more direct or AllDebrid links to the «Subir» list.
/// The headers are read in streaming unless the user approves downloading
/// 7z volumes for extraction or volumes from a direct server without range support.
pub async fn add_link(
    app: &LocalService,
    st: &RenamerState,
    active_download: &DirectDownload,
    req: LinkRequest,
    download: Option<DownloadWatch>,
) -> Res<AddReport> {
    let password = password_of(req.password);
    let mut added = Added::default();
    let allow_download = req.allow_download.unwrap_or(false);
    let (active, control) = if let Some(download) = download.filter(|_| allow_download) {
        let (active, token) = active_download.begin(download.id)?;
        let on_progress = download.on_progress;
        let control = DirectDownloadControl::new(token, on_progress);
        (Some(active), control)
    } else {
        (None, DirectDownloadControl::default())
    };
    let result = if req.direct.unwrap_or(false) {
        app.list_remote_direct_controlled(&req.link, password.as_deref(), allow_download, &control)
            .await
    } else {
        app.list_remote_link_controlled(&req.link, password.as_deref(), allow_download, &control)
            .await
    };
    if let Some(active) = active {
        active.finish()?;
    }
    let (listings, downloaded_path) = result?;
    added.downloaded_path = downloaded_path;
    for listing in listings {
        add_listing(st, listing, req.mode, &mut added).await?;
    }
    added.report(st).await
}

/// Adds the files of a listing already made («Buscar enlaces»).
pub async fn add_prepared(
    st: &RenamerState,
    listing: RemoteListing,
    mode: ScanMode,
) -> Res<AddReport> {
    let mut added = Added::default();
    add_listing(st, listing, mode, &mut added).await?;
    added.report(st).await
}

/// Adds the Stremio source via the direct HTTPS file probe and upload session.
pub async fn add_addon_stream(
    app: &LocalService,
    st: &RenamerState,
    source: reborn_worker::stremio::StreamSource,
    mode: ScanMode,
) -> Res<AddReport> {
    let mut listing = app.list_remote_direct(source.url.expose(), None).await?;
    if let Some(filename) = source.filename {
        listing.apply_addon_filename(&filename);
    }
    let mut added = Added::default();
    add_listing(st, listing, mode, &mut added).await?;
    added.report(st).await
}

/// Adds the videos of NZB files on this computer to the «Subir» list; they
/// are downloaded from the Usenet download account while uploading.
pub async fn add_nzb(
    app: &LocalService,
    st: &RenamerState,
    paths: Vec<String>,
    mode: ScanMode,
) -> Res<AddReport> {
    let mut added = Added::default();
    for p in paths {
        let path = PathBuf::from(&p);
        if !path.is_absolute() {
            return Err("invalid_path".into());
        }
        let listing = app.list_remote_nzb(&path).await?;
        add_listing(st, listing, mode, &mut added).await?;
    }
    added.report(st).await
}

/// Adds Telegram files chosen in a search to the «Subir» list. They are
/// read from Telegram while uploading: nothing is downloaded to disk.
pub async fn add_telegram(
    app: &LocalService,
    st: &RenamerState,
    files: Vec<reborn_provider_telegram::TgFileRef>,
    mode: ScanMode,
    password: Option<String>,
) -> Res<AddReport> {
    let password = password_of(password);
    let mut added = Added::default();
    let listing = app.list_remote_telegram(files, password.as_deref()).await?;
    add_listing(st, listing, mode, &mut added).await?;
    added.report(st).await
}

/// Adds files chosen in the browser of the web interface to the «Subir»
/// list. They are read through the browser while uploading.
pub async fn add_browser(
    app: &LocalService,
    st: &RenamerState,
    files: Vec<reborn_worker::browser_source::BrowserFileRef>,
    mode: ScanMode,
    password: Option<String>,
) -> Res<AddReport> {
    let password = password_of(password);
    let mut added = Added::default();
    let listing = app.list_remote_browser(files, password.as_deref()).await?;
    add_listing(st, listing, mode, &mut added).await?;
    added.report(st).await
}

/// Adds the videos inside the archives (`.rar` volume sets, `.001` splits)
/// under files or folders of this computer to the «Subir» list. They are
/// read from the volumes while uploading: nothing is extracted to disk.
pub async fn add_archives(
    app: &LocalService,
    st: &RenamerState,
    paths: Vec<String>,
    mode: ScanMode,
    password: Option<String>,
) -> Res<AddReport> {
    let paths: Vec<PathBuf> = paths.iter().map(PathBuf::from).collect();
    if paths.iter().any(|p| !p.is_absolute()) {
        return Err("invalid_path".into());
    }
    let password = password_of(password);
    let mut added = Added::default();
    for listing in app.list_disk_archives(&paths, password.as_deref()).await? {
        add_listing(st, listing, mode, &mut added).await?;
    }
    added.report(st).await
}

/// Queues the upload of the ready items `ids` of the «Subir» list.
pub async fn start(
    app: &LocalService,
    st: &RenamerState,
    ids: Vec<u32>,
    account: Option<String>,
) -> Res<StartReport> {
    let account = account.filter(|a| !a.trim().is_empty());
    let session = st.session(SCOPE)?;
    let jobs: Vec<(u32, Result<LocalJob, String>)> = {
        let s = session.lock().await;
        let views = s.views();
        ids.iter()
            .map(|&id| {
                let job = match views.iter().find(|v| v.id == id) {
                    None => Err("not_in_list".to_string()),
                    Some(v) if v.status != Status::Ready => {
                        Err(v.problem.clone().unwrap_or_else(|| "not_ready".into()))
                    }
                    Some(_) => s.upload_plan(id).map(|p| job_of(p, account.clone())),
                };
                (id, job)
            })
            .collect()
    };
    let mut started = Vec::new();
    let mut failed = Vec::new();
    for (id, job) in jobs {
        match job {
            Ok(job) => match app.upload_local(job).await {
                Ok(_) => started.push(id),
                Err(e) => failed.push((id, e)),
            },
            Err(code) => failed.push((id, code)),
        }
    }
    session.lock().await.remove(&started);
    Ok(StartReport {
        started,
        failed,
        state: st.snapshot_of(SCOPE).await?,
    })
}

/// Uploads of this session, newest first, with live progress.
pub async fn list(app: &LocalService) -> Res<Vec<LocalUploadView>> {
    Ok(app.local_uploads())
}

/// Pauses or resumes one «Subir» upload (its own pause, not «Colaborar»'s).
pub async fn pause(app: &LocalService, id: String, paused: bool) -> Res<bool> {
    Ok(app.local_upload_pause(&id, paused).await)
}

pub async fn cancel(app: &LocalService, id: String) -> Res<bool> {
    Ok(app.local_upload_cancel(&id))
}

pub async fn dismiss(app: &LocalService, id: String) -> Res<bool> {
    Ok(app.local_upload_dismiss(&id))
}

/// Queues a finished upload again from scratch: new articles, without
/// reusing the previous upload's checkpoints. Returns the new upload id.
pub async fn fresh(app: &LocalService, id: String) -> Res<String> {
    app.upload_local_fresh(&id).await
}

pub async fn nzb(app: &LocalService, id: String) -> Res<Option<String>> {
    Ok(app.local_upload_nzb(&id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use reborn_worker::local_remote::{RemoteFileRef, RemoteListedFile};
    use reborn_worker::secrets::{EnvSecretStore, LayeredStore, MemorySecretStore};

    #[test]
    fn cancel_only_affects_the_matching_active_download() {
        let state = DirectDownload::default();
        let (first, token) = state.begin("first".into()).unwrap();
        assert!(!state.cancel("other"));
        assert!(!token.is_cancelled());
        assert!(state.cancel("first"));
        assert!(token.is_cancelled());
        assert_eq!(first.finish().unwrap_err(), "download_cancelled");
        let (second, token) = state.begin("second".into()).unwrap();
        assert!(!state.cancel("first"));
        second.finish().unwrap();
        assert!(!state.cancel("second"));
        assert!(!token.is_cancelled());
    }

    fn listing(origin: RemoteOrigin, name: &str) -> RemoteListing {
        RemoteListing {
            origin,
            files: vec![RemoteListedFile {
                file: RemoteFileRef {
                    index: 0,
                    name: name.into(),
                    path: Vec::new(),
                    size: 1024,
                    source_file_id: None,
                    archive: None,
                },
                sniffed_ext: None,
                media: None,
                hint: None,
            }],
            archives: 0,
            locked: 0,
            skipped: Vec::new(),
            incomplete: Vec::new(),
            hold: None,
        }
    }

    #[tokio::test]
    async fn downloaded_ids_only_include_items_from_the_confirmed_folder() {
        let dir = tempfile::tempdir().unwrap();
        let state = RenamerState::new(
            Arc::new(LayeredStore {
                env: EnvSecretStore,
                keyring: None,
                session: MemorySecretStore::default(),
            }),
            dir.path().join("history.jsonl"),
        );
        let old = listing(
            RemoteOrigin::Direct {
                digest: "old".into(),
            },
            "Old.mkv",
        );
        add_listing(&state, old, ScanMode::Movies, &mut Added::default())
            .await
            .unwrap();

        let folder = dir.path().join("full-download");
        let mut added = Added {
            downloaded_path: Some(folder.clone()),
            ..Default::default()
        };
        let streamed = listing(
            RemoteOrigin::Direct {
                digest: "mixed".into(),
            },
            "Streamed.mkv",
        );
        let extracted = listing(
            RemoteOrigin::Disk {
                root: folder.join("extracted").join("7z-set"),
            },
            "Extracted.mkv",
        );
        let saved = listing(RemoteOrigin::Disk { root: folder }, "Saved.mkv");
        add_listing(&state, streamed, ScanMode::Movies, &mut added)
            .await
            .unwrap();
        add_listing(&state, saved, ScanMode::Movies, &mut added)
            .await
            .unwrap();
        add_listing(&state, extracted, ScanMode::Movies, &mut added)
            .await
            .unwrap();

        let report = added.report(&state).await.unwrap();
        let items = state.session(SCOPE).unwrap().lock().await.views();
        let id = |name| items.iter().find(|item| item.original == name).unwrap().id;
        assert_eq!(report.added, 3);
        assert_eq!(
            report.added_ids,
            [id("Streamed.mkv"), id("Saved.mkv"), id("Extracted.mkv")]
        );
        assert_eq!(
            report.downloaded_ids,
            [id("Saved.mkv"), id("Extracted.mkv")]
        );
    }
}

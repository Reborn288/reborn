//! «Subir» tab: uploads files from this computer to the user's Usenet
//! account, with the names the media renamer gives them, and keeps only the
//! manifest in the output folder. The NZB stays in memory. Needs no origin (AllDebrid or NZB
//! account); joined coordinators receive the selected media metadata.
//!
//! The files are identified with the renamer commands on the `upload`
//! scope; these commands start, list, cancel, dismiss and retrieve in-memory NZBs.

use crate::media_renamer::commands::{RenamerState, Snapshot};
use crate::media_renamer::session::{Status, UploadPlan};
use reborn_worker::local_upload::{LocalFile, LocalJob, LocalUploadView};
use reborn_worker::service::{LocalService, Res};
use serde::Serialize;
use std::sync::Arc;
use tauri::State;

const SCOPE: Option<&str> = Some("upload");

#[derive(Serialize)]
pub struct StartReport {
    /// Items whose upload was queued (removed from the list).
    started: Vec<u32>,
    /// Items not queued, with a problem code.
    failed: Vec<(u32, String)>,
    state: Snapshot,
}

/// The job for one item: every file with its normalized name, in the
/// item's folders, posted with `account` (`None` = every upload account).
pub fn job_of(plan: UploadPlan, account: Option<String>) -> LocalJob {
    let mut media_info = plan.media_info;
    LocalJob {
        title: plan.title,
        account,
        files: plan
            .files
            .into_iter()
            .map(|(path, name)| LocalFile {
                path,
                name,
                folder: plan.folder.clone(),
                // the analysis is of the first (main) file
                media_info: media_info.take(),
            })
            .collect(),
        metadata: Some(plan.metadata),
    }
}

/// Queues the upload of the ready items `ids` of the «Subir» list.
#[tauri::command]
pub async fn up_start(
    app: State<'_, Arc<LocalService>>,
    st: State<'_, RenamerState>,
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
#[tauri::command]
pub async fn up_list(app: State<'_, Arc<LocalService>>) -> Res<Vec<LocalUploadView>> {
    Ok(app.local_uploads())
}

/// Pauses or resumes one «Subir» upload (its own pause, not «Colaborar»'s).
#[tauri::command]
pub async fn up_pause(app: State<'_, Arc<LocalService>>, id: String, paused: bool) -> Res<bool> {
    Ok(app.local_upload_pause(&id, paused))
}

#[tauri::command]
pub async fn up_cancel(app: State<'_, Arc<LocalService>>, id: String) -> Res<bool> {
    Ok(app.local_upload_cancel(&id))
}

#[tauri::command]
pub async fn up_dismiss(app: State<'_, Arc<LocalService>>, id: String) -> Res<bool> {
    Ok(app.local_upload_dismiss(&id))
}

#[tauri::command]
pub async fn up_nzb(app: State<'_, Arc<LocalService>>, id: String) -> Res<Option<String>> {
    Ok(app.local_upload_nzb(&id))
}

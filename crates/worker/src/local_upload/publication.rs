use super::{
    LocalJob, LocalPublicationStatus, LocalUploads, invalid, local_share_target, owned_manifest,
    stable_id,
};
use crate::config::write_private;
use crate::coordinated::{CoordinatorClient, client_for, merge_media_info, proto_media_probe};
use crate::runner::{WorkerContext, WorkerError};
use reborn_nzb::{Nzb, NzbFile, Segment};
use reborn_protocol as proto;
use reborn_transfer::PosterIdentity;
use reborn_transfer::checkpoint::{CheckpointStore, FileRecord, FileStatus, Par2SetState};
use reborn_transfer::naming::{Manifest, sanitize_file_name, subject};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub(super) fn publication_request<'a>(
    job: &LocalJob,
    manifest: &Manifest,
    records: impl IntoIterator<Item = &'a FileRecord>,
    nzb_xml: String,
) -> proto::LocalPublicationRequest {
    let title = sanitize_file_name(&job.title);
    proto::LocalPublicationRequest {
        title: if title.is_empty() {
            manifest.job_id.clone()
        } else {
            title
        },
        metadata: job.metadata.clone(),
        nzb_xml,
        confidence: proto::LocalPublicationConfidence::Unverified,
        manifest: proto::LocalPublicationManifest {
            format: manifest.format.clone(),
            job_id: manifest.job_id.clone(),
            created_at: manifest.created_at,
            files: manifest
                .files
                .iter()
                .zip(records)
                .map(|(file, record)| {
                    let probed = record
                        .media_info
                        .as_deref()
                        .and_then(|json| serde_json::from_str(json).ok());
                    proto::LocalPublicationFile {
                        publish_name: file.publish_name.clone(),
                        original_name: file.original_name.clone(),
                        path: file.path.clone(),
                        size: file.size,
                        sha256: file.sha256.clone(),
                        sample_hash: record.sample_hash.clone(),
                        media_info: merge_media_info(
                            job.files
                                .iter()
                                .find(|f| f.name == file.original_name && f.folder == file.path)
                                .and_then(|f| f.media_info.clone()),
                            probed.as_ref().map(proto_media_probe),
                        ),
                    }
                })
                .collect(),
        },
    }
}

pub(super) async fn save_pending(
    path: PathBuf,
    request: &proto::LocalPublicationRequest,
) -> io::Result<()> {
    if request.nzb_xml.len() > proto::MAX_NZB_BYTES {
        return Err(io::Error::other("NZB exceeds the coordinator size limit"));
    }
    let bytes = serde_json::to_vec(request)?;
    tokio::task::spawn_blocking(move || write_private(&path, &bytes))
        .await
        .map_err(io::Error::other)?
}

pub(super) async fn send_publication(
    client: &CoordinatorClient,
    request: &proto::LocalPublicationRequest,
) -> LocalPublicationStatus {
    match client.publish_local(request).await {
        Ok(true) => LocalPublicationStatus::Submitted,
        Ok(false) => LocalPublicationStatus::Unsupported,
        Err(error) => {
            tracing::warn!(%error, "coordinator did not accept local publication");
            LocalPublicationStatus::Failed
        }
    }
}

impl LocalUploads {
    pub(super) fn publication_path(&self, id: &str) -> Option<PathBuf> {
        (id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())).then_some(())?;
        Some(
            self.persistence
                .as_ref()?
                .with_extension("publications")
                .join(format!("{id}.json")),
        )
    }

    pub(super) fn remove_publication(&self, id: &str) {
        if let Some(path) = self.publication_path(id)
            && let Err(error) = std::fs::remove_file(path)
            && error.kind() != io::ErrorKind::NotFound
        {
            tracing::warn!(%error, "could not remove pending local publication");
        }
    }

    /// Sends the completed publication over HTTP using the original job id.
    /// No source files, transfer slots, or NNTP connections are used.
    pub async fn retry_publication(
        &self,
        ctx: Arc<WorkerContext>,
        id: &str,
    ) -> Result<LocalPublicationStatus, WorkerError> {
        let (job, manifest_path, nzb) = {
            let mut entries = self.entries.lock().unwrap();
            let entry = entries
                .iter_mut()
                .find(|entry| entry.view.id == id)
                .ok_or_else(|| invalid("not_in_list"))?;
            if entry.task_running {
                return Err(invalid("publication_retry_in_progress"));
            }
            if entry.share_target.is_none() || entry.share_target != local_share_target(&ctx) {
                return Err(invalid("publication_target_changed"));
            }
            if entry.view.coordinator == Some(LocalPublicationStatus::Submitted) {
                return Ok(LocalPublicationStatus::Submitted);
            }
            if !entry.publication_pending() {
                return Err(invalid("publication_unavailable"));
            }
            let manifest_path = entry.view.manifest_path.clone().unwrap();
            entry.task_running = true;
            (entry.job.clone(), manifest_path, entry.nzb_xml.clone())
        };
        let attempt = PublicationAttempt { uploads: self, id };
        let client = client_for(&ctx).map_err(|_| invalid("publication_target_changed"))?;
        let path = self.publication_path(id);
        let job_id = id.to_owned();
        let recovery_ctx = ctx.clone();
        let request = tokio::task::spawn_blocking(move || {
            if let Some(path) = path
                && let Ok(bytes) = std::fs::read(path)
                && let Ok(request) =
                    serde_json::from_slice::<proto::LocalPublicationRequest>(&bytes)
                && request.manifest.job_id == job_id
            {
                return Some(request);
            }
            rebuild_publication(&recovery_ctx, &job_id, &job, Path::new(&manifest_path), nzb)
        })
        .await
        .ok()
        .flatten()
        .ok_or_else(|| invalid("publication_unavailable"))?;
        if !client.still_authorized(&ctx) {
            return Err(invalid("publication_target_changed"));
        }
        let status = send_publication(&client, &request).await;
        {
            let mut entries = self.entries.lock().unwrap();
            let entry = entries
                .iter_mut()
                .find(|entry| entry.view.id == id)
                .unwrap();
            entry.view.coordinator = Some(status);
            if status == LocalPublicationStatus::Submitted {
                entry.view.nzb_available = false;
                entry.nzb_xml = None;
            }
            if let Err(error) = self.persist_locked(&entries) {
                tracing::warn!(error = %reborn_core::redact(&error.to_string()), "could not persist local publication retry");
            } else if status == LocalPublicationStatus::Submitted {
                self.remove_publication(id);
            }
        }
        drop(attempt);
        if status == LocalPublicationStatus::Submitted
            && let Some(metadata) = &request.metadata
        {
            crate::requests::report_in_background(&ctx, metadata);
        }
        Ok(status)
    }
}

struct PublicationAttempt<'a> {
    uploads: &'a LocalUploads,
    id: &'a str,
}

impl Drop for PublicationAttempt<'_> {
    fn drop(&mut self) {
        let mut entries = self.uploads.entries.lock().unwrap();
        if let Some(entry) = entries.iter_mut().find(|entry| entry.view.id == self.id) {
            entry.task_running = false;
        }
    }
}

/// Older queues only have the manifest and confirmed article checkpoints.
/// Reconstruct the NZB with the upload's original timestamp and Message-IDs.
fn rebuild_publication(
    ctx: &WorkerContext,
    id: &str,
    job: &LocalJob,
    manifest_path: &Path,
    cached_nzb: Option<String>,
) -> Option<proto::LocalPublicationRequest> {
    let manifest = owned_manifest(manifest_path, id)?;
    let records = manifest
        .files
        .iter()
        .enumerate()
        .map(|(i, file)| {
            let file_id = stable_id(&[
                "file",
                id,
                &i.to_string(),
                &file.original_name,
                &file.size.to_string(),
            ]);
            ctx.store.file(&file_id).ok().flatten().filter(|record| {
                record.status == FileStatus::Complete
                    && record.publish_name == file.publish_name
                    && record.sha256.as_deref() == Some(&file.sha256)
            })
        })
        .collect::<Option<Vec<_>>>()?;
    let nzb = match cached_nzb {
        Some(xml) => xml,
        None => rebuild_nzb(ctx, job, &manifest, &records)?,
    };
    Some(publication_request(job, &manifest, &records, nzb))
}

fn rebuild_nzb(
    ctx: &WorkerContext,
    job: &LocalJob,
    manifest: &Manifest,
    records: &[FileRecord],
) -> Option<String> {
    let profiles = ctx.config.upload_profiles();
    let groups = &profiles
        .iter()
        .find(|profile| {
            job.account
                .as_ref()
                .is_none_or(|name| &profile.name == name)
        })?
        .newsgroups;
    let identity = ctx.store.saved_job_identity(&manifest.job_id).ok()??;
    let build_file = |record: &FileRecord, count| {
        let selected = if ctx.config.obfuscation.is_per_article() && groups.len() > 1 {
            identity
                .obfuscation_seed
                .pick_group(&record.file_id, groups)
        } else {
            None
        };
        completed_nzb_file(
            &ctx.store,
            &identity,
            groups,
            selected,
            manifest.created_at,
            record,
            count,
        )
    };
    let mut files = records
        .iter()
        .map(|record| build_file(record, records.len()))
        .collect::<Option<Vec<_>>>()?;
    for record in records {
        if let Some(set) = ctx.store.par2_set(&record.file_id, record.resets).ok()? {
            match set.state {
                Par2SetState::Complete => {
                    for id in set.volume_file_ids {
                        let volume = ctx.store.file(&id).ok()??;
                        files.push(build_file(&volume, 1)?);
                    }
                }
                Par2SetState::InProgress => return None,
                Par2SetState::Skipped | Par2SetState::CappedOmitted => {}
            }
        }
    }
    Nzb {
        meta: vec![],
        files,
    }
    .to_xml()
    .ok()
}

fn completed_nzb_file(
    store: &CheckpointStore,
    identity: &PosterIdentity,
    groups: &[String],
    selected_group: Option<&str>,
    date: i64,
    record: &FileRecord,
    file_count: usize,
) -> Option<NzbFile> {
    let segments = store.segments(&record.file_id).ok()?;
    if record.status != FileStatus::Complete
        || segments.len() as u64 != record.total_segments
        || !segments
            .iter()
            .enumerate()
            .all(|(i, seg)| seg.confirmed && seg.idx == i as u64)
    {
        return None;
    }
    Some(NzbFile {
        poster: identity.poster.clone(),
        date,
        subject: subject(
            &record.publish_name,
            record.file_index,
            file_count,
            1,
            record.total_segments.try_into().ok()?,
        ),
        groups: selected_group.map_or_else(|| groups.to_vec(), |group| vec![group.to_owned()]),
        segments: segments
            .into_iter()
            .map(|seg| Segment {
                number: seg.idx as u32 + 1,
                bytes: seg.article_bytes.unwrap_or(seg.len),
                message_id: seg.message_id,
            })
            .collect(),
    })
}

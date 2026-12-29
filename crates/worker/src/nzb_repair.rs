//! On-demand PAR2 repair for the files of an imported NZB.

use crate::nzb_source::{
    NzbByteSource, NzbFetch, map_nntp_error, repair_disk_error, stage_for_repair,
};
use crate::repair_dir::RepairDir;
use async_trait::async_trait;
use bytes::Bytes;
use futures::stream::{self, BoxStream, StreamExt};
use reborn_nntp::{NntpConfig, NntpError, availability};
use reborn_nzb::{NzbFile, published_file_name};
use reborn_par2::repair_packets::{RecoverySet, read_recovery_sets};
use reborn_providers::{ByteSource, LocalFileSource, OpenedStream, SourceError, Validators};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

/// Seconds before each time a fallback account is asked for articles.
const FALLBACK_TRIES: [u32; 3] = [0, 1, 5];

const MAX_STAGED_DATA_BYTES: u64 = 128 * 1024 * 1024 * 1024;
const MAX_STAGED_PARITY_BYTES: u64 = 8 * 1024 * 1024 * 1024;

pub(crate) struct NzbRepair {
    config: NntpConfig,
    fallbacks: Vec<NntpConfig>,
    files: Vec<NzbFile>,
    parity: BTreeMap<String, Vec<usize>>,
    repaired: Mutex<HashMap<usize, RepairedFile>>,
}

/// A file and its size.
pub(crate) type Opened = (Arc<dyn ByteSource>, u64);
type Inspected = (Arc<dyn ByteSource>, u64, String, Option<Bytes>);

impl NzbRepair {
    pub(crate) fn new(
        config: NntpConfig,
        fallbacks: Vec<NntpConfig>,
        files: Vec<NzbFile>,
    ) -> Arc<Self> {
        let mut parity: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for (index, file) in files.iter().enumerate() {
            let name = normalized_name(published_file_name(&file.subject));
            if let Some(stem) = name.strip_suffix(".par2") {
                parity
                    .entry(parity_family(stem).to_owned())
                    .or_default()
                    .push(index);
            }
        }
        for indices in parity.values_mut() {
            // Start with the index (normally the smallest file), then the
            // smallest recovery volumes, which also repeat the index packets.
            indices.sort_by_key(|&index| nzb_size(&files[index]));
        }
        Arc::new(Self {
            config,
            fallbacks,
            files,
            parity,
            repaired: Mutex::default(),
        })
    }

    pub(crate) fn files(&self) -> &[NzbFile] {
        &self.files
    }

    pub(crate) async fn inspect(
        self: &Arc<Self>,
        index: usize,
        fetch: NzbFetch,
    ) -> Result<Inspected, SourceError> {
        let file = self.files.get(index).ok_or(SourceError::Changed)?;
        let result = NzbByteSource::inspect_with_fallbacks(
            self.config.clone(),
            self.fallbacks.clone(),
            file.clone(),
        )
        .await;
        match result {
            Ok((source, size, name)) => {
                let head = Some(source.head());
                let source = source.with_fetch(fetch.clone());
                let source: Arc<dyn ByteSource> = if self.parity.is_empty() {
                    Arc::new(source)
                } else {
                    Arc::new(RepairingSource {
                        original: source,
                        repair: Arc::clone(self),
                        index,
                        size,
                        name: name.clone(),
                        fetch,
                    })
                };
                Ok((source, size, name, head))
            }
            Err(SourceError::Gone(missing)) if !self.parity.is_empty() => {
                let name = published_file_name(&file.subject).to_owned();
                let recovered = self.recover(index, &name, None, &fetch, &missing).await?;
                let size = recovered.size;
                Ok((Arc::new(recovered), size, name, None))
            }
            Err(error) => Err(error),
        }
    }

    /// Opens files, one or all the volumes of a set, for a reader that cannot
    /// wait half way through, like an open upload: every article is looked up
    /// first (`STAT`), and a file that misses some on all the accounts is
    /// rebuilt before this returns (the last value: whether any was). A
    /// fallback that does not answer may have them, so it is asked again, but
    /// not forever: it may never answer.
    pub(crate) async fn open_complete(
        &self,
        indices: &[usize],
        fetch: NzbFetch,
        second: Duration,
    ) -> Result<(Vec<Opened>, bool), SourceError> {
        let mut missing: Vec<String> = Vec::new();
        for &index in indices {
            let file = self.files.get(index).ok_or(SourceError::Changed)?;
            missing.extend(file.segments.iter().map(|s| s.message_id.clone()));
        }
        let accounts = std::iter::once(&self.config).chain(&self.fallbacks);
        for (i, account) in accounts.enumerate() {
            // Other accounts may allow fewer connections than the main one.
            let connections = if i == 0 {
                fetch.connections
            } else {
                fetch.connections.min(4)
            };
            for wait in FALLBACK_TRIES {
                tokio::time::sleep(second * wait).await;
                let e = match availability::stat_all(account, &missing, connections).await {
                    Ok(found) => {
                        let mut found = found.into_iter();
                        missing.retain(|_| found.next() != Some(true));
                        break;
                    }
                    // Not a word about the file: like any other failure to connect.
                    Err(e @ (NntpError::Tls(_) | NntpError::InsecurePlaintext)) => {
                        SourceError::Network(e.to_string())
                    }
                    Err(e) => map_nntp_error(e),
                };
                if i == 0 {
                    return Err(e);
                }
                tracing::warn!(host = %account.host, error = %e, "fallback account not checked");
                if !e.is_transient() {
                    break;
                }
            }
        }
        let why = format!("{} articles missing", missing.len());
        let missing: HashSet<String> = missing.into_iter().collect();
        let broken = |index: usize| {
            let segments = &self.files[index].segments;
            segments.iter().any(|s| missing.contains(&s.message_id))
        };
        let mut opened: BTreeMap<usize, Opened> = BTreeMap::new();
        for &index in indices.iter().filter(|i| !broken(**i)) {
            let file = self.files[index].clone();
            let (config, fallbacks) = (self.config.clone(), self.fallbacks.clone());
            let (source, size, _) =
                NzbByteSource::inspect_with_fallbacks(config, fallbacks, file).await?;
            let source = source.with_fetch(fetch.clone());
            opened.insert(index, (Arc::new(source), size));
        }
        // Last, so that no error of the others wastes a repair.
        for &index in indices.iter().filter(|i| broken(**i)) {
            let file = &self.files[index];
            let name = published_file_name(&file.subject);
            let repaired = self.recover(index, name, None, &fetch, &why).await;
            // Nothing about a repair is worth repeating at once: it may have
            // downloaded the whole release.
            let repaired = repaired.map_err(|e| SourceError::Gone(e.to_string()))?;
            let size = repaired.size;
            opened.insert(index, (Arc::new(repaired), size));
        }
        let opened = indices.iter().filter_map(|i| opened.remove(i)).collect();
        Ok((opened, !missing.is_empty()))
    }

    async fn recover(
        &self,
        index: usize,
        name: &str,
        size: Option<u64>,
        fetch: &NzbFetch,
        missing: &str,
    ) -> Result<RepairedFile, SourceError> {
        let mut repaired = self.repaired.lock().await;
        if let Some(file) = repaired.get(&index) {
            if size.is_some_and(|size| size != file.size) {
                return Err(SourceError::Changed);
            }
            return Ok(file.clone());
        }
        let result = self
            .repair(index, name, size, fetch)
            .await
            .map_err(|error| match error {
                SourceError::Gone(reason) => {
                    SourceError::Gone(format!("{missing}. PAR2 recovery failed ({reason})"))
                }
                other => other,
            })?;
        repaired.extend(result);
        repaired.get(&index).cloned().ok_or(SourceError::Changed)
    }

    async fn repair(
        &self,
        index: usize,
        name: &str,
        size: Option<u64>,
        fetch: &NzbFetch,
    ) -> Result<Vec<(usize, RepairedFile)>, SourceError> {
        let target = normalized_name(name);
        let mut families: Vec<_> = self.parity.iter().collect();
        families.sort_by_key(|(family, _)| {
            !target
                .strip_prefix(family.as_str())
                .is_some_and(|suffix| suffix.is_empty() || suffix.starts_with('.'))
        });
        let mut parity_budget = MAX_STAGED_PARITY_BYTES;
        for (_, indices) in families {
            let directory = Arc::new(RepairDir::new().map_err(repair_disk_error)?);
            let mut parity_paths = Vec::new();
            for &parity_index in indices {
                let file = &self.files[parity_index];
                let listed_size = nzb_size(file);
                if listed_size > parity_budget {
                    return Err(parity_limit());
                }
                let path = directory.path().join(format!("parity-{parity_index}"));
                if let Some(size) =
                    stage_for_repair(&self.config, &self.fallbacks, file, fetch, &path, None)
                        .await?
                {
                    parity_budget = parity_budget
                        .checked_sub(size.max(listed_size))
                        .ok_or_else(parity_limit)?;
                    parity_paths.push(path);
                }
            }
            let sets = read_sets(Arc::clone(&directory), parity_paths).await?;
            for set in sets {
                let mut matching = set.files.iter().enumerate().filter(|(_, entry)| {
                    normalized_name(&entry.name) == target
                        && size.is_none_or(|size| entry.size == size)
                });
                let Some((target_position, _)) = matching.next() else {
                    continue;
                };
                if matching.next().is_none() && !set.recovery.is_empty() {
                    return self
                        .repair_set(set, directory, fetch, index, target_position)
                        .await;
                }
            }
        }
        Err(SourceError::Gone(
            "no matching recovery volumes available".into(),
        ))
    }

    async fn repair_set(
        &self,
        set: RecoverySet,
        directory: Arc<RepairDir>,
        fetch: &NzbFetch,
        target_index: usize,
        target_position: usize,
    ) -> Result<Vec<(usize, RepairedFile)>, SourceError> {
        set.files
            .iter()
            .try_fold(0u64, |total, file| {
                total
                    .checked_add(file.size)
                    .filter(|&n| n <= MAX_STAGED_DATA_BYTES)
            })
            .ok_or_else(|| {
                SourceError::Unsupported(
                    "PAR2 protected files exceed the temporary storage limit".into(),
                )
            })?;

        let mut files_by_name = HashMap::new();
        for (index, file) in self.files.iter().enumerate() {
            let name = normalized_name(published_file_name(&file.subject));
            files_by_name
                .entry(name)
                .and_modify(|entry| *entry = None)
                .or_insert(Some(index));
        }
        let mut paths = Vec::with_capacity(set.files.len());
        let mut result = Vec::new();
        tracing::info!(
            protected_files = set.files.len(),
            recovery_slices = set.recovery.len(),
            "repairing NZB source with PAR2"
        );
        for (position, protected) in set.files.iter().enumerate() {
            let path = directory.path().join(format!("data-{position}"));
            let name = normalized_name(&protected.name);
            let matched = files_by_name.remove(&name).flatten();
            let index = if position == target_position {
                Some(target_index)
            } else {
                matched.filter(|&index| index != target_index)
            };
            if let Some(index) = index {
                stage_for_repair(
                    &self.config,
                    &self.fallbacks,
                    &self.files[index],
                    fetch,
                    &path,
                    Some(protected.size),
                )
                .await?;
                result.push((
                    index,
                    RepairedFile {
                        directory: Arc::clone(&directory),
                        source: LocalFileSource::new(&path),
                        size: protected.size,
                    },
                ));
            } else {
                let file = tokio::fs::File::create(&path)
                    .await
                    .map_err(repair_disk_error)?;
                file.set_len(protected.size)
                    .await
                    .map_err(repair_disk_error)?;
            }
            paths.push(path);
        }
        let cancelled = CancellationToken::new();
        let _cancel_on_drop = cancelled.clone().drop_guard();
        tokio::task::spawn_blocking(move || {
            let _directory = directory;
            reborn_par2::repair_files(&set, &paths, || cancelled.is_cancelled())
        })
        .await
        .map_err(|_| SourceError::Unexpected("PAR2 repair task failed".into()))?
        .map_err(repair_error)?;
        tracing::info!(
            files = result.len(),
            "resuming NZB source with verified PAR2 files"
        );
        Ok(result)
    }
}

fn parity_limit() -> SourceError {
    SourceError::Unsupported("PAR2 recovery volumes exceed the temporary storage limit".into())
}

fn repair_error(error: reborn_par2::RepairError) -> SourceError {
    use reborn_par2::RepairError;
    match error {
        RepairError::Io(error) => repair_disk_error(error),
        RepairError::Cancelled => SourceError::Temporary("PAR2 repair stopped".into()),
        RepairError::Insufficient => SourceError::Gone("insufficient recovery blocks".into()),
        RepairError::Corrupt => SourceError::Gone("reconstructed data failed verification".into()),
        RepairError::Invalid(_) | RepairError::TooLarge => {
            SourceError::Gone("unsupported recovery set".into())
        }
    }
}

async fn read_sets(
    directory: Arc<RepairDir>,
    paths: Vec<PathBuf>,
) -> Result<Vec<RecoverySet>, SourceError> {
    tokio::task::spawn_blocking(move || {
        let _directory = directory;
        read_recovery_sets(&paths)
    })
    .await
    .map_err(|_| SourceError::Unexpected("PAR2 reader task failed".into()))?
    .map_err(|error| match error {
        reborn_par2::repair_packets::RepairPacketError::Io(e) => repair_disk_error(e),
        reborn_par2::repair_packets::RepairPacketError::Invalid(_) => {
            SourceError::Gone("invalid PAR2 packets".into())
        }
    })
}

fn normalized_name(name: &str) -> String {
    name.rsplit(['/', '\\'])
        .next()
        .unwrap_or(name)
        .to_ascii_lowercase()
}

fn parity_family(stem: &str) -> &str {
    let Some((base, suffix)) = stem.rsplit_once(".vol") else {
        return stem;
    };
    let Some((start, count)) = suffix.split_once(['+', '-']) else {
        return stem;
    };
    if start.parse::<u32>().is_ok() && count.parse::<u32>().is_ok() {
        base
    } else {
        stem
    }
}

fn nzb_size(file: &NzbFile) -> u64 {
    file.segments
        .iter()
        .fold(0u64, |total, part| total.saturating_add(part.bytes))
}

#[derive(Clone)]
struct RepairedFile {
    directory: Arc<RepairDir>,
    source: LocalFileSource,
    size: u64,
}

#[async_trait]
impl ByteSource for RepairedFile {
    async fn open(&self, start: u64) -> Result<OpenedStream, SourceError> {
        self.open_range(start, self.size).await
    }

    async fn open_range(&self, start: u64, end: u64) -> Result<OpenedStream, SourceError> {
        let mut opened = self.source.open(start).await?;
        if opened.validators.size != Some(self.size) {
            return Err(SourceError::Changed);
        }
        opened.validators = Validators {
            size: Some(self.size),
            ..Default::default()
        };
        opened.name_hints = Default::default();
        let end = end.min(self.size);
        opened.stream = stream::try_unfold(
            (
                opened.stream,
                end.saturating_sub(start),
                Arc::clone(&self.directory),
            ),
            |(mut inner, remaining, directory)| async move {
                if remaining == 0 {
                    return Ok(None);
                }
                let chunk = inner.next().await.ok_or(SourceError::Changed)??;
                let take = remaining.min(chunk.len() as u64);
                Ok(Some((
                    chunk.slice(..take as usize),
                    (inner, remaining - take, directory),
                )))
            },
        )
        .boxed();
        Ok(opened)
    }
}

struct RepairingSource {
    original: NzbByteSource,
    repair: Arc<NzbRepair>,
    index: usize,
    size: u64,
    name: String,
    fetch: NzbFetch,
}

#[async_trait]
impl ByteSource for RepairingSource {
    async fn open(&self, start: u64) -> Result<OpenedStream, SourceError> {
        self.open_stream(start, None).await
    }

    async fn open_range(&self, start: u64, end: u64) -> Result<OpenedStream, SourceError> {
        self.open_stream(start, Some(end.min(self.size))).await
    }
}

impl RepairingSource {
    async fn open_stream(&self, start: u64, end: Option<u64>) -> Result<OpenedStream, SourceError> {
        let cached = self.repair.repaired.lock().await.get(&self.index).cloned();
        if let Some(file) = cached {
            if file.size != self.size {
                return Err(SourceError::Changed);
            }
            return file.open_range(start, end.unwrap_or(self.size)).await;
        }
        let request = RepairRequest {
            repair: Arc::clone(&self.repair),
            index: self.index,
            size: self.size,
            name: self.name.clone(),
            fetch: self.fetch.clone(),
            end: end.unwrap_or(self.size),
        };
        let opened = match end {
            Some(end) => self.original.open_range(start, end).await,
            None => self.original.open(start).await,
        };
        let mut opened = match opened {
            Err(SourceError::Gone(missing)) => return request.open(start, &missing).await,
            other => other?,
        };
        let actual_start = opened.start_offset;
        opened.stream = repair_stream(opened.stream, actual_start, request);
        Ok(opened)
    }
}

struct RepairRequest {
    repair: Arc<NzbRepair>,
    index: usize,
    size: u64,
    name: String,
    fetch: NzbFetch,
    end: u64,
}

impl RepairRequest {
    async fn open(&self, start: u64, missing: &str) -> Result<OpenedStream, SourceError> {
        self.repair
            .recover(
                self.index,
                &self.name,
                Some(self.size),
                &self.fetch,
                missing,
            )
            .await?
            .open_range(start, self.end)
            .await
    }
}

fn repair_stream(
    inner: BoxStream<'static, Result<Bytes, SourceError>>,
    offset: u64,
    request: RepairRequest,
) -> BoxStream<'static, Result<Bytes, SourceError>> {
    stream::try_unfold(
        (inner, offset, Some(request)),
        |(mut inner, offset, mut request)| async move {
            let chunk = match inner.next().await {
                Some(Ok(chunk)) => chunk,
                Some(Err(SourceError::Gone(missing))) if request.is_some() => {
                    // Release the NNTP sockets and their split permits before
                    // staging the parts needed by the repair.
                    drop(inner);
                    inner = request.take().unwrap().open(offset, &missing).await?.stream;
                    match inner.next().await {
                        Some(chunk) => chunk?,
                        None => return Ok(None),
                    }
                }
                Some(Err(error)) => return Err(error),
                None => return Ok(None),
            };
            let next = offset + chunk.len() as u64;
            Ok(Some((chunk, (inner, next, request))))
        },
    )
    .boxed()
}

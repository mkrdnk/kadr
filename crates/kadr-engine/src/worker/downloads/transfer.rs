use std::{
    fs::File,
    io::{self, Write},
    sync::Arc,
    time::{Duration, Instant},
};

use kadr_media::{ByteSource, HttpDownload, ResumableHttp};
use kadr_storage::{DownloadFailure as Failure, DownloadJob, DownloadProgress, StoredSource};
use kadr_torrent::engine::{EngineOptions, EngineState, PreparedTorrent};
use sha2::{Digest, Sha256};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use super::{
    super::{read_metainfo, tracker},
    files::JobFiles,
};

const SOURCE_TIMEOUT: Duration = Duration::from_secs(60);
const TORRENT_STALL: Duration = Duration::from_secs(90);
const SAMPLE_INTERVAL: Duration = Duration::from_millis(500);
const CHECKPOINT_BYTES: u64 = 8 * 1024 * 1024;

pub(super) struct Transfer {
    pub(super) options: EngineOptions,
    pub(super) tracker: tracker::Account,
    pub(super) vault: tracker::Vault,
    pub(super) cancel: CancellationToken,
    pub(super) progress: watch::Sender<Progress>,
}

#[derive(Clone, Copy)]
pub(super) struct Progress {
    pub(super) visible: DownloadProgress,
    pub(super) durable: DownloadProgress,
}

impl From<DownloadProgress> for Progress {
    fn from(progress: DownloadProgress) -> Self {
        Self {
            visible: progress,
            durable: progress,
        }
    }
}

impl Transfer {
    pub(super) async fn run(self, job: DownloadJob) -> Result<u64, Failure> {
        let location = job.location.clone();
        let recovered = blocking(move || JobFiles::published(&location)).await?;
        if let Some(bytes) = recovered {
            self.report(bytes, Some(bytes));
            return Ok(bytes);
        }
        let location = job.location.clone();
        let files = Arc::new(blocking(move || JobFiles::open(location)).await?);
        match &job.source {
            StoredSource::Link(url) => self.http(files, url).await,
            _ => self.torrent(files, &job).await,
        }
    }

    fn report(&self, verified_bytes: u64, total_bytes: Option<u64>) {
        self.progress.send_replace(
            DownloadProgress {
                verified_bytes,
                total_bytes,
            }
            .into(),
        );
    }

    async fn http(&self, files: Arc<JobFiles>, url: &str) -> Result<u64, Failure> {
        if let Some(source) = ResumableHttp::open(url, self.cancel.clone())
            .await
            .map_err(http_failure)?
        {
            let key = source.resume_key();
            let total = valid_size(source.len())?;
            let mut stage = Stage::open(files.clone(), Some(key), total, &self.cancel).await?;
            self.report(stage.offset, Some(total));
            let mut checkpoint_at = Instant::now();
            let mut checkpoint_offset = stage.offset;
            while stage.offset < total {
                let max = (total - stage.offset).min(ResumableHttp::MAX_READ_SIZE as u64) as usize;
                match source.read_at(stage.offset, max).await {
                    Ok(bytes) if !bytes.is_empty() && bytes.len() <= max => {
                        stage = stage.append(bytes).await?;
                        if checkpoint_at.elapsed() >= SAMPLE_INTERVAL
                            || stage.offset - checkpoint_offset >= CHECKPOINT_BYTES
                        {
                            stage = stage.checkpoint(key).await?;
                            checkpoint_at = Instant::now();
                            checkpoint_offset = stage.offset;
                            self.report(stage.offset, Some(total));
                        }
                    }
                    Ok(_) => return Err(Failure::Integrity),
                    Err(error) if error.kind() == io::ErrorKind::Unsupported => break,
                    Err(error) => {
                        // Only the validated, flushed prefix survives cancellation or transient I/O.
                        if stage.offset != checkpoint_offset {
                            stage = stage.checkpoint(key).await?;
                            self.report(stage.offset, Some(total));
                        }
                        return Err(http_failure(error));
                    }
                }
            }
            if stage.offset == total {
                stage = stage.checkpoint(key).await?;
                self.report(stage.offset, Some(total));
                return stage.publish(&self.cancel).await;
            }
        }
        // A non-range response can never inherit a prefix, even if opening it fails.
        Stage::open(files.clone(), None, 0, &self.cancel).await?;
        self.report(0, None);
        let mut source = HttpDownload::open(url, self.cancel.clone())
            .await
            .map_err(http_failure)?;
        let total = valid_size(source.len())?;
        let mut stage = Stage::open(files.clone(), None, total, &self.cancel).await?;
        self.report(0, Some(total));
        let result = async {
            let mut sample = Instant::now();
            while stage.offset < total {
                let bytes = source.next_chunk(64 * 1024).await.map_err(http_failure)?;
                if bytes.is_empty() || bytes.len() as u64 > total - stage.offset {
                    return Err(Failure::Integrity);
                }
                stage = stage.append(bytes).await?;
                if sample.elapsed() >= SAMPLE_INTERVAL {
                    sample = Instant::now();
                    self.progress.send_replace(Progress {
                        visible: DownloadProgress {
                            verified_bytes: stage.offset,
                            total_bytes: Some(total),
                        },
                        durable: DownloadProgress {
                            verified_bytes: 0,
                            total_bytes: Some(total),
                        },
                    });
                }
            }
            stage.publish(&self.cancel).await
        }
        .await;
        if result.is_err() {
            Stage::open(files, None, 0, &self.cancel).await?;
            self.report(0, Some(total));
        } else {
            self.report(total, Some(total));
        }
        result
    }

    async fn torrent(&self, files: Arc<JobFiles>, job: &DownloadJob) -> Result<u64, Failure> {
        if !self.options.network_enabled {
            return Err(Failure::AuthorizationRequired);
        }
        let file_id = job.source.file_id().ok_or(Failure::Integrity)?;
        let prepared = tokio::select! {
            biased;
            () = self.cancel.cancelled() => return Err(Failure::Network),
            result = tokio::time::timeout(SOURCE_TIMEOUT, self.prepare(job)) => {
                result.map_err(|_| Failure::Network)??
            },
        };
        if !files.matches_torrent(prepared.validated_info_hash()) {
            return Err(Failure::SourceChanged);
        }
        let total = valid_size(
            prepared
                .files
                .iter()
                .find(|file| file.id == file_id)
                .ok_or(Failure::SourceChanged)?
                .len,
        )?;
        let coverage = prepared
            .selected_file_coverage(file_id)
            .map_err(|_| Failure::Integrity)?
            .payload_bytes();
        Stage::open(files.clone(), None, 0, &self.cancel).await?;
        let roots = files.clone();
        let root = blocking(move || {
            let root = roots.torrent_root()?;
            roots.ensure_space(
                total.saturating_add(coverage.saturating_sub(roots.payload_allocated()?)),
            )?;
            Ok(root)
        })
        .await?;
        let startup = self.cancel.child_token();
        let started = tokio::time::timeout(
            SOURCE_TIMEOUT,
            prepared.start(file_id, root, self.options.clone(), startup.clone()),
        )
        .await;
        let torrent = match started {
            Ok(Ok(torrent)) => torrent,
            Ok(Err(_)) => return Err(Failure::Integrity),
            Err(_) => {
                startup.cancel();
                return Err(Failure::Network);
            }
        };
        let downloaded = async {
            let mut last_bytes = 0;
            let mut last_progress = Instant::now();
            loop {
                let stats = torrent.stats();
                if self.cancel.is_cancelled() || matches!(stats.state, EngineState::Error | EngineState::Stopped) {
                    return Err(Failure::Network);
                }
                self.report(stats.selected_file_bytes, Some(total));
                if stats.selected_file_ready {
                    break;
                }
                if stats.selected_file_bytes > last_bytes {
                    last_progress = Instant::now();
                    last_bytes = stats.selected_file_bytes;
                }
                if last_progress.elapsed() >= TORRENT_STALL {
                    return Err(Failure::Network);
                }
                tokio::select! {
                    () = self.cancel.cancelled() => return Err(Failure::Network),
                    () = tokio::time::sleep(SAMPLE_INTERVAL) => {}
                }
            }
            let mut stage = Stage::open(files, None, total, &self.cancel).await?;
            while stage.offset < total {
                let max = (total - stage.offset).min(ResumableHttp::MAX_READ_SIZE as u64) as usize;
                let bytes = tokio::select! {
                    biased;
                    () = self.cancel.cancelled() => return Err(Failure::Network),
                    result = torrent.source.read_at(stage.offset, max) => result.map_err(|_| Failure::Integrity)?,
                };
                if bytes.is_empty() || bytes.len() > max {
                    return Err(Failure::Integrity);
                }
                stage = stage.append(bytes).await?;
            }
            Ok(stage)
        }.await;
        torrent.stop().await;
        downloaded?.publish(&self.cancel).await
    }

    async fn prepare(&self, job: &DownloadJob) -> Result<PreparedTorrent, Failure> {
        match &job.source {
            StoredSource::TorrentFile { path, .. } => {
                let metainfo = read_metainfo(crate::Language::default(), path)
                    .await
                    .map_err(|_| Failure::SourceUnavailable)?;
                PreparedTorrent::from_bytes(metainfo.into()).map_err(|_| Failure::Integrity)
            }
            StoredSource::TorrentLink { uri, .. } => {
                PreparedTorrent::from_magnet(uri, self.options.clone(), self.cancel.clone())
                    .await
                    .map_err(|_| Failure::SourceUnavailable)
            }
            StoredSource::RuTracker {
                topic_id,
                info_hash,
                file_id,
            } => {
                let request = tracker::SelectionRequest::restore(
                    *topic_id,
                    info_hash.clone(),
                    *file_id,
                    job.target.clone(),
                );
                self.tracker
                    .prepare_saved_source(
                        &request,
                        self.options.clone(),
                        Some(&self.vault),
                        &self.cancel,
                    )
                    .await
                    .map(|(_, prepared)| prepared)
                    .map_err(|error| match error {
                        tracker::PrepareError::Login(_) => Failure::AuthorizationRequired,
                        tracker::PrepareError::Failed(_) => Failure::SourceUnavailable,
                    })
            }
            StoredSource::Link(_) => Err(Failure::Integrity),
        }
    }
}

fn valid_size(bytes: u64) -> Result<u64, Failure> {
    if bytes == 0 || bytes > i64::MAX as u64 {
        Err(Failure::Integrity)
    } else {
        Ok(bytes)
    }
}

fn http_failure(error: io::Error) -> Failure {
    match error.kind() {
        io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof => Failure::Integrity,
        io::ErrorKind::Unsupported | io::ErrorKind::InvalidInput => Failure::SourceUnavailable,
        _ => Failure::Network,
    }
}

async fn blocking<T: Send + 'static>(
    operation: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> Result<T, Failure> {
    tokio::task::spawn_blocking(operation)
        .await
        .map_err(|_| Failure::Other)?
        .map_err(|error| match error.kind() {
            io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => Failure::InsufficientSpace,
            io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied => {
                Failure::DestinationUnavailable
            }
            io::ErrorKind::AlreadyExists => Failure::Integrity,
            _ => Failure::Io,
        })
}

struct Stage {
    file: File,
    files: Arc<JobFiles>,
    offset: u64,
    digest: Sha256,
    hashed: bool,
}

impl Stage {
    async fn open(
        files: Arc<JobFiles>,
        key: Option<&str>,
        total: u64,
        cancel: &CancellationToken,
    ) -> Result<Self, Failure> {
        let key = key.map(str::to_owned);
        let cancel = cancel.clone();
        blocking(move || {
            let (file, offset, digest) = files.stage(key.as_deref(), total, &cancel)?;
            files.ensure_space(total - offset)?;
            Ok(Self {
                files,
                file,
                offset,
                digest,
                hashed: key.is_some(),
            })
        })
        .await
    }

    async fn append(mut self, bytes: impl AsRef<[u8]> + Send + 'static) -> Result<Self, Failure> {
        blocking(move || {
            let bytes = bytes.as_ref();
            self.file.write_all(bytes)?;
            if self.hashed {
                self.digest.update(bytes);
            }
            self.offset += bytes.len() as u64;
            Ok(self)
        })
        .await
    }

    async fn checkpoint(self, key: &str) -> Result<Self, Failure> {
        let key = key.to_owned();
        blocking(move || {
            self.files
                .checkpoint(&self.file, &key, self.offset, &self.digest)?;
            Ok(self)
        })
        .await
    }

    async fn publish(self, cancel: &CancellationToken) -> Result<u64, Failure> {
        let cancel = cancel.clone();
        blocking(move || {
            if cancel.is_cancelled() {
                return Err(io::Error::from(io::ErrorKind::Interrupted));
            }
            self.files.publish(&self.file, self.offset)?;
            Ok(self.offset)
        })
        .await
    }
}

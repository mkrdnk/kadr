use std::{collections::HashSet, fmt, path::PathBuf};

use kadr_core::catalog::{Media, MediaKind};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};

use crate::{
    EpisodeKey, Error, MediaId, PlaybackTarget, Result, SourceId, Storage, StoredSource,
    models::validate_timestamp,
    paths::{decode_path, encode_path},
    snapshots::{decode_source, decode_target, encode_source},
};

mod validation;

use validation::{download_location, download_source, owned_path, release_labels, snapshot};

/// Monotonically allocated queue ID which also identifies the resulting copy.
/// IDs are never reassigned to a newer job or replacement copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DownloadId(i64);

impl DownloadId {
    pub fn new(value: i64) -> Result<Self> {
        if value <= 0 {
            return Err(Error::InvalidInput("download ID"));
        }
        Ok(Self(value))
    }

    pub fn as_i64(self) -> i64 {
        self.0
    }

    fn from_row(row: &Row<'_>, column: &str) -> Result<Self> {
        Self::new(row.get(column)?).map_err(|_| Error::CorruptData("download ID"))
    }
}

/// Durable scheduling intent. The worker's current activity belongs to runtime.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DownloadStatus {
    Queued,
    Paused,
    Failed(DownloadFailure),
}

impl DownloadStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Paused => "paused",
            Self::Failed(_) => "failed",
        }
    }

    fn failure(self) -> Option<&'static str> {
        match self {
            Self::Failed(failure) => Some(failure.as_str()),
            _ => None,
        }
    }

    fn decode(value: &str, failure: Option<&str>) -> Result<Self> {
        match (value, failure) {
            ("queued", None) => Ok(Self::Queued),
            ("paused", None) => Ok(Self::Paused),
            ("failed", Some(code)) => Ok(Self::Failed(DownloadFailure::decode(code)?)),
            _ => Err(Error::CorruptData("download status")),
        }
    }
}

/// Display-safe failure category. Runtime diagnostics may contain private
/// source or path details and are kept out of the database.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DownloadFailure {
    AuthorizationRequired,
    SourceUnavailable,
    SourceChanged,
    Network,
    DestinationUnavailable,
    InsufficientSpace,
    Integrity,
    Io,
    Other,
}

impl DownloadFailure {
    fn as_str(self) -> &'static str {
        match self {
            Self::AuthorizationRequired => "authorization",
            Self::SourceUnavailable => "source_unavailable",
            Self::SourceChanged => "source_changed",
            Self::Network => "network",
            Self::DestinationUnavailable => "destination_unavailable",
            Self::InsufficientSpace => "insufficient_space",
            Self::Integrity => "integrity",
            Self::Io => "io",
            Self::Other => "other",
        }
    }

    fn decode(value: &str) -> Result<Self> {
        match value {
            "authorization" => Ok(Self::AuthorizationRequired),
            "source_unavailable" => Ok(Self::SourceUnavailable),
            "source_changed" => Ok(Self::SourceChanged),
            "network" => Ok(Self::Network),
            "destination_unavailable" => Ok(Self::DestinationUnavailable),
            "insufficient_space" => Ok(Self::InsufficientSpace),
            "integrity" => Ok(Self::Integrity),
            "io" => Ok(Self::Io),
            "other" => Ok(Self::Other),
            _ => Err(Error::CorruptData("download failure")),
        }
    }
}

/// Last checkpoint of verified bytes. The worker revalidates payloads and
/// reconstructs this value from its transport state when reopening.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DownloadProgress {
    pub verified_bytes: u64,
    pub total_bytes: Option<u64>,
}

impl DownloadProgress {
    fn validate(self) -> Result<()> {
        if self.verified_bytes > i64::MAX as u64
            || self.total_bytes.is_some_and(|total| {
                total == 0 || total > i64::MAX as u64 || self.verified_bytes > total
            })
        {
            return Err(Error::InvalidInput("download progress"));
        }
        Ok(())
    }
}

/// Absolute, immutable location reserved at enqueue. Both owned paths must be
/// distinct, non-overlapping descendants of the selected root.
#[derive(Clone, PartialEq, Eq)]
pub struct DownloadLocation {
    pub root: PathBuf,
    pub work_dir: PathBuf,
    pub output_path: PathBuf,
}

/// Enqueue after the worker validates the exact selected source. For local
/// torrent sources the worker must pin/revalidate metainfo identity as needed
/// in addition to the stored input path and selected file ID.
#[derive(Clone, PartialEq, Eq)]
pub struct NewDownload {
    pub target: PlaybackTarget,
    pub source: StoredSource,
    pub location: DownloadLocation,
    pub quality: Option<String>,
    pub language: Option<String>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct DownloadJob {
    pub id: DownloadId,
    pub target: PlaybackTarget,
    pub source: StoredSource,
    pub source_id: SourceId,
    pub location: DownloadLocation,
    pub quality: Option<String>,
    pub language: Option<String>,
    pub status: DownloadStatus,
    pub progress: DownloadProgress,
}

#[derive(Clone, PartialEq, Eq)]
pub struct DownloadCopy {
    pub id: DownloadId,
    pub target: PlaybackTarget,
    pub source_id: SourceId,
    pub root: PathBuf,
    pub path: PathBuf,
    pub quality: Option<String>,
    pub language: Option<String>,
    pub bytes: u64,
    pub completed_at: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DownloadCleanupKind {
    WorkDirectory,
    OutputFile,
}

impl DownloadCleanupKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::WorkDirectory => "work",
            Self::OutputFile => "output",
        }
    }

    fn decode(value: &str) -> Result<Self> {
        match value {
            "work" => Ok(Self::WorkDirectory),
            "output" => Ok(Self::OutputFile),
            _ => Err(Error::CorruptData("download cleanup kind")),
        }
    }
}

/// A retired path reserved until the worker confirms cleanup. The worker must
/// verify volume availability, path ownership and symlink safety before removing
/// a path or acknowledging its absence. Serialize cleanup execution with job
/// filesystem operations. The selected root itself is never owned.
#[derive(Clone, PartialEq, Eq)]
pub struct DownloadCleanup {
    pub id: DownloadId,
    pub kind: DownloadCleanupKind,
    pub root: PathBuf,
    pub path: PathBuf,
}

macro_rules! redacted_debug {
    ($($type:ident),+ $(,)?) => {
        $(
            impl fmt::Debug for $type {
                fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    f.write_str(concat!(stringify!($type), "([redacted])"))
                }
            }
        )+
    };
}

redacted_debug!(
    DownloadLocation,
    NewDownload,
    DownloadJob,
    DownloadCopy,
    DownloadCleanup
);

impl Storage {
    /// Append a selection for one title as a single transaction. Input order is
    /// queue order. Each target may have one job alongside one completed copy.
    /// The caller uses unique names for each job and publishes files without
    /// clobbering existing data. Storage validates absolute paths lexically.
    pub fn enqueue_downloads(
        &mut self,
        media: &Media,
        jobs: &[NewDownload],
    ) -> Result<Vec<DownloadId>> {
        if jobs.is_empty() {
            return Ok(Vec::new());
        }
        let episodes = snapshot(media)?;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Read under the same write lock that protects reservations and the queue.
        let mut reserved = reserved_paths(&transaction)?;
        write_snapshot(&transaction, media, &episodes)?;
        let mut ids = Vec::with_capacity(jobs.len());
        for job in jobs {
            validate_target(media, &episodes, &job.target)?;
            let location = download_location(&job.location)?;
            for path in [&location.work_dir, &location.output_path] {
                if reserved
                    .iter()
                    .any(|other| validation::overlap(path, other))
                {
                    return Err(Error::InvalidInput("overlapping download paths"));
                }
                reserved.push(path.clone());
            }
            release_labels(job.quality.as_deref(), job.language.as_deref())?;
            let (source, source_id) = download_source(&job.source)?;
            validation::validate_local_source(&media.id, &source, &source_id)?;
            let (kind, link, path, file_id) = encode_source(&source);
            let (season, episode) = job.target.sql_episode();
            let id = transaction
                .query_row(
                    "INSERT INTO managed_downloads(
                         media_id, season, episode, state, root, work_dir, output_path,
                         source_id, source_kind, source_link, source_path, file_id, quality, language,
                         verified_bytes
                     ) VALUES (?1, ?2, ?3, 'queued', ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, 0)
                     ON CONFLICT(media_id, season, episode) WHERE state <> 'ready' DO NOTHING
                     RETURNING id",
                    params![
                        media.id, season, episode, encode_path(&location.root),
                        encode_path(&location.work_dir), encode_path(&location.output_path),
                        source_id.as_str(), kind, link, path, file_id, job.quality, job.language,
                    ],
                    |row| row.get::<_, i64>(0),
                )
                .optional()?
                .ok_or(Error::DownloadChanged)?;
            ids.push(DownloadId::new(id)?);
        }
        transaction.commit()?;
        Ok(ids)
    }

    /// All unfinished jobs in durable FIFO order. Paused and failed jobs keep
    /// their places, and the worker can skip them when selecting the next job.
    pub fn download_jobs(&self) -> Result<Vec<DownloadJob>> {
        let mut statement = self
            .connection
            .prepare("SELECT * FROM managed_downloads WHERE state <> 'ready' ORDER BY id")?;
        let mut rows = statement.query([])?;
        let mut jobs = Vec::new();
        while let Some(row) = rows.next()? {
            jobs.push(decode_job(row)?);
        }
        Ok(jobs)
    }

    pub fn download_job(&self, id: DownloadId) -> Result<Option<DownloadJob>> {
        let mut statement = self
            .connection
            .prepare("SELECT * FROM managed_downloads WHERE id = ?1 AND state <> 'ready'")?;
        let mut rows = statement.query([id.0])?;
        rows.next()?.map(decode_job).transpose()
    }

    pub fn download_copies(&self) -> Result<Vec<DownloadCopy>> {
        let mut statement = self
            .connection
            .prepare("SELECT * FROM managed_downloads WHERE state = 'ready' ORDER BY id")?;
        let mut rows = statement.query([])?;
        let mut copies = Vec::new();
        while let Some(row) = rows.next()? {
            copies.push(decode_copy(row)?);
        }
        Ok(copies)
    }

    pub fn download_copy(&self, target: &PlaybackTarget) -> Result<Option<DownloadCopy>> {
        target.validate()?;
        let (season, episode) = target.sql_episode();
        let mut statement = self.connection.prepare(
            "SELECT * FROM managed_downloads
             WHERE media_id = ?1 AND season = ?2 AND episode = ?3 AND state = 'ready'",
        )?;
        let mut rows = statement.query(params![target.media_id.as_str(), season, episode])?;
        rows.next()?.map(decode_copy).transpose()
    }

    pub fn download_media(&self, id: &MediaId) -> Result<Option<Media>> {
        read_snapshot(&self.connection, id)
    }

    /// Change scheduling intent without changing FIFO position or progress.
    /// Setting Queued clears any prior failure. The worker must settle
    /// in-flight work before changing intent.
    pub fn set_download_status(&mut self, id: DownloadId, status: DownloadStatus) -> Result<bool> {
        Ok(self.connection.execute(
            "UPDATE managed_downloads SET state = ?2, failure = ?3
                 WHERE id = ?1 AND state <> 'ready'",
            params![id.0, status.as_str(), status.failure()],
        )? != 0)
    }

    /// Update the checkpoint of a queued job, including a lower value if the
    /// transport invalidates a checkpoint. Call before setting Paused or Failed.
    pub fn save_download_progress(
        &mut self,
        id: DownloadId,
        progress: DownloadProgress,
    ) -> Result<bool> {
        progress.validate()?;
        Ok(self.connection.execute(
            "UPDATE managed_downloads SET verified_bytes = ?2, total_bytes = ?3
             WHERE id = ?1 AND state = 'queued'",
            params![
                id.0,
                progress.verified_bytes as i64,
                progress.total_bytes.map(|n| n as i64)
            ],
        )? != 0)
    }

    /// Publish a queued job after the worker has finalized and synced the exact
    /// output at its reserved path. The old ready copy and the new job remain
    /// available until this transaction commits. Cleanup is recorded durably in
    /// the same transaction. If a crash occurs before commit, the worker can
    /// re-verify the output at the queued job's path and retry publication.
    pub fn finish_download(
        &mut self,
        id: DownloadId,
        bytes: u64,
        completed_at: i64,
    ) -> Result<bool> {
        let bytes = ready_size(bytes)?;
        validate_timestamp(completed_at)?;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some((verified, total)) = transaction
            .query_row(
                "SELECT verified_bytes, total_bytes FROM managed_downloads
             WHERE id = ?1 AND state = 'queued'",
                [id.0],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Option<i64>>(1)?)),
            )
            .optional()?
        else {
            return Ok(false);
        };
        if bytes < verified || total.is_some_and(|total| total != bytes) {
            return Err(Error::InvalidInput("completed download size"));
        }

        let old_copy: Option<i64> = transaction
            .query_row(
                "SELECT previous.id FROM managed_downloads AS previous
             JOIN managed_downloads AS replacement USING (media_id, season, episode)
             WHERE previous.state = 'ready' AND replacement.id = ?1",
                [id.0],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(old) = old_copy {
            retire_path(
                &transaction,
                DownloadId::new(old)?,
                DownloadCleanupKind::OutputFile,
            )?;
            transaction.execute("DELETE FROM managed_downloads WHERE id = ?1", [old])?;
        }
        retire_path(&transaction, id, DownloadCleanupKind::WorkDirectory)?;
        transaction.execute(
            "UPDATE managed_downloads SET state = 'ready', work_dir = NULL,
                 source_kind = NULL, source_link = NULL, source_path = NULL, file_id = NULL,
                 verified_bytes = ?2, total_bytes = ?2, completed_at = ?3
             WHERE id = ?1",
            params![id.0, bytes, completed_at],
        )?;
        transaction.execute(
            "DELETE FROM hidden_collection_copies WHERE (media_id, season, episode) =
                 (SELECT media_id, season, episode FROM managed_downloads WHERE id = ?1)",
            [id.0],
        )?;
        transaction.commit()?;
        Ok(true)
    }

    /// Cancel an unfinished job and durably queue its owned paths for cleanup.
    /// Any existing completed copy for its target is kept.
    pub fn cancel_download(&mut self, id: DownloadId) -> Result<bool> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(media_id) = row_media_id(&transaction, id, false)? else {
            return Ok(false);
        };
        retire_path(&transaction, id, DownloadCleanupKind::WorkDirectory)?;
        retire_path(&transaction, id, DownloadCleanupKind::OutputFile)?;
        transaction.execute("DELETE FROM managed_downloads WHERE id = ?1", [id.0])?;
        prune_snapshot(&transaction, &media_id)?;
        transaction.commit()?;
        Ok(true)
    }

    /// Remove exactly the confirmed ready copy IDs and return the titles whose
    /// last managed reference was removed. A stale ID aborts the entire write.
    /// Jobs (including replacements), exports and playback are independent.
    pub fn remove_download_copies(&mut self, ids: &[DownloadId]) -> Result<Vec<MediaId>> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut released = Vec::new();
        for &id in ids {
            let media_id = row_media_id(&transaction, id, true)?.ok_or(Error::DownloadChanged)?;
            retire_path(&transaction, id, DownloadCleanupKind::OutputFile)?;
            transaction.execute("DELETE FROM managed_downloads WHERE id = ?1", [id.0])?;
            if prune_snapshot(&transaction, &media_id)? {
                released.push(media_id);
            }
        }
        transaction.commit()?;
        Ok(released)
    }

    pub fn download_cleanup(&self) -> Result<Vec<DownloadCleanup>> {
        let mut statement = self
            .connection
            .prepare("SELECT id, kind, root, path FROM download_cleanup ORDER BY id, kind")?;
        let mut rows = statement.query([])?;
        let mut cleanup = Vec::new();
        while let Some(row) = rows.next()? {
            let root = decode_path(row.get("root")?)?;
            let path = decode_path(row.get("path")?)?;
            owned_path(&root, &path).map_err(|_| Error::CorruptData("download cleanup path"))?;
            cleanup.push(DownloadCleanup {
                id: DownloadId::from_row(row, "id")?,
                kind: DownloadCleanupKind::decode(&row.get::<_, String>("kind")?)?,
                root,
                path,
            });
        }
        Ok(cleanup)
    }

    /// Acknowledge one retired path after safe deletion, or verified absence
    /// on the expected volume. Until then it remains reserved across restarts.
    pub fn ack_download_cleanup(
        &mut self,
        id: DownloadId,
        kind: DownloadCleanupKind,
    ) -> Result<bool> {
        Ok(self.connection.execute(
            "DELETE FROM download_cleanup WHERE id = ?1 AND kind = ?2",
            params![id.0, kind.as_str()],
        )? != 0)
    }
}

fn validate_target(
    media: &Media,
    episodes: &HashSet<EpisodeKey>,
    target: &PlaybackTarget,
) -> Result<()> {
    target.validate()?;
    if target.media_id.as_str() != media.id
        || !match (media.kind, target.episode) {
            (MediaKind::Movie, None) => true,
            (MediaKind::Series, Some(episode)) => episodes.contains(&episode),
            _ => false,
        }
    {
        return Err(Error::InvalidInput("download target"));
    }
    Ok(())
}

fn ready_size(bytes: u64) -> Result<i64> {
    i64::try_from(bytes)
        .ok()
        .filter(|&bytes| bytes > 0)
        .ok_or(Error::InvalidInput("completed download size"))
}

fn read_snapshot(connection: &Connection, id: &MediaId) -> Result<Option<Media>> {
    let payload: Option<Vec<u8>> = connection
        .query_row(
            "SELECT snapshot FROM download_media WHERE media_id = ?1",
            [id.as_str()],
            |row| row.get(0),
        )
        .optional()?;
    payload
        .as_deref()
        .map(|bytes| validation::decode_snapshot(id, bytes))
        .transpose()
}

fn write_snapshot(
    connection: &Connection,
    media: &Media,
    episodes: &HashSet<EpisodeKey>,
) -> Result<()> {
    let mut media = media.clone();
    if media.kind == MediaKind::Series {
        let id = MediaId::new(media.id.as_str())?;
        if let Some(previous) = read_snapshot(connection, &id)? {
            // A fresh snapshot may cover only the requested season. Retain the
            // prior episode details for every existing managed target.
            let mut statement = connection.prepare(
                "SELECT DISTINCT season, episode FROM managed_downloads WHERE media_id = ?1",
            )?;
            let managed = statement
                .query_map([id.as_str()], |row| {
                    Ok(EpisodeKey {
                        season: row.get(0)?,
                        episode: row.get(1)?,
                    })
                })?
                .collect::<rusqlite::Result<HashSet<_>>>()?;
            media
                .episodes
                .extend(previous.episodes.into_iter().filter(|episode| {
                    let key = EpisodeKey {
                        season: episode.season,
                        episode: episode.number,
                    };
                    managed.contains(&key) && !episodes.contains(&key)
                }));
            media
                .episodes
                .sort_by_key(|episode| (episode.season, episode.number));
            if media.episodes.len() > 20_000 {
                return Err(Error::InvalidInput("download episode snapshot"));
            }
        }
    }
    let payload = validation::encode_snapshot(&media)?;
    connection.execute(
        "INSERT INTO download_media(media_id, snapshot) VALUES (?1, ?2)
         ON CONFLICT(media_id) DO UPDATE SET snapshot = excluded.snapshot",
        params![media.id, payload],
    )?;
    Ok(())
}

fn reserved_paths(connection: &Connection) -> Result<Vec<PathBuf>> {
    let mut statement = connection.prepare(
        "SELECT output_path FROM managed_downloads
         UNION ALL SELECT work_dir FROM managed_downloads WHERE work_dir IS NOT NULL
         UNION ALL SELECT path FROM download_cleanup",
    )?;
    let mut rows = statement.query([])?;
    let mut paths = Vec::new();
    while let Some(row) = rows.next()? {
        paths.push(decode_path(row.get(0)?)?);
    }
    Ok(paths)
}

fn row_media_id(connection: &Connection, id: DownloadId, ready: bool) -> Result<Option<MediaId>> {
    let raw: Option<String> = connection
        .query_row(
            "SELECT media_id FROM managed_downloads WHERE id = ?1 AND (state = 'ready') = ?2",
            params![id.0, ready],
            |row| row.get(0),
        )
        .optional()?;
    raw.map(decode_media_id).transpose()
}

fn prune_snapshot(connection: &Connection, media_id: &MediaId) -> Result<bool> {
    Ok(connection.execute(
        "DELETE FROM download_media WHERE media_id = ?1
         AND NOT EXISTS (SELECT 1 FROM managed_downloads WHERE media_id = ?1)",
        [media_id.as_str()],
    )? != 0)
}

fn retire_path(connection: &Connection, id: DownloadId, kind: DownloadCleanupKind) -> Result<()> {
    let updated = connection.execute(
        "INSERT INTO download_cleanup(id, kind, root, path)
         SELECT id, ?2, root, CASE ?2 WHEN 'work' THEN work_dir ELSE output_path END
         FROM managed_downloads WHERE id = ?1",
        params![id.0, kind.as_str()],
    )?;
    if updated != 1 {
        return Err(Error::CorruptData("download cleanup reference"));
    }
    Ok(())
}

fn decode_media_id(raw: String) -> Result<MediaId> {
    MediaId::new(raw).map_err(|_| Error::CorruptData("download media ID"))
}

fn target_from_row(row: &Row<'_>) -> Result<PlaybackTarget> {
    decode_target(
        decode_media_id(row.get("media_id")?)?,
        row.get("season")?,
        row.get("episode")?,
    )
}

fn source_id_from_row(row: &Row<'_>) -> Result<SourceId> {
    SourceId::new(row.get::<_, String>("source_id")?)
        .map_err(|_| Error::CorruptData("download source ID"))
}

fn decode_bytes(bytes: i64) -> Result<u64> {
    u64::try_from(bytes).map_err(|_| Error::CorruptData("download byte count"))
}

fn decode_job(row: &Row<'_>) -> Result<DownloadJob> {
    let source_id = source_id_from_row(row)?;
    let source = decode_source(
        &source_id,
        &row.get::<_, String>("source_kind")?,
        row.get("source_link")?,
        row.get("source_path")?,
        row.get("file_id")?,
    )?;
    if download_source(&source)
        .map_err(|_| Error::CorruptData("download source"))?
        .0
        != source
    {
        return Err(Error::CorruptData("download source"));
    }
    let location = DownloadLocation {
        root: decode_path(row.get("root")?)?,
        work_dir: decode_path(row.get("work_dir")?)?,
        output_path: decode_path(row.get("output_path")?)?,
    };
    download_location(&location).map_err(|_| Error::CorruptData("download location"))?;
    let progress = DownloadProgress {
        verified_bytes: decode_bytes(row.get("verified_bytes")?)?,
        total_bytes: row
            .get::<_, Option<i64>>("total_bytes")?
            .map(decode_bytes)
            .transpose()?,
    };
    progress
        .validate()
        .map_err(|_| Error::CorruptData("download progress"))?;
    let quality: Option<String> = row.get("quality")?;
    let language: Option<String> = row.get("language")?;
    release_labels(quality.as_deref(), language.as_deref())
        .map_err(|_| Error::CorruptData("download release labels"))?;
    Ok(DownloadJob {
        id: DownloadId::from_row(row, "id")?,
        target: target_from_row(row)?,
        source,
        source_id,
        location,
        quality,
        language,
        status: DownloadStatus::decode(
            &row.get::<_, String>("state")?,
            row.get::<_, Option<String>>("failure")?.as_deref(),
        )?,
        progress,
    })
}

fn decode_copy(row: &Row<'_>) -> Result<DownloadCopy> {
    let root = decode_path(row.get("root")?)?;
    let path = decode_path(row.get("output_path")?)?;
    owned_path(&root, &path).map_err(|_| Error::CorruptData("download copy path"))?;
    let bytes = decode_bytes(row.get("verified_bytes")?)?;
    ready_size(bytes).map_err(|_| Error::CorruptData("completed download size"))?;
    let completed_at = row.get("completed_at")?;
    validate_timestamp(completed_at).map_err(|_| Error::CorruptData("download completion time"))?;
    let quality: Option<String> = row.get("quality")?;
    let language: Option<String> = row.get("language")?;
    release_labels(quality.as_deref(), language.as_deref())
        .map_err(|_| Error::CorruptData("download release labels"))?;
    Ok(DownloadCopy {
        id: DownloadId::from_row(row, "id")?,
        target: target_from_row(row)?,
        source_id: source_id_from_row(row)?,
        root,
        path,
        quality,
        language,
        bytes,
        completed_at,
    })
}

pub(crate) fn migrate(connection: &Connection) -> Result<()> {
    connection.execute_batch(
        "CREATE TABLE download_media (
             media_id TEXT PRIMARY KEY NOT NULL,
             snapshot BLOB NOT NULL
         ) STRICT;
         CREATE TABLE managed_downloads (
             id INTEGER PRIMARY KEY AUTOINCREMENT,
             media_id TEXT NOT NULL REFERENCES download_media(media_id),
             season INTEGER NOT NULL,
             episode INTEGER NOT NULL,
             state TEXT NOT NULL CHECK(state IN ('queued', 'paused', 'failed', 'ready')),
             failure TEXT CHECK(failure IN ('authorization', 'source_unavailable', 'source_changed',
                 'network', 'destination_unavailable', 'insufficient_space', 'integrity', 'io', 'other')),
             root BLOB NOT NULL,
             work_dir BLOB,
             output_path BLOB NOT NULL,
             source_id TEXT NOT NULL,
             source_kind TEXT CHECK(source_kind IN ('link', 'magnet', 'torrent', 'rutracker')),
             source_link TEXT,
             source_path BLOB,
             file_id INTEGER CHECK(file_id >= 0),
             quality TEXT,
             language TEXT,
             verified_bytes INTEGER NOT NULL CHECK(verified_bytes >= 0),
             total_bytes INTEGER CHECK(total_bytes > 0 AND total_bytes >= verified_bytes),
             completed_at INTEGER CHECK(completed_at >= 0),
             CHECK ((state = 'failed') = (failure IS NOT NULL)),
             CHECK ((season = -1 AND episode = -1)
                 OR (season BETWEEN 0 AND 65535 AND episode BETWEEN 1 AND 65535)),
             CHECK ((state = 'ready' AND completed_at IS NOT NULL AND work_dir IS NULL
                     AND source_kind IS NULL AND source_link IS NULL AND source_path IS NULL
                     AND file_id IS NULL AND total_bytes IS NOT NULL AND total_bytes = verified_bytes)
                 OR (state <> 'ready' AND completed_at IS NULL AND work_dir IS NOT NULL
                     AND source_kind IS NOT NULL)),
             CHECK (source_kind IS NULL
                 OR (source_kind = 'link' AND source_link IS NOT NULL AND source_path IS NULL AND file_id IS NULL)
                 OR (source_kind = 'magnet' AND source_link IS NOT NULL AND source_path IS NULL AND file_id IS NOT NULL)
                 OR (source_kind = 'torrent' AND source_link IS NULL AND source_path IS NOT NULL AND file_id IS NOT NULL)
                 OR (source_kind = 'rutracker' AND source_link IS NULL AND source_path IS NULL AND file_id IS NOT NULL))
         ) STRICT;
         CREATE UNIQUE INDEX managed_job_target
             ON managed_downloads(media_id, season, episode) WHERE state <> 'ready';
         CREATE UNIQUE INDEX managed_copy_target
             ON managed_downloads(media_id, season, episode) WHERE state = 'ready';
         CREATE INDEX managed_media ON managed_downloads(media_id);
         CREATE TABLE download_cleanup (
             id INTEGER NOT NULL CHECK(id > 0),
             kind TEXT NOT NULL CHECK(kind IN ('work', 'output')),
             root BLOB NOT NULL,
             path BLOB NOT NULL,
             PRIMARY KEY (id, kind)
         ) STRICT;",
    )?;
    Ok(())
}

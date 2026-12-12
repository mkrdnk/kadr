use std::{collections::HashMap, fs::File};

use kadr_storage::{
    DownloadCleanup, DownloadCleanupKind, DownloadCopy, DownloadFailure, DownloadId,
    DownloadProgress, DownloadStatus, NewDownload,
};
use kadr_torrent::engine::RateLimit;
use tokio::sync::watch;

use super::*;
use crate::{
    DownloadItem, DownloadRemoval, DownloadState, DownloadTarget, DownloadTitle, Downloads,
};

mod files;
mod transfer;

pub(super) use files::inside_namespace as inside_download_namespace;

pub(super) fn download_copy_present(copy: &kadr_storage::DownloadCopy) -> bool {
    files::ready_file(copy).is_ok()
}

fn queue_unavailable(language: Language) -> &'static str {
    language.text(
        "Очередь загрузок недоступна. Проверьте доступ к локальным данным или другое окно Kadr.",
        "The download queue is unavailable. Check access to local data or another Kadr window.",
    )
}
fn copy_unavailable(language: Language) -> &'static str {
    language.text(
        "Скачанный файл недоступен. Проверьте папку загрузок или подключите диск.",
        "The downloaded file is unavailable. Check the download folder or connect the drive.",
    )
}
fn action_changed(language: Language) -> &'static str {
    language.text(
        "Состояние загрузок изменилось. Обновите список и повторите действие.",
        "The downloads have changed. Refresh the list and try again.",
    )
}

#[derive(Clone)]
pub(super) struct ResolvedDownload {
    pub(super) target: PlaybackTarget,
    pub(super) selection: Selection,
    pub(super) quality: Option<String>,
    pub(super) language: Option<String>,
}

struct Running {
    id: DownloadId,
    torrent: bool,
    tracker: bool,
    stop: CancellationToken,
    progress: watch::Receiver<transfer::Progress>,
    persisted_progress: DownloadProgress,
    task: JoinHandle<Result<u64, DownloadFailure>>,
}

pub(super) struct Queue {
    lock: Option<File>,
    running: Option<Running>,
    cleanup: Option<JoinHandle<Vec<DownloadCleanup>>>,
    last_view: Option<Downloads>,
}

impl Queue {
    pub(super) fn open(paths: &AppPaths) -> Self {
        Self {
            lock: files::lock(paths.data_dir()).ok(),
            running: None,
            cleanup: None,
            last_view: None,
        }
    }

    fn require_lock(&self, language: Language) -> Result<(), String> {
        self.lock
            .as_ref()
            .map(|_| ())
            .ok_or_else(|| queue_unavailable(language).into())
    }

    fn stop_job(&mut self, id: DownloadId) {
        if let Some(active) = &self.running
            && active.id == id
        {
            active.stop.cancel();
        }
    }

    pub(super) async fn wait(
        &mut self,
    ) -> Result<Result<u64, DownloadFailure>, tokio::task::JoinError> {
        match &mut self.running {
            Some(active) => (&mut active.task).await,
            None => std::future::pending().await,
        }
    }
}

impl Worker {
    fn download_directory(&self) -> PathBuf {
        self.settings
            .downloads_directory
            .clone()
            .unwrap_or_else(|| self.paths.downloads_dir())
    }

    pub(super) fn validate_download_directory(&self, path: &Path) -> Result<(), String> {
        let language = self.settings.language;
        let effective = settings::cache_root(&self.paths, self.cache_directory.as_deref());
        let configured =
            settings::cache_root(&self.paths, self.settings.cache_directory.as_deref());
        if files::inside_namespace(path)
            || path.starts_with(self.paths.cache_dir())
            || path.starts_with(effective)
            || path.starts_with(configured)
            || managed_cache_ancestor(path)
        {
            return Err(language
                .text(
                    "Папка загрузок должна находиться вне временного кэша.",
                    "The download folder must be outside the temporary cache.",
                )
                .into());
        }
        Ok(())
    }

    pub(super) fn check_download_directory_setting(&self, path: &Path) -> Result<(), String> {
        let language = self.settings.language;
        self.validate_download_directory(path)?;
        if path != self.paths.downloads_dir() {
            files::validate_directory(path).map_err(|_| {
                language
                    .text(
                        "Папка загрузок недоступна или содержит символическую ссылку.",
                        "The download folder is unavailable or contains a symbolic link.",
                    )
                    .to_owned()
            })?;
        }
        Ok(())
    }

    pub(super) fn check_cache_download_overlap(
        &self,
        cache: &Path,
        selected_downloads: &Path,
    ) -> Result<(), String> {
        let language = self.settings.language;
        let jobs = self
            .storage
            .download_jobs()
            .map_err(|error| download_database_error(self.settings.language, error))?;
        let copies = self
            .storage
            .download_copies()
            .map_err(|error| download_database_error(self.settings.language, error))?;
        let cleanup = self
            .storage
            .download_cleanup()
            .map_err(|error| download_database_error(self.settings.language, error))?;
        let overlap = std::iter::once(selected_downloads)
            .chain(jobs.iter().map(|job| job.location.root.as_path()))
            .chain(copies.iter().map(|copy| copy.root.as_path()))
            .chain(cleanup.iter().map(|record| record.root.as_path()))
            .any(|root| root.starts_with(cache));
        if overlap {
            return Err(language
                .text(
                    "Каталог временного кэша пересекается с папкой загрузок.",
                    "The temporary cache and download folders overlap.",
                )
                .into());
        }
        Ok(())
    }

    pub(super) fn enqueue_downloads(
        &mut self,
        media: &Media,
        entries: Vec<ResolvedDownload>,
    ) -> Result<Vec<DownloadId>, String> {
        let language = self.settings.language;
        self.downloads.require_lock(self.settings.language)?;
        if entries.is_empty() {
            return Ok(Vec::new());
        }
        let root = self.download_directory();
        self.validate_download_directory(&root)?;
        let existing = self
            .storage
            .download_jobs()
            .map_err(|error| download_database_error(self.settings.language, error))?;
        let copies = self
            .storage
            .download_copies()
            .map_err(|error| download_database_error(self.settings.language, error))?;
        let cleanup = self
            .storage
            .download_cleanup()
            .map_err(|error| download_database_error(self.settings.language, error))?;
        let known_root = existing.iter().any(|job| job.location.root == root)
            || copies.iter().any(|copy| copy.root == root)
            || cleanup.iter().any(|record| record.root == root);
        let namespace = files::Namespace::open(
            &root,
            !known_root,
            !known_root && root == self.paths.downloads_dir(),
        )
        .map_err(|_| copy_unavailable(self.settings.language).to_owned())?;
        // A different mounted volume can already have its own namespace.
        for job in existing.iter().filter(|job| job.location.root == root) {
            if !namespace.owns_path(&job.location.work_dir) {
                return Err(copy_unavailable(self.settings.language).into());
            }
        }
        for path in copies
            .iter()
            .filter(|copy| copy.root == root)
            .map(|copy| &copy.path)
            .chain(
                cleanup
                    .iter()
                    .filter(|record| record.root == root)
                    .map(|record| &record.path),
            )
        {
            if !namespace.owns_path(path) {
                return Err(copy_unavailable(self.settings.language).into());
            }
        }
        let mut jobs = Vec::with_capacity(entries.len());
        for entry in entries {
            let selection = entry.selection;
            if selection
                .target
                .as_ref()
                .is_some_and(|target| *target != entry.target)
                || !selection.is_playable(self.settings.network.torrents_enabled)
            {
                return Err(language
                    .text(
                        "Выбранный источник больше не соответствует видео.",
                        "The selected source no longer matches the video.",
                    )
                    .into());
            }
            let source = selection.descriptor().ok_or_else(|| {
                language
                    .text(
                        "Этот источник не поддерживает автономное возобновление.",
                        "This source can’t resume offline.",
                    )
                    .to_owned()
            })?;
            if matches!(source, StoredSource::RuTracker { .. }) && !self.tracker_allowed() {
                return Err(language
                    .text(
                        "Для загрузки из RuTracker включите каталог и BitTorrent.",
                        "Enable the catalog and BitTorrent to download from RuTracker.",
                    )
                    .into());
            }
            let prepared = selection.origin.prepared();
            let filename = if let Some(prepared) = prepared {
                let id = selection.file_id.ok_or_else(|| {
                    language
                        .text(
                            "Выберите видеофайл раздачи.",
                            "Select a video file from the release.",
                        )
                        .to_owned()
                })?;
                prepared.selected_file_coverage(id).map_err(|_| {
                    language
                        .text(
                            "Недопустимый видеофайл раздачи.",
                            "Invalid video file in the release.",
                        )
                        .to_owned()
                })?;
                prepared
                    .files
                    .iter()
                    .find(|file| file.id == id && file.len > 0)
                    .and_then(|file| file.relative_filename.file_name())
                    .and_then(|name| name.to_str())
            } else if let StoredSource::Link(url) = &source {
                let path = source
                    .manual_source()
                    .map_err(|error| download_database_error(self.settings.language, error))?;
                if path.http_url().is_some_and(|url| url.query().is_some()) {
                    return Err(language
                        .text(
                            "Ссылка с параметрами не поддерживает сохранение в очередь.",
                            "Links with parameters can’t be added to the download queue.",
                        )
                        .into());
                }
                url.rsplit('/').next()
            } else {
                None
            }
            .ok_or_else(|| {
                language
                    .text(
                        "Не удалось определить видеофайл для скачивания.",
                        "Couldn’t identify the video file to download.",
                    )
                    .to_owned()
            })?;
            let relative = TorrentRelativePath::new(filename.to_owned()).map_err(|_| {
                language
                    .text("Недопустимое имя файла.", "Invalid file name.")
                    .to_owned()
            })?;
            VideoCandidate::from_file(FileIndex(0), relative, 1).ok_or_else(|| {
                language
                    .text(
                        "Выбранный источник не указывает на поддерживаемый видеофайл.",
                        "The selected source doesn’t point to a supported video file.",
                    )
                    .to_owned()
            })?;
            let extension = filename
                .rsplit_once('.')
                .expect("validated video suffix")
                .1
                .to_ascii_lowercase();
            jobs.push(NewDownload {
                target: entry.target,
                source,
                location: namespace.location(
                    &extension,
                    prepared.map(PreparedTorrent::validated_info_hash),
                ),
                quality: entry.quality,
                language: entry.language,
            });
        }
        let ids = self
            .storage
            .enqueue_downloads(media, &jobs)
            .map_err(|error| download_database_error(self.settings.language, error))?;
        self.schedule_download();
        self.publish_downloads();
        Ok(ids)
    }

    #[cfg(test)]
    pub(super) async fn enqueue_fixture_download(
        &mut self,
        media: &Media,
        source: ManualSource,
        episode: Option<(u16, u16)>,
    ) -> Result<(), String> {
        let target = PlaybackTarget {
            media_id: MediaId::new(&media.id)
                .map_err(|error| download_database_error(self.settings.language, error))?,
            episode: episode
                .map(|(season, number)| EpisodeKey::new(season, number))
                .transpose()
                .map_err(|error| download_database_error(self.settings.language, error))?,
        };
        let (prepared, file_id) = if let Some(path) = source.torrent_path() {
            let bytes = read_metainfo(self.settings.language, path)
                .await
                .map_err(|error| error.to_string())?;
            let prepared =
                PreparedTorrent::from_bytes(bytes.into()).map_err(|error| error.to_string())?;
            (Some(Arc::new(prepared)), Some(0))
        } else {
            (None, None)
        };
        let selection = Selection {
            origin: Origin::Manual {
                source,
                prepared,
                imported: false,
            },
            file_id,
            indexed_seeds: None,
            title: String::new(),
            filename: String::new(),
            target: Some(target.clone()),
        };
        self.enqueue_downloads(
            media,
            vec![ResolvedDownload {
                target,
                selection,
                quality: Some("1080p".into()),
                language: Some("en".into()),
            }],
        )
        .map(|_| ())
    }

    pub(super) fn schedule_download(&mut self) {
        if self.shutdown.is_cancelled()
            || self.downloads.lock.is_none()
            || self.downloads.running.is_some()
        {
            return;
        }
        let Ok(jobs) = self.storage.download_jobs() else {
            return;
        };
        for job in jobs {
            let torrent = !matches!(job.source, StoredSource::Link(_));
            let tracker = matches!(job.source, StoredSource::RuTracker { .. });
            if job.status != DownloadStatus::Queued
                || !files::JobFiles::online(&job.location)
                || (tracker && !self.tracker_allowed())
            {
                continue;
            }
            let options = self.torrent_options().unwrap_or_default();
            if torrent && (!options.network_enabled || options.download_limit == RateLimit::Paused)
            {
                continue;
            }
            let id = job.id;
            let stop = self.shutdown.child_token();
            let persisted_progress = job.progress;
            let (progress, receiver) = watch::channel(job.progress.into());
            let transfer = transfer::Transfer {
                options,
                tracker: self.tracker.clone(),
                vault: self.tracker_vault.clone(),
                cancel: stop.clone(),
                progress,
            };
            let task = tokio::spawn(transfer.run(job));
            self.downloads.running = Some(Running {
                id,
                torrent,
                tracker,
                stop,
                progress: receiver,
                persisted_progress,
                task,
            });
            break;
        }
    }

    fn checkpoint_download(&mut self) {
        if let Some(active) = &mut self.downloads.running
            && active.progress.has_changed().unwrap_or(false)
        {
            let progress = active.progress.borrow_and_update().durable;
            if progress != active.persisted_progress
                && self
                    .storage
                    .save_download_progress(active.id, progress)
                    .is_ok()
            {
                active.persisted_progress = progress;
            }
        }
    }

    pub(super) fn download_finished(
        &mut self,
        result: Result<Result<u64, DownloadFailure>, tokio::task::JoinError>,
    ) {
        let Some(active) = self.downloads.running.take() else {
            return;
        };
        let progress = active.progress.borrow().durable;
        let _ = self.storage.save_download_progress(active.id, progress);
        if !active.stop.is_cancelled() {
            match result {
                Ok(Ok(bytes)) => {
                    if self
                        .storage
                        .finish_download(active.id, bytes, now())
                        .is_err()
                    {
                        self.fail_download(active.id, DownloadFailure::Io);
                    }
                }
                Ok(Err(failure)) => {
                    // A detached destination is still queued; available jobs can use the slot.
                    if !self
                        .storage
                        .download_job(active.id)
                        .ok()
                        .flatten()
                        .is_some_and(|job| !files::JobFiles::online(&job.location))
                    {
                        self.fail_download(active.id, failure);
                    }
                }
                Err(_) => self.fail_download(active.id, DownloadFailure::Other),
            }
        }
        self.schedule_download();
        self.start_download_cleanup();
        self.publish_downloads();
        self.publish_collection();
    }

    fn fail_download(&mut self, id: DownloadId, failure: DownloadFailure) {
        let language = self.settings.language;
        if self
            .storage
            .set_download_status(id, DownloadStatus::Failed(failure))
            .is_err()
        {
            self.status(
                Level::Warning,
                language.text(
                    "Не удалось записать состояние аварийной загрузки.",
                    "Couldn’t save the state of the interrupted download.",
                ),
            );
        }
    }

    pub(super) fn download_network_changed(&mut self, torrents: bool, tracker: bool) {
        self.checkpoint_download();
        if let Some(active) = &self.downloads.running
            && ((active.torrent && torrents) || (active.tracker && tracker))
        {
            active.stop.cancel();
        }
        self.schedule_download();
    }

    pub(super) async fn stop_downloads(&mut self) {
        if let Some(active) = &self.downloads.running {
            active.stop.cancel();
            let result = self.downloads.wait().await;
            self.download_finished(result);
        }
        if let Some(cleanup) = self.downloads.cleanup.take() {
            self.ack_download_cleanup(cleanup.await);
        }
    }

    pub(super) async fn download_tick(&mut self) {
        self.checkpoint_download();
        if self
            .downloads
            .cleanup
            .as_ref()
            .is_some_and(JoinHandle::is_finished)
            && let Some(cleanup) = self.downloads.cleanup.take()
        {
            self.ack_download_cleanup(cleanup.await);
        }
        self.start_download_cleanup();
        self.schedule_download();
        self.publish_downloads();
    }

    pub(super) async fn refresh_downloads(&mut self) {
        self.downloads.last_view = None;
        self.download_tick().await;
    }

    fn start_download_cleanup(&mut self) {
        if self.shutdown.is_cancelled()
            || self.downloads.lock.is_none()
            || self.downloads.cleanup.is_some()
        {
            return;
        }
        let active = self.downloads.running.as_ref().map(|job| job.id);
        let records = self
            .storage
            .download_cleanup()
            .unwrap_or_default()
            .into_iter()
            .filter(|record| Some(record.id) != active)
            .collect::<Vec<_>>();
        if !records.is_empty() {
            self.downloads.cleanup = Some(tokio::task::spawn_blocking(move || {
                records
                    .into_iter()
                    .filter(|record| files::cleanup(record).is_ok())
                    .collect()
            }));
        }
    }

    fn ack_download_cleanup(
        &mut self,
        result: Result<Vec<DownloadCleanup>, tokio::task::JoinError>,
    ) {
        if let Ok(records) = result {
            for record in records {
                let _ = self.storage.ack_download_cleanup(record.id, record.kind);
            }
        }
    }

    pub(super) fn publish_downloads(&mut self) {
        match self.download_view() {
            Ok(view) if self.downloads.last_view.as_ref() != Some(&view) => {
                self.downloads.last_view = Some(view.clone());
                self.refresh_managed_selection();
                self.send(Event::Downloads(view));
            }
            Ok(_) => {}
            Err(message) if self.downloads.last_view.is_none() => {
                self.send(Event::DownloadAction(Err(message)));
            }
            Err(_) => {}
        }
    }

    fn download_view(&self) -> Result<Downloads, String> {
        let jobs = self
            .storage
            .download_jobs()
            .map_err(|error| download_database_error(self.settings.language, error))?;
        let copies = self
            .storage
            .download_copies()
            .map_err(|error| download_database_error(self.settings.language, error))?;
        let directory = self.download_directory();
        let default_directory = self.paths.downloads_dir();
        let mut used_bytes = 0u64;
        let mut selected_volume_missing = false;
        let mut grouped: HashMap<MediaId, Vec<DownloadItem>> = HashMap::new();
        for job in jobs {
            let online = files::JobFiles::online(&job.location);
            selected_volume_missing |= !online && job.location.root == directory;
            let active = self.downloads.running.as_ref().filter(|active| {
                job.status == DownloadStatus::Queued
                    && active.id == job.id
                    && !active.stop.is_cancelled()
            });
            let progress = active.map_or(job.progress, |active| active.progress.borrow().visible);
            let state = match job.status {
                DownloadStatus::Paused => DownloadState::Paused,
                DownloadStatus::Failed(failure) => DownloadState::Failed(failure),
                DownloadStatus::Queued if active.is_some() => DownloadState::Downloading,
                DownloadStatus::Queued if !online => DownloadState::WaitingForDestination,
                DownloadStatus::Queued => DownloadState::Queued,
            };
            if online {
                used_bytes = used_bytes.saturating_add(progress.verified_bytes);
            }
            let id = job.target.media_id;
            grouped.entry(id).or_default().push(DownloadItem {
                id: job.id,
                episode: job.target.episode.map(Into::into),
                state,
                verified_bytes: progress.verified_bytes,
                total_bytes: progress.total_bytes,
                quality: job.quality,
                language: job.language,
            });
        }
        for copy in copies {
            let present = files::ready_file(&copy).is_ok();
            if present {
                used_bytes = used_bytes.saturating_add(copy.bytes);
            } else if copy.root == directory {
                selected_volume_missing |= !files::Namespace::open(&copy.root, false, false)
                    .is_ok_and(|namespace| namespace.owns_path(&copy.path));
            }
            let id = copy.target.media_id;
            grouped.entry(id).or_default().push(DownloadItem {
                id: copy.id,
                episode: copy.target.episode.map(Into::into),
                state: if present {
                    DownloadState::Ready
                } else {
                    DownloadState::Missing
                },
                verified_bytes: copy.bytes,
                total_bytes: Some(copy.bytes),
                quality: copy.quality,
                language: copy.language,
            });
        }
        let mut titles = Vec::with_capacity(grouped.len());
        for (id, mut items) in grouped {
            if let Some(media) = self
                .storage
                .download_media(&id)
                .map_err(|error| download_database_error(self.settings.language, error))?
            {
                items.sort_by_key(|item| {
                    (
                        item.episode.map(|episode| (episode.season, episode.number)),
                        item.id,
                    )
                });
                titles.push(DownloadTitle { media, items });
            }
        }
        titles.sort_by_key(|title| {
            let active = title
                .items
                .iter()
                .any(|item| item.state == DownloadState::Downloading);
            let pending = title
                .items
                .iter()
                .any(|item| !matches!(item.state, DownloadState::Ready | DownloadState::Missing));
            (
                !active,
                !pending,
                title.items.iter().map(|item| item.id).min(),
            )
        });
        let free_bytes = (!selected_volume_missing)
            .then(|| files::available(&directory, directory == default_directory))
            .flatten();
        Ok(Downloads {
            titles,
            queue_owner: self.downloads.lock.is_some(),
            directory,
            default_directory,
            data_directory: self.paths.data_dir().to_owned(),
            used_bytes,
            free_bytes,
        })
    }

    pub(super) async fn download_action(&mut self, command: Command) {
        let clear = matches!(&command, Command::ClearDownloads(_));
        let result = match command {
            Command::RemoveDownloads(target) => self.remove_downloads(target).await,
            Command::ClearDownloads(confirmation) => self.clear_downloads(confirmation).await,
            _ => self.apply_download_action(command),
        };
        self.start_download_cleanup();
        self.schedule_download();
        self.publish_downloads();
        self.send(if clear {
            Event::DownloadClearResult(result)
        } else {
            Event::DownloadAction(result)
        });
    }

    fn apply_download_action(&mut self, command: Command) -> Result<(), String> {
        self.downloads.require_lock(self.settings.language)?;
        let (id, desired) = match command {
            Command::PauseDownload(id) => (id, DownloadStatus::Paused),
            Command::ResumeDownload(id) | Command::RetryDownload(id) => {
                (id, DownloadStatus::Queued)
            }
            Command::CancelDownload(id) => {
                let job = self
                    .storage
                    .download_job(id)
                    .map_err(|error| download_database_error(self.settings.language, error))?
                    .ok_or_else(|| action_changed(self.settings.language).to_owned())?;
                if !self
                    .storage
                    .cancel_download(id)
                    .map_err(|error| download_database_error(self.settings.language, error))?
                {
                    return Err(action_changed(self.settings.language).into());
                }
                self.downloads.stop_job(id);
                if self
                    .storage
                    .download_media(&job.target.media_id)
                    .map_err(|error| download_database_error(self.settings.language, error))?
                    .is_none()
                {
                    self.send(Event::DownloadMediaRemoved(vec![
                        job.target.media_id.as_str().to_owned(),
                    ]));
                }
                return Ok(());
            }
            _ => unreachable!("only download mutations are routed here"),
        };
        let job = self
            .storage
            .download_job(id)
            .map_err(|error| download_database_error(self.settings.language, error))?
            .ok_or_else(|| action_changed(self.settings.language).to_owned())?;
        let valid = match command {
            Command::PauseDownload(_) => job.status == DownloadStatus::Queued,
            Command::ResumeDownload(_) => job.status == DownloadStatus::Paused,
            Command::RetryDownload(_) => matches!(job.status, DownloadStatus::Failed(_)),
            _ => unreachable!(),
        };
        if !valid {
            return Err(action_changed(self.settings.language).into());
        }
        self.checkpoint_download();
        if !self
            .storage
            .set_download_status(id, desired)
            .map_err(|error| download_database_error(self.settings.language, error))?
        {
            return Err(action_changed(self.settings.language).into());
        }
        if desired == DownloadStatus::Paused {
            self.downloads.stop_job(id);
        }
        Ok(())
    }

    pub(super) fn preview_clear_downloads(&self) {
        let result = self
            .downloads
            .require_lock(self.settings.language)
            .and_then(|()| {
                let copies = self
                    .storage
                    .download_copies()
                    .map_err(|error| download_database_error(self.settings.language, error))?;
                let summary = removal(copies.iter().filter(|copy| files::ready_file(copy).is_ok()));
                if summary.is_empty() && !copies.is_empty() {
                    Err(copy_unavailable(self.settings.language).into())
                } else {
                    Ok(summary)
                }
            });
        self.send(Event::DownloadClearPreview(result));
    }

    async fn remove_downloads(&mut self, target: DownloadTarget) -> Result<(), String> {
        self.downloads.require_lock(self.settings.language)?;
        let copies = self
            .storage
            .download_copies()
            .map_err(|error| download_database_error(self.settings.language, error))?;
        let mut ids = copies
            .iter()
            .filter(|copy| matches_target(&target, &copy.target))
            .map(|copy| copy.id)
            .collect::<Vec<_>>();
        ids.sort_unstable();
        self.remove_download_copies(&ids).await
    }

    async fn clear_downloads(&mut self, confirmation: DownloadRemoval) -> Result<(), String> {
        self.downloads.require_lock(self.settings.language)?;
        let copies = self
            .storage
            .download_copies()
            .map_err(|error| download_database_error(self.settings.language, error))?;
        let preview = removal(copies.iter().filter(|copy| {
            confirmation.ids.binary_search(&copy.id).is_ok() && files::ready_file(copy).is_ok()
        }));
        if preview != confirmation {
            return Err(action_changed(self.settings.language).into());
        }
        self.remove_download_copies(&confirmation.ids).await
    }

    async fn remove_download_copies(&mut self, ids: &[DownloadId]) -> Result<(), String> {
        let language = self.settings.language;
        if ids.is_empty() {
            return Ok(());
        }
        let released = self
            .storage
            .remove_download_copies(ids)
            .map_err(|error| download_database_error(self.settings.language, error))?;
        self.publish_collection();
        if !released.is_empty() {
            self.send(Event::DownloadMediaRemoved(
                released.iter().map(|id| id.as_str().to_owned()).collect(),
            ));
        }
        let records = self
            .storage
            .download_cleanup()
            .map_err(|error| download_database_error(self.settings.language, error))?
            .into_iter()
            .filter(|record| {
                record.kind == DownloadCleanupKind::OutputFile
                    && ids.binary_search(&record.id).is_ok()
            })
            .collect::<Vec<_>>();
        let count = records.len();
        let cleaned = tokio::task::spawn_blocking(move || {
            records
                .into_iter()
                .filter(|record| files::cleanup(record).is_ok())
                .collect::<Vec<_>>()
        })
        .await
        .map_err(|_| copy_unavailable(self.settings.language).to_owned())?;
        let all_cleaned = cleaned.len() == count;
        self.ack_download_cleanup(Ok(cleaned));
        if all_cleaned {
            Ok(())
        } else {
            Err(
                language.text("Удаление отложено. Kadr повторит его, когда папка загрузок снова станет доступна.", "Deletion is pending. Kadr will retry when the download folder is available.")
                    .into(),
            )
        }
    }

    pub(super) fn managed_media(&self, id: &str) -> Option<Media> {
        let id = MediaId::new(id).ok()?;
        self.storage.download_media(&id).ok().flatten()
    }

    pub(super) fn managed_selection(&self, target: &PlaybackTarget) -> Option<Selection> {
        let copy = self.storage.download_copy(target).ok().flatten()?;
        files::ready_file(&copy).ok()?;
        Some(managed_selection(self.settings.language, copy))
    }

    pub(super) fn has_managed_movie(&self, media_id: &str) -> bool {
        let Ok(media_id) = MediaId::new(media_id) else {
            return false;
        };
        self.managed_selection(&PlaybackTarget {
            media_id,
            episode: None,
        })
        .is_some()
    }

    pub(super) fn select_current_managed_copy(&mut self) {
        let Some(media) = &self.media else { return };
        let Ok(media_id) = MediaId::new(&media.id) else {
            return;
        };
        let episode = self
            .episode
            .as_ref()
            .and_then(|episode| EpisodeKey::new(episode.season, episode.number).ok());
        if media.kind == MediaKind::Series && episode.is_none() {
            return;
        }
        if let Some(selection) = self.managed_selection(&PlaybackTarget { media_id, episode }) {
            self.selection = Some(selection);
            self.publish_selection();
        }
    }

    fn refresh_managed_selection(&mut self) {
        let Some(Origin::Managed(previous)) =
            self.selection.as_ref().map(|selection| &selection.origin)
        else {
            if self.selection.is_none() {
                self.select_current_managed_copy();
            }
            return;
        };
        let previous_id = previous.id;
        let selected = self.managed_selection(&previous.target);
        if selected.as_ref().is_some_and(|selection| matches!(&selection.origin, Origin::Managed(copy) if copy.id == previous_id)) {
            return;
        }
        self.selection = selected;
        if self.selection.is_some() {
            self.publish_selection();
        } else {
            self.send(Event::SourceSelected {
                manual_torrent: false,
                kind: None,
                title: String::new(),
                playable: false,
                suggested_filename: String::new(),
            });
        }
    }

    pub(super) fn select_managed_copy(&mut self, media: Media, selection: Selection) {
        let target = selection.target.as_ref().expect("managed target");
        self.episode = target.episode.map(|key| {
            media
                .episodes
                .iter()
                .find(|episode| episode.season == key.season && episode.number == key.episode)
                .cloned()
                .unwrap_or_else(|| snapshot_episode(key))
        });
        self.episode_explicit = self.episode.is_some();
        let favorite = self
            .storage
            .library_entry(&target.media_id)
            .ok()
            .flatten()
            .is_some_and(|entry| entry.favorite);
        self.media = Some(media);
        self.send(Event::MediaSelected {
            media: self.media.clone().map(Box::new),
            favorite,
            episode: target.episode.map(|key| (key.season, key.episode)),
        });
        self.selection = Some(selection);
        self.send(Event::TorrentFiles(Vec::new()));
        self.publish_selection();
    }

    pub(super) async fn play_download(
        &mut self,
        id: DownloadId,
        resume: bool,
        player: PlayerChoice,
        preferences: PlaybackPreferences,
        cancel: CancellationToken,
    ) {
        let language = self.settings.language;
        if !self.idle() {
            self.status(
                Level::Warning,
                language.text(
                    "Сначала остановите текущую сессию.",
                    "Stop the current session first.",
                ),
            );
            self.send(Event::PlaybackActive(self.active.is_some()));
            return;
        }
        let copy = self
            .storage
            .download_copies()
            .ok()
            .and_then(|copies| copies.into_iter().find(|copy| copy.id == id));
        let Some((copy, media)) = copy.and_then(|copy| {
            files::ready_file(&copy).ok()?;
            let media = self.managed_media(copy.target.media_id.as_str())?;
            Some((copy, media))
        }) else {
            self.send(Event::PlaybackActive(false));
            self.playback_failed(copy_unavailable(self.settings.language));
            self.publish_downloads();
            return;
        };
        self.detail_refresh.cancel();
        self.discovery.clear();
        self.reset_tracker_prompt();
        if let Some(record) = media_record(&media) {
            self.save_catalog_snapshot(&record, &media.episodes);
        }
        self.select_managed_copy(media, managed_selection(self.settings.language, copy));
        self.play_with_preferences(resume, player, preferences, cancel)
            .await;
    }

    pub(super) async fn open_managed_stream(
        language: Language,
        copy: DownloadCopy,
        cancel: CancellationToken,
    ) -> io::Result<Stream> {
        let path = copy.path.clone();
        let source =
            tokio::task::spawn_blocking(move || LocalFile::from_file(files::ready_file(&copy)?))
                .await
                .ok()
                .and_then(Result::ok)
                .ok_or_else(|| io::Error::other(copy_unavailable(language)))?;
        Stream::local_file(source, path, cancel).await
    }
}

fn managed_selection(language: Language, copy: DownloadCopy) -> Selection {
    let filename = copy
        .path
        .extension()
        .and_then(|extension| extension.to_str())
        .map_or_else(|| "video".into(), |extension| format!("video.{extension}"));
    Selection {
        target: Some(copy.target.clone()),
        origin: Origin::Managed(copy),
        file_id: None,
        indexed_seeds: None,
        title: language.text("Скачанный файл", "Downloaded file").into(),
        filename,
    }
}

fn download_database_error(language: Language, error: kadr_storage::Error) -> String {
    match error {
        kadr_storage::Error::DownloadChanged => action_changed(language).into(),
        _ => storage_error(language, error).to_string(),
    }
}

fn removal<'a>(copies: impl Iterator<Item = &'a DownloadCopy>) -> DownloadRemoval {
    let mut result = DownloadRemoval {
        films: 0,
        episodes: 0,
        bytes: 0,
        ids: Vec::new(),
    };
    for copy in copies {
        if copy.target.episode.is_some() {
            result.episodes += 1;
        } else {
            result.films += 1;
        }
        result.bytes = result.bytes.saturating_add(copy.bytes);
        result.ids.push(copy.id);
    }
    result.ids.sort_unstable();
    result
}

fn matches_target(filter: &DownloadTarget, target: &PlaybackTarget) -> bool {
    let id = target.media_id.as_str();
    match filter {
        DownloadTarget::Film(media_id) => id == media_id && target.episode.is_none(),
        DownloadTarget::Episode {
            media_id,
            season,
            episode,
        } => {
            id == media_id
                && target
                    .episode
                    .is_some_and(|key| key.season == *season && key.episode == *episode)
        }
        DownloadTarget::Season { media_id, season } => {
            id == media_id && target.episode.is_some_and(|key| key.season == *season)
        }
    }
}

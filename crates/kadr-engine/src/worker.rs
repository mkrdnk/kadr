use std::{
    ffi::OsString,
    io,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use futures_channel::mpsc::UnboundedSender;
use futures_util::StreamExt;
use kadr_cache::{CacheManager, SaveProgress};
use kadr_catalog::{Client, EpisodeAiring, MediaDetails, rutracker};
use kadr_core::{
    catalog::{Episode, Media, MediaKind},
    source::{ManualSource, SourceKind},
    sources::{Locator, MediaQuery, MediaSource},
    torrent::{EpisodeRecognition, FileIndex, TorrentRelativePath, VideoCandidate},
};
use kadr_media::{
    ByteSource, LocalFile,
    players::{PlayRequest, PlayerKind, PlayerOptions, PlayerSession, Telemetry},
};
use kadr_storage::{
    AppPaths, AppState, AppStatePatch, EpisodeKey, MediaId, MediaRecord, PlaybackProgress,
    PlaybackTarget, PlayerChoice, PlayerPreference, ProgressOrigin, ResumeAction, SavedFile,
    SettingsFile, SourceId, Storage, StoredSource, UserSettings,
};
use kadr_torrent::engine::{EngineState, PreparedTorrent};
use sha2::{Digest, Sha256};
use tokio::{
    sync::mpsc,
    task::{JoinHandle, JoinSet},
};
use tokio_util::sync::CancellationToken;

use super::playback::{Stream, engine_options};
use super::{
    AsyncState, BrowseCatalog, Command, Event, ExportProgress, FileChoice, Language, Level,
    OpenedMedia, PlaybackOverrides, PlaybackPreferences, Request, TorrentTransferStatus,
    TransferStatus, catalog,
};

mod discovery;
mod downloads;
pub(crate) mod embedded;
mod episode;
mod metadata;
mod settings;
mod tracker;
pub(crate) mod trakt;

#[derive(Clone, Copy, PartialEq, Eq)]
enum LibraryOpen {
    Restore,
    Desktop,
    Collection,
    NextEpisode,
    PlaybackNext,
}

#[derive(Clone)]
enum Origin {
    Manual {
        imported: bool,
        source: ManualSource,
        prepared: Option<Arc<PreparedTorrent>>,
    },
    RuTracker {
        topic_id: u64,
        kind: SourceKind,
        prepared: Arc<PreparedTorrent>,
    },
    /// Remote metainfo stays in memory. Never persist an authenticated enclosure
    /// or invent a magnet; reopening requires explicit discovery and selection.
    RemoteTorrent {
        prepared: Arc<PreparedTorrent>,
        kind: SourceKind,
    },
    Saved {
        path: PathBuf,
        source_id: SourceId,
    },
    Managed(kadr_storage::DownloadCopy),
}

impl Origin {
    fn prepared(&self) -> Option<&PreparedTorrent> {
        match self {
            Self::Manual { prepared, .. } => prepared.as_deref(),
            Self::RuTracker { prepared, .. } | Self::RemoteTorrent { prepared, .. } => {
                Some(prepared.as_ref())
            }
            Self::Saved { .. } | Self::Managed(_) => None,
        }
    }
}

#[derive(Clone)]
struct Selection {
    origin: Origin,
    file_id: Option<usize>,
    indexed_seeds: Option<u32>,
    title: String,
    filename: String,
    target: Option<PlaybackTarget>,
}

impl Selection {
    fn is_imported_torrent(&self) -> bool {
        matches!(&self.origin, Origin::Manual {
            imported: true,
            prepared: Some(_),
            source,
        } if source.http_url().is_none())
            && self.file_id.is_some()
    }

    fn descriptor(&self) -> Option<StoredSource> {
        match &self.origin {
            Origin::Manual { source, .. } => match source.kind() {
                SourceKind::Http => {
                    Some(StoredSource::Link(source.http_url()?.as_str().to_owned()))
                }
                SourceKind::Magnet => Some(StoredSource::TorrentLink {
                    uri: source.magnet_uri()?.to_owned(),
                    file_id: self.file_id,
                }),
                SourceKind::TorrentFile => Some(StoredSource::TorrentFile {
                    path: source.torrent_path()?.to_owned(),
                    file_id: self.file_id,
                }),
            },
            Origin::RuTracker {
                topic_id, prepared, ..
            } => Some(StoredSource::RuTracker {
                topic_id: *topic_id,
                info_hash: prepared.info_hash.clone(),
                file_id: self.file_id,
            }),
            Origin::RemoteTorrent { .. } | Origin::Saved { .. } | Origin::Managed(_) => None,
        }
    }

    fn source_id(&self, language: Language) -> io::Result<SourceId> {
        match &self.origin {
            Origin::Manual { source, .. } => SourceId::new(source.id().as_str().to_owned())
                .map_err(|error| storage_error(language, error)),
            Origin::RuTracker { .. } => self
                .descriptor()
                .expect("RuTracker always has a descriptor")
                .source_id()
                .map_err(|error| storage_error(language, error)),
            Origin::RemoteTorrent { prepared, .. } => SourceId::new(format!(
                "remote-torrent:v1:{}{}",
                prepared.info_hash,
                self.file_id
                    .map(|id| format!(":file:{id}"))
                    .unwrap_or_default()
            ))
            .map_err(|error| storage_error(language, error)),
            Origin::Saved { source_id, .. } => Ok(source_id.clone()),
            Origin::Managed(copy) => Ok(copy.source_id.clone()),
        }
    }

    fn is_playable(&self, network_enabled: bool) -> bool {
        match &self.origin {
            Origin::Saved { .. } | Origin::Managed(_) => true,
            Origin::Manual { source, .. } if source.http_url().is_some() => true,
            _ => {
                network_enabled
                    && self.file_id.is_some_and(|id| {
                        self.origin
                            .prepared()
                            .is_some_and(|metadata| metadata.files.iter().any(|file| file.id == id))
                    })
            }
        }
    }
}

struct Active {
    scrobble: trakt::Scrobble,
    stream: Stream,
    selection: Selection,
    title: String,
    settings: UserSettings,
    preferences: PlaybackPreferences,
    player: Option<PlayerSession>,
    embedded: Option<embedded::ActivePlayer>,
    awaiting_player: bool,
    awaiting_resume: bool,
    stop: CancellationToken,
    target: PlaybackTarget,
    source_id: SourceId,
    descriptor: Option<StoredSource>,
    origin: ProgressOrigin,
    progress_saved: bool,
    progress_failed: bool,
    last_progress: Option<PlaybackProgress>,
    eof: bool,
}

impl Active {
    fn has_player(&self) -> bool {
        self.player.is_some() || self.embedded.is_some() || self.awaiting_player
    }
}

// Completion in history must not signal EOF or interrupt playback.
fn in_last_minute(position: f64, duration: Option<f64>) -> bool {
    position > 0.0 && duration.is_some_and(|end| (0.0..=60.0).contains(&(end - position)))
}

#[test]
fn last_minute_requires_measured_progress_and_includes_exactly_sixty_seconds() {
    assert!(!in_last_minute(539.99, Some(600.0)));
    assert!(in_last_minute(540.0, Some(600.0)));
    assert!(in_last_minute(599.5, Some(600.0)));
    assert!(in_last_minute(600.0, Some(600.0)));
    assert!(!in_last_minute(601.0, Some(600.0)));
    assert!(!in_last_minute(540.0, None));
    assert!(!in_last_minute(0.0, Some(45.0)));
}

fn persist_progress(
    storage: &mut Storage,
    active: &mut Active,
    position: Option<f64>,
    duration: Option<f64>,
    completed: bool,
) {
    let progress = position
        .map(|position| PlaybackProgress {
            target: active.target.clone(),
            source_id: active.source_id.clone(),
            position_seconds: position,
            duration_seconds: duration.filter(|duration| *duration > 0.0 && *duration >= position),
            updated_at: now(),
            completed: completed || in_last_minute(position, duration),
            origin: active.origin,
        })
        .or_else(|| {
            let mut progress = completed.then(|| active.last_progress.clone()).flatten()?;
            progress.completed = true;
            progress.updated_at = now();
            progress.origin = active.origin;
            Some(progress)
        });
    if let Some(progress) = progress {
        let result = match &active.descriptor {
            Some(descriptor) => storage.save_progress_for_source(&progress, descriptor),
            None => storage.save_progress(&progress),
        };
        active.progress_failed = result.is_err();
        active.progress_saved |= result.is_ok();
        active.last_progress = Some(progress);
    } else if completed {
        active.progress_failed = storage.record_resume_eof(&active.target, now()).is_err();
    }
}

enum CatalogAnswer {
    Browse(Result<BrowseCatalog, String>),
    CachedPage(u64, catalog::CatalogPage),
    Page(u64, Result<catalog::CatalogPage, String>),
    Genres(MediaKind, Result<Vec<catalog::Genre>, String>),
    Search(Option<u64>, Result<Vec<Media>, String>),
    Details(Option<u64>, Result<Box<MediaDetails>, String>),
    LibraryDetails(Box<MediaDetails>),
    MarkSeries(String, Result<Box<MediaDetails>, String>),
    Sources(crate::resolver::ProviderResult),
    DownloadSources(u64, discovery::DownloadSourceAnswer),
}

struct CatalogResult {
    cancel: CancellationToken,
    revision: u64,
    answer: CatalogAnswer,
}

type SaveResult = (PlaybackTarget, PathBuf, Result<(), kadr_cache::Error>);

enum SaveInput {
    Positional(Arc<dyn ByteSource>),
    FullResponse(kadr_media::HttpDownload),
}

impl SaveInput {
    fn len(&self) -> u64 {
        match self {
            Self::Positional(source) => source.len(),
            Self::FullResponse(download) => download.len(),
        }
    }
}

struct Worker {
    trakt: mpsc::UnboundedSender<trakt::Message>,
    storage: Storage,
    paths: AppPaths,
    settings: UserSettings,
    settings_file: SettingsFile,
    settings_error: Option<String>,
    app_state: AppState,
    cache: Option<Arc<CacheManager>>,
    cache_limit: kadr_storage::CacheLimit,
    cache_directory: Option<PathBuf>,
    pending_cache: Option<settings::PendingCache>,
    catalog: Arc<Client>,
    metadata: metadata::Cache,
    shutdown: CancellationToken,
    detail_refresh: CancellationToken,
    catalog_revision: u64,
    trakt_id: Option<&'static str>,
    events: UnboundedSender<Event>,
    selection: Option<Selection>,
    media: Option<Media>,
    media_airings: Option<(String, Vec<EpisodeAiring>)>,
    episode: Option<Episode>,
    episode_explicit: bool,
    discovery: discovery::Discovery,
    download_sources: discovery::DownloadSourcePicker,
    popcorn_only: bool,
    source_preferences: super::SourcePreferences,
    tracker: tracker::Account,
    tracker_search: CancellationToken,
    pending_tracker: Option<tracker::Pending>,
    tracker_vault: tracker::Vault,
    active: Option<Active>,
    embedded_retry: Option<(u64, Selection, PlaybackPreferences)>,
    next_episode: Option<episode::Next>,
    downloads: downloads::Queue,
    save: Option<JoinHandle<SaveResult>>,
    save_stop: Option<CancellationToken>,
    save_generation: u64,
    saving: String,
    export: Option<ExportProgress>,
    save_progress: mpsc::UnboundedSender<(u64, SaveProgress)>,
    catalog_results: mpsc::UnboundedSender<CatalogResult>,
    catalog_jobs: JoinSet<()>,
    headless: bool,
    network_override: Option<kadr_torrent::engine::EngineOptions>,
}

pub(super) async fn run(
    mut commands: mpsc::Receiver<Request>,
    events: UnboundedSender<Event>,
    shutdown: CancellationToken,
    paths: Option<AppPaths>,
    headless: bool,
    network_override: Option<kadr_torrent::engine::EngineOptions>,
) {
    let platform_profile = paths.is_none();
    let paths = match paths.map_or_else(AppPaths::discover, Ok) {
        Ok(paths) => paths,
        Err(_) => {
            send_error(
                &events,
                Language::default().text(
                    "Не удалось определить пользовательские каталоги.",
                    "Couldn’t locate user directories.",
                ),
            );
            return;
        }
    };
    let settings_file = if platform_profile {
        super::platform_settings_file(&paths)
    } else {
        SettingsFile::new(&paths)
    };
    let startup_language = settings_file.startup_language();
    let mut storage = match Storage::open_default(&paths) {
        Ok(storage) => storage,
        Err(_) => {
            send_error(
                &events,
                startup_language.text("Не удалось открыть БД. Данные не сброшены; проверьте доступ и версию схемы.", "Couldn’t open the database. Check access and the schema version. Your data was kept."),
            );
            return;
        }
    };
    let (settings, settings_error) = settings::load(&settings_file, &mut storage, startup_language);
    let language = settings.language;
    let app_state = storage.load_app_state().unwrap_or_else(|_| {
        send_error(
            &events,
            language.text(
                "Не удалось прочитать состояние интерфейса.",
                "Couldn’t read the interface state.",
            ),
        );
        AppState::default()
    });
    let cache = settings::open_cache(&paths, &settings)
        .map_err(|error| {
            send_error(
                &events,
                &crate::localized_format!(
                    language,
                    "Кэш недоступен: {}.",
                    "The cache is unavailable: {}.",
                    settings::cache_error(language, error)
                ),
            );
        })
        .ok()
        .map(Arc::new);
    let trakt_id = option_env!("KADR_TRAKT_CLIENT_ID")
        .filter(|id| kadr_core::catalog::valid_trakt_client_id(id));
    #[cfg(test)]
    let trakt_id = if headless { None } else { trakt_id };
    let catalog = match settings::catalog_client(&settings, trakt_id) {
        Ok(client) => Arc::new(client),
        Err(_) => {
            send_error(
                &events,
                language.text(
                    "Не удалось настроить каталог.",
                    "Couldn’t configure the catalog.",
                ),
            );
            return;
        }
    };
    let mut source_preferences = match storage.load_source_preferences() {
        Ok(value) => value,
        Err(_) => {
            send_error(
                &events,
                language.text(
                    "Не удалось прочитать настройки поставщиков источников.",
                    "Couldn’t read source provider settings.",
                ),
            );
            return;
        }
    };
    settings::apply_playback_preferences(&settings, &mut source_preferences);
    let tracker = tracker::Account::new(settings.catalog_proxy.clone(), language);
    let (save_progress, mut progress) = mpsc::unbounded_channel();
    let (catalog_results, mut answers) = mpsc::unbounded_channel();
    // Keep database ownership on this worker for the entire application lifetime.
    let (trakt, mut changes) =
        trakt::spawn(&paths, catalog.clone(), events.clone(), shutdown.clone());
    let mut worker = Worker {
        trakt,
        metadata: metadata::Cache::new(&paths),
        downloads: downloads::Queue::open(&paths),
        shutdown: shutdown.clone(),
        detail_refresh: shutdown.child_token(),
        storage,
        paths,
        cache_limit: settings.cache_limit,
        cache_directory: settings.cache_directory.clone(),
        settings,
        settings_file,
        settings_error,
        app_state,
        cache,
        pending_cache: None,
        catalog,
        catalog_revision: 0,
        trakt_id,
        events,
        selection: None,
        media: None,
        media_airings: None,
        episode: None,
        episode_explicit: false,
        discovery: discovery::Discovery::default(),
        download_sources: discovery::DownloadSourcePicker::default(),
        popcorn_only: false,
        source_preferences,
        tracker,
        tracker_search: shutdown.child_token(),
        pending_tracker: None,
        tracker_vault: tracker::Vault::default(),
        active: None,
        embedded_retry: None,
        next_episode: None,
        save: None,
        save_stop: None,
        save_generation: 0,
        saving: String::new(),
        export: None,
        save_progress,
        catalog_results,
        catalog_jobs: JoinSet::new(),
        headless,
        network_override,
    };
    worker.send(Event::Ready {
        settings: worker.legacy_settings(),
        cache: worker.cache_usage(),
    });
    worker.send(Event::SettingsState(worker.settings_state()));
    worker.send(Event::AppState(worker.app_state));
    worker.send(Event::SourcePreferences(worker.source_preferences.clone()));
    if let Some(message) = &worker.settings_error {
        worker.status(Level::Warning, message);
    }
    worker.publish_library();
    worker.publish_marks();
    worker.schedule_download();
    worker.publish_downloads();
    let mut video_tick = tokio::time::interval(Duration::from_millis(100));
    video_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        let language = worker.settings.language;
        let stop = worker
            .active
            .as_ref()
            .map(|active| active.stop.clone())
            .unwrap_or_else(|| shutdown.clone());
        tokio::select! {
            biased;
            () = shutdown.cancelled() => break,
            () = stop.cancelled(), if worker.active.is_some() => {
                worker.close_active(language.text("Воспроизведение остановлено.", "Playback stopped.")).await;
            }
            request = commands.recv() => match request {
                Some(request) => worker.command(request).await,
                None => break,
            },
            Some(())=changes.recv()=>{worker.publish_marks();worker.publish_library();},
            Some(answer) = answers.recv() => worker.catalog_answer(answer),
            Some((generation, progress)) = progress.recv() => {
                if generation == worker.save_generation && worker.save.is_some() {
                    worker.export = Some(ExportProgress {
                        written_bytes: progress.written_bytes,
                        total_bytes: Some(progress.total_bytes),
                    });
                    worker.saving = crate::localized_format!(language, "Сохранение: {} / {} байт", "Saving: {} / {} bytes", progress.written_bytes, progress.total_bytes);
                    worker.publish_transfer();
                }
            },
            result = async {
                match worker.save.as_mut() {
                    Some(save) => save.await,
                    None => std::future::pending().await,
                }
            } => {
                worker.save = None;
                worker.save_finished(result);
                worker.publish_library();
                worker.publish_transfer();
                if worker.active.as_ref().is_some_and(|active| !active.has_player()) {
                    let eof = worker.active.as_ref().is_some_and(|active| active.eof);
                    worker.finish_active(language.text("Загрузка для сохранения завершена.", "Download complete. Saving the file."), eof).await;
                }
            },
            result = episode::wait(&mut worker.next_episode) => worker.episode_prepared(result).await,
            result = worker.downloads.wait() => worker.download_finished(result),
            Some(_) = worker.catalog_jobs.join_next(), if !worker.catalog_jobs.is_empty() => {},
            _ = video_tick.tick(), if worker.active.as_ref().is_some_and(|active| active.embedded.is_some()) => {
                worker.publish_embedded().await;
            },
            _ = tick.tick() => {
                worker.download_tick().await;
                worker.tick().await;
            },
        }
    }
    worker.close_active("").await;
    worker.stop_downloads().await;
    worker.catalog_jobs.abort_all();
    while worker.catalog_jobs.join_next().await.is_some() {}
}

impl Worker {
    fn status(&self, level: Level, message: &str) {
        let _ = self
            .events
            .unbounded_send(Event::Status(level, message.to_owned()));
    }

    fn send(&self, event: Event) {
        let _ = self.events.unbounded_send(event);
    }

    fn source_error(&self, level: Level, message: &str) {
        self.send(Event::SourcesState(AsyncState::Error(message.into())));
        self.status(level, message);
    }

    fn playback_failed(&self, message: &str) {
        self.send(Event::PlaybackFailed(message.into()));
        self.status(Level::Error, message);
    }

    fn browsing_allowed(&self) -> bool {
        self.active
            .as_ref()
            .is_none_or(|active| active.embedded.is_some())
    }

    fn idle(&self) -> bool {
        let language = self.settings.language;
        if self.active.is_some() {
            self.status(
                Level::Warning,
                language.text(
                    "Сначала остановите текущую сессию. Данные кэша будут сохранены.",
                    "Stop the current session first to preserve the cached data.",
                ),
            );
            false
        } else {
            true
        }
    }

    async fn command(&mut self, request: Request) {
        let language = self.settings.language;
        let cancel = request.cancel;
        if cancel.is_cancelled() {
            if let Command::PlayNextEpisode(id) = &request.command {
                self.send(Event::NextEpisodeTransition {
                    id: id.clone(),
                    accepted: false,
                });
            }
            if self.active.is_none()
                && matches!(
                    request.command,
                    Command::Play { .. }
                        | Command::PlayWithPreferences { .. }
                        | Command::PlayWithOverrides { .. }
                        | Command::LaunchPlayback { .. }
                        | Command::WatchRelease(_)
                        | Command::WatchRecommended { .. }
                        | Command::WatchRecommendedWithOverrides { .. }
                        | Command::WatchSource { .. }
                        | Command::WatchSourceWithOverrides { .. }
                        | Command::PlayDownload { .. }
                )
            {
                self.send(Event::PlaybackActive(false));
            }
            return;
        }
        if self.active.is_none()
            && matches!(
                &request.command,
                Command::OpenMedia(_)
                    | Command::OpenMediaDetails { .. }
                    | Command::SelectEpisode(..)
                    | Command::AssignEpisode(..)
                    | Command::ImportSource(_)
                    | Command::SelectSource(_)
                    | Command::ChooseSource(_)
                    | Command::ChooseTorrentFile(_)
                    | Command::OpenNextEpisode(_)
                    | Command::OpenDesktopLibrary(_)
                    | Command::OpenCollection(_)
                    | Command::PrepareLibraryPlayback(_)
                    | Command::OpenLibrary(_)
                    | Command::UnlinkMedia
            )
        {
            self.cancel_episode_preparation(true).await;
        }
        match request.command {
            Command::CardMark{id,title,poster,watchlist,value}=>self.card_mark(id,title,poster,watchlist,value),
            Command::HistoryPage(page)=>self.publish_history(page),
            Command::DeletePlay(id,at)=>{
                if let Some(target)=parse_library_target(&id) && self.storage.remove_history_entry(&target,at).is_ok(){
                    self.publish_marks();
                    self.publish_library();
                }
            }
            Command::Trakt(action)=>{let _=self.trakt.send(trakt::Message::Action(action, self.settings.language));},
            Command::Rate{id,score}=>self.feedback(id,Some(score)),
            Command::DismissRecommendation(id)=>self.feedback(id,None),
            Command::Mark{id,episodes,value}=>self.mark(id,episodes,value),
            Command::Browse => {
                self.send(Event::BrowseState(AsyncState::Loading));
                self.refresh_catalog(
                    metadata::HOME.into(),
                    cancel,
                    |client, cancel, previous: Option<BrowseCatalog>| async move {
                        client
                            .refresh_browse(previous.unwrap_or_default(), &cancel)
                            .await
                    },
                    |update| update.result().map(CatalogAnswer::Browse),
                );
            }
            Command::CatalogPage { request, query } => {
                let key = format!("trakt:page:{}", serde_json::json!(&query));
                self.refresh_catalog(
                    key,
                    cancel,
                    move |client, cancel, _| async move { client.catalog(&query, &cancel).await },
                    move |update| {
                        Some(match update {
                            metadata::Update::Cached(page) => {
                                CatalogAnswer::CachedPage(request, page)
                            }
                            metadata::Update::Finished(result) => {
                                CatalogAnswer::Page(request, result)
                            }
                            metadata::Update::Unchanged(page) => {
                                CatalogAnswer::Page(request, Ok(page))
                            }
                        })
                    },
                );
            }
            Command::CatalogGenres(kind) => {
                self.refresh_catalog(
                    format!("trakt:genres:{kind:?}"),
                    cancel,
                    move |client, cancel, _| async move { client.genres(kind, &cancel).await },
                    move |update| {
                        update
                            .result()
                            .map(|result| CatalogAnswer::Genres(kind, result))
                    },
                );
            }
            Command::Search(query) => self.search_titles(None, query, cancel),
            Command::SearchTitles { request, query } => {
                self.search_titles(Some(request), query, cancel);
            }
            Command::CancelTitleSearch { .. } => {}
            Command::CancelSearch => {
                self.send(Event::SearchState(AsyncState::Ready(Vec::new())));
            }
            #[cfg(test)]
            Command::OpenFixtureMovie(media) => {
                self.catalog_answer(CatalogResult {
                    revision: self.catalog_revision,
                    cancel,
                    answer: CatalogAnswer::Details(
                        None,
                        Ok(Box::new(MediaDetails {
                            media: *media,
                            episode_airings: None,
                        })),
                    ),
                });
            }
            #[cfg(test)]
            Command::OpenFixtureDownloadDetails(details) => {
                self.catalog_answer(CatalogResult {
                    revision: self.catalog_revision,
                    cancel,
                    answer: CatalogAnswer::Details(None, Ok(details)),
                });
            }
            #[cfg(test)]
            Command::EnqueueFixtureDownload {
                media,
                source,
                episode,
            } => {
                let result = self.enqueue_fixture_download(&media, source, episode).await;
                self.send(Event::DownloadAction(result));
            }
            Command::OpenMedia(id) => self.open_media(id, None, cancel),
            Command::OpenMediaDetails { id, request } => self.open_media(id, Some(request), cancel),
            Command::FindDownloadSources {
                request,
                media_id,
                selection,
            } => {
                self.find_download_sources(request, &media_id, selection, cancel);
            }
            Command::CancelDownloadSources { request } => {
                self.download_sources.cancel_request(request);
            }
            Command::PrepareDownload { request, choices } => {
                self.prepare_download_sources(request, choices, cancel);
            }
            Command::ConfirmDownload {
                request,
                confirmation,
            } => {
                self.confirm_download_sources(request, confirmation);
            }
            Command::PrefetchMovieSources(id) => {
                if !self.has_managed_movie(&id) {
                    self.prefetch_movie(&id, cancel);
                }
            }
            Command::CancelMoviePrefetch => self.discovery.cancel_movie_prefetch(),
            Command::FindPopcornSources { refresh } => {
                if self.browsing_allowed() {
                    self.reset_tracker_prompt();
                    if !self.popcorn_only {
                        self.discovery.clear();
                    }
                    self.popcorn_only = true;
                    self.resolve_sources(cancel, refresh);
                }
            }
            Command::FindSources => {
                if self.popcorn_only {
                    self.discovery.clear();
                    self.popcorn_only = false;
                }
                if self.browsing_allowed() {
                    self.reset_tracker_prompt();
                    self.find_sources(cancel);
                }
            }
            Command::DiscoverOnOpen => {
                if self.settings.catalog_enabled
                    && self.source_preferences.auto_discover
                    && self.active.is_none()
                    && !self
                        .selection
                        .as_ref()
                        .is_some_and(|selection| matches!(selection.origin, Origin::Managed(_)))
                {
                    self.find_sources(cancel);
                }
            }
            Command::RetrySources => {
                if !self.browsing_allowed() {
                    return;
                }
                if matches!(self.pending_tracker, Some(tracker::Pending::Source(_))) {
                    self.load_tracker_selection(true, cancel).await;
                    return;
                }
                self.reset_tracker_prompt();
                let retry = self
                    .selection
                    .as_ref()
                    .and_then(|selection| match &selection.origin {
                        Origin::Manual {
                            source,
                            prepared: None,
                            imported,
                        } if source.http_url().is_none() => Some((
                            source.clone(),
                            selection.file_id,
                            selection.target.clone(),
                            selection.indexed_seeds,
                            *imported,
                        )),
                        _ => None,
                    });
                if let Some((source, file_id, target, indexed_seeds, imported)) = retry {
                    self.select_source(source, file_id, target, indexed_seeds, imported, cancel)
                        .await;
                } else {
                    self.resolve_sources(cancel, true);
                }
            }
            Command::SelectEpisode(season, number) => {
                if !self.browsing_allowed() {
                    return;
                }
                self.reset_tracker_prompt();
                self.episode = self.media.as_ref().and_then(|media| {
                    media
                        .episodes
                        .iter()
                        .find(|episode| episode.season == season && episode.number == number)
                        .cloned()
                });
                if self.episode.is_none() {
                    self.status(Level::Error, language.text("Эпизод отсутствует в карточке сериала.", "The episode is missing from the show’s title page."));
                    return;
                }
                self.episode_explicit = true;
                self.discovery.clear();
                self.selection = None;
                self.send(Event::TorrentFiles(Vec::new()));
                self.send(Event::SourceSelected {
                    manual_torrent: false,
                    kind: None,
                    title: String::new(),
                    playable: false,
                    suggested_filename: String::new(),
                });
                self.publish_source_offers();
                self.select_current_managed_copy();
            }
            Command::ImportSource(source) => {
                if self.browsing_allowed() {
                    self.reset_tracker_prompt();
                    self.discovery.clear();
                    self.media = None;
                    self.episode = None;
                    self.episode_explicit = false;
                    self.send(Event::MediaSelected {
                        media: None,
                        favorite: false,
                        episode: None,
                    });
                    self.select_source(source, None, None, None, true, cancel)
                        .await;
                }
            }
            Command::SelectSource(source) => {
                if self.browsing_allowed() {
                    self.reset_tracker_prompt();
                    self.select_source(source, None, None, None, false, cancel)
                        .await;
                }
            }
            Command::AddImportedTorrent(title) => {
                let result = self.add_imported_torrent(&title);
                self.report_import_action(result, language.text("Видео добавлено в библиотеку.", "Video added to the library."));
            }
            Command::DownloadImportedTorrent => {
                let result = self.download_imported_torrent();
                self.report_import_action(result, language.text("Видео добавлено в очередь загрузок.", "Video added to the download queue."));
            }
            Command::ChooseSource(index) => {
                if self.browsing_allowed() {
                    self.choose_offer(index, cancel).await;
                }
            }
            Command::WatchRelease(index) => {
                let valid = self.validate_legacy_watch_recommendation(index);
                let preferences = self
                    .discovery
                    .playback_request()
                    .cloned()
                    .unwrap_or_else(|| PlaybackOverrides::default().resolve(&self.settings));
                self.watch_offer(valid.then_some(index), true, true, self.settings.default_player, preferences, cancel)
                    .await;
            }
            Command::RecommendPlayback(preferences) => {
                self.recommend_playback(
                    PlaybackOverrides::from(preferences).resolve(&self.settings),
                );
            }
            Command::RecommendPlaybackWithOverrides(overrides) => {
                self.recommend_playback(overrides.resolve(&self.settings));
            }
            Command::WatchRecommended {
                index,
                preferences,
                resume,
            } => {
                let preferences = PlaybackOverrides::from(preferences).resolve(&self.settings);
                let valid = self.validate_watch_recommendation(index, &preferences);
                self.watch_offer(valid.then_some(index), true, resume, self.settings.default_player, preferences, cancel)
                    .await;
            }
            Command::WatchRecommendedWithOverrides {
                index,
                overrides,
                resume,
            } => {
                let preferences = overrides.resolve(&self.settings);
                let valid = self.validate_watch_recommendation(index, &preferences);
                self.watch_offer(valid.then_some(index), true, resume, self.settings.default_player, preferences, cancel)
                    .await;
            }
            Command::WatchSource {
                index,
                preferences,
                resume,
            } => {
                let preferences = PlaybackOverrides::from(preferences).resolve(&self.settings);
                let valid = self.can_choose_offer(index);
                self.watch_offer(valid.then_some(index), false, resume, self.settings.default_player, preferences, cancel)
                    .await;
            }
            Command::WatchSourceWithOverrides {
                index,
                overrides,
                resume,
            } => {
                let preferences = overrides.resolve(&self.settings);
                let valid = self.can_choose_offer(index);
                self.watch_offer(valid.then_some(index), false, resume, self.settings.default_player, preferences, cancel)
                    .await;
            }
            Command::SignInRuTracker { username, password } => {
                if self.idle() {
                    self.sign_in_tracker(username, password, cancel).await;
                }
            }
            Command::ForgetRuTracker => {
                self.cancel_episode_preparation(false).await;
                self.forget_tracker(cancel).await;
            }
            Command::ChooseTorrentFile(index) => {
                if self.browsing_allowed() {
                    self.choose_file(index);
                }
            }
            Command::AssignEpisode(season, number) => {
                if self.browsing_allowed() {
                    if number == 0 {
                        self.status(Level::Error, language.text("Номер эпизода должен быть больше нуля.", "The episode number must be greater than zero."));
                        return;
                    }
                    self.discovery.clear();
                    self.publish_source_offers();
                    self.episode = Some(Episode {
                        season,
                        number,
                        title: format!("S{season:02}E{number:02}"),
                        description: String::new(),
                        runtime_minutes: None,
                        screenshot_url: None,
                    });
                    self.episode_explicit = true;
                    if let Some(selection) = self.selection.as_mut() {
                        selection.target = None;
                    }
                    self.status(
                        Level::Info,
                        language.text("Привязка эпизода изменена. Прогресс будет храниться отдельно.", "Episode selection changed. Playback progress will be stored separately."),
                    );
                    if let Some(index) = self.selection.as_ref().and_then(|s| s.file_id) {
                        self.choose_file(index);
                    }
                }
            }
            Command::Play { resume } => {
                self.play(resume, self.settings.default_player, cancel)
                    .await
            }
            Command::PlayWithPreferences {
                resume,
                preferences,
            } => {
                let preferences = PlaybackOverrides::from(preferences).resolve(&self.settings);
                self.play_with_preferences(
                    resume,
                    self.settings.default_player,
                    preferences,
                    cancel,
                )
                .await;
            }
            Command::PlayWithOverrides { resume, overrides } => {
                let preferences = overrides.resolve(&self.settings);
                self.play_with_preferences(
                    resume,
                    self.settings.default_player,
                    preferences,
                    cancel,
                )
                .await;
            }
            Command::LaunchPlayback { input, resume, overrides, player } => {
                let preferences = overrides.resolve(&self.settings);
                let player = PlayerChoice::Explicit(player.into_storage());
                match input {
                    super::PlaybackInput::Prepared => {
                        self.play_with_preferences(resume, player, preferences, cancel).await;
                    }
                    super::PlaybackInput::Release(index) => {
                        let index = self.can_choose_offer(index).then_some(index);
                        self.watch_offer(index, false, resume, player, preferences, cancel).await;
                    }
                    super::PlaybackInput::Download(id) => {
                        self.play_download(id, resume, player, preferences, cancel).await;
                    }
                }
            }
            Command::OpenIn(_) | Command::OpenInAuto => {
                let choice = match request.command {
                    Command::OpenIn(player) => PlayerChoice::Explicit(player.into_storage()),
                    _ => PlayerChoice::Auto,
                };
                if self.active.is_some() {
                    self.switch_player(choice).await;
                } else {
                    self.play(true, choice, cancel).await;
                }
            }
            Command::EmbeddedControl { id, control } => self.embedded_control(id, control).await,
            Command::RetryEmbedded(id) => self.retry_embedded(id, cancel).await,
            Command::EmbeddedSubtitle { id, file } => self.embedded_subtitle(id, file).await,
            Command::Stop => {
                self.close_active(language.text("Сессия остановлена.", "Session stopped.")).await;
                self.send(Event::PlaybackStopped);
            }
            Command::SaveTo(path) => self.save_to(path, cancel).await,
            Command::RefreshDownloads => self.refresh_downloads().await,
            Command::PauseDownload(_)
            | Command::ResumeDownload(_)
            | Command::RetryDownload(_)
            | Command::CancelDownload(_)
            | Command::RemoveDownloads(_)
            | Command::ClearDownloads(_) => self.download_action(request.command).await,
            Command::PreviewClearDownloads => self.preview_clear_downloads(),
            Command::PlayDownload { id, resume } => {
                let preferences = PlaybackOverrides::default().resolve(&self.settings);
                self.play_download(id, resume, self.settings.default_player, preferences, cancel).await;
            }
            Command::SetFavorite { media_id, favorite } => self.favorite(media_id, favorite),
            Command::RemoveCollection(id) => self.remove_collection(&id),
            Command::SetResumeHidden { media_id, hidden } => {
                self.set_resume_hidden(media_id, hidden)
            }
            Command::PlayNextEpisode(id) => self.play_next_episode(id, cancel).await,
            Command::OpenNextEpisode(id) => {
                if self.idle() {
                    self.open_library(&id, cancel, LibraryOpen::NextEpisode)
                        .await;
                }
            }
            Command::OpenDesktopLibrary(id) => {
                if self.browsing_allowed() {
                    self.open_library(&id, cancel, LibraryOpen::Desktop).await;
                }
            }
            Command::OpenCollection(id) => {
                if self.browsing_allowed() {
                    self.open_library(&id, cancel, LibraryOpen::Collection)
                        .await;
                }
            }
            Command::PrepareLibraryPlayback(id) => {
                if self.idle() {
                    self.open_library(&id, cancel.clone(), LibraryOpen::Desktop)
                        .await;
                    self.send(Event::LibraryPreparationFinished(super::DiscoveryStamp(
                        cancel,
                    )));
                }
            }
            Command::OpenLibrary(id) => {
                if self.idle() {
                    self.open_library(&id, cancel, LibraryOpen::Restore).await;
                }
            }
            Command::UpdateSettings(settings) => self.update_settings(settings).await,
            Command::PatchSettings { request, patch } => self.patch_settings(request, patch).await,
            Command::ResetSettingsFile { request } => self.reset_settings_file(request).await,
            Command::PatchAppState(patch) => self.patch_app_state(patch),
            Command::SetSidebarCollapsed(collapsed) => {
                self.patch_app_state(AppStatePatch::SidebarCollapsed(collapsed))
            }
            Command::SetSourcePreferences(preferences) => {
                self.cancel_episode_preparation(false).await;
                self.set_source_preferences(preferences);
            }
            Command::ClearCache => match self.clear_cache().await {
                Ok(()) => self.status(
                    Level::Info,
                    language.text("Неактивный кэш очищен. Активная сессия и сохранённые файлы не удалены.", "Cleared unused cache files. The current session and saved files were kept."),
                ),
                Err(message) => self.status(Level::Error, &message),
            },
            Command::ClearHistory => {
                if self.idle() {
                    match self.clear_history().await {
                        Ok(()) => self.status(
                            Level::Info,
                            language.text("История и прогресс очищены. Добавленные произведения и локальные копии сохранены.", "Watch history and progress were cleared. Added titles and local copies were kept."),
                        ),
                        Err(message) => self.status(Level::Error, &message),
                    }
                }
            }
            Command::ClearSettingsCache { request } => {
                let result = self.clear_cache().await;
                self.publish_settings_result(request, result);
            }
            Command::ClearSettingsHistory { request } => {
                let result = self.clear_history().await;
                self.publish_settings_result(request, result);
            }
            Command::UnlinkMedia => {
                if self.idle() {
                    self.reset_tracker_prompt();
                    self.discovery.clear();
                    self.send(Event::SourcesState(AsyncState::Ready(Vec::new())));
                    self.media = None;
                    self.episode = None;
                    self.episode_explicit = false;
                    if let Some(selection) = &mut self.selection {
                        selection.target = None;
                    }
                    self.send(Event::MediaSelected {
                        media: None,
                        favorite: false,
                        episode: None,
                    });
                    self.status(
                        Level::Info,
                        language.text("Источник отвязан от каталога; используется локальная запись.", "The source was detached from the catalog and now uses a local entry."),
                    );
                }
            }
            Command::CancelSources | Command::Cancel => {
                if matches!(request.command, Command::Cancel) {
                    self.cancel_episode_preparation(true).await;
                }
                self.reset_tracker_prompt();
                self.discovery.clear();
                if self.browsing_allowed() {
                    self.selection = None;
                    self.send(Event::TorrentFiles(Vec::new()));
                    self.send(Event::SourceSelected {
                        manual_torrent: false,
                        kind: None,
                        title: String::new(),
                        playable: false,
                        suggested_filename: String::new(),
                    });
                }
                if matches!(request.command, Command::Cancel) {
                    self.send(Event::SearchState(AsyncState::Ready(Vec::new())));
                }
                self.send(Event::SourcesState(AsyncState::Ready(Vec::new())));
                self.status(Level::Info, language.text("Операция отменена.", "Operation cancelled."));
            }
        }
    }

    fn find_sources(&mut self, cancel: CancellationToken) {
        self.resolve_sources(cancel, false);
    }

    async fn watch_offer(
        &mut self,
        index: Option<usize>,
        automatic: bool,
        resume: bool,
        player: PlayerChoice,
        preferences: PlaybackPreferences,
        cancel: CancellationToken,
    ) {
        let language = self.settings.language;
        if !self.idle() {
            self.send(Event::PlaybackActive(true));
            return;
        }
        if let Some(index) =
            index.filter(|_| super::playback::validate_preferences(language, &preferences).is_ok())
        {
            // Never play a previous selection if preparing this release fails.
            self.selection = None;
            self.choose_offer(index, cancel.clone()).await;
            if !cancel.is_cancelled()
                && (!automatic || self.recommended_selection_is_unambiguous(index))
                && self.selection.as_ref().is_some_and(|source| {
                    source.is_playable(self.settings.network.torrents_enabled)
                })
            {
                // Play owns process startup, progress reporting, and Stop from here.
                self.play_with_preferences(resume, player, preferences, cancel)
                    .await;
                return;
            }
        } else {
            self.source_error(
                Level::Warning,
                language.text(
                    "Не удалось подтвердить источник для просмотра. Обновите список.",
                    "Couldn’t confirm the playback source. Refresh the list.",
                ),
            );
        }
        self.send(Event::PlaybackActive(false));
        if !cancel.is_cancelled() {
            self.send(Event::MovieWatchNeedsInput(super::DiscoveryStamp(cancel)));
        }
    }

    fn search_titles(&mut self, request: Option<u64>, query: String, cancel: CancellationToken) {
        if request.is_none() {
            self.send(Event::SearchState(AsyncState::Loading));
        }
        self.refresh_catalog(
            format!("trakt:search:{}", query.trim()),
            cancel,
            move |client, cancel, previous: Option<Vec<Media>>| async move {
                client
                    .refresh_search(&query, previous.unwrap_or_default(), &cancel)
                    .await
            },
            move |update| {
                update
                    .result()
                    .map(|result| CatalogAnswer::Search(request, result))
            },
        );
    }

    fn open_media(&mut self, id: String, request: Option<u64>, cancel: CancellationToken) {
        let language = self.settings.language;
        if !self.browsing_allowed() {
            if let Some(request) = request {
                self.send(Event::MediaDetails {
                    request,
                    result: Err(language
                        .text(
                            "Сначала остановите текущую сессию.",
                            "Stop the current session first.",
                        )
                        .into()),
                });
            }
            return;
        }
        self.reset_tracker_prompt();
        self.discovery.clear();
        self.media = None;
        self.media_airings = None;
        self.episode = None;
        self.episode_explicit = false;
        self.selection = None;
        if let Some(media) = self.managed_media(&id) {
            let episode_airings = self
                .cached_details(&id)
                .and_then(|details| details.episode_airings);
            self.catalog_answer(CatalogResult {
                revision: self.catalog_revision,
                cancel,
                answer: CatalogAnswer::Details(
                    request,
                    Ok(Box::new(MediaDetails {
                        media,
                        episode_airings,
                    })),
                ),
            });
            return;
        }
        if request.is_none() {
            self.send(Event::SearchState(AsyncState::Loading));
        }
        self.refresh_details(id, request, cancel);
    }

    fn catalog_answer(&mut self, result: CatalogResult) {
        let language = self.settings.language;
        if result.revision != self.catalog_revision || result.cancel.is_cancelled() {
            return;
        }
        match result.answer {
            CatalogAnswer::Browse(result) => self.send(Event::BrowseState(match result {
                Ok(catalog) => AsyncState::Ready(catalog),
                Err(message) => AsyncState::Error(message),
            })),
            CatalogAnswer::CachedPage(request, page) => {
                self.send(Event::CachedCatalogPage { request, page })
            }
            CatalogAnswer::Page(request, result) => {
                self.send(Event::CatalogPage { request, result })
            }
            CatalogAnswer::Genres(kind, result) => self.send(Event::CatalogGenres { kind, result }),
            CatalogAnswer::MarkSeries(owner, result) => {
                if self.storage.trakt_account().is_ok_and(|a| a.owner == owner) {
                    match result {
                        Ok(details) => self.mark_aired(&details),
                        Err(error) => self.status(Level::Warning, &error),
                    }
                }
            }
            CatalogAnswer::LibraryDetails(details) => {
                let MediaDetails {
                    media,
                    episode_airings,
                } = *details;
                if self.settings.catalog_enabled
                    && self
                        .media
                        .as_ref()
                        .is_some_and(|current| current.id == media.id)
                {
                    self.media_airings = episode_airings.map(|airings| (media.id.clone(), airings));
                    self.publish_airings(&media.id);
                    if self.media.as_ref() == Some(&media) {
                        return;
                    }
                    let favorite = MediaId::new(&media.id)
                        .ok()
                        .and_then(|id| self.storage.library_entry(&id).ok().flatten())
                        .is_some_and(|entry| entry.favorite);
                    if let Some(record) = media_record(&media) {
                        self.save_catalog_snapshot(&record, &media.episodes);
                    }
                    self.media = Some(media);
                    self.send(Event::MediaSelected {
                        media: self.media.clone().map(Box::new),
                        favorite,
                        episode: self.catalog_episode().map(|ep| (ep.season, ep.number)),
                    });
                }
            }
            CatalogAnswer::Search(Some(request), result) => {
                self.send(Event::TitleSearch { request, result });
            }
            CatalogAnswer::Search(None, result) => self.send(Event::SearchState(match result {
                Ok(media) => AsyncState::Ready(media),
                Err(message) => AsyncState::Error(message),
            })),
            CatalogAnswer::Details(request, result) => match result {
                Ok(details) => {
                    let MediaDetails {
                        media,
                        episode_airings,
                    } = *details;
                    if !self.browsing_allowed() {
                        let message = language.text(
                            "Остановите просмотр перед выбором другого произведения.",
                            "Stop playback before selecting another title.",
                        );
                        if let Some(request) = request {
                            self.send(Event::MediaDetails {
                                request,
                                result: Err(message.into()),
                            });
                        } else {
                            self.status(Level::Warning, message);
                            self.send(Event::SearchState(AsyncState::Ready(Vec::new())));
                        }
                        return;
                    }
                    let record = media_record(&media);
                    if let Some(record) = &record {
                        self.save_catalog_snapshot(record, &media.episodes);
                    }
                    let favorite = record
                        .and_then(|record| self.storage.library_entry(&record.id).ok().flatten())
                        .is_some_and(|entry| entry.favorite);
                    self.media_airings = episode_airings.map(|airings| (media.id.clone(), airings));
                    self.publish_airings(&media.id);
                    self.load_extras(&media.id);
                    self.media = Some(media.clone());
                    self.episode = None;
                    self.episode_explicit = false;
                    self.discovery.clear();
                    self.selection = None;
                    self.send(Event::TorrentFiles(Vec::new()));
                    self.send(Event::SourceSelected {
                        manual_torrent: false,
                        kind: None,
                        title: String::new(),
                        playable: false,
                        suggested_filename: String::new(),
                    });
                    if let Some(request) = request {
                        self.send(Event::MediaDetails {
                            request,
                            result: Ok(OpenedMedia {
                                media: Box::new(media),
                                favorite,
                            }),
                        });
                    } else {
                        self.send(Event::SearchState(AsyncState::Ready(Vec::new())));
                        self.send(Event::MediaSelected {
                            media: Some(Box::new(media)),
                            favorite,
                            episode: None,
                        });
                    }
                    self.send(Event::SourcesState(AsyncState::Ready(Vec::new())));
                    self.select_current_managed_copy();
                }
                Err(message) => {
                    if let Some(request) = request {
                        self.send(Event::MediaDetails {
                            request,
                            result: Err(message),
                        });
                    } else {
                        self.send(Event::SearchState(AsyncState::Error(message)));
                    }
                }
            },
            CatalogAnswer::Sources(result) => self.provider_answer(result),
            CatalogAnswer::DownloadSources(request, answer) => {
                self.download_source_answer(request, answer, result.cancel);
            }
        }
    }

    fn publish_source_offers(&self) {
        self.send(Event::SourcesState(AsyncState::Ready(
            self.discovery.rows(),
        )));
    }

    async fn select_source(
        &mut self,
        source: ManualSource,
        file_id: Option<usize>,
        target: Option<PlaybackTarget>,
        indexed_seeds: Option<u32>,
        imported: bool,
        cancel: CancellationToken,
    ) {
        let language = self.settings.language;
        self.selection = Some(Selection {
            origin: Origin::Manual {
                imported,
                source: source.clone(),
                prepared: None,
            },
            file_id,
            indexed_seeds,
            target: target.clone(),
            title: language
                .text("Метаданные не получены", "Metadata unavailable")
                .into(),
            filename: "video.mp4".into(),
        });
        if !self.episode_explicit {
            self.episode = None;
        }
        self.send(Event::TorrentFiles(Vec::new()));
        let kind = source.kind();
        self.send(Event::SourceSelected {
            manual_torrent: false,
            kind: Some(kind),
            title: language
                .text("Проверка источника…", "Checking source…")
                .into(),
            playable: false,
            suggested_filename: "video.mp4".into(),
        });
        self.send(Event::SourcesState(AsyncState::Loading));
        let prepared = if kind == SourceKind::Http {
            None
        } else {
            self.status(
                Level::Info,
                language.text("Получение метаданных торрента… Для magnet требуется разрешение сети в Настройках.", "Getting torrent metadata… Enable network access in Settings to open magnet links."),
            );
            let result = match kind {
                SourceKind::TorrentFile => tokio::select! {
                    () = cancel.cancelled() => return,
                    result = read_metainfo(language, source.torrent_path().expect("validated torrent")) => result
                        .and_then(|bytes| PreparedTorrent::from_bytes(bytes.into()).map_err(|_| io::Error::other(language.text("Некорректные метаданные .torrent.", "Invalid .torrent metadata.")))),
                },
                SourceKind::Magnet => match self.torrent_options() {
                    Ok(options) => tokio::time::timeout(
                        Duration::from_secs(45),
                        PreparedTorrent::from_magnet(source.magnet_uri().expect("validated magnet"), options, cancel.clone()),
                    ).await.map_err(|_| io::Error::other(language.text("Пиры не ответили за 45 секунд. Выберите другую раздачу.", "Peers didn’t respond within 45 seconds. Choose another release.")))
                        .and_then(|result| result.map_err(|_| io::Error::other(language.text("Не удалось получить список файлов от пиров. Выберите другую раздачу.", "Couldn’t retrieve the file list from peers. Choose another release.")))),
                    Err(error) => Err(error),
                },
                SourceKind::Http => unreachable!(),
            };
            if cancel.is_cancelled() {
                return;
            }
            match result {
                Ok(prepared) => Some(prepared),
                Err(error) => {
                    self.send(Event::SourcesState(AsyncState::Error(error.to_string())));
                    self.status(Level::Error, &error.to_string());
                    return;
                }
            }
        };
        if cancel.is_cancelled() {
            return;
        }
        let filename = match &prepared {
            Some(prepared) => prepared
                .files
                .iter()
                .find(|file| Some(file.id) == file_id)
                .and_then(|file| file.relative_filename.file_name())
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| "video.mp4".into()),
            None => source
                .http_url()
                .and_then(|url| url.path_segments()?.next_back())
                .filter(|name| name.contains('.'))
                .map(str::to_owned)
                .unwrap_or_else(|| "video.mp4".into()),
        };
        let title = if kind == SourceKind::Http {
            language
                .text("Ручной HTTP(S)-источник", "Manual HTTP(S) source")
                .into()
        } else {
            "BitTorrent".into()
        };
        self.finish_selection(Selection {
            origin: Origin::Manual {
                imported,
                source,
                prepared: prepared.map(Arc::new),
            },
            file_id,
            indexed_seeds,
            title,
            filename,
            target,
        });
        self.status(
            Level::Info,
            language.text("Источник проверен.", "Source verified."),
        );
    }

    fn finish_selection(&mut self, selection: Selection) {
        self.selection = Some(selection);
        let choices = self.file_choices();
        let selected = self
            .selection
            .as_ref()
            .and_then(|selection| selection.file_id);
        let suggested = if selected.is_some() {
            selected
        } else {
            let matches: Vec<_> = choices
                .iter()
                .filter(|choice| {
                    self.episode.as_ref().is_some_and(|episode| {
                        choice.season == Some(episode.season)
                            && choice.episode == Some(episode.number)
                            && !choice.ambiguous
                    })
                })
                .map(|choice| choice.index)
                .collect();
            if matches.len() == 1 {
                Some(matches[0])
            } else if let [only] = choices.as_slice()
                && self.episode.is_none()
                // A single video is not enough when its filename identifies
                // an episode or pack rather than the film on this card.
                && !(self.media.as_ref().is_some_and(|m| m.kind == MediaKind::Movie)
                    && (only.episode.is_some() || only.ambiguous))
            {
                Some(only.index)
            } else {
                None
            }
        };
        self.send(Event::TorrentFiles(choices));
        self.publish_source_offers();
        if let Some(index) = suggested {
            self.choose_file(index);
        } else {
            self.publish_selection();
        }
    }

    fn file_choices(&self) -> Vec<FileChoice> {
        let Some(prepared) = self
            .selection
            .as_ref()
            .and_then(|selection| selection.origin.prepared())
        else {
            return Vec::new();
        };
        prepared
            .files
            .iter()
            .filter_map(|file| {
                let path = TorrentRelativePath::new(
                    file.relative_filename
                        .to_str()?
                        .replace(std::path::MAIN_SEPARATOR, "/"),
                )
                .ok()?;
                let video =
                    VideoCandidate::from_file(FileIndex(file.id.try_into().ok()?), path, file.len)?;
                let (season, episode, ambiguous) = match video.episode() {
                    EpisodeRecognition::Recognized(episode) => {
                        (Some(episode.season()), Some(episode.episode()), false)
                    }
                    EpisodeRecognition::Ambiguous(_) => (None, None, true),
                    EpisodeRecognition::Unrecognized => (None, None, false),
                };
                Some(FileChoice {
                    index: file.id,
                    name: video.path().as_str().to_owned(),
                    len: file.len,
                    season,
                    episode,
                    ambiguous,
                })
            })
            .collect()
    }

    fn choose_file(&mut self, index: usize) {
        let language = self.settings.language;
        let Some(choice) = self
            .file_choices()
            .into_iter()
            .find(|choice| choice.index == index)
        else {
            if let Some(selection) = &mut self.selection {
                selection.file_id = None;
            }
            self.publish_selection();
            self.status(
                Level::Error,
                language.text(
                    "Выберите видеофайл из списка.",
                    "Select a video file from the list.",
                ),
            );
            return;
        };
        if self.episode_explicit
            && let Some(episode) = &self.episode
            && let Some((season, number)) = choice.season.zip(choice.episode)
            && (season, number) != (episode.season, episode.number)
        {
            let message = crate::localized_format!(
                language,
                "Файл распознан как S{season:02}E{number:02}, но выбран S{:02}E{:02}. Выберите другой файл, измените эпизод или отвяжите источник от каталога.",
                "The file was detected as S{season:02}E{number:02}, but S{:02}E{:02} is selected. Choose another file, change the episode, or detach the source from the catalog.",
                episode.season,
                episode.number,
            );
            if let Some(selection) = &mut self.selection {
                selection.file_id = None;
                selection.target = None;
            }
            self.publish_selection();
            self.status(Level::Error, &message);
            return;
        }
        if !self.episode_explicit {
            self.episode = None;
            if let (Some(season), Some(number)) = (choice.season, choice.episode) {
                self.episode = Some(Episode {
                    season,
                    number,
                    title: format!("S{season:02}E{number:02}"),
                    description: String::new(),
                    runtime_minutes: None,
                    screenshot_url: None,
                });
            }
        }
        if let Some(selection) = &mut self.selection {
            if selection.file_id.is_some_and(|previous| previous != index) {
                selection.target = None;
            }
            selection.file_id = Some(index);
            selection.filename = Path::new(&choice.name)
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            selection.title = choice.name;
        }
        self.publish_selection();
    }

    fn publish_selection(&self) {
        let language = self.settings.language;
        let Some(selection) = &self.selection else {
            return;
        };
        let kind = match &selection.origin {
            Origin::Manual { source, .. } => Some(source.kind()),
            Origin::RuTracker { kind, .. } => Some(*kind),
            Origin::RemoteTorrent { kind, .. } => Some(*kind),
            Origin::Saved { .. } | Origin::Managed(_) => None,
        };
        let playable = selection.is_playable(self.settings.network.torrents_enabled);
        self.send(Event::SourceSelected {
            manual_torrent: selection.is_imported_torrent(),
            kind,
            title: selection.title.clone(),
            playable,
            suggested_filename: selection.filename.clone(),
        });
        if matches!(&selection.origin, Origin::Manual { source, prepared: None, .. } if source.http_url().is_none())
        {
            self.send(Event::SourcesState(AsyncState::Error(
                language.text("Метаданные ещё не получены. Проверьте разрешение BitTorrent в Настройках и нажмите «Повторить».", "Metadata isn’t ready yet. Check BitTorrent permissions in Settings and select Retry.").into(),
            )));
        }
    }

    fn target(&self, selection: &Selection) -> io::Result<PlaybackTarget> {
        let language = self.settings.language;
        if let Origin::Managed(copy) = &selection.origin {
            return Ok(copy.target.clone());
        }
        if let Some(target) = &selection.target {
            return Ok(target.clone());
        }
        if self.media.is_none()
            && let Origin::Saved { path, .. } = &selection.origin
        {
            return Ok(PlaybackTarget {
                media_id: MediaId::new(format!(
                    "saved-item:v1:{:x}",
                    Sha256::digest(path.as_os_str().as_encoded_bytes())
                ))
                .map_err(|error| storage_error(language, error))?,
                episode: self.episode.as_ref().map(|episode| EpisodeKey {
                    season: episode.season,
                    episode: episode.number,
                }),
            });
        }
        let id = if let Some(media) = &self.media
            && !media.id.starts_with("source:")
        {
            media.id.clone()
        } else {
            let source = selection.source_id(self.settings.language)?;
            match selection.file_id {
                Some(index) => format!("{}:file:{index}", source.as_str()),
                None => source.as_str().to_owned(),
            }
        };
        Ok(PlaybackTarget {
            media_id: MediaId::new(id).map_err(|error| storage_error(language, error))?,
            episode: self.episode.as_ref().map(|episode| EpisodeKey {
                season: episode.season,
                episode: episode.number,
            }),
        })
    }

    async fn play(&mut self, resume: bool, player: PlayerChoice, cancel: CancellationToken) {
        let preferences = PlaybackOverrides::default().resolve(&self.settings);
        self.play_with_preferences(resume, player, preferences, cancel)
            .await;
    }

    async fn play_with_preferences(
        &mut self,
        resume: bool,
        player: PlayerChoice,
        preferences: PlaybackPreferences,
        cancel: CancellationToken,
    ) {
        self.start_playback(resume, player, preferences, cancel, None)
            .await;
    }

    async fn start_playback(
        &mut self,
        resume: bool,
        player: PlayerChoice,
        preferences: PlaybackPreferences,
        cancel: CancellationToken,
        mut prepared_stream: Option<Stream>,
    ) -> bool {
        let language = self.settings.language;
        if let Err(error) =
            super::playback::validate_preferences(self.settings.language, &preferences)
        {
            self.send(Event::PlaybackActive(false));
            self.playback_failed(&error.to_string());
            return false;
        }
        if self.active.is_some() {
            self.status(
                Level::Warning,
                language.text(
                    "Сессия уже активна. Используйте «Открыть в…» для смены плеера.",
                    "A session is already active. Use Open With to switch players.",
                ),
            );
            self.send(Event::PlaybackActive(true));
            return false;
        }
        self.embedded_retry = None;
        self.cancel_episode_preparation(true).await;
        self.apply_pending_cache();
        let result = self
            .open_active(preferences, cancel.clone(), &mut prepared_stream)
            .await;
        match result {
            Ok(active) => self.active = Some(active),
            Err(error) => {
                if let Some(mut stream) = prepared_stream {
                    stream.stop().await;
                }
                self.send(Event::PlaybackActive(false));
                if !cancel.is_cancelled() {
                    self.playback_failed(&error.to_string());
                }
                return false;
            }
        }
        self.status(
            Level::Info,
            language.text("Открываем плеер…", "Opening the player…"),
        );
        if let Err(error) = self.launch_player(player, resume, true).await {
            self.close_active("").await;
            if !cancel.is_cancelled() {
                self.playback_failed(&error.to_string());
            }
            false
        } else {
            self.send(Event::PlaybackActive(true));
            self.publish_transfer();
            self.publish_library();
            true
        }
    }

    async fn open_active(
        &mut self,
        preferences: PlaybackPreferences,
        cancel: CancellationToken,
        prepared_stream: &mut Option<Stream>,
    ) -> io::Result<Active> {
        let language = self.settings.language;
        self.saving.clear();
        if self.selection.is_none() {
            self.select_current_managed_copy();
        }
        let selection = self.selection.clone().ok_or_else(|| {
            io::Error::other(language.text("Сначала выберите источник.", "Select a source first."))
        })?;
        let target = self.target(&selection)?;
        let source_id = selection.source_id(self.settings.language)?;
        let descriptor = selection.descriptor();
        let last_progress = self
            .storage
            .load_progress(&target)
            .map_err(|error| storage_error(language, error))?
            .filter(|progress| {
                progress.source_id.as_str() == "trakt:progress"
                    || progress.source_id == source_id
                    || matches!(selection.origin, Origin::Managed(_))
            });
        if let Some(descriptor) = &descriptor {
            self.storage
                .save_source(&source_id, descriptor)
                .map_err(|error| storage_error(language, error))?;
            self.storage
                .link_source(&target, &source_id)
                .map_err(|error| storage_error(language, error))?;
        }
        if self.media.is_none()
            && self
                .storage
                .media_record(&target.media_id)
                .map_err(|error| storage_error(language, error))?
                .is_none()
        {
            let media = local_media(&target, selection.title.clone());
            let mut record = media_record(&media).expect("validated local target");
            record.description = language
                .text(
                    "Локальный источник пользователя.",
                    "Local source added by the user.",
                )
                .into();
            self.storage
                .upsert_media(&record)
                .map_err(|error| storage_error(language, error))?;
        }
        let saved_association = match &selection.origin {
            Origin::Saved { path, .. }
                if self
                    .storage
                    .saved_file(&target)
                    .map_err(|error| storage_error(language, error))?
                    .is_none_or(|saved| saved.path != *path) =>
            {
                Some(path.clone())
            }
            _ => None,
        };
        let mut stream = if let Some(stream) = prepared_stream.take() {
            stream
        } else {
            match &selection.origin {
                Origin::Managed(copy) => {
                    Self::open_managed_stream(language, copy.clone(), cancel.child_token()).await?
                }
                Origin::Saved { path, .. } => {
                    Stream::saved(language, path.clone(), cancel.child_token()).await?
                }
                Origin::Manual { source, .. } if source.http_url().is_some() => {
                    Stream::http(language, source, cancel.child_token()).await?
                }
                origin => {
                    let prepared = origin.prepared().ok_or_else(|| {
                        io::Error::other(language.text(
                            "Метаданные торрента не получены.",
                            "Torrent metadata isn’t ready.",
                        ))
                    })?;
                    let file_id = selection.file_id.ok_or_else(|| {
                        io::Error::other(language.text(
                            "Выберите видеофайл торрента.",
                            "Select a video file from the torrent.",
                        ))
                    })?;
                    Stream::torrent(
                        language,
                        prepared,
                        file_id,
                        self.cache.as_ref().ok_or_else(|| {
                            io::Error::other(language.text(
                                "Каталог кэша недоступен. Проверьте настройки кэша.",
                                "The cache folder is unavailable. Check your cache settings.",
                            ))
                        })?,
                        self.torrent_options()?,
                        cancel.child_token(),
                    )
                    .await?
                }
            }
        };
        if let Some(path) = saved_association
            && let Err(error) = self.storage.save_saved_file(&SavedFile {
                target: target.clone(),
                path,
                saved_at: now(),
            })
        {
            stream.stop().await;
            return Err(storage_error(language, error));
        }
        if cancel.is_cancelled() {
            stream.stop().await;
            return Err(io::Error::other(
                language.text("Запуск отменён.", "Playback cancelled."),
            ));
        }
        let title = self
            .media
            .as_ref()
            .filter(|media| media.id == target.media_id.as_str())
            .map_or_else(|| selection.title.clone(), |media| media.title.clone());
        Ok(Active {
            scrobble: Default::default(),
            stream,
            selection,
            title,
            settings: self.settings.clone(),
            preferences,
            player: None,
            embedded: None,
            awaiting_player: false,
            awaiting_resume: false,
            stop: cancel,
            target,
            source_id,
            descriptor,
            origin: ProgressOrigin::Mpv,
            progress_saved: false,
            progress_failed: false,
            last_progress,
            eof: false,
        })
    }

    async fn launch_player(
        &mut self,
        choice: PlayerChoice,
        restore: bool,
        explicit_launch: bool,
    ) -> io::Result<()> {
        let language = self.settings.language;
        let active = self.active.as_mut().ok_or_else(|| {
            io::Error::other(language.text("Нет активного источника.", "No active source."))
        })?;
        let preference = match choice {
            PlayerChoice::Auto => match PlayerOptions::discover(&active.stop).await {
                Ok(PlayerKind::Mpv) => PlayerPreference::Mpv,
                Ok(PlayerKind::Vlc) => PlayerPreference::Vlc,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    active.awaiting_player = true;
                    active.awaiting_resume = restore;
                    self.send(Event::AutoPlayerUnavailable(true));
                    self.status(
                        Level::Warning,
                        language.text(
                            "Внешний плеер не найден. Откройте видео в Kadr.",
                            "No external player was found. Open the video in Kadr.",
                        ),
                    );
                    return Ok(());
                }
                Err(_) => {
                    return Err(io::Error::other(language.text(
                        "Не удалось проверить наличие mpv и VLC.",
                        "Couldn’t check whether mpv or VLC is installed.",
                    )));
                }
            },
            PlayerChoice::Explicit(player) => player,
        };
        let was_waiting = std::mem::take(&mut active.awaiting_player);
        let explicit_launch = explicit_launch || was_waiting;
        let restore = if was_waiting {
            active.awaiting_resume
        } else {
            restore
        };
        let resume = if restore {
            self.storage
                .load_progress(&active.target)
                .map_err(|error| storage_error(language, error))?
                .filter(|progress| !progress.completed && progress.position_seconds >= 1.0)
                .and_then(|progress| Duration::try_from_secs_f64(progress.position_seconds).ok())
        } else {
            None
        };
        let track_preferences = super::playback::player_preferences(language, &active.preferences)?;
        if preference == PlayerPreference::Kadr {
            let player = embedded::ActivePlayer::launch(
                active,
                resume,
                track_preferences,
                self.headless,
                self.app_state.embedded,
            )
            .await
            .map_err(|_| {
                io::Error::other(language.text(
                    "Не удалось запустить встроенный плеер Kadr.",
                    "Could not start the built-in Kadr player.",
                ))
            })?;
            self.events
                .unbounded_send(Event::EmbeddedOpened(player.presentation(active)))
                .ok();
            active.embedded = Some(player);
            active.origin = ProgressOrigin::Kadr;
        } else {
            let kind = match preference {
                PlayerPreference::Mpv => PlayerKind::Mpv,
                PlayerPreference::Vlc => PlayerKind::Vlc,
                PlayerPreference::Kadr => unreachable!("embedded player handled above"),
            };
            let mut options = PlayerOptions::for_player(kind);
            options.headless = self.headless;
            options.sequential_http = active.stream.sequential_http;
            let request = PlayRequest {
                media: OsString::from(&active.stream.url),
                resume,
            };
            let player = PlayerSession::launch_with_preferences(
                kind, request, options, track_preferences, &active.stop,
            )
            .await
            .map_err(|error| {
                let message = if error.kind() == io::ErrorKind::NotFound {
                    language.text(
                        "Плеер не найден. Установите выбранный mpv/VLC или выберите другой.",
                        "Player unavailable. Install the selected mpv or VLC player, or choose another.",
                    )
                } else {
                    language.text(
                        "Не удалось запустить плеер или IPC. Проверьте установку и повторите.",
                        "Couldn’t start the player or its IPC connection. Check the installation and try again.",
                    )
                };
                io::Error::other(message)
            })?;
            active.player = Some(player);
            active.origin = if kind == PlayerKind::Mpv {
                ProgressOrigin::Mpv
            } else {
                ProgressOrigin::Vlc
            };
        }
        self.send(Event::AutoPlayerUnavailable(false));
        let active = self.active.as_mut().expect("launch keeps the session");
        let record_open = if explicit_launch {
            Storage::record_opened_target
        } else {
            Storage::record_reopened_target
        };
        let history_failed =
            record_open(&mut self.storage, &active.target, &active.source_id, now()).is_err();
        let warning = active.stream.proxy_warning;
        self.status(
            if history_failed || warning || preference == PlayerPreference::Vlc { Level::Warning } else { Level::Info },
            if history_failed { language.text("Источник открыт, но историю не удалось сохранить.", "The source opened, but watch history couldn’t be saved.") }
            else if preference == PlayerPreference::Kadr { language.text("Видео открыто в Kadr.", "Video opened in Kadr.") }
            else if preference == PlayerPreference::Vlc { language.text("VLC открыт. Эта версия RC не предоставляет надёжную телеметрию; новый прогресс не записывается.", "VLC opened. This version of its remote control interface doesn’t reliably report watch progress.") }
            else if warning { language.text("mpv открыт напрямую: для этого источника локальный Range-прокси недоступен. Сохранение использует отдельный HTTP-запрос.", "mpv opened the source directly because the local Range proxy is unavailable. Saving uses a separate HTTP request.") }
            else { language.text("mpv открыт. Реальная позиция сохраняется в приватной локальной БД.", "mpv opened. Watch progress is stored in the private local database.") },
        );
        Ok(())
    }

    async fn switch_player(&mut self, choice: PlayerChoice) {
        self.stop_embedded(false).await;
        self.cancel_episode_preparation(true).await;
        if let Some(active) = &mut self.active {
            active.eof = false;
            trakt::scrobble::record(&mut self.storage, active, Some(true), false);
            active.scrobble = Default::default();
            active.progress_saved = false;
            if let Some(mut player) = active.player.take() {
                let _ = player.stop().await;
            }
        }
        if let Err(error) = self.launch_player(choice, true, false).await {
            let cancelled = self
                .active
                .as_ref()
                .is_some_and(|active| active.stop.is_cancelled());
            self.close_active("").await;
            if !cancelled {
                self.playback_failed(&error.to_string());
            }
        }
        self.publish_transfer();
    }

    async fn tick(&mut self) {
        let language = self.settings.language;
        let Some(active) = self.active.as_mut() else {
            return;
        };
        let mut exited = None;
        let mut near_end = false;
        let mut before_window = false;
        if let Some(player) = &mut active.player {
            match player.snapshot(&active.stop).await {
                Ok(snapshot) => {
                    if active.stop.is_cancelled() {
                        return;
                    }
                    active.eof |= snapshot.completed;
                    if let Some(remaining) = episode::remaining(&snapshot) {
                        near_end = remaining <= episode::MAX_REMAINING_SECONDS;
                        before_window = !near_end;
                    }
                    let seconds = |value| match value {
                        Telemetry::Seconds(seconds) => Some(seconds),
                        _ => None,
                    };
                    let paused = if snapshot.exit.is_none()
                        && seconds(snapshot.position).is_some()
                        && seconds(snapshot.duration).is_some()
                        && self.storage.trakt_connected()
                    {
                        player.paused(&active.stop).await
                    } else {
                        None
                    };
                    persist_progress(
                        &mut self.storage,
                        active,
                        seconds(snapshot.position),
                        seconds(snapshot.duration),
                        snapshot.completed,
                    );
                    if snapshot.exit.is_none() && seconds(snapshot.position).is_some() {
                        trakt::scrobble::record(&mut self.storage, active, paused, false);
                    }
                    exited = snapshot.exit.map(|exit| exit.success());
                }
                Err(_) => exited = Some(false),
            }
        }
        if let Some(player) = &active.embedded {
            let snapshot = player.session.snapshot();
            active.eof |= snapshot.completed;
            if let Some(remaining) = snapshot
                .duration
                .zip(snapshot.position)
                .map(|(duration, position)| duration - position)
                .filter(|time| *time >= 0.0)
            {
                near_end = remaining <= episode::MAX_REMAINING_SECONDS;
                before_window = !near_end;
            }
            persist_progress(
                &mut self.storage,
                active,
                snapshot.position,
                snapshot.duration,
                snapshot.completed,
            );
            trakt::scrobble::record(&mut self.storage, active, Some(snapshot.paused), false);
            exited = if snapshot.failed {
                Some(false)
            } else {
                snapshot.completed.then_some(true)
            };
        }
        if active.stop.is_cancelled() {
            return;
        }
        let torrent_failed = active.stream.torrent.as_ref().is_some_and(|torrent| {
            matches!(
                torrent.stats().state,
                EngineState::Error | EngineState::Stopped
            )
        });
        let eof = active.eof;
        if before_window && !eof {
            self.cancel_distant_episode().await;
        }
        if !torrent_failed && exited != Some(false) && (near_end || eof) {
            self.consider_next_episode(near_end && !eof && exited.is_none());
        }
        if exited == Some(false) || torrent_failed {
            if let Some(active) = &self.active
                && let Some(player) = &active.embedded
            {
                let mut selection = active.selection.clone();
                selection.target = Some(active.target.clone());
                self.embedded_retry = Some((player.id(), selection, active.preferences.clone()));
                let mut state = player.session.snapshot();
                state.failed = true;
                self.send(Event::EmbeddedUpdated {
                    id: player.id(),
                    state,
                    subtitle_pending: None,
                });
            }
            // Preserve a measured pause on player failure without declaring a completed play.
            if let Some(active) = self.active.as_mut() {
                trakt::scrobble::record(&mut self.storage, active, Some(true), false);
                active.progress_saved = false;
            }
            self.close_active("").await;
            self.playback_failed(if torrent_failed {
                language.text("Торрент остановился с ошибкой. Выберите другой источник.", "The torrent stopped with an error. Choose another source.")
            } else {
                language.text("Плеер или связь IPC завершились с ошибкой. Выберите другой источник или плеер.", "The player or its IPC connection failed. Choose another source or player.")
            });
        } else if exited == Some(true) {
            if self.save.is_some() {
                self.stop_embedded(eof).await;
                if let Some(active) = &mut self.active {
                    trakt::scrobble::record(&mut self.storage, active, None, true);
                }
                self.publish_marks();
                self.publish_library();
                if let Some(active) = &mut self.active
                    && let Some(mut player) = active.player.take()
                {
                    let _ = player.stop().await;
                }
                self.status(
                    Level::Info,
                    language.text(
                        "Плеер завершён; сохранение файла продолжается. «Стоп» отменит его.",
                        "The player closed. File saving continues. Select Stop to cancel it.",
                    ),
                );
            } else {
                self.finish_active(
                    language.text("Плеер завершил работу.", "The player closed."),
                    eof,
                )
                .await;
            }
        }
        self.publish_transfer();
    }

    async fn save_to(&mut self, destination: PathBuf, cancel: CancellationToken) {
        let language = self.settings.language;
        if self.save.is_some() {
            self.status(
                Level::Warning,
                language.text(
                    "Сохранение уже выполняется.",
                    "A file is already being saved.",
                ),
            );
            return;
        }
        if self.active.is_none() {
            self.status(
                Level::Warning,
                language.text(
                    "Сначала запустите выбранный источник.",
                    "Play the selected source first.",
                ),
            );
            return;
        }
        let active = self.active.as_ref().expect("active session");
        self.saving.clear();
        self.export = None;
        let target = active.target.clone();
        let positional = active.stream.bytes.clone();
        let fallback = active
            .descriptor
            .as_ref()
            .and_then(|descriptor| match descriptor {
                StoredSource::Link(link) => Some(link.clone()),
                _ => None,
            });
        let parent = match destination
            .parent()
            .and_then(|path| path.canonicalize().ok())
        {
            Some(parent) => parent,
            None => {
                self.status(
                    Level::Error,
                    language.text(
                        "Папка сохранения недоступна.",
                        "The save folder is unavailable.",
                    ),
                );
                return;
            }
        };
        let cache_root = settings::cache_root(&self.paths, self.cache_directory.as_deref());
        if cache_root
            .canonicalize()
            .is_ok_and(|root| parent.starts_with(root))
            || managed_cache_ancestor(&parent)
            || downloads::inside_download_namespace(&parent)
        {
            self.status(
                Level::Error,
                language.text(
                    "Сохраните файл вне временного кэша, иначе очистка может удалить его.",
                    "Save the file outside the temporary cache so it isn’t removed during cleanup.",
                ),
            );
            return;
        }
        let source = match positional {
            Some(source) => SaveInput::Positional(source),
            None => {
                let Some(url) = fallback else {
                    self.status(
                        Level::Error,
                        language.text(
                            "Источник не предоставляет данные для сохранения.",
                            "The source doesn’t provide data for saving.",
                        ),
                    );
                    return;
                };
                self.saving = language
                    .text(
                        "Получение полного HTTP-файла…",
                        "Downloading the full HTTP file…",
                    )
                    .into();
                self.export = Some(ExportProgress {
                    written_bytes: 0,
                    total_bytes: None,
                });
                self.publish_transfer();
                match kadr_media::HttpDownload::open(url, cancel.clone()).await {
                    Ok(download) => SaveInput::FullResponse(download),
                    Err(error) => {
                        self.export = None;
                        self.saving = crate::localized_format!(
                            language,
                            "Сохранение не начато: {error}",
                            "Saving didn’t start: {error}"
                        );
                        self.status(
                            if cancel.is_cancelled() {
                                Level::Info
                            } else {
                                Level::Error
                            },
                            &self.saving,
                        );
                        self.publish_transfer();
                        return;
                    }
                }
            }
        };
        self.cancel_episode_preparation(false).await;
        if let Some(cache) = &self.cache
            && let Err(error) = cache.check_save_capacity(&parent, source.len())
        {
            let error = settings::cache_error(language, error);
            self.export = None;
            self.saving = crate::localized_format!(
                language,
                "Сохранение не начато: {error}",
                "Saving didn’t start: {error}"
            );
            self.status(
                Level::Error,
                &crate::localized_format!(
                    language,
                    "Недостаточно места с учётом резервов загрузки: {error}",
                    "Insufficient disk space after accounting for reserved downloads: {error}"
                ),
            );
            self.publish_transfer();
            return;
        }
        let progress = self.save_progress.clone();
        self.export = Some(ExportProgress {
            written_bytes: 0,
            total_bytes: Some(source.len()),
        });
        let save_cancel = cancel.clone();
        self.save_generation = self.save_generation.wrapping_add(1);
        let generation = self.save_generation;
        self.save_stop = Some(cancel);
        self.save = Some(tokio::spawn(async move {
            // Await the authoritative atomic-publication result. Cancelling
            // through save_cancel may prevent commit, but must not discard a
            // successful hardlink that finished just before Stop.
            let report = move |value| {
                let _ = progress.send((generation, value));
            };
            let result = match source {
                SaveInput::Positional(source) => {
                    kadr_cache::save_source(source, destination.clone(), &save_cancel, report).await
                }
                SaveInput::FullResponse(download) => {
                    let len = download.len();
                    let chunks =
                        futures_util::stream::try_unfold(download, |mut download| async move {
                            let next = download.next_chunk(64 * 1024).await;
                            // HttpDownload owns and sanitizes every error before
                            // this generic reader boundary discards its detail.
                            #[cfg(test)]
                            if let Err(error) = &next {
                                eprintln!(
                                    "owned HTTP download read failed ({:?}): {error}",
                                    error.kind()
                                );
                            }
                            let bytes = next?;
                            Ok::<_, io::Error>(if bytes.is_empty() {
                                None
                            } else {
                                Some((bytes, download))
                            })
                        })
                        .boxed();
                    let reader = tokio_util::io::StreamReader::new(chunks);
                    kadr_cache::save_reader(reader, len, destination.clone(), &save_cancel, report)
                        .await
                }
            };
            (target, destination, result)
        }));
        self.saving = language
            .text(
                "Ожидание проверенных данных и сохранение…",
                "Waiting for verified data to save…",
            )
            .into();
        self.publish_transfer();
    }

    async fn close_active(&mut self, message: &str) {
        self.finish_active(message, false).await;
    }

    async fn finish_active(&mut self, message: &str, retain_next: bool) {
        if let Some(active) = &mut self.active
            && active.embedded.is_some()
            && self.save.is_none()
        {
            // Close any blocked Range requests before joining the native player.
            active.stream.close_reader().await;
        }
        self.stop_embedded(retain_next).await;
        self.send(Event::AutoPlayerUnavailable(false));
        let language = self.settings.language;
        if !retain_next {
            self.cancel_episode_preparation(true).await;
        }
        if let Some(stop) = self.save_stop.take() {
            stop.cancel();
        }
        if let Some(save) = self.save.take() {
            // A concurrent save may already have atomically committed. Do not
            // lose its permanent-copy record merely because Stop won the select.
            self.save_finished(save.await);
        }
        self.save_generation = self.save_generation.wrapping_add(1);
        let Some(mut active) = self.active.take() else {
            return;
        };
        trakt::scrobble::record(&mut self.storage, &mut active, None, true);
        self.publish_marks();
        if let Some(mut player) = active.player.take() {
            let _ = player.stop().await;
        }
        if !retain_next || !self.retain_episode_torrent(&mut active.stream).await {
            active.stream.stop().await;
        }
        let mut message = message.to_owned();
        if active.progress_failed {
            message.push_str(language.text(
                " Последний прогресс не удалось сохранить.",
                " The latest watch progress couldn’t be saved.",
            ));
        } else if active.progress_saved {
            message.push_str(language.text(
                " Последняя измеренная позиция сохранена.",
                " The last measured position was saved.",
            ));
        }
        let progress_failed = active.progress_failed;
        drop(active);
        self.saving.clear();
        self.export = None;
        self.apply_pending_cache();
        self.send(Event::SettingsState(self.settings_state()));
        self.send(Event::PlaybackActive(false));
        self.send(Event::Transfer(None));
        self.publish_library();
        if let Some(usage) = self.cache_usage() {
            self.send(Event::CacheUsage(usage));
        }
        if !message.is_empty() {
            self.status(
                if progress_failed {
                    Level::Warning
                } else {
                    Level::Info
                },
                &message,
            );
        }
    }

    fn save_finished(&mut self, result: Result<SaveResult, tokio::task::JoinError>) {
        let language = self.settings.language;
        self.save_stop = None;
        self.export = None;
        self.save_generation = self.save_generation.wrapping_add(1);
        match result {
            Ok((target, path, Ok(()))) => {
                let record = SavedFile {
                    target,
                    path,
                    saved_at: now(),
                };
                if self.storage.save_saved_file(&record).is_ok() {
                    self.saving = language
                        .text(
                            "Файл сохранён вне временного кэша.",
                            "File saved outside the temporary cache.",
                        )
                        .into();
                    self.status(Level::Info, &self.saving);
                } else {
                    self.saving = language
                        .text(
                            "Файл сохранён, но путь не удалось записать в библиотеку.",
                            "The file was saved, but its path couldn’t be added to the library.",
                        )
                        .into();
                    self.status(Level::Warning, &self.saving);
                }
            }
            Ok((_, _, Err(error))) => {
                let error = settings::cache_error(language, error);
                self.saving = crate::localized_format!(
                    language,
                    "Сохранение не завершено: {error}",
                    "Couldn’t finish saving: {error}"
                );
                self.status(Level::Warning, &self.saving);
            }
            Err(_) => self.status(
                Level::Error,
                language.text(
                    "Фоновое сохранение завершилось с ошибкой.",
                    "Background saving failed.",
                ),
            ),
        }
    }

    fn publish_transfer(&self) {
        let language = self.settings.language;
        let Some(active) = &self.active else {
            return;
        };
        let viewing = active.player.is_some();
        let (stage, torrent, done) = if let Some(torrent) = &active.stream.torrent {
            let stats = torrent.stats();
            let stage = match stats.state {
                EngineState::Initializing => language.text(
                    "Проверка файла и подключение к пирам",
                    "Checking the file and connecting to peers",
                ),
                EngineState::Downloading if stats.peers == 0 => {
                    language.text("Ожидание пиров", "Waiting for peers")
                }
                EngineState::Downloading => language.text("Загрузка файла", "Downloading file"),
                EngineState::Ready => language.text("Файл загружен", "File downloaded"),
                EngineState::Paused => language.text("Загрузка приостановлена", "Download paused"),
                EngineState::Stopped => language.text("Торрент остановлен", "Torrent stopped"),
                EngineState::Error => language.text("Ошибка торрента", "Torrent error"),
            };
            let initialized =
                !matches!(stats.state, EngineState::Initializing | EngineState::Error);
            (
                stage,
                Some(TorrentTransferStatus {
                    indexed_seeds: active.selection.indexed_seeds,
                    download_bps: initialized.then_some(stats.download_bps),
                    upload_bps: initialized.then_some(stats.upload_bps),
                    peers: initialized.then_some(stats.peers),
                }),
                initialized.then_some(stats.selected_file_bytes),
            )
        } else {
            (language.text("Воспроизведение", "Playing"), None, None)
        };
        self.send(Event::Transfer(Some(TransferStatus {
            media_id: active.target.media_id.as_str().to_owned(),
            episode: active.target.episode.map(Into::into),
            stage: if viewing {
                stage
            } else {
                language.text("Сохранение файла", "Saving file")
            }
            .into(),
            viewing,
            torrent,
            done,
            total: active.stream.total,
            buffered: done,
            saving: self.saving.clone(),
            export: self.export,
        })));
    }

    fn imported_torrent(&self) -> Result<(PlaybackTarget, Selection), String> {
        let language = self.settings.language;
        let selection = self
            .selection
            .as_ref()
            .filter(|selection| self.idle() && selection.is_imported_torrent())
            .ok_or_else(|| {
                language
                    .text(
                        "Выберите видеофайл своего торрента.",
                        "Select a video file from your torrent.",
                    )
                    .to_owned()
            })?;
        let target = self.target(selection).map_err(|error| error.to_string())?;
        Ok((target, selection.clone()))
    }

    fn add_imported_torrent(&mut self, title: &str) -> Result<(), String> {
        let language = self.settings.language;
        let title = title.trim();
        if title.is_empty() || title.len() > 4096 || title.contains('\0') {
            return Err(language
                .text(
                    "Введите название фильма или сериала.",
                    "Enter the name of a movie or TV show.",
                )
                .into());
        }
        let (target, selection) = self.imported_torrent()?;
        let media = local_media(&target, title.to_owned());
        let record = media_record(&media).expect("validated local target");
        let source = selection.descriptor().expect("validated imported torrent");
        self.storage
            .add_torrent(&target, &record, &source, now())
            .map_err(|_| {
                language
                    .text(
                        "Не удалось добавить видео в библиотеку.",
                        "Couldn’t add the video to the library.",
                    )
                    .to_owned()
            })?;
        self.publish_collection();
        Ok(())
    }

    fn download_imported_torrent(&mut self) -> Result<(), String> {
        let language = self.settings.language;
        let (target, selection) = self.imported_torrent()?;
        if !self.settings.network.torrents_enabled {
            return Err(language
                .text(
                    "Для скачивания разрешите BitTorrent в настройках.",
                    "Enable BitTorrent in Settings to download.",
                )
                .into());
        }
        let title = self
            .storage
            .collection_target(&target)
            .ok()
            .flatten()
            .and_then(|entry| entry.item.media.map(|media| media.title))
            .unwrap_or_else(|| selection.filename.clone());
        let media = local_media(&target, title);
        self.enqueue_downloads(
            &media,
            vec![downloads::ResolvedDownload {
                target,
                selection,
                quality: None,
                language: None,
            }],
        )?;
        Ok(())
    }

    fn report_import_action(&self, result: Result<(), String>, success: &str) {
        match result {
            Ok(()) => self.status(Level::Info, success),
            Err(message) => self.status(Level::Error, &message),
        }
    }

    fn collection_media(&self, entry: &mut kadr_storage::CollectionItem) {
        let target = &entry.item.target;
        if (entry.item.media.is_none()
            || (!entry.added && target.media_id.as_str().starts_with("source:")))
            && let Some(record) = self
                .managed_media(target.media_id.as_str())
                .as_ref()
                .and_then(media_record)
        {
            entry.item.media = Some(record);
        }
    }

    fn publish_collection(&self) {
        let language = self.settings.language;
        match self.storage.collection(1000) {
            Ok(entries) => self.send(Event::Collection(
                entries
                    .into_iter()
                    .map(|mut entry| {
                        self.collection_media(&mut entry);
                        super::CollectionItem {
                            item: super::LibraryItem::from_storage(entry.item, language),
                            added: entry.added,
                        }
                    })
                    .collect(),
            )),
            Err(_) => self.status(
                Level::Error,
                language.text(
                    "Не удалось прочитать библиотеку.",
                    "Couldn’t read the library.",
                ),
            ),
        }
    }

    fn publish_airings(&self, id: &str) {
        let aired = self
            .media_airings
            .as_ref()
            .filter(|(key, _)| key == id)
            .map(|(_, rows)| {
                let time = now();
                rows.iter()
                    .filter(|row| row.first_aired_at <= time)
                    .map(|row| (row.season, row.number))
                    .collect()
            });
        self.send(Event::Aired(id.to_owned(), aired));
    }

    fn publish_history(&self, page: u32) {
        if let Ok(mut entries) = self.storage.history_page(page) {
            let more = entries.len() > 100;
            entries.truncate(100);
            let rows = entries
                .into_iter()
                .map(|(entry, play)| {
                    let date = entry
                        .opened_at
                        .and_then(|t| chrono::DateTime::from_timestamp(t, 0))
                        .map(|d| d.format("%d.%m.%Y · %H:%M:%S UTC").to_string())
                        .unwrap_or_default();
                    (
                        super::LibraryItem::from_storage(entry, self.settings.language),
                        play,
                        date,
                    )
                })
                .collect();
            self.send(Event::History { page, more, rows });
        }
    }

    fn publish_library(&self) {
        self.publish_history(0);
        let language = self.settings.language;
        self.publish_collection();
        match self.storage.library_targets(1000) {
            Ok(items) => self.send(Event::Library(
                items
                    .into_iter()
                    .map(|item| super::LibraryItem::from_storage(item, language))
                    .collect(),
            )),
            Err(_) => self.status(
                Level::Error,
                language.text(
                    "Не удалось прочитать библиотеку. Данные не сброшены.",
                    "Couldn’t read the library. Your data was kept.",
                ),
            ),
        }
        self.publish_resume();
    }

    fn publish_resume(&self) {
        let language = self.settings.language;
        if let Ok(hidden) = self.storage.hidden_titles() {
            self.send(Event::HiddenTitles(hidden));
        }
        match self.storage.resume_items(1000) {
            Ok(items) => self.send(Event::ResumeItems(
                items
                    .into_iter()
                    .map(|item| super::ResumeItem::from_storage(item, language))
                    .collect(),
            )),
            Err(_) => self.status(
                Level::Error,
                language.text(
                    "Не удалось прочитать список продолжения.",
                    "Couldn’t read Continue Watching.",
                ),
            ),
        }
    }

    fn set_resume_hidden(&mut self, media_id: String, hidden: bool) {
        let language = self.settings.language;
        let saved =
            MediaId::new(&media_id).and_then(|id| self.storage.set_resume_hidden(&id, hidden));
        if saved.is_ok() {
            self.send(Event::ResumeHidden { media_id, hidden });
            self.publish_resume();
        } else {
            self.status(
                Level::Error,
                language.text(
                    "Не удалось изменить список продолжения.",
                    "Couldn’t update Continue Watching.",
                ),
            );
        }
    }

    fn save_catalog_snapshot(&mut self, record: &MediaRecord, episodes: &[Episode]) {
        let language = self.settings.language;
        let episodes: Vec<_> = episodes
            .iter()
            .filter_map(|episode| EpisodeKey::new(episode.season, episode.number).ok())
            .collect();
        if self
            .storage
            .upsert_media_with_episodes(record, &episodes)
            .is_err()
        {
            self.status(
                Level::Warning,
                language.text(
                    "Карточка получена, но метаданные не удалось сохранить.",
                    "The title loaded, but its metadata couldn’t be saved.",
                ),
            );
        } else if !episodes.is_empty() {
            self.publish_resume();
        }
    }

    fn favorite(&mut self, id: String, favorite: Option<bool>) {
        let language = self.settings.language;
        let id = if favorite.is_none() {
            self.media
                .as_ref()
                .map(|media| media.id.clone())
                .unwrap_or(id)
        } else {
            id.split('@').next().unwrap_or("").to_owned()
        };
        let Ok(id) = MediaId::new(id) else {
            self.status(
                Level::Warning,
                language.text(
                    "Сначала откройте карточку произведения.",
                    "Open a title first.",
                ),
            );
            return;
        };
        let current = self
            .storage
            .library_entry(&id)
            .ok()
            .flatten()
            .is_some_and(|entry| entry.favorite);
        let favorite = favorite.unwrap_or(!current);
        if self.storage.set_favorite(&id, favorite).is_ok() {
            self.publish_favorite(&id, favorite);
            self.publish_library();
        } else {
            self.status(
                Level::Error,
                language.text(
                    "Не удалось изменить запись в библиотеке.",
                    "Couldn’t update the library entry.",
                ),
            );
        }
    }

    fn remove_collection(&mut self, id: &str) {
        let language = self.settings.language;
        let Some(target) = parse_library_target(id) else {
            self.status(
                Level::Warning,
                language.text("Запись библиотеки не найдена.", "Library entry not found."),
            );
            return;
        };
        match self.storage.remove_collection_target(&target) {
            Ok(favorite_removed) => {
                if favorite_removed {
                    self.publish_favorite(&target.media_id, false);
                }
                self.publish_library();
            }
            Err(_) => self.status(
                Level::Error,
                language.text(
                    "Не удалось убрать запись из библиотеки.",
                    "Couldn’t remove the library entry.",
                ),
            ),
        }
    }

    fn publish_favorite(&self, id: &MediaId, favorite: bool) {
        if self
            .media
            .as_ref()
            .is_some_and(|media| media.id == id.as_str())
        {
            self.send(Event::MediaSelected {
                media: self.media.clone().map(Box::new),
                favorite,
                episode: self.catalog_episode().map(|ep| (ep.season, ep.number)),
            });
        }
    }

    async fn open_library(&mut self, id: &str, cancel: CancellationToken, mode: LibraryOpen) {
        let language = self.settings.language;
        // Replacing a library item must never leave the previous input ready
        // for an unrelated card after an error or a later settings update.
        self.reset_tracker_prompt();
        self.discovery.clear();
        self.selection = None;
        self.send(Event::TorrentFiles(Vec::new()));
        self.send(Event::SourceSelected {
            manual_torrent: false,
            kind: None,
            title: String::new(),
            playable: false,
            suggested_filename: String::new(),
        });
        let target = parse_library_target(id);
        let collection = if mode == LibraryOpen::Collection {
            let item = target
                .as_ref()
                .and_then(|target| self.storage.collection_target(target).ok().flatten());
            let Some(mut item) = item else {
                self.source_error(
                    Level::Error,
                    language.text("Запись библиотеки не найдена.", "Library entry not found."),
                );
                return;
            };
            self.collection_media(&mut item);
            Some(item.item)
        } else {
            None
        };
        if let Some(target) = &target
            && let Some(mut media) = self.managed_media(target.media_id.as_str())
            && let Some(selection) = self.managed_selection(target)
            && (mode != LibraryOpen::Restore
                || self.storage.saved_file(target).ok().flatten().is_none())
        {
            self.detail_refresh.cancel();
            if let Some(record) = collection.as_ref().and_then(|item| item.media.as_ref()) {
                media.title.clone_from(&record.title);
            }
            if let Some(record) = media_record(&media) {
                self.save_catalog_snapshot(&record, &media.episodes);
            }
            self.select_managed_copy(media, selection);
            self.send(Event::LibraryOpened {
                source_available: true,
            });
            return;
        }
        let stored_item = || {
            target.and_then(|target| {
                if matches!(mode, LibraryOpen::Restore | LibraryOpen::Desktop) {
                    return self.storage.library_target(&target).ok().flatten();
                }
                let media = if mode == LibraryOpen::NextEpisode {
                    let resume = self.storage.resume_item(&target.media_id).ok().flatten()?;
                    if resume.target != target || resume.action != ResumeAction::NextEpisode {
                        return None;
                    }
                    resume.media
                } else {
                    if let Some(item) = self.storage.library_target(&target).ok().flatten() {
                        return Some(item);
                    }
                    self.storage.media_record(&target.media_id).ok().flatten()
                };
                let entry = self
                    .storage
                    .library_entry(&target.media_id)
                    .ok()
                    .flatten()?;
                Some(kadr_storage::LibraryItem {
                    entry,
                    media,
                    target,
                    opened_at: None,
                    progress: None,
                    source: None,
                })
            })
        };
        let item = collection.or_else(stored_item);
        let Some(mut item) = item else {
            self.source_error(
                Level::Error,
                language.text("Запись библиотеки не найдена.", "Library entry not found."),
            );
            return;
        };
        self.detail_refresh.cancel();
        let desktop = mode != LibraryOpen::Restore;
        if desktop && matches!(item.source, Some(StoredSource::RuTracker { .. })) {
            item.source = None;
        }
        let target = item.target;
        let saved = (mode != LibraryOpen::NextEpisode)
            .then(|| self.storage.saved_file(&target).ok().flatten())
            .flatten()
            .filter(|saved| mode != LibraryOpen::Collection || saved.path.is_file());
        let mut episodes = self
            .storage
            .media_episodes(&target.media_id)
            .unwrap_or_default();
        if episodes.is_empty() && target.media_id.as_str().starts_with("source:") {
            episodes.extend(target.episode);
        }
        let episodes = episodes.into_iter().map(snapshot_episode).collect();
        let current_media = self.media.take().filter(|media| {
            mode == LibraryOpen::PlaybackNext && media.id == target.media_id.as_str()
        });
        let cached = if self.settings.catalog_enabled && self.trakt_id.is_some() {
            self.cached_details(target.media_id.as_str())
        } else {
            None
        };
        if current_media.is_none() {
            self.media_airings = cached.as_ref().and_then(|details| {
                Some((details.media.id.clone(), details.episode_airings.clone()?))
            });
        }
        self.media = current_media
            .or_else(|| cached.as_ref().map(|details| details.media.clone()))
            .or_else(|| {
                item.media.map(|record| Media {
                    id: record.id.as_str().to_owned(),
                    external: Default::default(),
                    title: record.title,
                    original_title: record.original_title,
                    year: record.year,
                    aired_episodes: None,
                    rating_tenths: None,
                    runtime_minutes: None,
                    genres: Vec::new(),
                    certification: None,
                    external_ratings: Vec::new(),
                    kind: if record.kind == kadr_storage::MediaKind::Series {
                        MediaKind::Series
                    } else {
                        MediaKind::Movie
                    },
                    description: record.description,
                    poster_url: super::dto::public_catalog_poster(record.poster_url),
                    backdrop_url: None,
                    attribution: record.attribution,
                    episodes,
                    license: None,
                    source_page: String::new(),
                })
            });
        if mode == LibraryOpen::Collection
            && target.episode.is_none()
            && self
                .media
                .as_ref()
                .is_some_and(|media| media.kind == MediaKind::Series)
            && let Some(download) = self.managed_media(target.media_id.as_str())
            && let Some(media) = &mut self.media
        {
            // The offline snapshot may include seasons missing from the catalog snapshot.
            media.episodes.extend(download.episodes);
            media.episodes.sort_by_key(|ep| (ep.season, ep.number));
            media.episodes.dedup_by_key(|ep| (ep.season, ep.number));
        }
        self.publish_airings(target.media_id.as_str());
        self.episode = target.episode.map(snapshot_episode);
        self.episode_explicit = desktop && self.episode.is_some();
        self.send(Event::MediaSelected {
            media: self.media.clone().map(Box::new),
            favorite: item.entry.favorite,
            episode: target.episode.map(|ep| (ep.season, ep.episode)),
        });
        if self.settings.catalog_enabled
            && let Some(media) = self
                .media
                .as_ref()
                .filter(|media| media.id.starts_with("trakt:"))
        {
            let id = media.id.clone();
            let revision = self.catalog_revision;
            let client = self.catalog.clone();
            let output = self.catalog_results.clone();
            let cancel = cancel.clone();
            let cache = self.metadata.clone();
            let ratings = media.external_ratings.clone();
            let missing_imdb = media.external.imdb_id.is_none();
            if desktop {
                self.detail_refresh = self.shutdown.child_token();
                self.load_extras(&id);
            }
            if desktop && item.source.is_none() && saved.is_none() && missing_imdb {
                // Older local snapshots have no external IDs. Restore the IMDb
                // identity before the controller offers alternative releases.
                if let Ok(details) = client
                    .refresh_details_with_airings(&id, ratings, &cancel)
                    .await
                {
                    if !cancel.is_cancelled() {
                        cache.store_details(&details).await;
                    }
                    self.catalog_answer(CatalogResult {
                        revision,
                        cancel: cancel.clone(),
                        answer: CatalogAnswer::LibraryDetails(Box::new(details)),
                    });
                }
                if cancel.is_cancelled() {
                    return;
                }
            } else {
                self.catalog_jobs.spawn(async move {
                    if let Ok(details) = client
                        .refresh_details_with_airings(&id, ratings, &cancel)
                        .await
                        && !cancel.is_cancelled()
                        && cached.as_ref() != Some(&details)
                    {
                        cache.store_details(&details).await;
                        let _ = output.send(CatalogResult {
                            revision,
                            cancel,
                            answer: CatalogAnswer::LibraryDetails(Box::new(details)),
                        });
                    }
                });
            }
        }
        self.send(Event::LibraryOpened {
            source_available: saved.is_some() || item.source.is_some(),
        });
        if let Some(saved) = saved {
            let source_id = item
                .source
                .as_ref()
                .and_then(|source| source.source_id().ok())
                .or(item.entry.last_source_id)
                .unwrap_or_else(|| SourceId::new("saved").expect("constant ID"));
            let filename = saved
                .path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            self.selection = Some(Selection {
                origin: Origin::Saved {
                    path: saved.path,
                    source_id,
                },
                file_id: None,
                indexed_seeds: None,
                title: filename.clone(),
                filename,
                target: Some(target),
            });
            self.send(Event::TorrentFiles(Vec::new()));
            self.publish_selection();
        } else if let Some(StoredSource::RuTracker {
            topic_id,
            info_hash,
            file_id,
        }) = item.source
        {
            self.episode_explicit = self.episode.is_some();
            self.select_tracker(
                tracker::SelectionRequest::restore(topic_id, info_hash, file_id, target),
                cancel,
            )
            .await;
        } else if let Some(descriptor) = item.source {
            let file_id = descriptor.file_id();
            match descriptor.manual_source() {
                Ok(source) => {
                    self.select_source(source, file_id, Some(target), None, false, cancel)
                        .await
                }
                Err(_) => self.source_error(
                    Level::Error,
                    language.text(
                        "Сохранённый источник повреждён. Выберите другой для продолжения.",
                        "The saved source is damaged. Choose another source to continue.",
                    ),
                ),
            }
        } else if !matches!(mode, LibraryOpen::NextEpisode | LibraryOpen::PlaybackNext) {
            self.status(
                Level::Warning,
                language.text("У записи пока нет источника. Откройте карточку и добавьте ссылку или .torrent.", "This entry has no source yet. Open the title and add a link or .torrent file."),
            );
        }
    }

    fn torrent_options(&self) -> io::Result<kadr_torrent::engine::EngineOptions> {
        let mut options = match &self.network_override {
            Some(options) => options.clone(),
            None => engine_options(&self.settings.network, self.settings.language)?,
        };
        options.network_enabled = self.settings.network.torrents_enabled;
        Ok(options)
    }
}

fn managed_cache_ancestor(parent: &Path) -> bool {
    // Former roots remain disposable after changing preferences.
    parent.ancestors().any(|ancestor| {
        ancestor.join("manager.lock").is_file() && ancestor.join("index.json").is_file()
    })
}

fn parse_library_target(row: &str) -> Option<PlaybackTarget> {
    let (id, episode) = match row.split_once('@') {
        Some((id, encoded)) => {
            let (season, number) = encoded.split_once(':')?;
            (
                id,
                Some(EpisodeKey::new(season.parse().ok()?, number.parse().ok()?).ok()?),
            )
        }
        None => (row, None),
    };
    Some(PlaybackTarget {
        media_id: MediaId::new(id).ok()?,
        episode,
    })
}

fn local_media(target: &PlaybackTarget, title: String) -> Media {
    Media {
        id: target.media_id.as_str().to_owned(),
        external: Default::default(),
        title,
        original_title: None,
        year: None,
        aired_episodes: None,
        rating_tenths: None,
        runtime_minutes: None,
        genres: Vec::new(),
        certification: None,
        external_ratings: Vec::new(),
        kind: if target.episode.is_some() {
            MediaKind::Series
        } else {
            MediaKind::Movie
        },
        description: String::new(),
        poster_url: None,
        backdrop_url: None,
        attribution: String::new(),
        episodes: target.episode.into_iter().map(snapshot_episode).collect(),
        license: None,
        source_page: String::new(),
    }
}

fn media_record(media: &Media) -> Option<MediaRecord> {
    Some(MediaRecord {
        id: MediaId::new(media.id.clone()).ok()?,
        title: media.title.clone(),
        original_title: media.original_title.clone(),
        year: media.year,
        kind: if media.kind == MediaKind::Series {
            kadr_storage::MediaKind::Series
        } else {
            kadr_storage::MediaKind::Movie
        },
        description: media.description.clone(),
        poster_url: media.poster_url.clone(),
        attribution: format!(
            "{}{}{}",
            media.attribution,
            media
                .license
                .as_ref()
                .map(|license| format!(" · {license}"))
                .unwrap_or_default(),
            if media.source_page.is_empty() {
                String::new()
            } else {
                format!(" · {}", media.source_page)
            }
        ),
    })
}

fn snapshot_episode(key: EpisodeKey) -> Episode {
    Episode {
        season: key.season,
        number: key.episode,
        title: format!("S{:02}E{:02}", key.season, key.episode),
        description: String::new(),
        runtime_minutes: None,
        screenshot_url: None,
    }
}

fn storage_error(language: Language, _: kadr_storage::Error) -> io::Error {
    io::Error::other(language.text(
        "Не удалось сохранить или прочитать локальные данные. Проверьте доступ к БД.",
        "Couldn’t read or save local data. Check database access.",
    ))
}

fn send_error(events: &UnboundedSender<Event>, message: &str) {
    let _ = events.unbounded_send(Event::Status(Level::Error, message.into()));
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|time| time.as_secs().min(i64::MAX as u64) as i64)
        .unwrap_or(0)
}

async fn read_metainfo(language: Language, path: &Path) -> io::Result<Vec<u8>> {
    let file = LocalFile::open(path).await.map_err(|_| {
        io::Error::other(language.text(
            "Файл .torrent недоступен или не является обычным файлом.",
            "The .torrent file is unavailable or is not a regular file.",
        ))
    })?;
    if file.len() > 8 * 1024 * 1024 {
        return Err(io::Error::other(language.text(
            "Файл .torrent превышает допустимый размер 8 MiB.",
            "The .torrent file exceeds the 8 MiB limit.",
        )));
    }
    let mut bytes = Vec::with_capacity(file.len() as usize);
    while bytes.len() < file.len() as usize {
        let chunk = file
            .read_at(bytes.len() as u64, 64 * 1024)
            .await
            .map_err(|_| {
                io::Error::other(language.text(
                    "Не удалось прочитать .torrent.",
                    "Couldn’t read the .torrent file.",
                ))
            })?;
        if chunk.is_empty() {
            return Err(io::Error::other(language.text(
                "Файл .torrent изменился во время чтения.",
                "The .torrent file changed while being read.",
            )));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

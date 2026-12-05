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
use kadr_catalog::{Client, Options, rutracker};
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
    AppPaths, EpisodeKey, MediaId, MediaRecord, PlaybackProgress, PlaybackTarget, PlayerPreference,
    ProgressOrigin, ResumeAction, SavedFile, Settings, SourceId, Storage, StoredSource,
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
    AsyncState, BrowseCatalog, Command, Event, FileChoice, Level, PlaybackPreferences, Request,
    TorrentTransferStatus, TransferStatus, catalog,
};

mod discovery;
mod tracker;

#[derive(Clone, Copy, PartialEq, Eq)]
enum LibraryOpen {
    Restore,
    Desktop,
    NextEpisode,
}

#[derive(Clone)]
enum Origin {
    Manual {
        source: ManualSource,
        prepared: Option<PreparedTorrent>,
    },
    RuTracker {
        topic_id: u64,
        kind: SourceKind,
        prepared: PreparedTorrent,
    },
    /// Remote metainfo stays in memory. Never persist an authenticated enclosure
    /// or invent a magnet; reopening requires explicit discovery and selection.
    RemoteTorrent {
        prepared: PreparedTorrent,
        kind: SourceKind,
    },
    Saved {
        path: PathBuf,
        source_id: SourceId,
    },
}

impl Origin {
    fn prepared(&self) -> Option<&PreparedTorrent> {
        match self {
            Self::Manual { prepared, .. } => prepared.as_ref(),
            Self::RuTracker { prepared, .. } | Self::RemoteTorrent { prepared, .. } => {
                Some(prepared)
            }
            Self::Saved { .. } => None,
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
            Origin::RemoteTorrent { .. } | Origin::Saved { .. } => None,
        }
    }

    fn source_id(&self) -> io::Result<SourceId> {
        match &self.origin {
            Origin::Manual { source, .. } => {
                SourceId::new(source.id().as_str().to_owned()).map_err(storage_error)
            }
            Origin::RuTracker { .. } => self
                .descriptor()
                .expect("RuTracker always has a descriptor")
                .source_id()
                .map_err(storage_error),
            Origin::RemoteTorrent { prepared, .. } => SourceId::new(format!(
                "remote-torrent:v1:{}{}",
                prepared.info_hash,
                self.file_id
                    .map(|id| format!(":file:{id}"))
                    .unwrap_or_default()
            ))
            .map_err(storage_error),
            Origin::Saved { source_id, .. } => Ok(source_id.clone()),
        }
    }

    fn is_playable(&self, network_enabled: bool) -> bool {
        match &self.origin {
            Origin::Saved { .. } => true,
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
    stream: Stream,
    indexed_seeds: Option<u32>,
    player: Option<PlayerSession>,
    browser: bool,
    stop: CancellationToken,
    target: PlaybackTarget,
    source_id: SourceId,
    descriptor: Option<StoredSource>,
    origin: ProgressOrigin,
    progress_saved: bool,
    progress_failed: bool,
    last_progress: Option<PlaybackProgress>,
}

enum CatalogAnswer {
    Browse(Result<BrowseCatalog, String>),
    Page(u64, Result<catalog::CatalogPage, String>),
    Genres(MediaKind, Result<Vec<catalog::Genre>, String>),
    Search(Result<Vec<Media>, String>),
    Details(Result<Box<Media>, String>),
    LibraryDetails(Box<Media>),
    Sources(crate::resolver::ProviderResult),
}

struct CatalogResult {
    cancel: CancellationToken,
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
    storage: Storage,
    paths: AppPaths,
    settings: Settings,
    cache: Arc<CacheManager>,
    catalog: Arc<Client>,
    events: UnboundedSender<Event>,
    selection: Option<Selection>,
    media: Option<Media>,
    episode: Option<Episode>,
    episode_explicit: bool,
    discovery: discovery::Discovery,
    popcorn_only: bool,
    source_preferences: super::SourcePreferences,
    tracker: tracker::Account,
    tracker_search: CancellationToken,
    pending_tracker: Option<tracker::Pending>,
    tracker_vault: tracker::Vault,
    active: Option<Active>,
    save: Option<JoinHandle<SaveResult>>,
    save_stop: Option<CancellationToken>,
    save_generation: u64,
    saving: String,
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
    let paths = match paths.map_or_else(AppPaths::discover, Ok) {
        Ok(paths) => paths,
        Err(_) => {
            send_error(&events, "Не удалось определить пользовательские каталоги.");
            return;
        }
    };
    let storage = match Storage::open_default(&paths) {
        Ok(storage) => storage,
        Err(_) => {
            send_error(
                &events,
                "Не удалось открыть БД. Данные не сброшены; проверьте доступ и версию схемы.",
            );
            return;
        }
    };
    let settings = match storage.load_settings() {
        Ok(settings) => settings,
        Err(_) => {
            send_error(
                &events,
                "Не удалось прочитать настройки. Повреждённые данные не заменены defaults.",
            );
            return;
        }
    };
    let cache = match open_cache(&paths, &settings) {
        Ok(cache) => Arc::new(cache),
        Err(error) => {
            send_error(&events, &format!("Кэш недоступен: {error}"));
            return;
        }
    };
    let catalog = match catalog_client(&settings) {
        Ok(client) => Arc::new(client),
        Err(_) => {
            send_error(&events, "Не удалось настроить каталоги.");
            return;
        }
    };
    let source_preferences = match storage.load_source_preferences() {
        Ok(value) => value,
        Err(_) => {
            send_error(
                &events,
                "Не удалось прочитать настройки поставщиков источников.",
            );
            return;
        }
    };
    let tracker = tracker::Account::new(settings.catalog_proxy.clone());
    let (save_progress, mut progress) = mpsc::unbounded_channel();
    let (catalog_results, mut answers) = mpsc::unbounded_channel();
    let _ = events.unbounded_send(Event::Ready {
        settings: super::Settings::from_storage(settings.clone()),
        cache: cache.usage().ok().map(super::CacheUsage::from_cache),
    });
    let _ = events.unbounded_send(Event::SourcePreferences(source_preferences.clone()));
    // Keep database ownership on this worker for the entire application lifetime.
    let mut worker = Worker {
        storage,
        paths,
        settings,
        cache,
        catalog,
        events,
        selection: None,
        media: None,
        episode: None,
        episode_explicit: false,
        discovery: discovery::Discovery::default(),
        popcorn_only: false,
        source_preferences,
        tracker,
        tracker_search: shutdown.child_token(),
        pending_tracker: None,
        tracker_vault: tracker::Vault::default(),
        active: None,
        save: None,
        save_stop: None,
        save_generation: 0,
        saving: String::new(),
        save_progress,
        catalog_results,
        catalog_jobs: JoinSet::new(),
        headless,
        network_override,
    };
    worker.publish_library();
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        let stop = worker
            .active
            .as_ref()
            .map(|active| active.stop.clone())
            .unwrap_or_else(|| shutdown.clone());
        tokio::select! {
            biased;
            () = shutdown.cancelled() => break,
            () = stop.cancelled(), if worker.active.is_some() => {
                worker.close_active("Воспроизведение остановлено.").await;
            }
            request = commands.recv() => match request {
                Some(request) => worker.command(request).await,
                None => break,
            },
            Some(answer) = answers.recv() => worker.catalog_answer(answer),
            Some((generation, progress)) = progress.recv() => {
                if generation == worker.save_generation && worker.save.is_some() {
                    worker.saving = format!("Сохранение: {} / {} байт", progress.written_bytes, progress.total_bytes);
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
                if worker.active.as_ref().is_some_and(|active| active.player.is_none() && !active.browser) {
                    worker.close_active("Загрузка для сохранения завершена.").await;
                }
            },
            Some(_) = worker.catalog_jobs.join_next(), if !worker.catalog_jobs.is_empty() => {},
            _ = tick.tick(), if worker.active.is_some() => worker.tick().await,
        }
    }
    worker.close_active("").await;
    worker.catalog_jobs.abort_all();
    while worker.catalog_jobs.join_next().await.is_some() {}
}

fn catalog_client(settings: &Settings) -> Result<Client, kadr_catalog::Error> {
    Client::with_settings(
        Options {
            enabled: settings.catalog_enabled,
        },
        settings.catalog_proxy.as_deref(),
        settings.trakt_client_id.as_deref(),
    )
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

    fn idle(&self) -> bool {
        if self.active.is_some() {
            self.status(
                Level::Warning,
                "Сначала остановите текущую сессию. Данные кэша будут сохранены.",
            );
            false
        } else {
            true
        }
    }

    async fn command(&mut self, request: Request) {
        let cancel = request.cancel;
        if cancel.is_cancelled() {
            if self.active.is_none()
                && matches!(
                    request.command,
                    Command::Play { .. }
                        | Command::PlayWithPreferences { .. }
                        | Command::WatchRelease(_)
                        | Command::WatchRecommended { .. }
                        | Command::WatchSource { .. }
                )
            {
                self.send(Event::PlaybackActive(false));
            }
            return;
        }
        match request.command {
            Command::Browse => {
                self.send(Event::BrowseState(AsyncState::Loading));
                let client = self.catalog.clone();
                let output = self.catalog_results.clone();
                self.catalog_jobs.spawn(async move {
                    let result = client
                        .browse(&cancel)
                        .await
                        .map_err(|error| error.to_string());
                    let _ = output.send(CatalogResult {
                        cancel,
                        answer: CatalogAnswer::Browse(result),
                    });
                });
            }
            Command::CatalogPage { request, query } => {
                let client = self.catalog.clone();
                let output = self.catalog_results.clone();
                self.catalog_jobs.spawn(async move {
                    let result = client
                        .catalog(&query, &cancel)
                        .await
                        .map_err(|e| e.to_string());
                    let _ = output.send(CatalogResult {
                        cancel,
                        answer: CatalogAnswer::Page(request, result),
                    });
                });
            }
            Command::CatalogGenres(kind) => {
                let client = self.catalog.clone();
                let output = self.catalog_results.clone();
                self.catalog_jobs.spawn(async move {
                    let result = client
                        .genres(kind, &cancel)
                        .await
                        .map_err(|e| e.to_string());
                    let _ = output.send(CatalogResult {
                        cancel,
                        answer: CatalogAnswer::Genres(kind, result),
                    });
                });
            }
            Command::Search(query) => {
                self.send(Event::SearchState(AsyncState::Loading));
                let client = self.catalog.clone();
                let output = self.catalog_results.clone();
                self.catalog_jobs.spawn(async move {
                    let result = client
                        .search(&query, &cancel)
                        .await
                        .map_err(|error| error.to_string());
                    let _ = output.send(CatalogResult {
                        cancel,
                        answer: CatalogAnswer::Search(result),
                    });
                });
            }
            Command::CancelSearch => {
                self.send(Event::SearchState(AsyncState::Ready(Vec::new())));
            }
            #[cfg(test)]
            Command::OpenFixtureMovie(media) => {
                self.catalog_answer(CatalogResult {
                    cancel,
                    answer: CatalogAnswer::Details(Ok(media)),
                });
            }
            Command::OpenMedia(id) => {
                if !self.idle() {
                    return;
                }
                self.reset_tracker_prompt();
                self.discovery.clear();
                self.media = None;
                self.episode = None;
                self.episode_explicit = false;
                self.selection = None;
                self.send(Event::SearchState(AsyncState::Loading));
                let client = self.catalog.clone();
                let output = self.catalog_results.clone();
                self.catalog_jobs.spawn(async move {
                    let result = client
                        .details(&id, &cancel)
                        .await
                        .map(Box::new)
                        .map_err(|error| error.to_string());
                    let _ = output.send(CatalogResult {
                        cancel,
                        answer: CatalogAnswer::Details(result),
                    });
                });
            }
            Command::PrefetchMovieSources(id) => self.prefetch_movie(&id, cancel),
            Command::CancelMoviePrefetch => self.discovery.cancel_movie_prefetch(),
            Command::FindPopcornSources { refresh } => {
                if self.idle() {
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
                if self.idle() {
                    self.reset_tracker_prompt();
                    self.find_sources(cancel);
                }
            }
            Command::DiscoverOnOpen => {
                if self.settings.catalog_enabled
                    && self.source_preferences.auto_discover
                    && self.active.is_none()
                {
                    self.find_sources(cancel);
                }
            }
            Command::RetrySources => {
                if !self.idle() {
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
                        } if source.http_url().is_none() => Some((
                            source.clone(),
                            selection.file_id,
                            selection.target.clone(),
                            selection.indexed_seeds,
                        )),
                        _ => None,
                    });
                if let Some((source, file_id, target, indexed_seeds)) = retry {
                    self.select_source(source, file_id, target, indexed_seeds, cancel)
                        .await;
                } else {
                    self.resolve_sources(cancel, true);
                }
            }
            Command::SelectEpisode(season, number) => {
                if !self.idle() {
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
                    self.status(Level::Error, "Эпизод отсутствует в карточке сериала.");
                    return;
                }
                self.episode_explicit = true;
                self.discovery.clear();
                self.selection = None;
                self.send(Event::TorrentFiles(Vec::new()));
                self.send(Event::SourceSelected {
                    kind: None,
                    title: String::new(),
                    playable: false,
                    suggested_filename: String::new(),
                });
                self.publish_source_offers();
            }
            Command::ImportSource { source, attach } => {
                if self.idle() {
                    self.reset_tracker_prompt();
                    self.discovery.clear();
                    if !attach {
                        self.media = None;
                        self.episode = None;
                        self.episode_explicit = false;
                        self.send(Event::MediaSelected {
                            media: None,
                            favorite: false,
                            episode: None,
                        });
                    }
                    self.select_source(source, None, None, None, cancel).await;
                }
            }
            Command::SelectSource(source) => {
                if self.idle() {
                    self.reset_tracker_prompt();
                    self.select_source(source, None, None, None, cancel).await;
                }
            }
            Command::ChooseSource(index) => {
                if self.idle() {
                    self.choose_offer(index, cancel).await;
                }
            }
            Command::WatchRelease(index) => {
                let valid = self.validate_legacy_watch_recommendation(index);
                self.watch_offer(
                    index,
                    valid,
                    true,
                    true,
                    PlaybackPreferences::default(),
                    cancel,
                )
                .await;
            }
            Command::RecommendPlayback(preferences) => self.recommend_playback(preferences),
            Command::WatchRecommended {
                index,
                preferences,
                resume,
            } => {
                let valid = self.validate_watch_recommendation(index, &preferences);
                self.watch_offer(index, valid, true, resume, preferences, cancel)
                    .await;
            }
            Command::WatchSource {
                index,
                preferences,
                resume,
            } => {
                let valid = self.can_choose_offer(index);
                self.watch_offer(index, valid, false, resume, preferences, cancel)
                    .await;
            }
            Command::SignInRuTracker { username, password } => {
                if self.idle() {
                    self.sign_in_tracker(username, password, cancel).await;
                }
            }
            Command::ForgetRuTracker => self.forget_tracker(cancel).await,
            Command::ChooseTorrentFile(index) => {
                if self.idle() {
                    self.choose_file(index);
                }
            }
            Command::AssignEpisode(season, number) => {
                if self.idle() {
                    if number == 0 {
                        self.status(Level::Error, "Номер эпизода должен быть больше нуля.");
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
                        "Привязка эпизода изменена. Прогресс будет храниться отдельно.",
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
                self.play_with_preferences(
                    resume,
                    self.settings.default_player,
                    preferences,
                    cancel,
                )
                .await;
            }
            Command::OpenIn(player) => {
                let player = player.into_storage();
                if self.active.is_some() {
                    self.switch_player(player).await;
                } else {
                    self.play(true, player, cancel).await;
                }
            }
            Command::Stop => {
                self.close_active("Сессия остановлена.").await;
                self.send(Event::PlaybackStopped);
            }
            Command::SaveTo(path) => self.save_to(path, cancel).await,
            Command::SetFavorite { media_id, favorite } => self.favorite(media_id, favorite),
            Command::SetResumeHidden { media_id, hidden } => {
                self.set_resume_hidden(media_id, hidden)
            }
            Command::OpenNextEpisode(id) => {
                if self.idle() {
                    self.open_library(&id, cancel, LibraryOpen::NextEpisode)
                        .await;
                }
            }
            Command::OpenDesktopLibrary(id) => {
                if self.idle() {
                    self.open_library(&id, cancel, LibraryOpen::Desktop).await;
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
            Command::UpdateSettings(mut settings) => {
                settings.sidebar_collapsed = self.settings.sidebar_collapsed;
                self.update_settings(settings.into_storage());
            }
            Command::SetSidebarCollapsed(collapsed) => {
                let mut settings = self.settings.clone();
                settings.sidebar_collapsed = collapsed;
                if self.storage.save_settings(&settings).is_ok() {
                    self.settings.sidebar_collapsed = collapsed;
                } else {
                    self.status(Level::Error, "Не удалось сохранить состояние сайдбара.");
                }
                self.send(Event::SidebarCollapsed(self.settings.sidebar_collapsed));
            }
            Command::SetSourcePreferences(preferences) => self.set_source_preferences(preferences),
            Command::ClearCache => {
                match self.cache.clear_inactive() {
                    Ok(usage) => {
                        self.send(Event::CacheUsage(super::CacheUsage::from_cache(usage)));
                        self.status(Level::Info, "Неактивный кэш очищен. Активная сессия и сохранённые файлы не удалены.");
                    }
                    Err(error) => self.status(Level::Error, &error.to_string()),
                }
            }
            Command::ClearHistory => {
                if !self.idle() {
                    return;
                }
                if self.storage.clear_playback_data().is_ok() {
                    self.publish_library();
                    self.status(
                        Level::Info,
                        "История и прогресс очищены. Избранное и сохранённые файлы оставлены.",
                    );
                } else {
                    self.status(Level::Error, "Не удалось очистить историю.");
                }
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
                        "Источник отвязан от каталога; используется локальная запись.",
                    );
                }
            }
            Command::CancelSources | Command::Cancel => {
                self.reset_tracker_prompt();
                self.discovery.clear();
                if self.active.is_none() {
                    self.selection = None;
                    self.send(Event::TorrentFiles(Vec::new()));
                    self.send(Event::SourceSelected {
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
                self.status(Level::Info, "Операция отменена.");
            }
        }
    }

    fn find_sources(&mut self, cancel: CancellationToken) {
        self.resolve_sources(cancel, false);
    }

    async fn watch_offer(
        &mut self,
        index: usize,
        valid: bool,
        automatic: bool,
        resume: bool,
        preferences: PlaybackPreferences,
        cancel: CancellationToken,
    ) {
        if !self.idle() {
            self.send(Event::PlaybackActive(true));
            return;
        }
        if !valid || super::playback::validate_preferences(&preferences).is_err() {
            self.source_error(
                Level::Warning,
                "Не удалось подтвердить источник для просмотра. Обновите список.",
            );
        } else {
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
                self.play_with_preferences(
                    resume,
                    self.settings.default_player,
                    preferences,
                    cancel,
                )
                .await;
                return;
            }
        }
        self.send(Event::PlaybackActive(false));
        if !cancel.is_cancelled() {
            self.send(Event::MovieWatchNeedsInput(super::DiscoveryStamp(cancel)));
        }
    }

    fn catalog_answer(&mut self, result: CatalogResult) {
        if result.cancel.is_cancelled() {
            return;
        }
        match result.answer {
            CatalogAnswer::Browse(result) => self.send(Event::BrowseState(match result {
                Ok(catalog) => AsyncState::Ready(catalog),
                Err(message) => AsyncState::Error(message),
            })),
            CatalogAnswer::Page(request, result) => {
                self.send(Event::CatalogPage { request, result })
            }
            CatalogAnswer::Genres(kind, result) => self.send(Event::CatalogGenres { kind, result }),
            CatalogAnswer::LibraryDetails(media) => {
                if self.settings.catalog_enabled
                    && self
                        .media
                        .as_ref()
                        .is_some_and(|current| current.id == media.id)
                {
                    let favorite = MediaId::new(&media.id)
                        .ok()
                        .and_then(|id| self.storage.library_entry(&id).ok().flatten())
                        .is_some_and(|entry| entry.favorite);
                    if let Some(record) = media_record(&media) {
                        self.save_catalog_snapshot(&record, &media.episodes);
                    }
                    self.media = Some(*media);
                    self.send(Event::MediaSelected {
                        media: self.media.clone().map(Box::new),
                        favorite,
                        episode: self.catalog_episode().map(|ep| (ep.season, ep.number)),
                    });
                }
            }
            CatalogAnswer::Search(result) => self.send(Event::SearchState(match result {
                Ok(media) => AsyncState::Ready(media),
                Err(message) => AsyncState::Error(message),
            })),
            CatalogAnswer::Details(result) => match result {
                Ok(media) => {
                    let media = *media;
                    if self.active.is_some() {
                        self.status(
                            Level::Warning,
                            "Остановите просмотр перед выбором другого произведения.",
                        );
                        self.send(Event::SearchState(AsyncState::Ready(Vec::new())));
                        return;
                    }
                    let record = media_record(&media);
                    if let Some(record) = &record {
                        self.save_catalog_snapshot(record, &media.episodes);
                    }
                    let favorite = record
                        .and_then(|record| self.storage.library_entry(&record.id).ok().flatten())
                        .is_some_and(|entry| entry.favorite);
                    self.media = Some(media.clone());
                    self.episode = None;
                    self.episode_explicit = false;
                    self.discovery.clear();
                    self.selection = None;
                    self.send(Event::TorrentFiles(Vec::new()));
                    self.send(Event::SourceSelected {
                        kind: None,
                        title: String::new(),
                        playable: false,
                        suggested_filename: String::new(),
                    });
                    self.send(Event::SearchState(AsyncState::Ready(Vec::new())));
                    self.send(Event::MediaSelected {
                        media: Some(Box::new(media)),
                        favorite,
                        episode: None,
                    });
                    self.send(Event::SourcesState(AsyncState::Ready(Vec::new())));
                }
                Err(message) => self.send(Event::SearchState(AsyncState::Error(message))),
            },
            CatalogAnswer::Sources(result) => self.provider_answer(result),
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
        cancel: CancellationToken,
    ) {
        self.selection = Some(Selection {
            origin: Origin::Manual {
                source: source.clone(),
                prepared: None,
            },
            file_id,
            indexed_seeds,
            target: target.clone(),
            title: "Метаданные не получены".into(),
            filename: "video.mp4".into(),
        });
        if !self.episode_explicit {
            self.episode = None;
        }
        self.send(Event::TorrentFiles(Vec::new()));
        let kind = source.kind();
        self.send(Event::SourceSelected {
            kind: Some(kind),
            title: "Проверка источника…".into(),
            playable: false,
            suggested_filename: "video.mp4".into(),
        });
        self.send(Event::SourcesState(AsyncState::Loading));
        let prepared = if kind == SourceKind::Http {
            None
        } else {
            self.status(
                Level::Info,
                "Получение метаданных торрента… Для magnet требуется разрешение сети в Настройках.",
            );
            let result = match kind {
                SourceKind::TorrentFile => tokio::select! {
                    () = cancel.cancelled() => return,
                    result = read_metainfo(source.torrent_path().expect("validated torrent")) => result
                        .and_then(|bytes| PreparedTorrent::from_bytes(bytes.into()).map_err(|_| io::Error::other("Некорректные метаданные .torrent."))),
                },
                SourceKind::Magnet => match self.torrent_options() {
                    Ok(options) => tokio::time::timeout(
                        Duration::from_secs(45),
                        PreparedTorrent::from_magnet(source.magnet_uri().expect("validated magnet"), options, cancel.clone()),
                    ).await.map_err(|_| io::Error::other("Пиры не ответили за 45 секунд. Выберите другую раздачу."))
                        .and_then(|result| result.map_err(|_| io::Error::other("Не удалось получить список файлов от пиров. Выберите другую раздачу."))),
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
            "Ручной HTTP(S)-источник".into()
        } else {
            "BitTorrent".into()
        };
        self.finish_selection(Selection {
            origin: Origin::Manual { source, prepared },
            file_id,
            indexed_seeds,
            title,
            filename,
            target,
        });
        self.status(Level::Info, "Источник проверен. Ссылка или путь сохраняются только в приватной локальной БД для продолжения просмотра.");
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
        let Some(choice) = self
            .file_choices()
            .into_iter()
            .find(|choice| choice.index == index)
        else {
            if let Some(selection) = &mut self.selection {
                selection.file_id = None;
            }
            self.publish_selection();
            self.status(Level::Error, "Выберите видеофайл из списка.");
            return;
        };
        if self.episode_explicit
            && let Some(episode) = &self.episode
            && let Some((season, number)) = choice.season.zip(choice.episode)
            && (season, number) != (episode.season, episode.number)
        {
            let message = format!(
                "Файл распознан как S{season:02}E{number:02}, но выбран S{:02}E{:02}. Выберите другой файл, измените эпизод или отвяжите источник от каталога.",
                episode.season, episode.number,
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
        let Some(selection) = &self.selection else {
            return;
        };
        let kind = match &selection.origin {
            Origin::Manual { source, .. } => Some(source.kind()),
            Origin::RuTracker { kind, .. } => Some(*kind),
            Origin::RemoteTorrent { kind, .. } => Some(*kind),
            Origin::Saved { .. } => None,
        };
        let playable = selection.is_playable(self.settings.network.torrents_enabled);
        self.send(Event::SourceSelected {
            kind,
            title: selection.title.clone(),
            playable,
            suggested_filename: selection.filename.clone(),
        });
        if matches!(&selection.origin, Origin::Manual { source, prepared: None } if source.http_url().is_none())
        {
            self.send(Event::SourcesState(AsyncState::Error(
                "Метаданные ещё не получены. Проверьте разрешение BitTorrent в Настройках и нажмите «Повторить».".into(),
            )));
        }
    }

    fn target(&self, selection: &Selection) -> io::Result<PlaybackTarget> {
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
                .map_err(storage_error)?,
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
            let source = selection.source_id()?;
            match selection.file_id {
                Some(index) => format!("{}:file:{index}", source.as_str()),
                None => source.as_str().to_owned(),
            }
        };
        Ok(PlaybackTarget {
            media_id: MediaId::new(id).map_err(storage_error)?,
            episode: self.episode.as_ref().map(|episode| EpisodeKey {
                season: episode.season,
                episode: episode.number,
            }),
        })
    }

    async fn play(&mut self, resume: bool, player: PlayerPreference, cancel: CancellationToken) {
        self.play_with_preferences(resume, player, PlaybackPreferences::default(), cancel)
            .await;
    }

    async fn play_with_preferences(
        &mut self,
        resume: bool,
        player: PlayerPreference,
        preferences: PlaybackPreferences,
        cancel: CancellationToken,
    ) {
        if let Err(error) = super::playback::validate_preferences(&preferences) {
            self.send(Event::PlaybackActive(false));
            self.playback_failed(&error.to_string());
            return;
        }
        if self.active.is_some() {
            self.status(
                Level::Warning,
                "Сессия уже активна. Используйте «Открыть в…» для смены плеера.",
            );
            self.send(Event::PlaybackActive(true));
            return;
        }
        let result = self.open_active(cancel.clone()).await;
        match result {
            Ok(active) => self.active = Some(active),
            Err(error) => {
                self.send(Event::PlaybackActive(false));
                if !cancel.is_cancelled() {
                    self.playback_failed(&error.to_string());
                }
                return;
            }
        }
        self.status(Level::Info, "Открываем плеер…");
        if let Err(error) = self.launch_player(player, resume, &preferences, true).await {
            self.close_active("").await;
            if !cancel.is_cancelled() {
                self.playback_failed(&error.to_string());
            }
        } else {
            self.send(Event::PlaybackActive(true));
            self.publish_transfer();
            self.publish_library();
        }
    }

    async fn open_active(&mut self, cancel: CancellationToken) -> io::Result<Active> {
        self.saving.clear();
        let selection = self
            .selection
            .clone()
            .ok_or_else(|| io::Error::other("Сначала выберите источник."))?;
        let target = self.target(&selection)?;
        let source_id = selection.source_id()?;
        let descriptor = selection.descriptor();
        let last_progress = self
            .storage
            .load_progress(&target)
            .map_err(storage_error)?
            .filter(|progress| progress.source_id == source_id);
        if let Some(descriptor) = &descriptor {
            self.storage
                .save_source(&source_id, descriptor)
                .map_err(storage_error)?;
            self.storage
                .link_source(&target, &source_id)
                .map_err(storage_error)?;
        }
        if self.media.is_none() {
            self.storage
                .upsert_media(&MediaRecord {
                    id: target.media_id.clone(),
                    title: selection.title.clone(),
                    original_title: None,
                    year: None,
                    kind: if target.episode.is_some() {
                        kadr_storage::MediaKind::Series
                    } else {
                        kadr_storage::MediaKind::Movie
                    },
                    description: "Локальный источник пользователя.".into(),
                    poster_url: None,
                    attribution: String::new(),
                })
                .map_err(storage_error)?;
        }
        let saved_association = match &selection.origin {
            Origin::Saved { path, .. }
                if self
                    .storage
                    .saved_file(&target)
                    .map_err(storage_error)?
                    .is_none_or(|saved| saved.path != *path) =>
            {
                Some(path.clone())
            }
            _ => None,
        };
        let mut stream = match &selection.origin {
            Origin::Saved { path, .. } => Stream::saved(path.clone(), cancel.child_token()).await?,
            Origin::Manual { source, .. } if source.http_url().is_some() => {
                Stream::http(source, cancel.child_token()).await?
            }
            origin => {
                let prepared = origin
                    .prepared()
                    .ok_or_else(|| io::Error::other("Метаданные торрента не получены."))?;
                let file_id = selection
                    .file_id
                    .ok_or_else(|| io::Error::other("Выберите видеофайл торрента."))?;
                Stream::torrent(
                    prepared,
                    file_id,
                    &self.cache,
                    self.torrent_options()?,
                    cancel.child_token(),
                )
                .await?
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
            return Err(storage_error(error));
        }
        if cancel.is_cancelled() {
            stream.stop().await;
            return Err(io::Error::other("Запуск отменён."));
        }
        Ok(Active {
            stream,
            indexed_seeds: selection.indexed_seeds,
            player: None,
            browser: false,
            stop: cancel,
            target,
            source_id,
            descriptor,
            origin: ProgressOrigin::Mpv,
            progress_saved: false,
            progress_failed: false,
            last_progress,
        })
    }

    async fn launch_player(
        &mut self,
        preference: PlayerPreference,
        restore: bool,
        preferences: &PlaybackPreferences,
        explicit_launch: bool,
    ) -> io::Result<()> {
        let active = self
            .active
            .as_mut()
            .ok_or_else(|| io::Error::other("Нет активного источника."))?;
        if preference == PlayerPreference::Browser {
            if active.stream.bytes.is_none() {
                return Err(io::Error::other(
                    "Браузеру нужен безопасный локальный поток. Этот HTTP-источник не предоставляет стабильные Range/validators; выберите mpv/VLC.",
                ));
            }
            open::that_detached(&active.stream.url)
                .map_err(|_| io::Error::other("Не удалось открыть системный браузер."))?;
            active.browser = true;
        } else {
            let resume = if restore {
                self.storage
                    .load_progress(&active.target)
                    .map_err(storage_error)?
                    .filter(|progress| !progress.completed && progress.position_seconds >= 1.0)
                    .and_then(|progress| {
                        Duration::try_from_secs_f64(progress.position_seconds).ok()
                    })
            } else {
                None
            };
            let kind = match preference {
                PlayerPreference::Mpv => PlayerKind::Mpv,
                _ => PlayerKind::Vlc,
            };
            let mut options = PlayerOptions::for_player(kind);
            options.headless = self.headless;
            options.sequential_http = active.stream.sequential_http;
            #[cfg(target_os = "macos")]
            {
                let candidates = match kind {
                    PlayerKind::Mpv => [
                        "/opt/homebrew/bin/mpv",
                        "/usr/local/bin/mpv",
                        "/Applications/mpv.app/Contents/MacOS/mpv",
                    ],
                    PlayerKind::Vlc => [
                        "/Applications/VLC.app/Contents/MacOS/VLC",
                        "/opt/homebrew/bin/vlc",
                        "/usr/local/bin/vlc",
                    ],
                };
                if let Some(path) = candidates.iter().find(|path| Path::new(path).is_file()) {
                    options.executable = (*path).into();
                }
            }
            let track_preferences =
                super::playback::player_preferences(preferences, &self.source_preferences)?;
            let player = PlayerSession::launch_with_preferences(
                kind,
                PlayRequest {
                    media: OsString::from(&active.stream.url),
                    resume,
                },
                options,
                track_preferences,
                &active.stop,
            )
            .await
            .map_err(|error| {
                if error.kind() == io::ErrorKind::NotFound {
                    io::Error::other(
                        "Плеер не найден. Установите выбранный mpv/VLC или выберите другой.",
                    )
                } else {
                    io::Error::other(
                        "Не удалось запустить плеер или IPC. Проверьте установку и повторите.",
                    )
                }
            })?;
            active.player = Some(player);
            active.browser = false;
            active.origin = if kind == PlayerKind::Mpv {
                ProgressOrigin::Mpv
            } else {
                ProgressOrigin::Vlc
            };
        }
        let record_open = if explicit_launch {
            Storage::record_opened_target
        } else {
            Storage::record_reopened_target
        };
        let history_failed =
            record_open(&mut self.storage, &active.target, &active.source_id, now()).is_err();
        let warning = active.stream.proxy_warning;
        self.status(
            if history_failed || warning || preference != PlayerPreference::Mpv { Level::Warning } else { Level::Info },
            if history_failed { "Источник открыт, но историю не удалось сохранить." }
            else if preference == PlayerPreference::Browser { "Поток открыт в браузере. Контейнер/кодек могут не поддерживаться; автоматический прогресс браузера недоступен. Для завершения нажмите «Стоп»." }
            else if preference == PlayerPreference::Vlc { "VLC открыт. Эта версия RC не предоставляет надёжную телеметрию; новый прогресс не записывается." }
            else if warning { "mpv открыт напрямую: для этого источника локальный Range-прокси недоступен. Сохранение использует отдельный HTTP-запрос; браузер недоступен." }
            else { "mpv открыт. Реальная позиция сохраняется в приватной локальной БД." },
        );
        Ok(())
    }

    async fn switch_player(&mut self, preference: PlayerPreference) {
        if let Some(active) = &mut self.active {
            if let Some(mut player) = active.player.take() {
                let _ = player.stop().await;
            }
            active.browser = false;
        }
        if let Err(error) = self
            .launch_player(preference, true, &PlaybackPreferences::default(), false)
            .await
        {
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
        let Some(active) = self.active.as_mut() else {
            return;
        };
        let mut exited = None;
        if let Some(player) = &mut active.player {
            match player.snapshot(&active.stop).await {
                Ok(snapshot) => {
                    let progress = if let Telemetry::Seconds(position) = snapshot.position {
                        let duration = match snapshot.duration {
                            Telemetry::Seconds(duration)
                                if duration > 0.0 && duration >= position =>
                            {
                                Some(duration)
                            }
                            _ => None,
                        };
                        Some(PlaybackProgress {
                            target: active.target.clone(),
                            source_id: active.source_id.clone(),
                            position_seconds: position,
                            duration_seconds: duration,
                            updated_at: now(),
                            completed: snapshot.completed,
                            origin: active.origin,
                        })
                    } else if snapshot.completed {
                        active.last_progress.clone().map(|mut progress| {
                            // Preserve the last real observation. EOF is a
                            // separate IPC fact, not a fabricated final position.
                            progress.completed = true;
                            progress.updated_at = now();
                            progress
                        })
                    } else {
                        None
                    };
                    if let Some(progress) = progress {
                        let result = match &active.descriptor {
                            Some(descriptor) => {
                                self.storage.save_progress_for_source(&progress, descriptor)
                            }
                            None => self.storage.save_progress(&progress),
                        };
                        active.progress_failed = result.is_err();
                        active.progress_saved |= result.is_ok();
                        active.last_progress = Some(progress);
                    } else if snapshot.completed {
                        active.progress_failed = self
                            .storage
                            .record_resume_eof(&active.target, now())
                            .is_err();
                    }
                    exited = snapshot.exit.map(|exit| exit.success());
                }
                Err(_) => exited = Some(false),
            }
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
        if exited == Some(false) || torrent_failed {
            self.close_active("").await;
            self.playback_failed(if torrent_failed {
                "Торрент остановился с ошибкой. Выберите другой источник."
            } else {
                "Плеер или связь IPC завершились с ошибкой. Выберите другой источник или плеер."
            });
        } else if exited == Some(true) {
            if self.save.is_some() {
                self.publish_library();
                if let Some(active) = &mut self.active
                    && let Some(mut player) = active.player.take()
                {
                    let _ = player.stop().await;
                }
                self.status(
                    Level::Info,
                    "Плеер завершён; сохранение файла продолжается. «Стоп» отменит его.",
                );
            } else {
                self.close_active("Плеер завершил работу.").await;
            }
        }
        self.publish_transfer();
    }

    async fn save_to(&mut self, destination: PathBuf, cancel: CancellationToken) {
        if self.save.is_some() {
            self.status(Level::Warning, "Сохранение уже выполняется.");
            return;
        }
        let Some(active) = self.active.as_ref() else {
            self.status(Level::Warning, "Сначала запустите выбранный источник.");
            return;
        };
        self.saving.clear();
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
                self.status(Level::Error, "Папка сохранения недоступна.");
                return;
            }
        };
        let cache_root = cache_root(&self.paths, &self.settings);
        if cache_root
            .canonicalize()
            .is_ok_and(|root| parent.starts_with(root))
            || managed_cache_ancestor(&parent)
        {
            self.status(
                Level::Error,
                "Сохраните файл вне временного кэша, иначе очистка может удалить его.",
            );
            return;
        }
        let source = match positional {
            Some(source) => SaveInput::Positional(source),
            None => {
                let Some(url) = fallback else {
                    self.status(
                        Level::Error,
                        "Источник не предоставляет данные для сохранения.",
                    );
                    return;
                };
                self.saving = "Получение полного HTTP-файла…".into();
                self.publish_transfer();
                match kadr_media::HttpDownload::open(url, cancel.clone()).await {
                    Ok(download) => SaveInput::FullResponse(download),
                    Err(error) => {
                        self.saving = format!("Сохранение не начато: {error}");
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
        if let Err(error) = self.cache.check_save_space(&parent, source.len()) {
            self.saving = format!("Сохранение не начато: {error}");
            self.status(
                Level::Error,
                &format!("Недостаточно места с учётом резервов загрузки: {error}"),
            );
            self.publish_transfer();
            return;
        }
        let progress = self.save_progress.clone();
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
        self.saving = "Ожидание проверенных данных и сохранение…".into();
        self.publish_transfer();
    }

    async fn close_active(&mut self, message: &str) {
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
        if let Some(mut player) = active.player.take() {
            let _ = player.stop().await;
        }
        active.stream.stop().await;
        let mut message = message.to_owned();
        if active.progress_failed {
            message.push_str(" Последний прогресс не удалось сохранить.");
        } else if active.progress_saved {
            message.push_str(" Последняя измеренная позиция сохранена.");
        }
        let progress_failed = active.progress_failed;
        drop(active);
        self.saving.clear();
        self.send(Event::PlaybackActive(false));
        self.send(Event::Transfer(None));
        self.publish_library();
        if let Ok(usage) = self.cache.usage() {
            self.send(Event::CacheUsage(super::CacheUsage::from_cache(usage)));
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
        self.save_stop = None;
        self.save_generation = self.save_generation.wrapping_add(1);
        match result {
            Ok((target, path, Ok(()))) => {
                let record = SavedFile {
                    target,
                    path,
                    saved_at: now(),
                };
                if self.storage.save_saved_file(&record).is_ok() {
                    self.saving = "Файл сохранён вне временного кэша.".into();
                    self.status(Level::Info, &self.saving);
                } else {
                    self.saving = "Файл сохранён, но путь не удалось записать в библиотеку.".into();
                    self.status(Level::Warning, &self.saving);
                }
            }
            Ok((_, _, Err(error))) => {
                self.saving = format!("Сохранение не завершено: {error}");
                self.status(Level::Warning, &self.saving);
            }
            Err(_) => self.status(Level::Error, "Фоновое сохранение завершилось с ошибкой."),
        }
    }

    fn publish_transfer(&self) {
        let Some(active) = &self.active else {
            return;
        };
        let viewing = active.player.is_some() || active.browser;
        let (stage, torrent, done) = if let Some(torrent) = &active.stream.torrent {
            let stats = torrent.stats();
            let stage = match stats.state {
                EngineState::Initializing => "Проверка файла и подключение к пирам",
                EngineState::Downloading if stats.peers == 0 => "Ожидание пиров",
                EngineState::Downloading => "Загрузка файла",
                EngineState::Ready => "Файл загружен",
                EngineState::Paused => "Загрузка приостановлена",
                EngineState::Stopped => "Торрент остановлен",
                EngineState::Error => "Ошибка торрента",
            };
            let initialized =
                !matches!(stats.state, EngineState::Initializing | EngineState::Error);
            (
                stage,
                Some(TorrentTransferStatus {
                    indexed_seeds: active.indexed_seeds,
                    download_bps: initialized.then_some(stats.download_bps),
                    upload_bps: initialized.then_some(stats.upload_bps),
                    peers: initialized.then_some(stats.peers),
                }),
                initialized.then_some(stats.selected_file_bytes),
            )
        } else {
            (
                if active.browser {
                    "Воспроизведение в браузере"
                } else {
                    "Воспроизведение"
                },
                None,
                None,
            )
        };
        self.send(Event::Transfer(Some(TransferStatus {
            stage: if viewing {
                stage
            } else {
                "Сохранение файла"
            }
            .into(),
            viewing,
            torrent,
            done,
            total: active.stream.total,
            buffered: done,
            saving: self.saving.clone(),
        })));
    }

    fn publish_library(&self) {
        match self.storage.library_targets(1000) {
            Ok(items) => self.send(Event::Library(
                items
                    .into_iter()
                    .map(super::LibraryItem::from_storage)
                    .collect(),
            )),
            Err(_) => self.status(
                Level::Error,
                "Не удалось прочитать библиотеку. Данные не сброшены.",
            ),
        }
        self.publish_resume();
    }

    fn publish_resume(&self) {
        match self.storage.resume_items(1000) {
            Ok(items) => self.send(Event::ResumeItems(
                items
                    .into_iter()
                    .map(super::ResumeItem::from_storage)
                    .collect(),
            )),
            Err(_) => self.status(Level::Error, "Не удалось прочитать список продолжения."),
        }
    }

    fn set_resume_hidden(&mut self, media_id: String, hidden: bool) {
        let saved =
            MediaId::new(&media_id).and_then(|id| self.storage.set_resume_hidden(&id, hidden));
        if saved.is_ok() {
            self.send(Event::ResumeHidden { media_id, hidden });
            self.publish_resume();
        } else {
            self.status(Level::Error, "Не удалось изменить список продолжения.");
        }
    }

    fn save_catalog_snapshot(&mut self, record: &MediaRecord, episodes: &[Episode]) {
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
                "Карточка получена, но метаданные не удалось сохранить.",
            );
        } else if !episodes.is_empty() {
            self.publish_resume();
        }
    }

    fn favorite(&mut self, id: String, favorite: Option<bool>) {
        let id = if favorite.is_none() {
            self.media
                .as_ref()
                .map(|media| media.id.clone())
                .unwrap_or(id)
        } else {
            id.split('@').next().unwrap_or("").to_owned()
        };
        let Ok(id) = MediaId::new(id) else {
            self.status(Level::Warning, "Сначала откройте карточку произведения.");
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
            self.publish_library();
        } else {
            self.status(Level::Error, "Не удалось изменить избранное.");
        }
    }

    async fn open_library(&mut self, id: &str, cancel: CancellationToken, mode: LibraryOpen) {
        // Replacing a library item must never leave the previous input ready
        // for an unrelated card after an error or a later settings update.
        self.reset_tracker_prompt();
        self.discovery.clear();
        self.selection = None;
        self.send(Event::TorrentFiles(Vec::new()));
        self.send(Event::SourceSelected {
            kind: None,
            title: String::new(),
            playable: false,
            suggested_filename: String::new(),
        });
        let item = parse_library_target(id).and_then(|target| {
            if mode != LibraryOpen::NextEpisode {
                return self.storage.library_target(&target).ok().flatten();
            }
            let resume = self.storage.resume_item(&target.media_id).ok().flatten()?;
            if resume.target != target || resume.action != ResumeAction::NextEpisode {
                return None;
            }
            let entry = self
                .storage
                .library_entry(&target.media_id)
                .ok()
                .flatten()?;
            Some(kadr_storage::LibraryItem {
                entry,
                media: resume.media,
                target,
                opened_at: None,
                progress: None,
                source: None,
            })
        });
        let Some(mut item) = item else {
            self.source_error(Level::Error, "Запись библиотеки не найдена.");
            return;
        };
        let desktop = mode != LibraryOpen::Restore;
        if desktop && matches!(item.source, Some(StoredSource::RuTracker { .. })) {
            item.source = None;
        }
        let target = item.target;
        let saved = (mode != LibraryOpen::NextEpisode)
            .then(|| self.storage.saved_file(&target).ok().flatten())
            .flatten();
        let episodes = self
            .storage
            .media_episodes(&target.media_id)
            .unwrap_or_default()
            .into_iter()
            .map(snapshot_episode)
            .collect();
        self.media = item.media.map(|record| Media {
            id: record.id.as_str().to_owned(),
            external: Default::default(),
            title: record.title,
            original_title: record.original_title,
            year: record.year,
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
        });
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
            let client = self.catalog.clone();
            let output = self.catalog_results.clone();
            let cancel = cancel.clone();
            if desktop && item.source.is_none() && saved.is_none() {
                // Older local snapshots have no external IDs. Restore the IMDb
                // identity before the controller offers alternative releases.
                if let Ok(details) = client.details(&id, &cancel).await {
                    self.catalog_answer(CatalogResult {
                        cancel: cancel.clone(),
                        answer: CatalogAnswer::LibraryDetails(Box::new(details)),
                    });
                }
                if cancel.is_cancelled() {
                    return;
                }
            } else {
                self.catalog_jobs.spawn(async move {
                    if let Ok(media) = client.details(&id, &cancel).await {
                        let _ = output.send(CatalogResult {
                            cancel,
                            answer: CatalogAnswer::LibraryDetails(Box::new(media)),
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
                    self.select_source(source, file_id, Some(target), None, cancel)
                        .await
                }
                Err(_) => self.source_error(
                    Level::Error,
                    "Сохранённый источник повреждён. Выберите другой для продолжения.",
                ),
            }
        } else if mode != LibraryOpen::NextEpisode {
            self.status(
                Level::Warning,
                "У записи пока нет источника. Откройте карточку и добавьте ссылку или .torrent.",
            );
        }
    }

    fn update_settings(&mut self, settings: Settings) {
        if !settings.catalog_enabled {
            // Dispatch already cancelled pending Browse work. End its Loading
            // state even if validation or persistence rejects this update.
            self.send(Event::BrowseState(AsyncState::Error(
                "Запрос каталога отменён изменением настроек.".into(),
            )));
        }
        if settings
            .trakt_client_id
            .as_deref()
            .is_some_and(|id| !kadr_core::catalog::valid_trakt_client_id(id))
        {
            self.reject_settings("Проверьте Trakt Client ID. Допустимы латинские буквы, цифры, дефис и подчёркивание, до 256 символов.");
            return;
        }
        if let Some(endpoint) = &settings.catalog_proxy
            && !kadr_core::proxy::is_valid_endpoint(endpoint)
        {
            self.reject_settings(
                "Укажите адрес прокси HTTP(S) или SOCKS5 без логина, пароля и пути.",
            );
            return;
        }
        if settings.validate().is_err() {
            self.reject_settings("Проверьте лимиты, путь к кэшу и сетевые настройки.");
            return;
        }
        if self.active.is_some()
            && (settings.network != self.settings.network
                || settings.cache_limit_bytes != self.settings.cache_limit_bytes
                || settings.cache_directory != self.settings.cache_directory)
        {
            let message = "Остановите сессию перед изменением сети, пути или лимита кэша. Выбор плеера можно менять во время просмотра.";
            self.send(Event::PreferencesRejected {
                settings: super::Settings::from_storage(self.settings.clone()),
                message: message.into(),
            });
            self.status(Level::Warning, message);
            return;
        }
        if settings.network.torrents_enabled && engine_options(&settings).is_err() {
            self.reject_settings(
                "Лимит BitTorrent: paused, unlimited или 16 384…4 294 967 295 байт/с.",
            );
            return;
        }
        let catalog = match catalog_client(&settings) {
            Ok(client) => Arc::new(client),
            Err(_) => {
                self.reject_settings("Не удалось настроить каталог; прежние настройки оставлены.");
                return;
            }
        };
        let changed_root = settings.cache_directory != self.settings.cache_directory;
        let replacement = if changed_root {
            match open_cache(&self.paths, &settings) {
                Ok(cache) => Some(Arc::new(cache)),
                Err(error) => {
                    self.reject_settings(&format!("Новый каталог кэша недоступен: {error}"));
                    return;
                }
            }
        } else {
            if let Err(error) = self.cache.set_limit(settings.cache_limit_bytes) {
                self.reject_settings(&error.to_string());
                return;
            }
            None
        };
        if changed_root && let Err(error) = self.cache.clear_inactive() {
            self.reject_settings(&format!(
                "Не удалось освободить прежний временный кэш: {error}"
            ));
            return;
        }
        if self.storage.save_settings(&settings).is_err() {
            let _ = self.cache.set_limit(self.settings.cache_limit_bytes);
            self.reject_settings("Не удалось сохранить настройки; прежние значения оставлены.");
            return;
        }
        if let Some(cache) = replacement {
            self.cache = cache;
        }
        let proxy_changed = settings.catalog_proxy != self.settings.catalog_proxy;
        let tracker_disabled = (!settings.catalog_enabled && self.settings.catalog_enabled)
            || (!settings.network.torrents_enabled && self.settings.network.torrents_enabled);
        if tracker_disabled || proxy_changed {
            // A fresh account must never reuse a client or cookie jar on the old route.
            self.tracker_search.cancel();
            self.tracker = tracker::Account::new(settings.catalog_proxy.clone());
        }
        if tracker_disabled || proxy_changed {
            self.discovery.cancel_movie_prefetch();
        }
        if proxy_changed && self.discovery.active() {
            self.reset_tracker_prompt();
            self.discovery.clear();
            self.publish_source_offers();
        }
        self.settings = settings;
        self.catalog = catalog;
        self.send(Event::PreferencesSaved(super::Settings::from_storage(
            self.settings.clone(),
        )));
        if !self.settings.catalog_enabled {
            self.discovery.clear();
            self.send(Event::BrowseState(AsyncState::Error(
                "Каталог отключён в Настройках. Ручные источники и локальная библиотека доступны."
                    .into(),
            )));
            self.send(Event::SearchState(AsyncState::Error(
                "Каталог отключён в Настройках. Ручные источники и локальная библиотека доступны."
                    .into(),
            )));
            self.send(Event::SourcesState(AsyncState::Ready(Vec::new())));
        }
        if tracker_disabled {
            self.tracker_search.cancel();
            let was_preparing = self.pending_tracker.is_some();
            self.reset_tracker_prompt();
            if self.settings.catalog_enabled && (was_preparing || self.discovery.active()) {
                self.discovery.clear();
                self.source_error(
                    Level::Warning,
                    "Поиск RuTracker выключен вместе с BitTorrent.",
                );
            }
        }
        if let Ok(usage) = self.cache.usage() {
            self.send(Event::CacheUsage(super::CacheUsage::from_cache(usage)));
        }
        self.publish_selection();
    }

    fn reject_settings(&self, message: &str) {
        self.send(Event::PreferencesRejected {
            settings: super::Settings::from_storage(self.settings.clone()),
            message: message.into(),
        });
        self.status(Level::Error, message);
    }

    fn torrent_options(&self) -> io::Result<kadr_torrent::engine::EngineOptions> {
        let mut options = match &self.network_override {
            Some(options) => options.clone(),
            None => engine_options(&self.settings)?,
        };
        options.network_enabled = self.settings.network.torrents_enabled;
        Ok(options)
    }
}

fn cache_root(paths: &AppPaths, settings: &Settings) -> PathBuf {
    settings
        .cache_directory
        .as_deref()
        .unwrap_or_else(|| paths.cache_dir())
        .join("torrents-v1")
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

fn open_cache(paths: &AppPaths, settings: &Settings) -> Result<CacheManager, kadr_cache::Error> {
    CacheManager::open(cache_root(paths, settings), settings.cache_limit_bytes)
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

fn storage_error(_: kadr_storage::Error) -> io::Error {
    io::Error::other("Не удалось сохранить или прочитать локальные данные. Проверьте доступ к БД.")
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

async fn read_metainfo(path: &Path) -> io::Result<Vec<u8>> {
    let file = LocalFile::open(path).await.map_err(|_| {
        io::Error::other("Файл .torrent недоступен или не является обычным файлом.")
    })?;
    if file.len() > 8 * 1024 * 1024 {
        return Err(io::Error::other(
            "Файл .torrent превышает допустимый размер 8 MiB.",
        ));
    }
    let mut bytes = Vec::with_capacity(file.len() as usize);
    while bytes.len() < file.len() as usize {
        let chunk = file
            .read_at(bytes.len() as u64, 64 * 1024)
            .await
            .map_err(|_| io::Error::other("Не удалось прочитать .torrent."))?;
        if chunk.is_empty() {
            return Err(io::Error::other("Файл .torrent изменился во время чтения."));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

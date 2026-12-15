//! UI-independent media engine. One worker owns SQLite, sessions and cache.
//!
//! Start an [`Engine`], consume its [`Event`] stream, and send [`Command`] values
//! after [`Event::Ready`]. Enqueuing a command is not an acknowledgement: settings,
//! playback and library changes are confirmed by events. The client owns native
//! dialogs, presentation state and any GUI-framework integration.
//!
//! [`Engine::cancel`] is non-blocking. Call [`Engine::join`] outside the UI event
//! loop to wait for player teardown, pending saves and storage cleanup.
mod downloads;
mod dto;
mod playback;
mod resolver;
mod settings;
#[cfg(test)]
mod tests;
mod worker;
pub use worker::trakt::{Action as TraktAction, Marks, Status as TraktStatus, View as TraktView};

/// Startup operations for the desktop controller. These may run before the worker starts.
pub mod usage_policy {
    use kadr_storage::{AppPaths, Result, usage_policy};

    // Increment when the usage-policy text changes.
    const REVISION: u32 = 2;

    pub fn has_accepted() -> Result<bool> {
        usage_policy::has_accepted(&AppPaths::discover()?, REVISION)
    }

    pub fn accept() -> Result<()> {
        usage_policy::accept(&AppPaths::discover()?, REVISION)
    }
}

pub use downloads::{
    DownloadFailure, DownloadId, DownloadItem, DownloadRemoval, DownloadSelection,
    DownloadSourceIssue, DownloadSourceOptions, DownloadSourceReview, DownloadSourceTarget,
    DownloadState, DownloadTarget, DownloadTitle, Downloads,
};
pub use dto::{
    CacheUsage, CollectionItem, EngineDirectories, LibraryEpisode, LibraryItem, LibraryProgress,
    NetworkLimits, PlaybackPreferences, PlayerPreference, RateLimit, ResumeItem, Settings,
    SourceCandidate,
};
pub use kadr_catalog::BrowseCatalog;
pub use kadr_core::source;
pub use kadr_media::embedded::{
    Control as EmbeddedControl, State as EmbeddedState, Surface as EmbeddedSurface,
};
pub use kadr_storage::{
    AppState, AppStatePatch, Language, ResumeAction, SettingsSection, SourcePreferences,
    TorznabConfig, WindowBounds, WindowSize,
};
pub use settings::{
    CacheLimit, PlaybackOverrides, PlayerChoice, SettingsPatch, SettingsResult, SettingsState,
    SubtitlePreference, ThemePreference, UserSettings,
};
pub use worker::embedded::{EmbeddedPlayback, TorrentSubtitle};

/// Provider-neutral metadata, without actionable source descriptors.
///
/// Source events use the engine's own [`crate::SourceCandidate`]. Topic IDs,
/// magnet URLs and tracker credentials remain behind the engine boundary.
///
/// ```compile_fail
/// use kadr_engine::catalog::SourceCandidate;
/// ```
pub mod catalog {
    pub use kadr_catalog::{
        CatalogPage, CatalogQuery, CatalogSort, Genre, YearRange, is_public_catalog_image,
    };
    pub use kadr_core::catalog::{Episode, Media, MediaKind};

    /// A separate, disposable cache for public artwork, outside the torrent cache.
    /// Returns a location only; the desktop image client owns access and eviction.
    pub fn artwork_cache_directory() -> std::io::Result<std::path::PathBuf> {
        super::AppPaths::discover()
            .map(|paths| paths.app_cache_dir().join("catalog-images-v1"))
            .map_err(|_| std::io::Error::other("Не удалось определить каталог кэша обложек."))
    }
}

use std::{path::PathBuf, thread};

use futures_channel::mpsc::{UnboundedReceiver, unbounded};
use kadr_core::localized_format;
use kadr_core::{
    catalog::Media,
    source::{ManualSource, SourceKind},
};
use kadr_storage::{AppPaths, SettingsFile};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// Display the saved language or the first supported system language at launch.
pub fn startup_interface_language() -> kadr_storage::Result<Language> {
    let paths = AppPaths::discover()?;
    Ok(platform_settings_file(&paths).startup_language())
}

pub fn startup_main_window_size() -> Option<WindowSize> {
    let paths = AppPaths::discover().ok()?;
    kadr_storage::Storage::startup_main_window_size(&paths)
        .ok()
        .flatten()
}

fn platform_settings_file(paths: &AppPaths) -> SettingsFile {
    let language = sys_locale::get_locales()
        .find_map(|locale| {
            let code = locale.split(['-', '_']).next()?;
            if code.eq_ignore_ascii_case("ru") {
                Some(Language::Russian)
            } else if code.eq_ignore_ascii_case("en") {
                Some(Language::English)
            } else {
                None
            }
        })
        .unwrap_or_default();
    SettingsFile::new(paths).with_initial_language(language)
}

pub enum AsyncState<T> {
    Loading,
    Ready(T),
    Error(String),
}

/// A read-only validity check for snapshots already queued on the UI loop.
pub struct DiscoveryStamp(CancellationToken);

impl DiscoveryStamp {
    pub fn is_current(&self) -> bool {
        !self.0.is_cancelled()
    }
}

pub struct FileChoice {
    pub index: usize,
    pub name: String,
    pub len: u64,
    pub season: Option<u16>,
    pub episode: Option<u16>,
    pub ambiguous: bool,
}

pub struct TransferStatus {
    pub media_id: String,
    pub episode: Option<LibraryEpisode>,
    pub stage: String,
    /// False when playback has exited but an explicit save still needs the stream.
    pub viewing: bool,
    pub torrent: Option<TorrentTransferStatus>,
    /// Verified bytes and size of the selected video file.
    pub done: Option<u64>,
    pub total: Option<u64>,
    pub buffered: Option<u64>,
    pub saving: String,
    pub export: Option<ExportProgress>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ExportProgress {
    pub written_bytes: u64,
    pub total_bytes: Option<u64>,
}

pub struct TorrentTransferStatus {
    /// Reported by the discovery provider when the release was selected.
    pub indexed_seeds: Option<u32>,
    pub download_bps: Option<u64>,
    pub upload_bps: Option<u64>,
    pub peers: Option<usize>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NextEpisode {
    /// Opaque target ID to pass to `Command::PlayNextEpisode`.
    pub id: String,
    pub episode: LibraryEpisode,
    pub state: NextEpisodeState,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NextEpisodeState {
    /// Selection can proceed through the regular source picker.
    Available,
    Preparing,
    /// The startup buffer is verified, or a permanent copy is available.
    Ready,
}

pub struct OpenedMedia {
    pub media: Box<Media>,
    pub favorite: bool,
}

pub enum Event {
    Trakt(Box<TraktView>),
    Marks(Marks),
    Aired(String, Option<Vec<(u16, u16)>>),
    History {
        page: u32,
        more: bool,
        rows: Vec<(LibraryItem, bool, String)>,
    },
    Extras {
        id: String,
        related: Vec<kadr_core::catalog::Media>,
        cast: Vec<String>,
    },
    Ready {
        settings: Settings,
        cache: Option<CacheUsage>,
    },
    PreferencesSaved(Settings),
    PreferencesRejected {
        settings: Settings,
        message: String,
    },
    /// Startup state and later changes in effective settings after playback.
    SettingsState(SettingsState),
    /// Acknowledgement of a typed patch or explicit reset.
    SettingsResult(SettingsResult),
    AppState(AppState),
    SidebarCollapsed(bool),
    Status(Level, String),
    PlaybackActive(bool),
    EmbeddedOpened(EmbeddedPlayback),
    EmbeddedUpdated {
        id: u64,
        state: EmbeddedState,
        subtitle_pending: Option<usize>,
    },
    EmbeddedEnded {
        id: u64,
        completed: bool,
    },
    AutoPlayerUnavailable(bool),
    PlaybackFailed(String),
    PlaybackStopped,
    NextEpisode(Option<NextEpisode>),
    /// Acknowledges a requested handoff before the current playback is changed.
    NextEpisodeTransition {
        id: String,
        accepted: bool,
    },
    /// A requested release needs a file choice, login, or another source.
    MovieWatchNeedsInput(DiscoveryStamp),
    BrowseState(AsyncState<BrowseCatalog>),
    CatalogPage {
        request: u64,
        result: Result<catalog::CatalogPage, String>,
    },
    CachedCatalogPage {
        request: u64,
        page: catalog::CatalogPage,
    },
    CatalogGenres {
        kind: catalog::MediaKind,
        result: Result<Vec<catalog::Genre>, String>,
    },
    SearchState(AsyncState<Vec<Media>>),
    TitleSearch {
        request: u64,
        result: Result<Vec<Media>, String>,
    },
    MediaDetails {
        request: u64,
        result: Result<OpenedMedia, String>,
    },
    MediaSelected {
        media: Option<Box<Media>>,
        favorite: bool,
        episode: Option<(u16, u16)>,
    },
    SourcesState(AsyncState<Vec<SourceCandidate>>),
    /// Cumulative provider results. Only the originating target should render
    /// this snapshot; a zero pending count marks the end of the search.
    SourceDiscovery {
        stamp: DiscoveryStamp,
        media_id: String,
        episode: Option<(u16, u16)>,
        rows: Vec<SourceCandidate>,
        pending: usize,
        succeeded: usize,
        failures: Vec<String>,
        /// Informational outcomes from successful providers, not failures.
        notices: Vec<String>,
    },
    SourcePreferences(SourcePreferences),
    PlaybackRecommendation {
        stamp: DiscoveryStamp,
        index: Option<usize>,
    },
    RuTrackerLogin {
        message: Option<String>,
        pending: bool,
    },
    SourceSelected {
        kind: Option<SourceKind>,
        title: String,
        playable: bool,
        suggested_filename: String,
        manual_torrent: bool,
    },
    TorrentFiles(Vec<FileChoice>),
    Library(Vec<LibraryItem>),
    Collection(Vec<CollectionItem>),
    ResumeItems(Vec<ResumeItem>),
    HiddenTitles(std::collections::HashSet<String>),
    ResumeHidden {
        media_id: String,
        hidden: bool,
    },
    LibraryOpened {
        source_available: bool,
    },
    LibraryPreparationFinished(DiscoveryStamp),
    Transfer(Option<TransferStatus>),
    Downloads(Downloads),
    DownloadSourceOptions {
        request: u64,
        stamp: DiscoveryStamp,
        state: AsyncState<DownloadSourceOptions>,
    },
    DownloadSourceReview {
        request: u64,
        stamp: DiscoveryStamp,
        state: AsyncState<DownloadSourceReview>,
    },
    DownloadEnqueueResult {
        request: u64,
        result: Result<Vec<DownloadId>, String>,
    },
    DownloadClearPreview(Result<DownloadRemoval, String>),
    DownloadClearResult(Result<(), String>),
    DownloadAction(Result<(), String>),
    /// Titles whose last managed job or copy has been removed.
    DownloadMediaRemoved(Vec<String>),
    CacheUsage(CacheUsage),
}

#[derive(Clone, Copy, Debug)]
pub enum Level {
    Info,
    Warning,
    Error,
}

/// The three ways a desktop playback request can identify video.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlaybackInput {
    Prepared,
    Release(usize),
    Download(DownloadId),
}

/// Check the same native executables used by the playback backend.
pub fn player_available(player: PlayerPreference) -> bool {
    use kadr_media::players::{PlayerKind, PlayerOptions};
    match player {
        PlayerPreference::Kadr => true,
        PlayerPreference::Mpv => PlayerOptions::is_available(PlayerKind::Mpv),
        PlayerPreference::Vlc => PlayerOptions::is_available(PlayerKind::Vlc),
    }
}

pub enum Command {
    Trakt(TraktAction),
    HistoryPage(u32),
    DeletePlay(String, i64),
    Rate {
        id: String,
        score: u8,
    },
    DismissRecommendation(String),
    CardMark {
        id: String,
        title: String,
        poster: Option<String>,
        watchlist: bool,
        value: bool,
    },
    Mark {
        id: String,
        episodes: Option<Vec<(u16, u16)>>,
        value: bool,
    },
    /// Fetch bounded provider shelves in response to explicit user action.
    Browse,
    CatalogPage {
        request: u64,
        query: catalog::CatalogQuery,
    },
    CatalogGenres(catalog::MediaKind),
    Search(String),
    CancelSearch,
    /// Search titles independently of media detail and source selection work.
    SearchTitles {
        request: u64,
        query: String,
    },
    CancelTitleSearch {
        request: u64,
    },
    /// Supply a local Trakt card to command-boundary tests without API credentials.
    #[cfg(test)]
    OpenFixtureMovie(Box<kadr_core::catalog::Media>),
    #[cfg(test)]
    OpenFixtureDownloadDetails(Box<kadr_catalog::MediaDetails>),
    #[cfg(test)]
    EnqueueFixtureDownload {
        media: Box<Media>,
        source: ManualSource,
        episode: Option<(u16, u16)>,
    },
    OpenMedia(String),
    /// Fetch details for a desktop navigation request.
    OpenMediaDetails {
        id: String,
        request: u64,
    },
    /// Warm only RuTracker on an explicitly opened movie. Never starts playback.
    PrefetchMovieSources(String),
    CancelMoviePrefetch,
    FindSources,
    /// Search only the built-in Popcorn index after an explicit desktop request.
    FindPopcornSources {
        refresh: bool,
    },
    DiscoverOnOpen,
    RetrySources,
    SelectEpisode(u16, u16),
    SelectSource(ManualSource),
    ImportSource(ManualSource),
    AddImportedTorrent(String),
    DownloadImportedTorrent,
    ChooseSource(usize),
    /// Explicit Watch action, bound to the winning handle of a completed search.
    WatchRelease(usize),
    RecommendPlayback(PlaybackPreferences),
    WatchRecommended {
        index: usize,
        preferences: PlaybackPreferences,
        resume: bool,
    },
    WatchSource {
        index: usize,
        preferences: PlaybackPreferences,
        resume: bool,
    },
    RecommendPlaybackWithOverrides(PlaybackOverrides),
    WatchRecommendedWithOverrides {
        index: usize,
        overrides: PlaybackOverrides,
        resume: bool,
    },
    WatchSourceWithOverrides {
        index: usize,
        overrides: PlaybackOverrides,
        resume: bool,
    },
    /// Submit the user's own credentials. The command intentionally has no Debug.
    SignInRuTracker {
        username: String,
        password: String,
    },
    ForgetRuTracker,
    ChooseTorrentFile(usize),
    AssignEpisode(u16, u16),
    Play {
        resume: bool,
    },
    PlayWithPreferences {
        resume: bool,
        preferences: PlaybackPreferences,
    },
    PlayWithOverrides {
        resume: bool,
        overrides: PlaybackOverrides,
    },
    LaunchPlayback {
        input: PlaybackInput,
        resume: bool,
        overrides: PlaybackOverrides,
        player: PlayerPreference,
    },
    Stop,
    OpenIn(PlayerPreference),
    OpenInAuto,
    EmbeddedControl {
        id: u64,
        control: EmbeddedControl,
    },
    RetryEmbedded(u64),
    EmbeddedSubtitle {
        id: u64,
        file: usize,
    },
    SaveTo(PathBuf),
    /// Search Popcorn and sources already attached to the selected targets.
    FindDownloadSources {
        request: u64,
        media_id: String,
        selection: DownloadSelection,
    },
    CancelDownloadSources {
        request: u64,
    },
    /// One common handle, or at most one handle per target.
    PrepareDownload {
        request: u64,
        choices: Vec<usize>,
    },
    ConfirmDownload {
        request: u64,
        confirmation: u64,
    },
    RefreshDownloads,
    PauseDownload(DownloadId),
    ResumeDownload(DownloadId),
    RetryDownload(DownloadId),
    CancelDownload(DownloadId),
    PlayDownload {
        id: DownloadId,
        resume: bool,
    },
    RemoveDownloads(DownloadTarget),
    PreviewClearDownloads,
    ClearDownloads(DownloadRemoval),
    SetFavorite {
        media_id: String,
        favorite: Option<bool>,
    },
    OpenLibrary(String),
    OpenDesktopLibrary(String),
    OpenCollection(String),
    RemoveCollection(String),
    PrepareLibraryPlayback(String),
    OpenNextEpisode(String),
    /// Explicit action on the latest next-episode offer from playback.
    PlayNextEpisode(String),
    SetResumeHidden {
        media_id: String,
        hidden: bool,
    },
    /// Compatibility for older clients. Changed fields are saved together.
    UpdateSettings(Settings),
    PatchSettings {
        request: u64,
        patch: SettingsPatch,
    },
    ResetSettingsFile {
        request: u64,
    },
    PatchAppState(AppStatePatch),
    SetSidebarCollapsed(bool),
    SetSourcePreferences(SourcePreferences),
    ClearCache,
    ClearHistory,
    ClearSettingsCache {
        request: u64,
    },
    ClearSettingsHistory {
        request: u64,
    },
    UnlinkMedia,
    CancelSources,
    Cancel,
}

struct Request {
    command: Command,
    cancel: CancellationToken,
}

/// Single-client command handle with an independent worker and event stream.
pub struct Engine {
    commands: mpsc::Sender<Request>,
    shutdown: CancellationToken,
    browse_stop: CancellationToken,
    catalog_pages: [CancellationToken; 2],
    genre_stop: CancellationToken,
    title_search: Option<(u64, CancellationToken)>,
    catalog_stop: CancellationToken,
    download_source_request: Option<DownloadSourceRequest>,
    movie_prefetch_stop: CancellationToken,
    source_stop: CancellationToken,
    playback_stop: CancellationToken,
    next_episode_stop: CancellationToken,
    save_stop: CancellationToken,
    thread: Option<thread::JoinHandle<()>>,
}

struct DownloadSourceRequest {
    request: u64,
    discovery: CancellationToken,
    preparation: CancellationToken,
}

impl Engine {
    /// Starts using the platform's application directories.
    ///
    /// Startup I/O failures arrive as events followed by stream closure, without
    /// a `Ready` event. The returned error only covers failure to spawn the worker.
    pub fn start() -> std::io::Result<(Self, UnboundedReceiver<Event>)> {
        Self::start_with(None, false)
    }

    /// Starts the engine using validated, user-selected application roots.
    pub fn start_with_directories(
        directories: EngineDirectories,
    ) -> std::io::Result<(Self, UnboundedReceiver<Event>)> {
        let paths = AppPaths::from_roots(
            directories.data_directory,
            directories.config_directory,
            directories.cache_directory,
        )
        .map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Недопустимые пользовательские каталоги.",
            )
        })?;
        Self::start_with(Some(paths), false)
    }

    fn start_with(
        paths: Option<AppPaths>,
        headless: bool,
    ) -> std::io::Result<(Self, UnboundedReceiver<Event>)> {
        Self::start_with_network(paths, headless, None)
    }

    fn start_with_network(
        paths: Option<AppPaths>,
        headless: bool,
        network: Option<kadr_torrent::engine::EngineOptions>,
    ) -> std::io::Result<(Self, UnboundedReceiver<Event>)> {
        let (commands, receiver) = mpsc::channel(32);
        let (events, output) = unbounded();
        let shutdown = CancellationToken::new();
        let worker_shutdown = shutdown.clone();
        let thread = thread::Builder::new()
            .name("kadr-media".into())
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build();
                match runtime {
                    Ok(runtime) => runtime.block_on(worker::run(
                        receiver,
                        events,
                        worker_shutdown,
                        paths,
                        headless,
                        network,
                    )),
                    Err(_) => {
                        let _ = events.unbounded_send(Event::Status(
                            Level::Error,
                            "Не удалось запустить медиаядро.".into(),
                        ));
                    }
                }
            })?;
        let catalog_stop = shutdown.child_token();
        Ok((
            Self {
                commands,
                browse_stop: shutdown.child_token(),
                catalog_pages: std::array::from_fn(|_| shutdown.child_token()),
                genre_stop: shutdown.child_token(),
                title_search: None,
                movie_prefetch_stop: catalog_stop.child_token(),
                catalog_stop,
                download_source_request: None,
                source_stop: shutdown.child_token(),
                playback_stop: shutdown.child_token(),
                next_episode_stop: shutdown.child_token(),
                save_stop: shutdown.child_token(),
                shutdown,
                thread: Some(thread),
            },
            output,
        ))
    }

    /// Tries to enqueue a command without blocking the caller.
    ///
    /// Returns false if the queue is full or the worker has stopped. Cancellation
    /// of superseded work happens immediately, even if the queue rejects a command.
    pub fn dispatch(&mut self, command: Command) -> bool {
        // Cancellation bypasses the queue: a pending metadata/IPC operation
        // cannot prevent Stop, a newer search, or application shutdown.
        if matches!(
            &command,
            Command::OpenMedia(_)
                | Command::OpenMediaDetails { .. }
                | Command::OpenLibrary(_)
                | Command::OpenDesktopLibrary(_)
                | Command::OpenCollection(_)
                | Command::OpenNextEpisode(_)
                | Command::PlayDownload { .. }
                | Command::LaunchPlayback {
                    input: PlaybackInput::Download(_),
                    ..
                }
                | Command::PrepareLibraryPlayback(_)
                | Command::PlayNextEpisode(_)
                | Command::ImportSource(_)
                | Command::UnlinkMedia
                | Command::Cancel
        ) && let Some(previous) = self.download_source_request.take()
        {
            previous.discovery.cancel();
        }
        let cancel = match &command {
            Command::FindDownloadSources { request, .. } => {
                if let Some(previous) = self.download_source_request.take() {
                    previous.discovery.cancel();
                }
                let discovery = self.shutdown.child_token();
                self.download_source_request = Some(DownloadSourceRequest {
                    request: *request,
                    preparation: discovery.child_token(),
                    discovery: discovery.clone(),
                });
                discovery
            }
            Command::CancelDownloadSources { request } => {
                if self
                    .download_source_request
                    .as_ref()
                    .is_some_and(|current| current.request == *request)
                    && let Some(current) = self.download_source_request.take()
                {
                    current.discovery.cancel();
                }
                self.shutdown.child_token()
            }
            Command::PrepareDownload { request, .. } => {
                if let Some(current) = self
                    .download_source_request
                    .as_mut()
                    .filter(|current| current.request == *request)
                {
                    current.preparation.cancel();
                    current.preparation = current.discovery.child_token();
                    current.preparation.clone()
                } else {
                    self.shutdown.child_token()
                }
            }
            Command::ConfirmDownload { .. } => self.shutdown.child_token(),
            Command::PrefetchMovieSources(_) => {
                if self.catalog_stop.is_cancelled() {
                    self.catalog_stop = self.shutdown.child_token();
                }
                if self.movie_prefetch_stop.is_cancelled() {
                    self.movie_prefetch_stop = self.catalog_stop.child_token();
                }
                self.movie_prefetch_stop.clone()
            }
            Command::CancelMoviePrefetch => {
                self.movie_prefetch_stop.cancel();
                self.shutdown.child_token()
            }
            Command::Browse => {
                self.browse_stop.cancel();
                self.browse_stop = self.shutdown.child_token();
                self.browse_stop.clone()
            }
            Command::CatalogPage { query, .. } => {
                let stop =
                    &mut self.catalog_pages[usize::from(query.kind == catalog::MediaKind::Series)];
                stop.cancel();
                *stop = self.shutdown.child_token();
                stop.clone()
            }
            Command::CatalogGenres(_) => {
                if self.genre_stop.is_cancelled() {
                    self.genre_stop = self.shutdown.child_token();
                }
                self.genre_stop.child_token()
            }
            Command::SearchTitles { request, .. } => {
                if let Some((_, previous)) = self.title_search.take() {
                    previous.cancel();
                }
                let cancel = self.shutdown.child_token();
                self.title_search = Some((*request, cancel.clone()));
                cancel
            }
            Command::CancelTitleSearch { request } => {
                if self
                    .title_search
                    .as_ref()
                    .is_some_and(|(id, _)| id == request)
                    && let Some((_, cancel)) = self.title_search.take()
                {
                    cancel.cancel();
                }
                return !self.commands.is_closed();
            }
            Command::FindSources | Command::FindPopcornSources { .. } | Command::DiscoverOnOpen => {
                // The worker coalesces repeated clicks for the current target.
                self.source_stop.cancel();
                if self.catalog_stop.is_cancelled() {
                    self.catalog_stop = self.shutdown.child_token();
                }
                self.catalog_stop.clone()
            }
            Command::SelectEpisode(_, _) | Command::AssignEpisode(_, _) => {
                // A synchronous target change invalidates previous IO. It
                // must itself survive the immediately following Find/Select:
                // that command relies on the target already queued before it.
                self.catalog_stop.cancel();
                self.source_stop.cancel();
                self.shutdown.child_token()
            }
            Command::Search(_)
            | Command::OpenMedia(_)
            | Command::OpenMediaDetails { .. }
            | Command::RetrySources => {
                if !matches!(&command, Command::Search(_)) {
                    self.source_stop.cancel();
                }
                self.catalog_stop.cancel();
                self.catalog_stop = self.shutdown.child_token();
                self.catalog_stop.clone()
            }
            Command::CancelSearch => {
                self.catalog_stop.cancel();
                self.shutdown.child_token()
            }
            Command::SelectSource(_)
            | Command::ImportSource(_)
            | Command::ChooseSource(_)
            | Command::OpenLibrary(_)
            | Command::OpenDesktopLibrary(_)
            | Command::OpenCollection(_)
            | Command::OpenNextEpisode(_)
            | Command::SignInRuTracker { .. }
            | Command::ForgetRuTracker
            | Command::UnlinkMedia => {
                self.catalog_stop.cancel();
                self.source_stop.cancel();
                self.source_stop = self.shutdown.child_token();
                self.source_stop.clone()
            }
            Command::Play { .. }
            | Command::RetryEmbedded(_)
            | Command::PlayWithPreferences { .. }
            | Command::PlayWithOverrides { .. }
            | Command::LaunchPlayback { .. }
            | Command::WatchRelease(_)
            | Command::WatchRecommended { .. }
            | Command::WatchRecommendedWithOverrides { .. }
            | Command::WatchSource { .. }
            | Command::WatchSourceWithOverrides { .. }
            | Command::PlayDownload { .. }
            | Command::PrepareLibraryPlayback(_) => {
                if matches!(
                    &command,
                    Command::PrepareLibraryPlayback(_)
                        | Command::PlayDownload { .. }
                        | Command::LaunchPlayback {
                            input: PlaybackInput::Download(_),
                            ..
                        }
                ) {
                    self.catalog_stop.cancel();
                    self.source_stop.cancel();
                }
                self.playback_stop.cancel();
                self.next_episode_stop.cancel();
                self.playback_stop = self.shutdown.child_token();
                self.playback_stop.clone()
            }
            Command::PlayNextEpisode(_) => {
                if self.next_episode_stop.is_cancelled() {
                    self.next_episode_stop = self.shutdown.child_token();
                }
                self.next_episode_stop.clone()
            }
            Command::OpenIn(_) | Command::OpenInAuto => {
                if self.playback_stop.is_cancelled() {
                    self.playback_stop = self.shutdown.child_token();
                }
                self.playback_stop.clone()
            }
            Command::SaveTo(_) => {
                self.save_stop.cancel();
                self.save_stop = self.shutdown.child_token();
                self.save_stop.clone()
            }
            Command::Stop => {
                self.catalog_stop.cancel();
                self.source_stop.cancel();
                self.playback_stop.cancel();
                self.next_episode_stop.cancel();
                self.save_stop.cancel();
                self.shutdown.child_token()
            }
            Command::Cancel => {
                self.catalog_stop.cancel();
                self.source_stop.cancel();
                self.save_stop.cancel();
                self.shutdown.child_token()
            }
            Command::CancelSources => {
                self.catalog_stop.cancel();
                self.source_stop.cancel();
                self.shutdown.child_token()
            }
            Command::SetSourcePreferences(_) => {
                self.catalog_stop.cancel();
                self.source_stop.cancel();
                self.shutdown.child_token()
            }
            _ => self.shutdown.child_token(),
        };
        self.commands.try_send(Request { command, cancel }).is_ok()
    }

    /// Requests shutdown without blocking; use `join` to wait for completion.
    pub fn cancel(&self) {
        self.shutdown.cancel();
    }

    /// Cancels outstanding work and waits for owned resources to stop.
    pub fn join(&mut self) -> bool {
        self.cancel();
        self.thread
            .take()
            .is_none_or(|thread| thread.join().is_ok())
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.cancel();
    }
}

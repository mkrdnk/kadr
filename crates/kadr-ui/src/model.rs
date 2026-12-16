//! Display-only state. Playback URLs and credentials belong to the controller.
//! Metadata, public image URLs and user-configured cache paths are display data.

use std::{borrow::Cow, path::PathBuf};

use crate::Language;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Section {
    #[default]
    Home,
    Movies,
    Shows,
    Search,
    Library,
    Watchlist,
    History,
    Sources,
    Transfers,
}

impl Section {
    pub const ALL: [Self; 9] = [
        Self::Home,
        Self::Movies,
        Self::Shows,
        Self::Search,
        Self::Library,
        Self::Watchlist,
        Self::History,
        Self::Sources,
        Self::Transfers,
    ];

    pub fn title(self, language: Language) -> &'static str {
        match self {
            Self::Home => language.text("Главная", "Home"),
            Self::Movies => language.text("Фильмы", "Movies"),
            Self::Shows => language.text("Сериалы", "TV Shows"),
            Self::Search => language.text("Результаты поиска", "Search results"),
            Self::Library => language.text("Моя библиотека", "My Library"),
            Self::Watchlist => language.text("Смотреть позже", "Watchlist"),
            Self::History => language.text("История", "History"),
            Self::Sources => language.text("Источники", "Sources"),
            Self::Transfers => language.text("Загрузки", "Downloads"),
        }
    }

    pub(crate) fn index(self) -> usize {
        self as usize
    }

    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Home => "nav-home",
            Self::Movies => "nav-movies",
            Self::Shows => "nav-shows",
            Self::Search => "nav-search",
            Self::Library => "nav-library",
            Self::Watchlist => "nav-watchlist",
            Self::History => "nav-history",
            Self::Sources => "nav-sources",
            Self::Transfers => "nav-transfers",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PlayerChoice {
    Auto,
    #[default]
    Mpv,
    Kadr,
    Vlc,
}

impl PlayerChoice {
    pub const ALL: [Self; 4] = [Self::Auto, Self::Kadr, Self::Mpv, Self::Vlc];
    pub const PLAYERS: [Self; 3] = [Self::Kadr, Self::Mpv, Self::Vlc];

    pub(super) fn available(self, external: [bool; 2]) -> bool {
        match self {
            Self::Auto | Self::Kadr => true,
            Self::Mpv => external[0],
            Self::Vlc => external[1],
        }
    }

    pub(super) fn unavailable_label(self, language: Language) -> String {
        crate::localized_format!(
            language,
            "{} недоступен. Проверьте установку.",
            "{} is unavailable. Check that it’s installed.",
            self.playback_label(language)
        )
    }

    pub fn playback_label(self, language: Language) -> &'static str {
        match self {
            Self::Auto => language.text("Спрашивать каждый раз", "Ask every time"),
            Self::Kadr => language.text("Встроенный плеер", "Built-in player"),
            Self::Mpv => "mpv",
            Self::Vlc => "VLC",
        }
    }

    pub fn label(self, language: Language) -> &'static str {
        match self {
            Self::Auto => language.text("Авто", "Auto"),
            Self::Kadr => "Kadr",
            Self::Mpv => "mpv",
            Self::Vlc => "vlc",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SourceKind {
    #[default]
    Http,
    Magnet,
    TorrentFile,
    LocalFile,
}

impl SourceKind {
    pub fn is_torrent(self) -> bool {
        matches!(self, Self::Magnet | Self::TorrentFile)
    }

    pub fn label(self, language: Language) -> &'static str {
        match self {
            Self::Http => "HTTP(S)",
            Self::Magnet => "Magnet",
            Self::TorrentFile => ".torrent",
            Self::LocalFile => language.text("Локальное видео", "Local video"),
        }
    }
}

/// Only a controller-sanitized display name, never a URL, token or full path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourcePreview {
    pub kind: SourceKind,
    pub title: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusLevel {
    Info,
    Warning,
    Error,
}

/// Display copy that can follow a language change after it has been published.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UiText {
    Plain(String),
    Localized {
        russian: Cow<'static, str>,
        english: Cow<'static, str>,
    },
}

impl UiText {
    pub const fn localized(russian: &'static str, english: &'static str) -> Self {
        Self::Localized {
            russian: Cow::Borrowed(russian),
            english: Cow::Borrowed(english),
        }
    }

    pub fn localized_owned(russian: String, english: String) -> Self {
        Self::Localized {
            russian: Cow::Owned(russian),
            english: Cow::Owned(english),
        }
    }

    pub fn as_str(&self, language: Language) -> &str {
        match self {
            Self::Plain(message) => message,
            Self::Localized { russian, english } => language.text(russian, english),
        }
    }
}

impl Default for UiText {
    fn default() -> Self {
        Self::Plain(String::new())
    }
}

impl From<String> for UiText {
    fn from(message: String) -> Self {
        Self::Plain(message)
    }
}

impl From<&str> for UiText {
    fn from(message: &str) -> Self {
        Self::Plain(message.to_owned())
    }
}

/// Human-readable, privacy-safe feedback supplied by the controller.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UiStatus {
    pub level: StatusLevel,
    pub message: UiText,
}

impl UiStatus {
    pub fn info(message: impl Into<UiText>) -> Self {
        Self {
            level: StatusLevel::Info,
            message: message.into(),
        }
    }

    pub fn warning(message: impl Into<UiText>) -> Self {
        Self {
            level: StatusLevel::Warning,
            message: message.into(),
        }
    }

    pub fn error(message: impl Into<UiText>) -> Self {
        Self {
            level: StatusLevel::Error,
            message: message.into(),
        }
    }
}

/// States are explicit; an unavailable integration is not an empty result.
/// Messages must be safe for display, not raw errors from a URL/file API.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SectionState {
    Unavailable(UiText),
    Loading(UiText),
    Empty(UiText),
    Error(UiText),
}

impl SectionState {
    pub(crate) fn heading(&self, language: Language) -> &'static str {
        match self {
            Self::Unavailable(_) => language.text("Пока недоступно", "Unavailable"),
            Self::Loading(_) => language.text("Выполняется…", "Working…"),
            Self::Empty(_) => language.text("Здесь пока пусто", "Nothing here yet"),
            Self::Error(_) => language.text(
                "Не удалось выполнить действие",
                "Couldn’t complete the action",
            ),
        }
    }

    pub(crate) fn message(&self, language: Language) -> &str {
        match self {
            Self::Unavailable(message)
            | Self::Loading(message)
            | Self::Empty(message)
            | Self::Error(message) => message.as_str(language),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UiEvent {
    Rate {
        id: String,
        score: u8,
    },
    DismissRecommendation(String),
    CardMark {
        media: Box<MediaCard>,
        watchlist: bool,
        value: bool,
    },
    HistoryPage(u32),
    DeletePlay(String, i64),
    Mark {
        id: String,
        episodes: Option<Vec<(u16, u16)>>,
        value: bool,
    },
    Player {
        id: u64,
        action: crate::PlayerAction,
    },
    OpenInKadrFromAuto,
    RetryPlayer(u64),
    SetPlayerScale(u8),
    PasteSource,
    OpenTorrent,
    AddImportedTorrent(String),
    DownloadImportedTorrent,
    Play,
    PlayFromStart,
    Stop,
    OpenSettings(Option<crate::settings_window::SettingsSection>),
    SetSidebarCollapsed(bool),
    Retry(Section),
    Cancel(Section),
    /// Stop quiet card warming without discarding an explicit source choice.
    CancelMoviePrefetch,
    Search {
        request: u64,
        query: String,
    },
    CancelSearch {
        request: u64,
    },
    Browse,
    CatalogPage(crate::CatalogRequest),
    CatalogGenres(MediaKind),
    OpenMedia(String),
    /// Open the download-owned metadata snapshot by its Trakt media ID.
    /// Complete through the normal detail setters without requesting Trakt.
    OpenDownloadedMedia(String),
    /// Manage a pending job or interact with a verified local copy.
    Download(crate::DownloadAction),
    /// Explicit discovery for a card and the exact targets requested by the user.
    FindDownloadSources {
        request: u64,
        media_id: String,
        selection: DownloadSelection,
    },
    CancelDownloadSources {
        request: u64,
    },
    PrepareDownload {
        request: u64,
        choices: Vec<usize>,
    },
    ConfirmDownload {
        request: u64,
        confirmation: u64,
    },
    /// Watch the current movie. The controller plays a ready explicit/saved
    /// choice normally, or resolves a recommendation for automatic playback.
    /// Unlike `FindSources`, this is a playback intent, not just discovery.
    WatchMovie,
    WatchDetail {
        resume: bool,
        preferences: PlaybackOptions,
    },
    FindSources,
    ChoosePlaybackRelease,
    ConfirmPlayback {
        source: PlaybackSource,
        player: PlayerChoice,
        remember: bool,
    },
    CancelPlaybackChoice,
    DiscoverSources,
    SelectEpisode {
        season: u16,
        number: u16,
    },
    ChooseSource(usize),
    ToggleFavorite,
    SetFavorite {
        id: String,
        favorite: bool,
    },
    OpenLibrary(String),
    OpenCollection(String),
    RemoveCollection(String),
    ResumeLibrary(String),
    OpenNextEpisode(String),
    PlayNextEpisode(String),
    SetResumeHidden {
        media_id: String,
        hidden: bool,
    },
    ChooseTorrentFile(usize),
    AssignEpisode {
        season: u16,
        number: u16,
    },
    Save,
    OpenIn(PlayerChoice),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlaybackSource {
    Pending,
    Prepared,
    Release(usize),
}

/// Transient choices for one title. Outer `None` inherits the configured value.
/// `Some(None)` chooses automatic quality or audio.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PlaybackOptions {
    pub preferred_resolution: Option<Option<String>>,
    pub preferred_language: Option<Option<String>>,
    pub subtitles_off: Option<bool>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MediaKind {
    #[default]
    Movie,
    Series,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EpisodeRow {
    pub season: u16,
    pub number: u16,
    pub title: String,
    pub runtime_minutes: Option<u32>,
    pub screenshot_url: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct DownloadEpisode {
    pub season: u16,
    pub number: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DownloadSelection {
    Film,
    Season { season: u16 },
    Episodes(Vec<DownloadEpisode>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DownloadSourceState<T> {
    Loading,
    Ready(T),
    Error(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DownloadSourceOptions {
    pub targets: Vec<DownloadSourceTarget>,
    pub common: Vec<SourceRow>,
    pub issues: Vec<DownloadSourceIssue>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DownloadSourceTarget {
    /// Films use `None`.
    pub episode: Option<DownloadEpisode>,
    pub sources: Vec<SourceRow>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DownloadSourceIssue {
    pub episode: Option<DownloadEpisode>,
    /// Controller-sanitized display message.
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DownloadSourceReview {
    pub confirmation: u64,
    /// Only these targets can be enqueued.
    pub ready: Vec<Option<DownloadEpisode>>,
    pub replacements: Vec<Option<DownloadEpisode>>,
    pub issues: Vec<DownloadSourceIssue>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NextEpisode {
    pub id: String,
    pub season: u16,
    pub number: u16,
    pub state: NextEpisodeState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NextEpisodeState {
    Available,
    Preparing,
    Ready,
}

/// Locally saved title artwork validated by the controller.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LocalArtwork {
    pub poster: Option<PathBuf>,
    pub backdrop: Option<PathBuf>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MediaCard {
    pub id: String,
    pub title: String,
    pub original_title: Option<String>,
    pub year: Option<u16>,
    pub description: Option<String>,
    /// Public metadata URL only, never a playback or authenticated URL.
    pub poster_url: Option<String>,
    /// Public wide metadata image supplied by the controller; falls back to the poster.
    pub backdrop_url: Option<String>,
    /// Provider rating on a ten-point scale, in tenths (87 represents 8.7).
    pub rating_tenths: Option<u8>,
    pub aired_episodes: Option<u32>,
    pub external_ratings: Vec<crate::DetailRating>,
    pub runtime_minutes: Option<u32>,
    pub genres: Vec<String>,
    pub certification: Option<String>,
    pub kind: MediaKind,
    pub episodes: Vec<EpisodeRow>,
    pub attribution: UiText,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SourceRow {
    pub index: usize,
    /// Resolver recommendation only; never implies selection or starts playback.
    pub recommended: bool,
    /// Plausible release for explicit selection only.
    pub possible_match: bool,
    pub title: String,
    pub kind: SourceKind,
    pub quality: Option<String>,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub language: Option<String>,
    /// Search metadata, not verified against the video file.
    pub resolution: Option<u16>,
    pub languages: Vec<String>,
    pub origin: String,
    pub license: Option<String>,
    /// Controller-provided size in bytes; absence is not a zero-size download.
    pub size: Option<u64>,
    pub seeds: Option<u32>,
    pub peers: Option<u32>,
    /// Tracker metadata is unverified, including quality and rights claims.
    pub rutracker: bool,
}

/// Controller-sanitized provider feedback, never raw URLs or credentials.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SourceDiscovery {
    pub pending: usize,
    pub succeeded: usize,
    pub failures: Vec<String>,
    /// Non-error provider statuses, independent of failures and row count.
    pub notices: Vec<String>,
}

impl SourceDiscovery {
    pub(crate) fn heading(&self, has_rows: bool, language: Language) -> &'static str {
        match (
            self.pending > 0,
            has_rows,
            self.succeeded > 0,
            self.failures.is_empty(),
        ) {
            (true, false, _, _) => language.text("Поиск источников…", "Finding sources…"),
            (true, true, _, _) => language.text(
                "Источники найдены · поиск продолжается",
                "Sources found · still searching",
            ),
            (false, _, false, false) => language.text(
                "Все провайдеры завершились с ошибкой",
                "All providers failed",
            ),
            (false, true, _, false) => {
                language.text("Поиск завершён частично", "Search completed with errors")
            }
            (false, true, _, true) => language.text("Поиск завершён", "Search complete"),
            (false, false, _, _) => language.text("Источники не найдены", "No sources found"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TorrentFileRow {
    pub index: usize,
    pub name: String,
    pub size: u64,
    pub season: Option<u16>,
    pub episode: Option<u16>,
    pub ambiguous: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LibraryRow {
    pub id: String,
    pub media_id: String,
    pub episode: Option<(u16, u16)>,
    pub title: String,
    pub poster_url: Option<String>,
    pub details: UiText,
    pub favorite: bool,
    /// Actual successful source open, independently of player telemetry.
    pub opened_at: Option<i64>,
    pub completed: bool,
    /// Measured playback position and duration in seconds, not byte progress.
    pub position: Option<u64>,
    pub duration: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResumeRow {
    pub id: String,
    pub media_id: String,
    pub episode: Option<(u16, u16)>,
    pub title: String,
    pub poster_url: Option<String>,
    pub action: ResumeAction,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResumeAction {
    Continue {
        position: u64,
        duration: Option<u64>,
    },
    NextEpisode,
}

impl ResumeRow {
    pub(super) fn is_trakt_title(&self) -> bool {
        self.media_id.starts_with("trakt:movie:") || self.media_id.starts_with("trakt:show:")
    }

    pub(super) fn kind(&self) -> MediaKind {
        if self.episode.is_some() {
            MediaKind::Series
        } else {
            MediaKind::Movie
        }
    }

    pub(super) fn card(&self) -> MediaCard {
        MediaCard {
            id: self.media_id.clone(),
            title: self.title.clone(),
            poster_url: self.poster_url.clone(),
            kind: self.kind(),
            original_title: None,
            year: None,
            description: None,
            backdrop_url: None,
            rating_tenths: None,
            aired_episodes: None,
            external_ratings: Vec::new(),
            runtime_minutes: None,
            genres: Vec::new(),
            certification: None,
            episodes: Vec::new(),
            attribution: UiText::default(),
        }
    }

    pub(crate) fn open_event(&self) -> UiEvent {
        match self.action {
            ResumeAction::Continue { .. } => UiEvent::ResumeLibrary(self.id.clone()),
            ResumeAction::NextEpisode => UiEvent::OpenNextEpisode(self.id.clone()),
        }
    }
}

impl LibraryRow {
    pub fn has_history(&self) -> bool {
        self.opened_at.is_some()
    }

    pub fn can_resume(&self) -> bool {
        !self.completed
            && self.position.is_some_and(|position| {
                position > 0 && self.duration.is_none_or(|duration| position < duration)
            })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TransferView {
    pub stage: String,
    pub viewing: bool,
    pub torrent: Option<TorrentTransferView>,
    pub done: Option<u64>,
    pub total: Option<u64>,
    pub buffered: Option<u64>,
    /// Display-safe export status, including completion or failure feedback.
    pub saving: String,
    /// Present while a save is in progress, including after the player closes.
    pub export: Option<ExportProgress>,
}

impl TransferView {
    pub fn remaining(&self) -> Option<u64> {
        self.torrent.as_ref()?;
        self.total
            .zip(self.done)
            .map(|(total, done)| total.saturating_sub(done))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExportProgress {
    pub written_bytes: u64,
    pub total_bytes: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TorrentTransferView {
    pub indexed_seeds: Option<u32>,
    pub download_bps: Option<u64>,
    pub upload_bps: Option<u64>,
    pub peers: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RateLimit {
    Paused,
    Unlimited,
    Bps(u64),
}

pub(crate) struct ShellModel {
    pub(crate) embedded: bool,
    pub section: Section,
    pub states: [SectionState; Section::ALL.len()],
    pub default_player: PlayerChoice,
    pub source: Option<SourcePreview>,
    pub playback_available: bool,
    pub playback_active: bool,
    pub next_episode: Option<NextEpisode>,
    pub preparing: bool,
    pub session_stopping: bool,
    pub status: UiStatus,
    pub watched: std::collections::HashMap<String, std::collections::HashSet<Option<(u16, u16)>>>,
    pub watchlist: Vec<MediaCard>,
    pub related: Vec<MediaCard>,
    pub cast: Vec<String>,
    pub ratings: std::collections::HashMap<String, u8>,
    pub dismissed: std::collections::HashSet<String>,
    pub hidden_titles: std::collections::HashSet<String>,
    pub trakt_connected: bool,
    pub recommendations: Vec<MediaCard>,
    pub airing_id: String,
    pub aired: Option<std::collections::HashSet<(u16, u16)>>,
    pub upcoming: Vec<(MediaCard, u16, u16)>,
    pub movies: Vec<MediaCard>,
    pub shows: Vec<MediaCard>,
    pub browse_state: SectionState,
    pub media: Option<MediaCard>,
    pub sources: Vec<SourceRow>,
    pub source_discovery: Option<SourceDiscovery>,
    pub source_discovery_starting: bool,
    pub movie_watch_pending: bool,
    pub files: Vec<TorrentFileRow>,
    pub history: Vec<LibraryRow>,
    pub history_page: u32,
    pub history_more: bool,
    pub library: Vec<LibraryRow>,
    pub collection: Vec<LibraryRow>,
    pub manual_torrent: bool,
    pub resume: Vec<ResumeRow>,
    pub resume_undo: Option<(String, String)>,
    pub transfer: Option<TransferView>,
    pub downloads: Option<crate::DownloadsView>,
    pub selected_episode: Option<(u16, u16)>,
    pub selected_file: Option<usize>,
    pub media_favorite: bool,
}

impl Default for ShellModel {
    fn default() -> Self {
        Self {
            section: Section::Home,
            states: Section::ALL.map(|section| {
                SectionState::Empty(match section {
                    Section::Search => UiText::localized(
                        "Введите название фильма или сериала.",
                        "Enter the name of a movie or TV show.",
                    ),
                    Section::Library => {
                        UiText::localized("Библиотека пока пуста.", "Your library is empty.")
                    }
                    Section::Watchlist => {
                        UiText::localized("Список пока пуст.", "Your watchlist is empty.")
                    }
                    Section::History => {
                        UiText::localized("История пока пуста.", "Your history is empty.")
                    }
                    Section::Sources => UiText::localized(
                        "Вставьте HTTP(S)- или magnet-ссылку либо откройте файл .torrent.",
                        "Paste an HTTP(S) or magnet link, or open a .torrent file.",
                    ),
                    Section::Transfers => UiText::localized(
                        "Загружайте фильмы и эпизоды из карточек, чтобы смотреть без сети.",
                        "Download movies and episodes from their title pages to watch offline.",
                    ),
                    _ => crate::CATALOG_NOT_LOADED,
                })
            }),
            embedded: false,
            default_player: PlayerChoice::Mpv,
            source: None,
            playback_available: false,
            playback_active: false,
            next_episode: None,
            preparing: false,
            session_stopping: false,
            status: UiStatus::info(UiText::localized(
                "Откройте источник или найдите фильм в каталоге.",
                "Open a source or find a movie in the catalog.",
            )),
            watched: Default::default(),
            watchlist: vec![],
            related: vec![],
            cast: vec![],
            ratings: Default::default(),
            dismissed: Default::default(),
            hidden_titles: Default::default(),
            trakt_connected: false,
            recommendations: vec![],
            airing_id: String::new(),
            aired: None,
            upcoming: vec![],
            movies: Vec::new(),
            shows: Vec::new(),
            browse_state: SectionState::Empty(crate::CATALOG_NOT_LOADED),
            media: None,
            sources: Vec::new(),
            source_discovery: None,
            source_discovery_starting: false,
            movie_watch_pending: false,
            files: Vec::new(),
            history: vec![],
            history_page: 0,
            history_more: false,
            library: Vec::new(),
            collection: Vec::new(),
            manual_torrent: false,
            resume: Vec::new(),
            resume_undo: None,
            transfer: None,
            downloads: None,
            selected_episode: None,
            selected_file: None,
            media_favorite: false,
        }
    }
}

impl ShellModel {
    pub(crate) fn can_open_resume(&self) -> bool {
        (!self.playback_active || self.embedded) && !self.preparing
    }

    pub(crate) fn can_add_imported_torrent(&self) -> bool {
        self.manual_torrent && self.can_open_resume() && !self.movie_watch_pending
    }

    pub fn can_play(&self) -> bool {
        self.playback_available
            && self.source.is_some()
            && !self.movie_watch_pending
            && (!self.playback_active || self.embedded)
            && !self.preparing
            && (self.discovering()
                || !matches!(
                    self.states[Section::Sources.index()],
                    SectionState::Loading(_)
                ))
    }

    pub(crate) fn discovering(&self) -> bool {
        self.source_discovery_starting || self.source_discovery.is_some()
    }

    pub(super) fn session_visible(&self) -> bool {
        self.preparing
            || self.export_active()
            || (self.playback_active
                && self
                    .transfer
                    .as_ref()
                    .is_none_or(|transfer| transfer.viewing))
    }

    pub(super) fn export_active(&self) -> bool {
        self.transfer
            .as_ref()
            .is_some_and(|transfer| transfer.export.is_some())
    }

    pub(super) fn can_play_next_episode(&self, id: &str) -> bool {
        !self.preparing
            && !self.session_stopping
            && !self.export_active()
            && self.next_episode.as_ref().is_some_and(|episode| {
                episode.id == id
                    && if self.embedded {
                        episode.state == NextEpisodeState::Ready
                    } else {
                        !self.playback_active
                    }
            })
    }

    pub(super) fn can_drop(&self, id: &str) -> bool {
        !self.hidden_titles.contains(id)
            && (self.resume.iter().any(|r| r.media_id == id)
                || self.upcoming.iter().any(|(m, _, _)| m.id == id)
                || self
                    .watched
                    .get(id)
                    .is_some_and(|entries| entries.iter().any(Option::is_some)))
    }

    pub(super) fn media_title(&self, id: &str) -> Option<&str> {
        self.movies
            .iter()
            .chain(&self.shows)
            .chain(&self.watchlist)
            .chain(&self.related)
            .chain(&self.recommendations)
            .chain(self.upcoming.iter().map(|r| &r.0))
            .chain(&self.media)
            .find(|media| media.id == id)
            .map(|media| media.title.as_str())
            .or_else(|| {
                self.resume
                    .iter()
                    .find(|row| row.media_id == id && row.is_trakt_title())
                    .map(|row| row.title.as_str())
            })
    }

    pub(super) fn can_open_media(&self, id: &str, in_catalog: impl FnOnce() -> bool) -> bool {
        (!self.playback_active || self.embedded)
            && !self.preparing
            && (self.media_title(id).is_some() || in_catalog())
    }

    pub(super) fn can_assign_episode(&self) -> bool {
        self.selected_file.is_some()
            && (!self.playback_active || self.embedded)
            && !self.preparing
            && !self.movie_watch_pending
    }

    /// Check again when handling a click/key event, not only when rendering.
    pub fn accepts(&self, event: &UiEvent) -> bool {
        match event {
            UiEvent::Play | UiEvent::PlayFromStart => self.can_play(),
            UiEvent::PlayNextEpisode(id) => self.can_play_next_episode(id),
            UiEvent::Stop => (self.session_visible() || self.embedded) && !self.session_stopping,
            UiEvent::PasteSource | UiEvent::OpenTorrent => {
                (!self.playback_active || self.embedded)
                    && !self.preparing
                    && !self.movie_watch_pending
                    && (self.discovering()
                        || !matches!(
                            self.states[Section::Sources.index()],
                            SectionState::Loading(_)
                        ))
            }
            UiEvent::AddImportedTorrent(_) => self.can_add_imported_torrent(),
            UiEvent::DownloadImportedTorrent => self.manual_torrent && self.can_play(),
            UiEvent::Retry(Section::Sources) if self.media.is_some() => {
                self.accepts(&UiEvent::PasteSource)
            }
            UiEvent::Retry(section) => {
                matches!(self.states[section.index()], SectionState::Error(_))
            }
            UiEvent::Cancel(section) => {
                *section == Section::Sources
                    || matches!(self.states[section.index()], SectionState::Loading(_))
            }
            UiEvent::ChooseSource(index) => {
                self.sources.iter().any(|row| row.index == *index)
                    && self.accepts(&UiEvent::PasteSource)
            }
            UiEvent::ChooseTorrentFile(index) => {
                self.files.iter().any(|row| row.index == *index)
                    && (!self.playback_active || self.embedded)
                    && !self.preparing
                    && !self.movie_watch_pending
            }
            UiEvent::AssignEpisode { .. } => self.can_assign_episode(),
            UiEvent::WatchMovie => {
                self.media
                    .as_ref()
                    .is_some_and(|media| media.kind == MediaKind::Movie)
                    && self.accepts(&UiEvent::PasteSource)
            }
            UiEvent::WatchDetail { .. } => self.accepts(&UiEvent::FindSources),
            UiEvent::FindSources | UiEvent::ChoosePlaybackRelease | UiEvent::DiscoverSources => {
                self.media.as_ref().is_some_and(|media| {
                    media.kind == MediaKind::Movie || self.selected_episode.is_some()
                }) && self.accepts(&UiEvent::PasteSource)
            }
            UiEvent::ToggleFavorite => self.media.is_some(),
            UiEvent::SelectEpisode { season, number } => {
                (!self.playback_active || self.embedded)
                    && !self.preparing
                    && self.media.as_ref().is_some_and(|media| {
                        media
                            .episodes
                            .iter()
                            .any(|episode| episode.season == *season && episode.number == *number)
                    })
            }
            UiEvent::OpenMedia(id) => self.can_open_media(id, || false),
            UiEvent::OpenDownloadedMedia(id) => {
                self.can_open_resume()
                    && self
                        .downloads
                        .as_ref()
                        .and_then(|view| view.title(id))
                        .is_some()
            }
            UiEvent::Download(action) => {
                matches!(action, crate::DownloadAction::Refresh)
                    || self.downloads.as_ref().is_some_and(|view| {
                        view.accepts(action, self.can_open_resume() && !self.export_active())
                    })
            }
            UiEvent::Browse => !matches!(self.browse_state, SectionState::Loading(_)),
            UiEvent::OpenLibrary(id) => {
                self.can_open_resume()
                    && self
                        .library
                        .iter()
                        .chain(&self.history)
                        .any(|row| row.id == *id)
            }
            UiEvent::OpenCollection(id) => {
                self.can_open_resume() && self.collection.iter().any(|row| row.id == *id)
            }
            UiEvent::RemoveCollection(id) => self.collection.iter().any(|row| row.id == *id),
            UiEvent::ResumeLibrary(id) | UiEvent::OpenNextEpisode(id) => {
                let next = matches!(event, UiEvent::OpenNextEpisode(_));
                self.can_open_resume()
                    && self.resume.iter().any(|row| {
                        row.id == *id && (row.action == ResumeAction::NextEpisode) == next
                    })
            }
            UiEvent::SetResumeHidden { media_id, hidden } => {
                if *hidden {
                    self.can_drop(media_id)
                } else {
                    self.hidden_titles.contains(media_id)
                        || self
                            .resume_undo
                            .as_ref()
                            .is_some_and(|(id, _)| id == media_id)
                }
            }
            UiEvent::SetFavorite { id, .. } => {
                self.library
                    .iter()
                    .chain(&self.history)
                    .any(|row| row.id == *id)
                    || self.collection.iter().any(|row| row.id == *id)
            }
            UiEvent::OpenIn(_) => {
                self.source.is_some()
                    && self.session_visible()
                    && !self.preparing
                    && !self.session_stopping
            }
            UiEvent::Save => {
                self.accepts(&UiEvent::OpenIn(self.default_player)) && !self.export_active()
            }
            UiEvent::Search { query, .. } => !query.trim().is_empty(),
            _ => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_episode_intent_requires_the_offered_episode_after_playback() {
        let mut model = ShellModel {
            playback_active: true,
            ..ShellModel::default()
        };
        let event = UiEvent::PlayNextEpisode("exact".into());
        assert!(!model.accepts(&event));
        for state in [
            NextEpisodeState::Available,
            NextEpisodeState::Preparing,
            NextEpisodeState::Ready,
        ] {
            model.next_episode = Some(NextEpisode {
                id: "exact".into(),
                season: 2,
                number: 1,
                state,
            });
            assert!(!model.accepts(&event));
            model.playback_active = false;
            assert!(model.accepts(&event));
            model.playback_active = true;
        }
        model.playback_active = false;
        assert!(!model.accepts(&UiEvent::PlayNextEpisode("stale".into())));
        assert!(!model.accepts(&UiEvent::OpenNextEpisode("exact".into())));
        model.preparing = true;
        assert!(!model.accepts(&event));
        model.preparing = false;
        model.session_stopping = true;
        assert!(!model.accepts(&event));
        model.session_stopping = false;
        assert!(model.accepts(&event));
        model.next_episode = None;
        assert!(!model.accepts(&event));
    }

    fn media(kind: MediaKind) -> MediaCard {
        MediaCard {
            id: "media".into(),
            title: "Title".into(),
            original_title: None,
            year: None,
            description: None,
            poster_url: None,
            backdrop_url: None,
            aired_episodes: None,
            rating_tenths: None,
            external_ratings: vec![],
            runtime_minutes: None,
            genres: vec![],
            certification: None,
            kind,
            episodes: vec![EpisodeRow {
                season: 1,
                number: 2,
                title: "Episode".into(),
                runtime_minutes: None,
                screenshot_url: None,
            }],
            attribution: UiText::default(),
        }
    }

    #[test]
    fn detail_watch_intent_allows_resolution_but_rejects_duplicate_playback() {
        let mut model = ShellModel::default();
        let watch = UiEvent::WatchDetail {
            resume: true,
            preferences: PlaybackOptions::default(),
        };
        assert!(!model.accepts(&UiEvent::WatchMovie));
        assert!(!model.accepts(&watch));
        model.media = Some(media(MediaKind::Movie));
        assert!(model.accepts(&watch));
        assert!(model.accepts(&UiEvent::WatchMovie));
        model.source = Some(SourcePreview {
            kind: SourceKind::Http,
            title: "Manual HTTP source".into(),
        });
        assert!(model.accepts(&watch));
        model.playback_available = true;
        assert!(model.accepts(&watch));
        assert!(model.accepts(&UiEvent::Play));
        assert!(model.accepts(&UiEvent::WatchMovie));
        for (active, preparing) in [(true, false), (false, true)] {
            model.playback_active = active;
            model.preparing = preparing;
            assert!(!model.accepts(&watch));
            assert!(!model.accepts(&UiEvent::Play));
            assert!(!model.accepts(&UiEvent::WatchMovie));
            assert!(!model.accepts(&UiEvent::FindSources));
        }
    }

    #[test]
    fn series_watch_requires_an_episode_even_with_a_prepared_source() {
        let mut model = ShellModel {
            media: Some(media(MediaKind::Series)),
            ..ShellModel::default()
        };
        let watch = UiEvent::WatchDetail {
            resume: false,
            preferences: PlaybackOptions::default(),
        };
        assert!(!model.accepts(&watch));
        assert!(!model.accepts(&UiEvent::WatchMovie));
        assert!(!model.accepts(&UiEvent::FindSources));
        assert!(model.accepts(&UiEvent::SelectEpisode {
            season: 1,
            number: 2
        }));
        model.source = Some(SourcePreview {
            kind: SourceKind::LocalFile,
            title: "Episode".into(),
        });
        model.playback_available = true;
        assert!(!model.accepts(&watch));
        model.selected_episode = Some((1, 2));
        assert!(model.accepts(&watch));
        assert!(model.accepts(&UiEvent::FindSources));
        assert!(model.can_play());
    }

    #[test]
    fn explicit_watch_cannot_be_superseded_even_by_nonblocking_discovery() {
        let mut model = ShellModel {
            media: Some(media(MediaKind::Movie)),
            movie_watch_pending: true,
            source_discovery_starting: true,
            selected_file: Some(4),
            files: vec![TorrentFileRow {
                index: 4,
                name: "Movie".into(),
                size: 42,
                season: None,
                episode: None,
                ambiguous: false,
            }],
            ..ShellModel::default()
        };
        model.states[Section::Sources.index()] = SectionState::Loading("Discovery".into());
        for event in [
            UiEvent::WatchMovie,
            UiEvent::FindSources,
            UiEvent::Retry(Section::Sources),
            UiEvent::PasteSource,
            UiEvent::OpenTorrent,
            UiEvent::ChooseTorrentFile(4),
            UiEvent::AssignEpisode {
                season: 1,
                number: 2,
            },
        ] {
            assert!(!model.accepts(&event), "{event:?}");
        }
        assert!(model.accepts(&UiEvent::Cancel(Section::Sources)));
        assert!(model.accepts(&UiEvent::OpenMedia("media".into())));
        assert!(model.accepts(&UiEvent::SelectEpisode {
            season: 1,
            number: 2,
        }));
        assert!(model.accepts(&UiEvent::ToggleFavorite));
        model.movie_watch_pending = false; // Fallback hands control to Sources.
        assert!(model.accepts(&UiEvent::FindSources));
        assert!(model.accepts(&UiEvent::PasteSource));
    }

    #[test]
    fn history_does_not_require_or_invent_resume_position() {
        let mut row = LibraryRow {
            id: "local:item".into(),
            media_id: "local:item".into(),
            episode: None,
            title: "Own video".into(),
            poster_url: None,
            details: UiText::default(),
            favorite: false,
            opened_at: Some(100),
            completed: false,
            position: None,
            duration: None,
        };
        assert!(row.has_history());
        assert!(!row.can_resume());
        row.opened_at = None;
        assert!(!row.has_history());
        row.position = Some(12);
        row.duration = Some(30);
        assert!(row.can_resume());
        row.completed = true;
        assert!(!row.can_resume());
        assert!(
            !row.has_history(),
            "a measurement is not an invented open timestamp"
        );
    }

    #[test]
    fn shelf_controls_match_the_current_action_and_hide_by_media() {
        let next = ResumeRow {
            id: "series@2:1".into(),
            media_id: "series".into(),
            episode: Some((2, 1)),
            title: "Series".into(),
            poster_url: None,
            action: ResumeAction::NextEpisode,
        };
        let open = next.open_event();
        let hide = UiEvent::SetResumeHidden {
            media_id: next.media_id.clone(),
            hidden: true,
        };
        let undo = UiEvent::SetResumeHidden {
            media_id: next.media_id.clone(),
            hidden: false,
        };
        let mut model = ShellModel {
            resume: vec![next],
            ..ShellModel::default()
        };
        assert!(model.accepts(&open));
        assert!(!model.accepts(&UiEvent::ResumeLibrary("series@2:1".into())));
        assert!(!model.accepts(&undo));
        model.playback_active = true;
        assert!(!model.accepts(&open));
        assert!(model.accepts(&hide));
        model.resume.clear();
        model.resume_undo = Some(("series".into(), "Series".into()));
        assert!(!model.accepts(&hide));
        assert!(model.accepts(&undo));
    }

    #[test]
    fn starts_without_fabricated_results_or_playback() {
        let model = ShellModel::default();
        assert_eq!(model.section, Section::Home);
        assert!(model.movies.is_empty());
        assert!(model.shows.is_empty());
        assert_eq!(model.default_player, PlayerChoice::Mpv);
        assert_eq!(model.status.level, StatusLevel::Info);
        assert!(model.source.is_none());
        assert!(!model.can_play());
        assert!(!model.accepts(&UiEvent::Play));
        assert!(!model.accepts(&UiEvent::PlayFromStart));
        assert!(!model.accepts(&UiEvent::Stop));
        assert!(matches!(
            model.states[Section::Search.index()],
            SectionState::Empty(_)
        ));
        assert!(matches!(
            model.states[Section::Library.index()],
            SectionState::Empty(_)
        ));
    }

    #[test]
    fn playback_requires_source_and_capability_and_no_active_launch() {
        let mut model = ShellModel {
            source: Some(SourcePreview {
                kind: SourceKind::Http,
                title: "HTTP-источник".into(),
            }),
            ..ShellModel::default()
        };
        assert!(!model.can_play());
        assert!(!model.accepts(&UiEvent::PlayFromStart));
        model.playback_available = true;
        assert!(model.accepts(&UiEvent::Play));
        assert!(model.accepts(&UiEvent::PlayFromStart));
        model.states[Section::Sources.index()] = SectionState::Loading("Проверка".into());
        assert!(!model.accepts(&UiEvent::Play));
        assert!(!model.accepts(&UiEvent::PlayFromStart));
        model.states[Section::Sources.index()] = SectionState::Empty("Готово".into());
        model.playback_active = true;
        assert!(!model.accepts(&UiEvent::Play));
        assert!(!model.accepts(&UiEvent::PlayFromStart));
        assert!(model.accepts(&UiEvent::Stop));
        assert!(!model.accepts(&UiEvent::PasteSource));
        assert!(!model.accepts(&UiEvent::OpenTorrent));
        model.playback_active = false;
        model.source = None;
        assert!(!model.can_play());
    }

    #[test]
    fn retry_and_cancel_only_apply_to_corresponding_states_except_source_cancellation() {
        let mut model = ShellModel::default();
        let section = Section::Sources;
        assert!(!model.accepts(&UiEvent::Retry(section)));
        assert!(model.accepts(&UiEvent::Cancel(section)));
        model.states[section.index()] = SectionState::Loading("Проверка источника".into());
        assert!(model.accepts(&UiEvent::Cancel(section)));
        assert!(!model.accepts(&UiEvent::Retry(section)));
        assert!(!model.accepts(&UiEvent::PasteSource));
        model.states[section.index()] = SectionState::Error("Источник недоступен".into());
        assert!(model.accepts(&UiEvent::Retry(section)));
        assert!(model.accepts(&UiEvent::Cancel(section)));
        assert!(model.accepts(&UiEvent::PasteSource));
        assert!(!model.accepts(&UiEvent::Cancel(Section::Search)));
    }

    #[test]
    fn discovery_is_nonblocking_but_preparation_and_playback_still_block_sources() {
        let mut model = ShellModel {
            playback_available: true,
            source: Some(SourcePreview {
                kind: SourceKind::Http,
                title: "Video".into(),
            }),
            sources: vec![SourceRow {
                index: 71,
                recommended: false,
                possible_match: true,
                title: "Source".into(),
                kind: SourceKind::Magnet,
                quality: None,
                language: None,
                resolution: None,
                languages: vec![],
                origin: "Indexer".into(),
                video_codec: None,
                audio_codec: None,
                peers: None,
                license: None,
                size: None,
                seeds: None,
                rutracker: true,
            }],
            ..ShellModel::default()
        };
        model.states[Section::Sources.index()] = SectionState::Loading("Discovery".into());
        model.source_discovery_starting = true;
        for snapshot in [
            None, // Provider count not known yet.
            Some(SourceDiscovery {
                pending: 2,
                succeeded: 0,
                failures: vec![],
                notices: vec![],
            }),
            Some(SourceDiscovery {
                pending: 1,
                succeeded: 1,
                failures: vec![],
                notices: vec!["RuTracker: найдено возможное совпадение".into()],
            }),
            Some(SourceDiscovery {
                pending: 0,
                succeeded: 1,
                failures: vec!["Indexer unavailable".into()],
                notices: vec!["RuTracker: найдено возможное совпадение".into()],
            }),
        ] {
            model.source_discovery_starting = snapshot.is_none();
            model.source_discovery = snapshot;
            assert!(model.accepts(&UiEvent::PasteSource));
            assert!(model.accepts(&UiEvent::OpenTorrent));
            assert!(model.accepts(&UiEvent::ChooseSource(71)));
            assert!(!model.accepts(&UiEvent::ChooseSource(0)));
            assert!(model.can_play());
        }
        model.source_discovery_starting = false;
        model.source_discovery = None; // Blocking preparation.
        assert!(!model.accepts(&UiEvent::PasteSource));
        assert!(!model.accepts(&UiEvent::OpenTorrent));
        assert!(!model.accepts(&UiEvent::ChooseSource(71)));
        assert!(!model.can_play());
        model.source_discovery = Some(SourceDiscovery::default());
        model.playback_active = true;
        assert!(!model.accepts(&UiEvent::PasteSource));
        assert!(!model.accepts(&UiEvent::OpenTorrent));
        assert!(!model.accepts(&UiEvent::ChooseSource(71)));
        assert!(!model.can_play());
        model.playback_active = false;
        model.preparing = true;
        assert!(!model.accepts(&UiEvent::PasteSource));
        assert!(!model.accepts(&UiEvent::OpenTorrent));
        assert!(!model.accepts(&UiEvent::ChooseSource(71)));
        assert!(!model.can_play());
        model.preparing = false;
        model.movie_watch_pending = true;
        assert!(!model.accepts(&UiEvent::ChooseSource(71)));
        assert!(!model.can_play());
        assert!(!model.accepts(&UiEvent::PlayFromStart));
        model.movie_watch_pending = false;
        assert!(model.accepts(&UiEvent::ChooseSource(71)));
        assert!(model.can_play());
    }

    #[test]
    fn discovery_feedback_distinguishes_loading_partial_complete_empty_and_failed() {
        let mut discovery = SourceDiscovery {
            pending: 2,
            ..SourceDiscovery::default()
        };
        assert_eq!(
            discovery.heading(false, Language::Russian),
            "Поиск источников…"
        );
        assert_eq!(
            discovery.heading(true, Language::Russian),
            "Источники найдены · поиск продолжается"
        );
        discovery.pending = 0;
        discovery.succeeded = 2;
        assert_eq!(discovery.heading(true, Language::Russian), "Поиск завершён");
        assert_eq!(
            discovery.heading(false, Language::Russian),
            "Источники не найдены"
        );
        discovery.failures.push("Provider unavailable".into());
        discovery.succeeded = 1;
        assert_eq!(
            discovery.heading(true, Language::Russian),
            "Поиск завершён частично"
        );
        discovery.succeeded = 0;
        assert_eq!(
            discovery.heading(false, Language::Russian),
            "Все провайдеры завершились с ошибкой"
        );
    }

    #[test]
    fn provider_notices_survive_empty_possible_and_mixed_failure_results() {
        let notices = vec![
            "RuTracker: темы найдены, подходящих раздач нет".to_owned(),
            "Commons: источники не найдены".to_owned(),
        ];
        let mut discovery = SourceDiscovery {
            pending: 1,
            succeeded: 2,
            notices: notices.clone(),
            failures: vec!["Indexer: недоступен".into()],
        };
        assert_eq!(
            discovery.heading(false, Language::Russian),
            "Поиск источников…"
        );
        discovery.pending = 0;
        assert_eq!(
            discovery.heading(false, Language::Russian),
            "Источники не найдены"
        );
        assert_eq!(
            discovery.heading(true, Language::Russian),
            "Поиск завершён частично"
        );
        assert_eq!(discovery.notices, notices);
        assert_eq!(discovery.failures, ["Indexer: недоступен"]);
        discovery.failures.clear();
        assert_eq!(discovery.heading(true, Language::Russian), "Поиск завершён");
        assert_eq!(
            discovery.heading(false, Language::Russian),
            "Источники не найдены"
        );
        assert_eq!(discovery.notices, notices, "notices are not failures");
    }

    #[test]
    fn sections_have_unique_stable_indices() {
        for (index, section) in Section::ALL.into_iter().enumerate() {
            assert_eq!(section.index(), index);
            assert!(!section.id().is_empty());
            assert!(!section.title(Language::Russian).is_empty());
            assert!(
                Section::ALL[..index]
                    .iter()
                    .all(|previous| previous.id() != section.id())
            );
        }
    }

    #[test]
    fn player_controls_have_unique_labels() {
        for (index, player) in PlayerChoice::ALL.into_iter().enumerate() {
            assert!(!player.label(Language::Russian).is_empty());
            assert!(PlayerChoice::ALL[..index].iter().all(|previous| {
                previous.label(Language::Russian) != player.label(Language::Russian)
            }));
        }
    }

    #[test]
    fn state_messages_are_not_replaced_with_fake_results() {
        let states = [
            SectionState::Unavailable("Нет интеграции".into()),
            SectionState::Loading("Получение данных".into()),
            SectionState::Empty("Нет записей".into()),
            SectionState::Error("Не удалось получить данные".into()),
        ];
        for state in states {
            assert!(!state.heading(Language::Russian).is_empty());
            assert!(!state.message(Language::Russian).is_empty());
        }
    }

    #[test]
    fn status_severity_is_preserved() {
        assert_eq!(UiStatus::info("Готово").level, StatusLevel::Info);
        assert_eq!(UiStatus::warning("Ограничение").level, StatusLevel::Warning);
        assert_eq!(UiStatus::error("Ошибка").level, StatusLevel::Error);
    }

    #[test]
    fn stale_source_file_and_library_controls_do_not_emit() {
        let mut model = ShellModel::default();
        assert!(!model.accepts(&UiEvent::ChooseSource(7)));
        model.sources.push(SourceRow {
            index: 7,
            recommended: false,
            possible_match: false,
            title: "Public source".into(),
            kind: SourceKind::Http,
            quality: None,
            language: None,
            resolution: None,
            languages: vec![],
            origin: "Provider".into(),
            video_codec: None,
            audio_codec: None,
            peers: None,
            license: None,
            size: None,
            seeds: None,
            rutracker: false,
        });
        assert!(model.accepts(&UiEvent::ChooseSource(7)));
        assert!(!model.accepts(&UiEvent::ChooseSource(0)));
        model.playback_active = true;
        assert!(!model.accepts(&UiEvent::ChooseSource(7)));
        assert!(!model.accepts(&UiEvent::OpenLibrary("missing".into())));
        assert!(!model.accepts(&UiEvent::ChooseTorrentFile(0)));
        assert!(!model.accepts(&UiEvent::AssignEpisode {
            season: 1,
            number: 1
        }));
        assert!(!model.accepts(&UiEvent::ToggleFavorite));
        assert!(!model.accepts(&UiEvent::SelectEpisode {
            season: 1,
            number: 1
        }));
    }

    #[test]
    fn active_source_is_required_for_session_actions() {
        let mut model = ShellModel::default();
        assert!(!model.accepts(&UiEvent::Save));
        model.source = Some(SourcePreview {
            kind: SourceKind::LocalFile,
            title: "Video".into(),
        });
        assert!(!model.accepts(&UiEvent::Save));
        model.playback_active = true;
        assert!(model.accepts(&UiEvent::Save));
        assert!(model.accepts(&UiEvent::OpenIn(PlayerChoice::Vlc)));
        model.source = None;
        assert!(!model.accepts(&UiEvent::OpenIn(PlayerChoice::Vlc)));
    }
}

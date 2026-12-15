use crate::{Language, RateLimit};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SettingsSection {
    #[default]
    Playback,
    Catalog,
    Network,
    Cache,
    Remote,
    About,
}

impl SettingsSection {
    pub const ALL: [Self; 6] = [
        Self::Playback,
        Self::Catalog,
        Self::Network,
        Self::Cache,
        Self::Remote,
        Self::About,
    ];

    pub const fn title(self, language: Language) -> &'static str {
        match self {
            Self::Playback => language.text("Воспроизведение", "Playback"),
            Self::Catalog => language.text("Каталог и источники", "Catalog and Sources"),
            Self::Network => language.text("Сеть", "Network"),
            Self::Cache => language.text("Кэш и данные", "Cache and Data"),
            Self::Remote => language.text("Пульт управления", "Remote Control"),
            Self::About => language.text("Приложение", "Application"),
        }
    }

    pub const fn id(self) -> &'static str {
        match self {
            Self::Playback => "playback",
            Self::Catalog => "catalog",
            Self::Network => "network",
            Self::Cache => "cache",
            Self::Remote => "remote",
            Self::About => "about",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ThemePreference {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SettingsPlayer {
    #[default]
    Auto,
    Kadr,
    Mpv,
    Vlc,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SettingsCacheLimit {
    #[default]
    Auto,
    Fixed(u64),
}

#[derive(Clone, PartialEq, Eq)]
pub struct SettingsValues {
    pub theme: ThemePreference,
    pub language: Language,
    pub player: SettingsPlayer,
    pub quality: Option<String>,
    pub audio: Option<String>,
    pub subtitles_off: bool,
    pub prefetch_next_episode: bool,
    pub catalog_enabled: bool,
    pub torrents_enabled: bool,
    pub download: RateLimit,
    pub upload: RateLimit,
    pub max_peers: u16,
    pub proxy: Option<String>,
    pub cache_limit: SettingsCacheLimit,
    pub remote_enabled: bool,
    pub remote_interface: Option<String>,
}

impl Default for SettingsValues {
    fn default() -> Self {
        Self {
            theme: ThemePreference::System,
            language: Language::default(),
            player: SettingsPlayer::Auto,
            quality: None,
            audio: None,
            subtitles_off: false,
            prefetch_next_episode: true,
            catalog_enabled: true,
            torrents_enabled: false,
            download: RateLimit::Bps(10 * 1024 * 1024),
            upload: RateLimit::Paused,
            max_peers: 64,
            proxy: None,
            cache_limit: SettingsCacheLimit::Auto,
            remote_enabled: false,
            remote_interface: None,
        }
    }
}

#[derive(Clone, Default, PartialEq, Eq)]
pub struct SettingsCacheStats {
    pub used_bytes: Option<u64>,
    pub limit_bytes: Option<u64>,
    pub free_bytes: Option<u64>,
}

/// The controller owns paths, capabilities, and the acknowledged values.
/// Display paths may be lossy. Actions resolve the actual path in the controller.
#[derive(Clone, PartialEq, Eq)]
pub struct SettingsModel {
    pub trakt: TraktModel,
    pub values: SettingsValues,
    pub remote: SettingsRemoteModel,
    pub cache_stats: SettingsCacheStats,
    pub cache_folder: Option<String>,
    /// The folder to open while a pending change is waiting for playback to stop.
    pub effective_cache_folder: Option<String>,
    /// The acknowledged destination for new downloads, including the default.
    pub downloads_folder: Option<String>,
    /// Whether the controller can accept a request to preview or clear downloads.
    pub downloads_clear_available: bool,
    pub config_path: Option<String>,
    pub config_error: Option<String>,
    pub catalog_available: bool,
    pub playback_active: bool,
    pub external_players: [bool; 2],
    pub version: String,
}

#[derive(Default, Clone, PartialEq, Eq)]
pub struct TraktModel {
    pub options: [bool; 6],
    pub local_plays: u32,
    pub name: Option<String>,
    pub avatar: Option<std::sync::Arc<Vec<u8>>>,
    pub synced: Option<String>,
    pub authorizing: bool,
    pub paste_callback: bool,
    pub status: (&'static str, &'static str),
    pub unavailable: bool,
}
impl Default for SettingsModel {
    fn default() -> Self {
        Self {
            trakt: Default::default(),
            values: SettingsValues::default(),
            remote: SettingsRemoteModel::default(),
            cache_stats: SettingsCacheStats::default(),
            cache_folder: None,
            effective_cache_folder: None,
            downloads_folder: None,
            downloads_clear_available: false,
            config_path: None,
            config_error: None,
            catalog_available: false,
            playback_active: false,
            external_players: [false; 2],
            version: env!("CARGO_PKG_VERSION").into(),
        }
    }
}

/// Presentation data for the local settings window.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct SettingsRemoteModel {
    pub status: SettingsRemoteStatus,
    pub interfaces: Vec<SettingsRemoteInterface>,
    pub pairing: Option<SettingsRemotePairing>,
    pub devices: Vec<SettingsRemoteDevice>,
}

#[derive(Clone, Default, PartialEq, Eq)]
pub enum SettingsRemoteStatus {
    #[default]
    Stopped,
    Starting,
    /// Base address for PIN pairing, without a token or fragment.
    Listening {
        address: String,
    },
    NoInterface,
    InterfaceUnavailable,
    BindFailed,
}

#[derive(Clone, PartialEq, Eq)]
pub struct SettingsRemoteInterface {
    pub key: String,
    pub name: String,
    pub address: String,
}

#[derive(Clone, PartialEq, Eq)]
pub struct SettingsRemotePairing {
    pub pin: String,
    pub qr: SettingsRemoteQr,
}

#[derive(Clone, PartialEq, Eq)]
pub struct SettingsRemoteQr {
    pub size: usize,
    /// Row-major modules, excluding the quiet zone.
    pub modules: Vec<bool>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct SettingsRemoteDevice {
    pub id: u64,
    pub name: String,
    pub connected: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SettingsRemoteIntent {
    Retry,
    RegeneratePairing,
    DisconnectDevice(u64),
    DisconnectAll,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SettingsField {
    Theme,
    Language,
    Player,
    Quality,
    Audio,
    Subtitles,
    PrefetchNextEpisode,
    CatalogEnabled,
    TorrentsEnabled,
    Download,
    Upload,
    MaxPeers,
    Proxy,
    CacheLimit,
    CacheFolder,
    RemoteEnabled,
    RemoteInterface,
}

impl SettingsField {
    pub const fn section(self) -> SettingsSection {
        match self {
            Self::Theme | Self::Language => SettingsSection::About,
            Self::Player
            | Self::Quality
            | Self::Audio
            | Self::Subtitles
            | Self::PrefetchNextEpisode => SettingsSection::Playback,
            Self::CatalogEnabled => SettingsSection::Catalog,
            Self::TorrentsEnabled
            | Self::Download
            | Self::Upload
            | Self::MaxPeers
            | Self::Proxy => SettingsSection::Network,
            Self::CacheLimit | Self::CacheFolder => SettingsSection::Cache,
            Self::RemoteEnabled | Self::RemoteInterface => SettingsSection::Remote,
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub enum SettingsChange {
    Theme(ThemePreference),
    Language(Language),
    Player(SettingsPlayer),
    Quality(Option<String>),
    Audio(Option<String>),
    SubtitlesOff(bool),
    PrefetchNextEpisode(bool),
    CatalogEnabled(bool),
    TorrentsEnabled(bool),
    Download(RateLimit),
    Upload(RateLimit),
    MaxPeers(u16),
    Proxy(Option<String>),
    CacheLimit(SettingsCacheLimit),
    RemoteEnabled(bool),
    RemoteInterface(Option<String>),
}

impl SettingsChange {
    pub const fn field(&self) -> SettingsField {
        match self {
            Self::Theme(_) => SettingsField::Theme,
            Self::Language(_) => SettingsField::Language,
            Self::Player(_) => SettingsField::Player,
            Self::Quality(_) => SettingsField::Quality,
            Self::Audio(_) => SettingsField::Audio,
            Self::SubtitlesOff(_) => SettingsField::Subtitles,
            Self::PrefetchNextEpisode(_) => SettingsField::PrefetchNextEpisode,
            Self::CatalogEnabled(_) => SettingsField::CatalogEnabled,
            Self::TorrentsEnabled(_) => SettingsField::TorrentsEnabled,
            Self::Download(_) => SettingsField::Download,
            Self::Upload(_) => SettingsField::Upload,
            Self::MaxPeers(_) => SettingsField::MaxPeers,
            Self::Proxy(_) => SettingsField::Proxy,
            Self::CacheLimit(_) => SettingsField::CacheLimit,
            Self::RemoteEnabled(_) => SettingsField::RemoteEnabled,
            Self::RemoteInterface(_) => SettingsField::RemoteInterface,
        }
    }

    pub(super) fn matches(&self, values: &SettingsValues) -> bool {
        match self {
            Self::Theme(value) => *value == values.theme,
            Self::Language(value) => *value == values.language,
            Self::Player(value) => *value == values.player,
            Self::Quality(value) => *value == values.quality,
            Self::Audio(value) => *value == values.audio,
            Self::SubtitlesOff(value) => *value == values.subtitles_off,
            Self::PrefetchNextEpisode(value) => *value == values.prefetch_next_episode,
            Self::CatalogEnabled(value) => *value == values.catalog_enabled,
            Self::TorrentsEnabled(value) => *value == values.torrents_enabled,
            Self::Download(value) => *value == values.download,
            Self::Upload(value) => *value == values.upload,
            Self::MaxPeers(value) => *value == values.max_peers,
            Self::Proxy(value) => *value == values.proxy,
            Self::CacheLimit(value) => *value == values.cache_limit,
            Self::RemoteEnabled(value) => *value == values.remote_enabled,
            Self::RemoteInterface(value) => *value == values.remote_interface,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SettingsProvider {
    Trakt,
    Popcorn,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SettingsAction {
    TraktOption(usize, bool),
    TraktLogin(bool),
    TraktDisconnect,
    TraktCancel,
    TraktSync,
    TraktMergeHistory,
    TraktActivate,
    TraktPaste,
    Reset(SettingsSection),
    RecoverConfig,
    ClearCache,
    ClearHistory,
    ChooseCacheFolder,
    OpenCacheFolder,
    /// Ask the controller to open its native directory picker.
    ChooseDownloadsFolder,
    /// Status key for deleting downloads. Use the preview and confirmation intents.
    ClearDownloads,
    OpenConfig,
    CopyConfigPath,
    CopyRemoteAddress,
    OpenGitHub,
    OpenLicense,
    OpenThirdPartyNotices,
    OpenProvider(SettingsProvider),
}

#[derive(Clone, PartialEq, Eq)]
pub enum SettingsIntent {
    Change(SettingsChange),
    Action(SettingsAction),
    Remote(SettingsRemoteIntent),
    CacheFolderChoice(SettingsCacheFolderChoice),
    /// Request a fresh removal plan and return its display data to the originating window.
    PreviewClearDownloads(SettingsDownloadClearRequest),
    /// Apply the exact plan retained for this request.
    ConfirmClearDownloads(SettingsDownloadClearRequest),
    /// Release the retained plan. The controller also releases plans when the window closes.
    CancelClearDownloads(SettingsDownloadClearRequest),
    SectionSelected(SettingsSection),
    Close,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SettingsCacheFolderChoice {
    Keep,
    Clear,
    Cancel,
}

/// Identifies a clear preview within a settings window instance.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SettingsDownloadClearRequest(pub(super) u64);

/// Display data for an authoritative removal plan retained by the controller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SettingsDownloadClearPreview {
    pub films: usize,
    pub episodes: usize,
    pub bytes: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum SettingsStatus {
    #[default]
    Idle,
    Applying,
    Applied,
    NextSession,
    Error(String),
}

use std::{fmt, path::PathBuf};

use crate::{NetworkLimits, PlayerPreference, RateLimit, Settings, SettingsSection};

pub use kadr_storage::{CacheLimit, SubtitlePreference, ThemePreference};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PlayerChoice {
    #[default]
    Auto,
    Explicit(PlayerPreference),
}

#[derive(Clone, PartialEq, Eq)]
pub struct UserSettings {
    pub theme: ThemePreference,
    pub language: crate::Language,
    pub default_player: PlayerChoice,
    pub preferred_resolution: Option<u16>,
    pub preferred_language: Option<String>,
    pub subtitles: SubtitlePreference,
    pub prefetch_next_episode: bool,
    pub network: NetworkLimits,
    pub cache_limit: CacheLimit,
    pub cache_directory: Option<PathBuf>,
    pub downloads_directory: Option<PathBuf>,
    pub catalog_enabled: bool,
    pub catalog_proxy: Option<String>,
    pub remote_enabled: bool,
    /// Opaque interface key. None lets the runtime choose an interface.
    pub remote_interface: Option<String>,
}

impl fmt::Debug for UserSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("UserSettings([redacted])")
    }
}

impl Default for UserSettings {
    fn default() -> Self {
        kadr_storage::UserSettings::default().into()
    }
}

impl From<kadr_storage::UserSettings> for UserSettings {
    fn from(value: kadr_storage::UserSettings) -> Self {
        Self {
            theme: value.theme,
            language: value.language,
            default_player: match value.default_player {
                kadr_storage::PlayerChoice::Auto => PlayerChoice::Auto,
                kadr_storage::PlayerChoice::Explicit(player) => {
                    PlayerChoice::Explicit(PlayerPreference::from_storage(player))
                }
            },
            preferred_resolution: value.preferred_resolution,
            preferred_language: value.preferred_language,
            subtitles: value.subtitles,
            prefetch_next_episode: value.prefetch_next_episode,
            network: NetworkLimits::from_storage(value.network),
            cache_limit: value.cache_limit,
            cache_directory: value.cache_directory,
            downloads_directory: value.downloads_directory,
            catalog_enabled: value.catalog_enabled,
            catalog_proxy: value.catalog_proxy,
            remote_enabled: value.remote_enabled,
            remote_interface: value.remote_interface,
        }
    }
}

impl UserSettings {
    pub(crate) fn legacy(&self, sidebar_collapsed: bool) -> Settings {
        Settings {
            default_player: match self.default_player {
                PlayerChoice::Auto => PlayerPreference::Mpv,
                PlayerChoice::Explicit(player) => player,
            },
            network: self.network.clone(),
            cache_limit_bytes: match self.cache_limit {
                CacheLimit::Fixed(bytes) => bytes,
                CacheLimit::Auto => Settings::default().cache_limit_bytes,
            },
            catalog_enabled: self.catalog_enabled,
            catalog_proxy: self.catalog_proxy.clone(),
            trakt_client_id: None,
            cache_directory: self.cache_directory.clone(),
            sidebar_collapsed,
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub enum SettingsPatch {
    Theme(ThemePreference),
    Language(crate::Language),
    DefaultPlayer(PlayerChoice),
    PreferredResolution(Option<u16>),
    PreferredLanguage(Option<String>),
    Subtitles(SubtitlePreference),
    PrefetchNextEpisode(bool),
    CatalogEnabled(bool),
    CatalogProxy(Option<String>),
    TorrentsEnabled(bool),
    Download(RateLimit),
    Upload(RateLimit),
    MaxConnections(u16),
    CacheLimit(CacheLimit),
    DownloadsDirectory(Option<PathBuf>),
    CacheDirectory {
        directory: Option<PathBuf>,
        clear_old: bool,
    },
    /// Applies a folder change and requests cleanup only if the expected base is still effective.
    CacheDirectoryWithCleanup {
        directory: Option<PathBuf>,
        expected_effective_directory: PathBuf,
    },
    RemoteEnabled(bool),
    RemoteInterface(Option<String>),
    ResetSection(SettingsSection),
}

impl fmt::Debug for SettingsPatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SettingsPatch([redacted])")
    }
}

impl SettingsPatch {
    pub(crate) fn into_storage(self) -> kadr_storage::SettingsPatch {
        use kadr_storage::SettingsPatch as Storage;

        match self {
            Self::Theme(value) => Storage::Theme(value),
            Self::Language(value) => Storage::Language(value),
            Self::DefaultPlayer(choice) => Storage::DefaultPlayer(match choice {
                PlayerChoice::Auto => kadr_storage::PlayerChoice::Auto,
                PlayerChoice::Explicit(player) => {
                    kadr_storage::PlayerChoice::Explicit(player.into_storage())
                }
            }),
            Self::PreferredResolution(value) => Storage::PreferredResolution(value),
            Self::PreferredLanguage(value) => Storage::PreferredLanguage(value),
            Self::Subtitles(value) => Storage::Subtitles(value),
            Self::PrefetchNextEpisode(value) => Storage::PrefetchNextEpisode(value),
            Self::CatalogEnabled(value) => Storage::CatalogEnabled(value),
            Self::CatalogProxy(value) => Storage::CatalogProxy(value),
            Self::TorrentsEnabled(value) => Storage::TorrentsEnabled(value),
            Self::Download(value) => Storage::Download(value.into_storage()),
            Self::Upload(value) => Storage::Upload(value.into_storage()),
            Self::MaxConnections(value) => Storage::MaxConnections(value),
            Self::CacheLimit(value) => Storage::CacheLimit(value),
            Self::DownloadsDirectory(directory) => Storage::DownloadsDirectory(directory),
            Self::CacheDirectory { directory, .. }
            | Self::CacheDirectoryWithCleanup { directory, .. } => {
                Storage::CacheDirectory(directory)
            }
            Self::RemoteEnabled(enabled) => Storage::RemoteEnabled(enabled),
            Self::RemoteInterface(interface) => Storage::RemoteInterface(interface),
            Self::ResetSection(section) => Storage::ResetSection(section),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct SettingsState {
    /// Settings acknowledged by the worker.
    pub settings: UserSettings,
    /// Settings in use by the current playback session and managed cache.
    pub effective: UserSettings,
    pub catalog_available: bool,
    /// Platform cache base used when the user has not selected a directory.
    pub default_cache_directory: PathBuf,
    /// Path for opening the user's settings document from a desktop client.
    pub file_path: PathBuf,
    /// A blocked settings file can be replaced by an explicit reset.
    pub file_error: Option<String>,
}

impl fmt::Debug for SettingsState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SettingsState")
            .field("settings", &self.settings)
            .field("effective", &self.effective)
            .field("catalog_available", &self.catalog_available)
            .field("file_error", &self.file_error)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingsResult {
    pub request: u64,
    pub state: SettingsState,
    pub result: Result<(), String>,
}

/// Per-item values. The outer `None` inherits the user's global setting.
/// `Some(None)` chooses automatic quality or audio for this item.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PlaybackOverrides {
    pub preferred_resolution: Option<Option<String>>,
    pub preferred_language: Option<Option<String>>,
    pub subtitles: Option<SubtitlePreference>,
}

impl From<crate::PlaybackPreferences> for PlaybackOverrides {
    fn from(value: crate::PlaybackPreferences) -> Self {
        Self {
            preferred_resolution: value.preferred_resolution.map(Some),
            preferred_language: value.preferred_language.map(Some),
            subtitles: value.subtitles_off.then_some(SubtitlePreference::Off),
        }
    }
}

impl PlaybackOverrides {
    pub(crate) fn resolve(self, global: &kadr_storage::UserSettings) -> crate::PlaybackPreferences {
        crate::PlaybackPreferences {
            preferred_resolution: self.preferred_resolution.unwrap_or_else(|| {
                global
                    .preferred_resolution
                    .map(|height| format!("{height}p"))
            }),
            preferred_language: self
                .preferred_language
                .unwrap_or_else(|| global.preferred_language.clone()),
            subtitles_off: self.subtitles.unwrap_or(global.subtitles) == SubtitlePreference::Off,
        }
    }
}

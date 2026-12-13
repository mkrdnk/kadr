use std::{fmt, path::PathBuf};

use crate::{
    Error, Language, NetworkLimits, PlayerPreference, RateLimit, Result, Settings, SettingsSection,
    paths::validate_private_path,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PlayerChoice {
    #[default]
    Auto,
    Explicit(PlayerPreference),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CacheLimit {
    #[default]
    Auto,
    Fixed(u64),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SubtitlePreference {
    #[default]
    PlayerDefault,
    Off,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ThemePreference {
    #[default]
    System,
    Light,
    Dark,
}

/// User settings shared between the settings file and the engine.
/// A missing playback resolution or audio language selects Auto.
#[derive(Clone, PartialEq, Eq)]
pub struct UserSettings {
    pub theme: ThemePreference,
    /// Language of the application interface.
    pub language: Language,
    pub default_player: PlayerChoice,
    /// Preferred pixel height.
    pub preferred_resolution: Option<u16>,
    pub preferred_language: Option<String>,
    pub subtitles: SubtitlePreference,
    pub prefetch_next_episode: bool,
    pub network: NetworkLimits,
    pub cache_limit: CacheLimit,
    /// None uses AppPaths::cache_dir().
    pub cache_directory: Option<PathBuf>,
    /// None uses AppPaths::downloads_dir(). Existing jobs retain their roots.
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
        let legacy = Settings::default();
        Self {
            theme: ThemePreference::default(),
            language: Language::default(),
            default_player: PlayerChoice::Auto,
            preferred_resolution: None,
            preferred_language: None,
            subtitles: SubtitlePreference::PlayerDefault,
            prefetch_next_episode: true,
            network: legacy.network,
            cache_limit: CacheLimit::Auto,
            cache_directory: None,
            downloads_directory: None,
            catalog_enabled: legacy.catalog_enabled,
            catalog_proxy: None,
            remote_enabled: false,
            remote_interface: None,
        }
    }
}

impl UserSettings {
    /// Safe defaults for an unreadable file or a file deleted after migration.
    pub fn recovery_defaults() -> Self {
        Self {
            catalog_enabled: false,
            ..Self::default()
        }
    }

    pub fn validate(&self) -> Result<()> {
        self.network.validate()?;
        if self
            .preferred_resolution
            .is_some_and(|height| !(1..=16_384).contains(&height))
        {
            return Err(Error::InvalidInput("playback resolution"));
        }
        if self
            .preferred_language
            .as_deref()
            .is_some_and(|language| !valid_language(language))
        {
            return Err(Error::InvalidInput("playback language"));
        }
        if let CacheLimit::Fixed(bytes) = self.cache_limit {
            crate::settings::validate_cache_limit(bytes)?;
        }
        if let Some(path) = &self.cache_directory {
            validate_private_path(path)?;
        }
        if let Some(path) = &self.downloads_directory {
            validate_private_path(path).map_err(|_| Error::InvalidInput("downloads directory"))?;
        }
        crate::settings::validate_proxy(self.catalog_proxy.as_deref())?;
        if self.remote_interface.as_deref().is_some_and(|key| {
            key.trim().is_empty() || key.len() > 256 || key.chars().any(char::is_control)
        }) {
            return Err(Error::InvalidInput("remote interface"));
        }
        Ok(())
    }

    pub(crate) fn from_legacy(
        legacy: Settings,
        resolution: Option<String>,
        language: Option<String>,
    ) -> Self {
        let preferred_resolution = resolution.as_deref().and_then(|label| {
            let digits = label.strip_suffix(['p', 'i']).unwrap_or(label);
            if !digits.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            digits
                .parse::<u16>()
                .ok()
                .filter(|height| (1..=16_384).contains(height))
        });
        let preferred_language = language.filter(|language| valid_language(language));
        Self {
            default_player: PlayerChoice::Explicit(legacy.default_player),
            preferred_resolution,
            preferred_language,
            network: legacy.network,
            cache_limit: CacheLimit::Fixed(legacy.cache_limit_bytes),
            cache_directory: legacy.cache_directory,
            catalog_enabled: legacy.catalog_enabled,
            catalog_proxy: legacy.catalog_proxy,
            ..Self::default()
        }
    }
}

fn valid_language(value: &str) -> bool {
    let mut parts = value.split('-');
    let primary = parts.next().unwrap_or_default();
    value.len() <= 35
        && (2..=3).contains(&primary.len())
        && primary.bytes().all(|byte| byte.is_ascii_alphabetic())
        && parts.all(|part| {
            !part.is_empty()
                && part.len() <= 8
                && part.bytes().all(|byte| byte.is_ascii_alphanumeric())
        })
}

#[derive(Clone, PartialEq, Eq)]
pub enum SettingsPatch {
    Theme(ThemePreference),
    Language(Language),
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
    CacheDirectory(Option<PathBuf>),
    DownloadsDirectory(Option<PathBuf>),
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
    /// Apply only the fields in this patch to an existing runtime snapshot.
    /// The caller can do this after a successful disk patch without activating
    /// unrelated manual file edits mid-session.
    pub fn apply(&self, settings: &mut UserSettings) {
        match self {
            Self::Theme(value) => settings.theme = *value,
            Self::Language(value) => settings.language = *value,
            Self::DefaultPlayer(value) => settings.default_player = *value,
            Self::PreferredResolution(value) => settings.preferred_resolution = *value,
            Self::PreferredLanguage(value) => settings.preferred_language.clone_from(value),
            Self::Subtitles(value) => settings.subtitles = *value,
            Self::PrefetchNextEpisode(value) => settings.prefetch_next_episode = *value,
            Self::CatalogEnabled(value) => settings.catalog_enabled = *value,
            Self::CatalogProxy(value) => settings.catalog_proxy.clone_from(value),
            Self::TorrentsEnabled(value) => settings.network.torrents_enabled = *value,
            Self::Download(value) => settings.network.download = *value,
            Self::Upload(value) => settings.network.upload = *value,
            Self::MaxConnections(value) => settings.network.max_connections = *value,
            Self::CacheLimit(value) => settings.cache_limit = *value,
            Self::CacheDirectory(value) => settings.cache_directory.clone_from(value),
            Self::DownloadsDirectory(value) => settings.downloads_directory.clone_from(value),
            Self::RemoteEnabled(value) => settings.remote_enabled = *value,
            Self::RemoteInterface(value) => settings.remote_interface.clone_from(value),
            Self::ResetSection(section) => {
                let defaults = UserSettings::default();
                match section {
                    SettingsSection::Playback => {
                        settings.default_player = defaults.default_player;
                        settings.preferred_resolution = defaults.preferred_resolution;
                        settings.preferred_language = defaults.preferred_language;
                        settings.subtitles = defaults.subtitles;
                        settings.prefetch_next_episode = defaults.prefetch_next_episode;
                    }
                    SettingsSection::Catalog => {
                        settings.catalog_enabled = defaults.catalog_enabled;
                    }
                    SettingsSection::Network => {
                        settings.network = defaults.network;
                        settings.catalog_proxy = defaults.catalog_proxy;
                    }
                    SettingsSection::Cache => {
                        settings.cache_limit = defaults.cache_limit;
                        settings.cache_directory = defaults.cache_directory;
                        settings.downloads_directory = defaults.downloads_directory;
                    }
                    SettingsSection::Remote => {
                        settings.remote_enabled = defaults.remote_enabled;
                        settings.remote_interface = defaults.remote_interface;
                    }
                    SettingsSection::About => {}
                }
            }
        }
    }
}

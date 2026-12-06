use kadr_cache::{CacheManager, CachePolicy, Error as CacheError};
use kadr_catalog::{Client, Error as CatalogError, Options};
use kadr_storage::{CacheLimit, Error as StorageError, SettingsPatch, UserSettings};

use super::*;
use crate::{SettingsResult, SettingsState};

const FILE_ERROR: &str = "Не удалось прочитать settings.toml. Доступны локальная библиотека и ручные HTTP-источники. Исправьте файл и перезапустите приложение или сбросьте файл в настройках.";

pub(super) fn load(file: &SettingsFile, storage: &mut Storage) -> (UserSettings, Option<String>) {
    let result = file.load_or_migrate(storage).and_then(|settings| {
        validate_network(&settings)?;
        Ok(settings)
    });
    match result {
        Ok(settings) => (settings, None),
        Err(_) => (
            UserSettings {
                prefetch_next_episode: false,
                ..UserSettings::recovery_defaults()
            },
            Some(FILE_ERROR.into()),
        ),
    }
}

pub(super) fn catalog_client(
    settings: &UserSettings,
    trakt_id: Option<&str>,
) -> Result<Client, CatalogError> {
    Client::with_settings(
        Options {
            enabled: settings.catalog_enabled,
        },
        settings.catalog_proxy.as_deref(),
        trakt_id,
    )
}

pub(super) fn catalog_error(error: CatalogError) -> String {
    match error {
        CatalogError::MissingClientId => {
            "Каталог Trakt недоступен в этой сборке. Ручные источники и локальная библиотека доступны. [TRAKT_MISSING_CLIENT_ID]".into()
        }
        CatalogError::Http(status @ (401 | 403)) => {
            format!("Trakt отклонил запрос (HTTP {status}).")
        }
        error => error.to_string(),
    }
}

pub(super) fn cache_error(error: CacheError) -> String {
    match error {
        CacheError::InvalidInput => "недопустимые параметры кэша",
        CacheError::UnsafePath => "небезопасный путь к кэшу",
        CacheError::Busy => "кэш уже открыт в другом процессе",
        CacheError::CorruptIndex => "повреждён или не поддерживается индекс кэша",
        CacheError::QuotaExceeded => "не хватает свободного лимита кэша",
        CacheError::ReservationExceeded => "данные превысили резерв кэша",
        CacheError::OutOfSpace => "на диске недостаточно места",
        CacheError::AlreadyExists => "файл уже существует",
        CacheError::Cancelled => "операция отменена",
        CacheError::Source => "не удалось прочитать данные источника",
        CacheError::Io => "ошибка доступа к файлам",
        CacheError::QuotaCapacity { .. } | CacheError::DiskCapacity { .. } => {
            return error.to_string();
        }
    }
    .into()
}

fn validate_network(settings: &UserSettings) -> Result<(), StorageError> {
    if settings.network.torrents_enabled && engine_options(&settings.network).is_err() {
        return Err(StorageError::InvalidInput("torrent rate"));
    }
    Ok(())
}

pub(super) fn cache_root(paths: &AppPaths, directory: Option<&Path>) -> PathBuf {
    directory
        .unwrap_or_else(|| paths.cache_dir())
        .join("torrents-v1")
}

fn cache_policy(limit: CacheLimit) -> CachePolicy {
    match limit {
        CacheLimit::Auto => CachePolicy::Auto,
        CacheLimit::Fixed(bytes) => CachePolicy::Fixed(bytes),
    }
}

pub(super) fn open_cache(
    paths: &AppPaths,
    settings: &UserSettings,
) -> Result<CacheManager, kadr_cache::Error> {
    let root = cache_root(paths, settings.cache_directory.as_deref());
    if root.parent().is_some_and(managed_cache_ancestor)
        || downloads::inside_download_namespace(&root)
    {
        return Err(kadr_cache::Error::UnsafePath);
    }
    CacheManager::open_with_policy(root, cache_policy(settings.cache_limit))
}

pub(super) fn apply_playback_preferences(
    settings: &UserSettings,
    providers: &mut crate::SourcePreferences,
) {
    providers.preferred_resolution = settings
        .preferred_resolution
        .map(|height| format!("{height}p"));
    providers
        .preferred_language
        .clone_from(&settings.preferred_language);
}

#[derive(Default)]
pub(super) struct PendingCache {
    replace: bool,
    replacement: Option<CacheManager>,
    clear_old: bool,
}

impl Worker {
    pub(super) fn legacy_settings(&self) -> crate::Settings {
        crate::UserSettings::from(self.settings.clone()).legacy(self.app_state.sidebar_collapsed)
    }

    pub(super) fn cache_usage(&self) -> Option<crate::CacheUsage> {
        self.cache
            .as_ref()?
            .usage()
            .ok()
            .map(crate::CacheUsage::from_cache)
    }

    pub(super) fn settings_state(&self) -> SettingsState {
        let mut effective = self.settings.clone();
        if let Some(active) = &self.active {
            effective.default_player = active.settings.default_player;
            effective.preferred_resolution = active.settings.preferred_resolution;
            effective
                .preferred_language
                .clone_from(&active.settings.preferred_language);
            effective.subtitles = active.settings.subtitles;
            effective.network = active.settings.network.clone();
        }
        effective.cache_limit = self.cache_limit;
        effective.cache_directory.clone_from(&self.cache_directory);
        SettingsState {
            settings: self.settings.clone().into(),
            effective: effective.into(),
            catalog_available: self.trakt_id.is_some(),
            default_cache_directory: self.paths.cache_dir().to_owned(),
            file_path: self.settings_file.path().to_owned(),
            file_error: self.settings_error.clone(),
        }
    }

    pub(super) fn patch_app_state(&mut self, patch: AppStatePatch) {
        match self.storage.patch_app_state(patch) {
            Ok(state) => self.app_state = state,
            Err(_) => self.status(Level::Error, "Не удалось сохранить состояние интерфейса."),
        }
        if matches!(patch, AppStatePatch::SidebarCollapsed(_)) {
            self.send(Event::SidebarCollapsed(self.app_state.sidebar_collapsed));
        }
        self.send(Event::AppState(self.app_state));
    }

    pub(super) async fn clear_cache(&mut self) -> Result<(), String> {
        self.cancel_episode_preparation(false).await;
        let cache = self.cache.as_deref().ok_or("Каталог кэша недоступен.")?;
        let usage = cache
            .clear_inactive()
            .map_err(|error| format!("Не удалось очистить кэш: {}.", cache_error(error)))?;
        self.send(Event::CacheUsage(crate::CacheUsage::from_cache(usage)));
        Ok(())
    }

    pub(super) async fn clear_history(&mut self) -> Result<(), String> {
        if self.active.is_some() {
            return Err("Сначала остановите текущую сессию.".into());
        }
        self.cancel_episode_preparation(true).await;
        self.storage
            .clear_playback_data()
            .map_err(|_| "Не удалось очистить историю.")?;
        self.publish_library();
        Ok(())
    }

    pub(super) fn publish_settings_result(&self, request: u64, result: Result<(), String>) {
        self.send(Event::SettingsResult(SettingsResult {
            request,
            state: self.settings_state(),
            result,
        }));
    }

    pub(super) async fn patch_settings(&mut self, request: u64, patch: crate::SettingsPatch) {
        let clear_old = match &patch {
            crate::SettingsPatch::CacheDirectory { clear_old, .. } => *clear_old,
            crate::SettingsPatch::CacheDirectoryWithCleanup {
                expected_effective_directory,
                ..
            } => {
                let effective_directory = self
                    .cache_directory
                    .as_deref()
                    .unwrap_or_else(|| self.paths.cache_dir());
                if expected_effective_directory != effective_directory {
                    self.publish_settings_result(
                        request,
                        Err("Папка кэша изменилась. Выберите папку снова.".into()),
                    );
                    return;
                }
                true
            }
            _ => false,
        };
        let patch = patch.into_storage();
        let result = self
            .apply_settings(Some(std::slice::from_ref(&patch)), clear_old)
            .await;
        self.publish_settings_result(request, result);
    }

    pub(super) async fn reset_settings_file(&mut self, request: u64) {
        let result = self.apply_settings(None, false).await;
        self.publish_settings_result(request, result);
    }

    pub(super) async fn update_settings(&mut self, requested: crate::Settings) {
        let result = self.apply_legacy_settings(requested).await;
        match result {
            Ok(()) => {
                self.send(Event::PreferencesSaved(self.legacy_settings()));
                if let Some(usage) = self.cache_usage() {
                    self.send(Event::CacheUsage(usage));
                }
            }
            Err(message) => {
                self.status(Level::Error, &message);
                self.send(Event::PreferencesRejected {
                    settings: self.legacy_settings(),
                    message,
                });
            }
        }
        self.send(Event::SettingsState(self.settings_state()));
    }

    async fn apply_legacy_settings(&mut self, requested: crate::Settings) -> Result<(), String> {
        if requested.trakt_client_id.is_some() {
            return Err("Для каталога Trakt используется Client ID, включённый в сборку.".into());
        }
        let current = self.legacy_settings().into_storage();
        let requested = requested.into_storage();
        let mut patches = Vec::new();
        if requested.cache_directory != current.cache_directory {
            patches.push(SettingsPatch::CacheDirectory(requested.cache_directory));
        }
        if requested.default_player != current.default_player {
            patches.push(SettingsPatch::DefaultPlayer(PlayerChoice::Explicit(
                requested.default_player,
            )));
        }
        if requested.network.torrents_enabled != current.network.torrents_enabled {
            patches.push(SettingsPatch::TorrentsEnabled(
                requested.network.torrents_enabled,
            ));
        }
        if requested.network.download != current.network.download {
            patches.push(SettingsPatch::Download(requested.network.download));
        }
        if requested.network.upload != current.network.upload {
            patches.push(SettingsPatch::Upload(requested.network.upload));
        }
        if requested.network.max_connections != current.network.max_connections {
            patches.push(SettingsPatch::MaxConnections(
                requested.network.max_connections,
            ));
        }
        if requested.cache_limit_bytes != current.cache_limit_bytes {
            patches.push(SettingsPatch::CacheLimit(CacheLimit::Fixed(
                requested.cache_limit_bytes,
            )));
        }
        if requested.catalog_enabled != current.catalog_enabled {
            patches.push(SettingsPatch::CatalogEnabled(requested.catalog_enabled));
        }
        if requested.catalog_proxy != current.catalog_proxy {
            patches.push(SettingsPatch::CatalogProxy(requested.catalog_proxy));
        }
        self.apply_settings(Some(&patches), false).await
    }

    async fn apply_settings(
        &mut self,
        patches: Option<&[SettingsPatch]>,
        clear_old: bool,
    ) -> Result<(), String> {
        let next = if let Some(patches) = patches {
            if let Some(message) = &self.settings_error {
                return Err(message.clone());
            }
            if patches.is_empty() {
                return Ok(());
            }
            let mut next = self.settings.clone();
            for patch in patches {
                patch.apply(&mut next);
            }
            next
        } else {
            UserSettings::default()
        };
        next.validate()
            .and_then(|()| validate_network(&next))
            .map_err(|error| settings_error(&error))?;
        let network_changed = next.network != self.settings.network;
        let download_directory_changed =
            next.downloads_directory != self.settings.downloads_directory;
        if download_directory_changed && let Some(directory) = next.downloads_directory.as_deref() {
            self.check_download_directory_setting(directory)?;
        }
        let catalog_changed = next.catalog_enabled != self.settings.catalog_enabled;
        let proxy_changed = next.catalog_proxy != self.settings.catalog_proxy;
        let catalog = if catalog_changed || proxy_changed {
            Some(catalog_client(&next, self.trakt_id).map_err(catalog_error)?)
        } else {
            None
        };
        let cache_changed = next.cache_limit != self.settings.cache_limit
            || next.cache_directory != self.settings.cache_directory;
        if next.cache_directory != self.settings.cache_directory {
            let cache = cache_root(&self.paths, next.cache_directory.as_deref());
            let default = self.paths.downloads_dir();
            self.check_cache_download_overlap(
                &cache,
                next.downloads_directory.as_deref().unwrap_or(&default),
            )?;
        }
        let cache_update = if cache_changed || (patches.is_none() && self.cache.is_none()) {
            let same_target = cache_root(&self.paths, next.cache_directory.as_deref())
                == cache_root(&self.paths, self.settings.cache_directory.as_deref());
            let replacing = cache_root(&self.paths, next.cache_directory.as_deref())
                != cache_root(&self.paths, self.cache_directory.as_deref());
            let mut update = PendingCache {
                replace: replacing || self.cache.is_none(),
                clear_old: replacing && clear_old,
                ..PendingCache::default()
            };
            if update.replace && !(same_target && self.pending_cache.is_some()) {
                match open_cache(&self.paths, &next) {
                    Ok(cache) => update.replacement = Some(cache),
                    Err(error) if patches.is_some() => {
                        return Err(format!(
                            "Выбранный каталог кэша недоступен: {}.",
                            cache_error(error)
                        ));
                    }
                    Err(_) => {} // Full-file recovery can proceed with the local library.
                }
            }
            Some((update, same_target))
        } else {
            None
        };

        let stored = match patches {
            Some(patches) => self.settings_file.patch_many(&mut self.storage, patches),
            None => self.settings_file.reset(&mut self.storage),
        };
        if let Err(error) = stored {
            if matches!(error, StorageError::InvalidSettingsFile(_)) {
                self.settings_error = Some(FILE_ERROR.into());
            }
            return Err(settings_error(&error));
        }
        self.settings_error = None;
        // The disk result includes unrelated edits. Only these acknowledged
        // fields are applied to a running process.
        let torrents_disabled =
            !next.network.torrents_enabled && self.settings.network.torrents_enabled;
        let tracker_disabled =
            (!next.catalog_enabled && self.settings.catalog_enabled) || torrents_disabled;
        let playback_preferences_changed = next.preferred_resolution
            != self.settings.preferred_resolution
            || next.preferred_language != self.settings.preferred_language
            || next.subtitles != self.settings.subtitles;
        if catalog_changed || proxy_changed || network_changed || download_directory_changed {
            self.download_sources.cancel();
        }
        if catalog_changed
            || proxy_changed
            || cache_update.is_some()
            || next.network != self.settings.network
            || !next.prefetch_next_episode
        {
            self.cancel_episode_preparation(false).await;
        }
        self.settings = next;
        if let Some((mut update, same_target)) = cache_update {
            if same_target && let Some(previous) = self.pending_cache.take() {
                update.replacement = previous.replacement;
                update.clear_old |= previous.clear_old;
            }
            self.pending_cache = Some(update);
        }
        if let Some(catalog) = catalog {
            self.catalog = Arc::new(catalog);
            self.catalog_revision = self.catalog_revision.wrapping_add(1);
            self.catalog_jobs.abort_all();
        }
        if tracker_disabled || proxy_changed {
            self.tracker_search.cancel();
            self.tracker = tracker::Account::new(self.settings.catalog_proxy.clone());
            self.reset_tracker_prompt();
            self.discovery.clear();
            self.publish_source_offers();
        }
        self.download_network_changed(network_changed, tracker_disabled || proxy_changed);
        if download_directory_changed || network_changed || catalog_changed || proxy_changed {
            self.publish_downloads();
        }
        if catalog_changed && !self.settings.catalog_enabled || proxy_changed {
            let message = if self.settings.catalog_enabled {
                "Маршрут каталога изменён. Повторите запрос."
            } else {
                "Каталог отключён в настройках. Ручные источники и локальная библиотека доступны."
            };
            self.send(Event::BrowseState(AsyncState::Error(message.into())));
            self.send(Event::SearchState(AsyncState::Error(message.into())));
            self.send(Event::SourcesState(AsyncState::Ready(Vec::new())));
        } else if torrents_disabled {
            self.source_error(
                Level::Warning,
                "Поиск торрент-источников выключен вместе с BitTorrent.",
            );
        }
        if playback_preferences_changed {
            apply_playback_preferences(&self.settings, &mut self.source_preferences);
            self.discovery
                .update_playback_preferences(&self.source_preferences);
            self.publish_discovery();
            self.send(Event::SourcePreferences(self.source_preferences.clone()));
        }
        if torrents_disabled
            && self
                .active
                .as_ref()
                .is_some_and(|active| active.stream.torrent.is_some())
        {
            self.close_active("Торрент-сессия остановлена: BitTorrent отключён.")
                .await;
        }
        if self.active.is_none() {
            self.apply_pending_cache();
        }
        self.publish_selection();
        Ok(())
    }

    pub(super) fn apply_pending_cache(&mut self) {
        let Some(mut pending) = self.pending_cache.take() else {
            return;
        };
        if pending.replace && pending.replacement.is_none() {
            match open_cache(&self.paths, &self.settings) {
                Ok(cache) => pending.replacement = Some(cache),
                Err(error) => {
                    self.status(
                        Level::Error,
                        &format!("Каталог кэша недоступен: {}.", cache_error(error)),
                    );
                    self.pending_cache = Some(pending);
                    return;
                }
            }
        }
        let cache = pending.replacement.as_ref().or(self.cache.as_deref());
        if let Some(cache) = cache
            && let Err(error) = cache.set_policy(cache_policy(self.settings.cache_limit))
        {
            self.status(
                Level::Error,
                &format!(
                    "Не удалось применить настройки кэша: {}.",
                    cache_error(error)
                ),
            );
            self.pending_cache = Some(pending);
            return;
        }
        if let Some(replacement) = pending.replacement.take() {
            let old = self.cache.replace(Arc::new(replacement));
            if pending.clear_old
                && let Some(old) = old
                && let Err(error) = old.clear_inactive()
            {
                self.status(
                    Level::Warning,
                    &format!("Не удалось очистить прежний кэш: {}.", cache_error(error)),
                );
            }
        }
        self.cache_limit = self.settings.cache_limit;
        self.cache_directory
            .clone_from(&self.settings.cache_directory);
        if let Some(usage) = self.cache_usage() {
            self.send(Event::CacheUsage(usage));
        }
    }
}

fn settings_error(error: &StorageError) -> String {
    match error {
        StorageError::InvalidInput("catalog proxy") => {
            "Укажите адрес прокси HTTP(S) или SOCKS5 без логина, пароля и пути."
        }
        StorageError::InvalidInput("torrent rate") => {
            "Лимит BitTorrent: пауза, без ограничений или 16 384…4 294 967 295 байт/с."
        }
        StorageError::InvalidInput(_) => "Проверьте значения настроек.",
        StorageError::InvalidSettingsFile(_) => FILE_ERROR,
        _ => "Не удалось сохранить настройки в settings.toml.",
    }
    .into()
}

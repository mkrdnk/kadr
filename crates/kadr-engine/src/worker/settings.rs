use kadr_cache::{CacheManager, CachePolicy, Error as CacheError};
use kadr_catalog::{Client, Error as CatalogError, Options};
use kadr_storage::{CacheLimit, Error as StorageError, SettingsPatch, UserSettings};

use super::*;
use crate::{SettingsResult, SettingsState};

fn file_error(language: Language) -> &'static str {
    language.text("Не удалось прочитать settings.toml. Доступны локальная библиотека и ручные HTTP-источники. Исправьте файл и перезапустите приложение или сбросьте файл в настройках.", "Couldn’t read settings.toml. You can still use the local library and open HTTP sources. Fix the file and restart, or recover the file in Settings.")
}

pub(super) fn load(
    file: &SettingsFile,
    storage: &mut Storage,
    language: Language,
) -> (UserSettings, Option<String>) {
    let result = file.load_or_migrate(storage).and_then(|settings| {
        validate_network(&settings)?;
        Ok(settings)
    });
    match result {
        Ok(settings) => (settings, None),
        Err(_) => (
            UserSettings {
                prefetch_next_episode: false,
                language,
                ..UserSettings::recovery_defaults()
            },
            Some(file_error(language).into()),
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

pub(super) fn catalog_error(language: Language, error: CatalogError) -> String {
    match error {
        CatalogError::MissingClientId => {
            language.text("Каталог Trakt недоступен в этой сборке. Ручные источники и локальная библиотека доступны. [TRAKT_MISSING_CLIENT_ID]", "Trakt is unavailable in this build. You can still use manual sources and the local library. [TRAKT_MISSING_CLIENT_ID]").into()
        }
        CatalogError::Http(status @ (401 | 403)) => {
            crate::localized_format!(language, "Trakt отклонил запрос (HTTP {status}).", "Trakt rejected the request (HTTP {status}).")
        }
        error => error.message(language),
    }
}

pub(super) fn cache_error(language: Language, error: CacheError) -> String {
    match error {
        CacheError::InvalidInput => {
            language.text("недопустимые параметры кэша", "invalid cache settings")
        }
        CacheError::UnsafePath => language.text("небезопасный путь к кэшу", "unsafe cache path"),
        CacheError::Busy => language.text(
            "кэш уже открыт в другом процессе",
            "the cache is already open in another process",
        ),
        CacheError::CorruptIndex => language.text(
            "повреждён или не поддерживается индекс кэша",
            "the cache index is damaged or unsupported",
        ),
        CacheError::QuotaExceeded => language.text(
            "не хватает свободного лимита кэша",
            "the cache limit is too low",
        ),
        CacheError::ReservationExceeded => language.text(
            "данные превысили резерв кэша",
            "the data exceeded the reserved cache space",
        ),
        CacheError::OutOfSpace => {
            language.text("на диске недостаточно места", "insufficient disk space")
        }
        CacheError::AlreadyExists => {
            language.text("файл уже существует", "the file already exists")
        }
        CacheError::Cancelled => language.text("операция отменена", "the operation was cancelled"),
        CacheError::Source => language.text(
            "не удалось прочитать данные источника",
            "couldn’t read the source data",
        ),
        CacheError::Io => language.text("ошибка доступа к файлам", "file access error"),
        CacheError::QuotaCapacity { needed, available } => {
            return crate::localized_format!(
                language,
                "кэш требует {needed} байт при доступном лимите {available} байт",
                "the cache requires {needed} bytes with {available} bytes available"
            );
        }
        CacheError::DiskCapacity { needed, available } => {
            return crate::localized_format!(
                language,
                "на диске требуется {needed} байт при доступных {available} байтах",
                "{needed} bytes are required with {available} bytes available on disk"
            );
        }
    }
    .into()
}

fn validate_network(settings: &UserSettings) -> Result<(), StorageError> {
    if settings.network.torrents_enabled
        && engine_options(&settings.network, settings.language).is_err()
    {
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
        let language = self.settings.language;
        match self.storage.patch_app_state(patch) {
            Ok(state) => self.app_state = state,
            Err(_) => self.status(
                Level::Error,
                language.text(
                    "Не удалось сохранить состояние интерфейса.",
                    "Couldn’t save the interface state.",
                ),
            ),
        }
        if matches!(patch, AppStatePatch::SidebarCollapsed(_)) {
            self.send(Event::SidebarCollapsed(self.app_state.sidebar_collapsed));
        }
        self.send(Event::AppState(self.app_state));
    }

    pub(super) async fn clear_cache(&mut self) -> Result<(), String> {
        let language = self.settings.language;
        self.cancel_episode_preparation(false).await;
        let cache = self.cache.as_deref().ok_or(language.text(
            "Каталог кэша недоступен.",
            "The cache folder is unavailable.",
        ))?;
        let usage = cache.clear_inactive().map_err(|error| {
            crate::localized_format!(
                language,
                "Не удалось очистить кэш: {}.",
                "Couldn’t clear the cache: {}.",
                cache_error(language, error)
            )
        })?;
        self.send(Event::CacheUsage(crate::CacheUsage::from_cache(usage)));
        Ok(())
    }

    pub(super) async fn clear_history(&mut self) -> Result<(), String> {
        let language = self.settings.language;
        if self.active.is_some() {
            return Err(language
                .text(
                    "Сначала остановите текущую сессию.",
                    "Stop the current session first.",
                )
                .into());
        }
        self.cancel_episode_preparation(true).await;
        self.storage.clear_playback_data().map_err(|_| {
            language.text(
                "Не удалось очистить историю.",
                "Couldn’t clear watch history.",
            )
        })?;
        self.publish_library();
        self.publish_marks();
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
        let language = self.settings.language;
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
                        Err(language
                            .text(
                                "Папка кэша изменилась. Выберите папку снова.",
                                "The cache folder changed. Choose it again.",
                            )
                            .into()),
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
        let language = self.settings.language;
        if requested.trakt_client_id.is_some() {
            return Err(language
                .text(
                    "Для каталога Trakt используется Client ID, включённый в сборку.",
                    "Trakt uses the Client ID included in this build.",
                )
                .into());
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
        let language = self.settings.language;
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
            .map_err(|error| settings_error(language, &error))?;
        let network_changed = next.network != self.settings.network;
        let download_directory_changed =
            next.downloads_directory != self.settings.downloads_directory;
        if download_directory_changed && let Some(directory) = next.downloads_directory.as_deref() {
            self.check_download_directory_setting(directory)?;
        }
        let catalog_changed = next.catalog_enabled != self.settings.catalog_enabled;
        let proxy_changed = next.catalog_proxy != self.settings.catalog_proxy;
        let catalog = if catalog_changed || proxy_changed {
            Some(
                catalog_client(&next, self.trakt_id)
                    .map_err(|error| catalog_error(language, error))?,
            )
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
                        return Err(crate::localized_format!(
                            language,
                            "Выбранный каталог кэша недоступен: {}.",
                            "The selected cache folder is unavailable: {}.",
                            cache_error(language, error)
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
                self.settings_error = Some(file_error(language).into());
            }
            return Err(settings_error(language, &error));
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
        self.tracker.language = self.settings.language;
        let language = self.settings.language;
        if let Some((mut update, same_target)) = cache_update {
            if same_target && let Some(previous) = self.pending_cache.take() {
                update.replacement = previous.replacement;
                update.clear_old |= previous.clear_old;
            }
            self.pending_cache = Some(update);
        }
        if let Some(catalog) = catalog {
            self.catalog = Arc::new(catalog);
            let _ = self
                .trakt
                .send(super::trakt::Message::Client(self.catalog.clone()));
            self.catalog_revision = self.catalog_revision.wrapping_add(1);
            self.catalog_jobs.abort_all();
        }
        if tracker_disabled || proxy_changed {
            self.tracker_search.cancel();
            self.tracker =
                tracker::Account::new(self.settings.catalog_proxy.clone(), self.settings.language);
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
                language.text(
                    "Маршрут каталога изменён. Повторите запрос.",
                    "The catalog connection changed. Try again.",
                )
            } else {
                language.text("Каталог отключён в настройках. Ручные источники и локальная библиотека доступны.", "The catalog is disabled in Settings. You can still use manual sources and the local library.")
            };
            self.send(Event::BrowseState(AsyncState::Error(message.into())));
            self.send(Event::SearchState(AsyncState::Error(message.into())));
            self.send(Event::SourcesState(AsyncState::Ready(Vec::new())));
        } else if torrents_disabled {
            self.source_error(
                Level::Warning,
                language.text(
                    "Поиск торрент-источников выключен вместе с BitTorrent.",
                    "Disabling BitTorrent also disabled torrent search.",
                ),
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
            self.close_active(language.text(
                "Торрент-сессия остановлена: BitTorrent отключён.",
                "The torrent session stopped because BitTorrent was disabled.",
            ))
            .await;
        }
        if self.active.is_none() {
            self.apply_pending_cache();
        }
        self.publish_selection();
        Ok(())
    }

    pub(super) fn apply_pending_cache(&mut self) {
        let language = self.settings.language;
        let Some(mut pending) = self.pending_cache.take() else {
            return;
        };
        if pending.replace && pending.replacement.is_none() {
            match open_cache(&self.paths, &self.settings) {
                Ok(cache) => pending.replacement = Some(cache),
                Err(error) => {
                    self.status(
                        Level::Error,
                        &crate::localized_format!(
                            language,
                            "Каталог кэша недоступен: {}.",
                            "The cache folder is unavailable: {}.",
                            cache_error(language, error)
                        ),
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
                &crate::localized_format!(
                    language,
                    "Не удалось применить настройки кэша: {}.",
                    "Couldn’t apply the cache settings: {}.",
                    cache_error(language, error)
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
                    &crate::localized_format!(
                        language,
                        "Не удалось очистить прежний кэш: {}.",
                        "Couldn’t clear the old cache: {}.",
                        cache_error(language, error)
                    ),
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

fn settings_error(language: Language, error: &StorageError) -> String {
    match error {
        StorageError::InvalidInput("catalog proxy") => language.text(
            "Укажите адрес прокси HTTP(S) или SOCKS5 без логина, пароля и пути.",
            "Enter an HTTP(S) or SOCKS5 proxy address without credentials or a path.",
        ),
        StorageError::InvalidInput("torrent rate") => language.text(
            "Лимит BitTorrent: пауза, без ограничений или 16 384…4 294 967 295 байт/с.",
            "Set the BitTorrent limit to paused, unlimited, or 16,384–4,294,967,295 B/s.",
        ),
        StorageError::InvalidInput(_) => {
            language.text("Проверьте значения настроек.", "Check the settings values.")
        }
        StorageError::InvalidSettingsFile(_) => file_error(language),
        _ => language.text(
            "Не удалось сохранить настройки в settings.toml.",
            "Couldn’t save settings.toml.",
        ),
    }
    .into()
}

#[cfg(test)]
mod tests {
    use std::{path::Path, time::Duration};

    use futures_channel::mpsc::UnboundedReceiver;
    use futures_util::StreamExt as _;

    use crate::{Command, Engine, EngineDirectories, Event, SettingsPatch, SettingsResult};

    fn start(root: &Path) -> (Engine, UnboundedReceiver<Event>) {
        Engine::start_with_directories(EngineDirectories {
            data_directory: root.join("data"),
            config_directory: root.join("config"),
            cache_directory: root.join("cache"),
        })
        .unwrap()
    }

    async fn wait<T>(
        events: &mut UnboundedReceiver<Event>,
        mut select: impl FnMut(Event) -> Option<T>,
    ) -> T {
        tokio::time::timeout(Duration::from_secs(8), async {
            while let Some(event) = events.next().await {
                if let Some(value) = select(event) {
                    return value;
                }
            }
            panic!("engine event stream closed");
        })
        .await
        .expect("engine settings event")
    }

    async fn patch(
        engine: &mut Engine,
        events: &mut UnboundedReceiver<Event>,
        request: u64,
        patch: SettingsPatch,
    ) -> SettingsResult {
        assert!(engine.dispatch(Command::PatchSettings { request, patch }));
        wait(events, |event| match event {
            Event::SettingsResult(result) if result.request == request => Some(result),
            _ => None,
        })
        .await
    }

    #[tokio::test]
    async fn remote_settings_commands_acknowledge_written_values_and_restart() {
        let directory = tempfile::tempdir().unwrap();
        let (mut engine, mut events) = start(directory.path());
        let initial = wait(&mut events, |event| match event {
            Event::SettingsState(state) => Some(state),
            _ => None,
        })
        .await;
        assert!(!initial.effective.remote_enabled);
        assert_eq!(initial.effective.remote_interface, None);
        let selected = Some("en0".into());
        let interface = patch(
            &mut engine,
            &mut events,
            1,
            SettingsPatch::RemoteInterface(selected.clone()),
        )
        .await;
        assert_eq!(interface.result, Ok(()));
        assert_eq!(interface.state.effective.remote_interface, selected);
        assert!(!interface.state.effective.remote_enabled);
        let enabled = patch(
            &mut engine,
            &mut events,
            2,
            SettingsPatch::RemoteEnabled(true),
        )
        .await;
        assert_eq!(enabled.result, Ok(()));
        assert!(enabled.state.effective.remote_enabled);
        let rejected = patch(
            &mut engine,
            &mut events,
            3,
            SettingsPatch::RemoteInterface(Some(String::new())),
        )
        .await;
        assert!(rejected.result.is_err());
        assert_eq!(rejected.state, enabled.state);
        assert!(engine.join());

        let (mut engine, mut events) = start(directory.path());
        let restarted = wait(&mut events, |event| match event {
            Event::SettingsState(state) => Some(state),
            _ => None,
        })
        .await;
        assert_eq!(restarted, enabled.state);
        let disabled = patch(
            &mut engine,
            &mut events,
            4,
            SettingsPatch::RemoteEnabled(false),
        )
        .await;
        assert_eq!(disabled.result, Ok(()));
        assert!(!disabled.state.effective.remote_enabled);
        assert_eq!(disabled.state.effective.remote_interface, selected);
        assert!(engine.join());
    }
}

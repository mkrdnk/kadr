use std::{
    cell::RefCell,
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    rc::Rc,
};

use gpui::{
    App, AppContext, Bounds, ClipboardItem, Entity, PathPromptOptions, Window, WindowHandle,
    WindowOptions, point, px, size,
};
use kadr_engine::{
    AppState, AppStatePatch, CacheLimit, CacheUsage, Command, DownloadRemoval, Engine,
    PlayerChoice, PlayerPreference, RateLimit, SettingsPatch, SettingsResult, SettingsState,
    SubtitlePreference, ThemePreference as EngineTheme, UserSettings, WindowBounds, WindowSize,
};
use kadr_ui::{
    KadrView, Language, UiStatus,
    settings_window::{
        SettingsAction, SettingsCacheFolderChoice, SettingsCacheLimit, SettingsCacheStats,
        SettingsChange, SettingsDownloadClearPreview, SettingsDownloadClearRequest, SettingsField,
        SettingsIntent, SettingsModel, SettingsPlayer, SettingsProvider, SettingsRemoteModel,
        SettingsRemoteStatus, SettingsSection, SettingsStatus, SettingsValues, SettingsWindow,
        ThemePreference, settings_window_title,
    },
};

use super::Desktop;

fn unavailable(cx: &App) -> &'static str {
    crate::interface_language(cx).text(
        "Медиаядро недоступно или занято. Попробуйте снова.",
        "The media engine is busy or unavailable. Try again.",
    )
}

const REPOSITORY: &str = "https://github.com/mkrdnk/kadr";

#[derive(Clone, Copy)]
enum Target {
    Field(SettingsField),
    Action(SettingsAction),
}

const CACHE_FOLDER_ACTION: Target = Target::Action(SettingsAction::ChooseCacheFolder);
const DOWNLOADS_FOLDER_ACTION: Target = Target::Action(SettingsAction::ChooseDownloadsFolder);
const CLEAR_DOWNLOADS_ACTION: Target = Target::Action(SettingsAction::ClearDownloads);

struct CacheFolderChange {
    effective: PathBuf,
    saved: PathBuf,
    selected: PathBuf,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct DownloadClearRequest {
    window: WindowHandle<SettingsWindow>,
    request: SettingsDownloadClearRequest,
}

#[derive(Default)]
pub(super) struct SettingsController {
    pub snapshot: Option<SettingsState>,
    pub cache: Option<CacheUsage>,
    pub downloads_available: bool,
    pub default_downloads_directory: Option<PathBuf>,
    app_state: Option<AppState>,
    app_state_writes: VecDeque<AppStatePatch>,
    open_on_ready: Option<Option<SettingsSection>>,
    window: Option<WindowHandle<SettingsWindow>>,
    cache_folder_change: Option<CacheFolderChange>,
    download_clear_previews: VecDeque<DownloadClearRequest>,
    download_clear_confirmation: Option<(DownloadClearRequest, DownloadRemoval)>,
    download_clear_results: VecDeque<WindowHandle<SettingsWindow>>,
    pending: HashMap<u64, Target>,
    next_request: u64,
    deferred: Vec<SettingsField>,
    model: Option<SettingsModel>,
    remote: SettingsRemoteModel,
    trakt: kadr_ui::settings_window::TraktModel,
    authorize_url: Option<String>,
    callback: Option<tokio::sync::mpsc::Sender<String>>,
}

impl SettingsController {
    pub fn window_handle(&self) -> Option<WindowHandle<SettingsWindow>> {
        self.window
    }

    pub fn update_trakt(&mut self, data: &kadr_engine::TraktView, active: bool, cx: &mut App) {
        use kadr_engine::TraktStatus::*;
        self.authorize_url = None;
        self.callback = None;
        if let Authorize { url, paste } = &data.status {
            self.authorize_url = Some(url.clone());
            self.callback = paste.clone();
            cx.open_url(url);
        }
        self.trakt = kadr_ui::settings_window::TraktModel {
            name: data.name.clone(),
            options: data.options,
            local_plays: data.local_plays,
            avatar: data.avatar.clone(),
            synced: data.synced.clone(),
            authorizing: self.authorize_url.is_some(),
            paste_callback: self.callback.is_some(),
            unavailable: matches!(data.status, Unconfigured),
            status: match data.status {
                Idle if data.name.is_some() => ("Подключено", "Connected"),
                Idle => ("", ""),
                Syncing if data.synced.is_none() => ("Первая синхронизация…", "Initial sync…"),
                Syncing => ("Синхронизация…", "Syncing…"),
                Authorize { paste: Some(_), .. } => (
                    "После входа скопируйте адрес страницы из браузера и вставьте его здесь.",
                    "After signing in, copy the page URL from your browser and paste it here.",
                ),
                Authorize { .. } => (
                    "Подтвердите вход в браузере. Kadr дождётся ответа.",
                    "Approve sign-in in your browser. Kadr will wait for confirmation.",
                ),
                Expired => (
                    "Время входа истекло. Попробуйте ещё раз.",
                    "Sign-in expired. Try again.",
                ),
                Denied => ("Вход отклонён.", "Sign-in denied."),
                CallbackUnavailable => (
                    "Проверьте адрес возврата Trakt и доступность локального порта 47831.",
                    "Check your Trakt redirect URI and availability of local port 47831.",
                ),
                Unauthorized => ("Войдите повторно", "Please sign in again"),
                Offline => (
                    "Нет соединения. Повторим позже.",
                    "Offline. Will retry later.",
                ),
                Limited => (
                    "Достигнут лимит Trakt. Проверьте ограничения аккаунта.",
                    "Trakt limit reached. Check your account limits.",
                ),
                Vault => (
                    "Нет доступа к системному хранилищу секретов. Разблокируйте его и повторите попытку.",
                    "Cannot access the system keychain. Unlock it and try again.",
                ),
                StorageError => (
                    "Не удалось обновить локальную базу Kadr. Повторим позже.",
                    "Could not update the local Kadr database. Will retry later.",
                ),
                Changed => (
                    "Данные Trakt изменились во время загрузки. Повторим синхронизацию автоматически.",
                    "Trakt data changed during download. Sync will retry automatically.",
                ),
                ProgressPending => (
                    "Часть прогресса ещё не отправлена в Trakt. Повторим автоматически.",
                    "Some playback progress is still pending. Kadr will retry automatically.",
                ),
                Pending => (
                    "Часть изменений ещё не отправлена в Trakt. Повторим автоматически.",
                    "Some changes are still pending. Kadr will retry automatically.",
                ),
                InvalidResponse => (
                    "Не удалось обработать данные Trakt. Повторим позже.",
                    "Could not process Trakt data. Will retry later.",
                ),
                Error => (
                    "Trakt не выполнил запрос. Повторим позже.",
                    "Trakt could not complete the request. Will retry later.",
                ),
                Unconfigured => (
                    "Вход в Trakt не настроен в этой сборке.",
                    "Trakt sign-in is unavailable in this build.",
                ),
            },
        };
        self.refresh(active, cx);
    }
    pub fn update_remote(
        &mut self,
        model: SettingsRemoteModel,
        playback_active: bool,
        cx: &mut App,
    ) {
        if self.remote != model {
            self.remote = model;
            self.refresh(playback_active, cx);
        }
    }

    pub fn acknowledge_app_state(&mut self, app_state: AppState) {
        if self.app_state.replace(app_state).is_some() {
            self.app_state_writes.pop_front();
        }
    }

    pub fn patch_app_state(&mut self, patch: AppStatePatch, backend: &mut Engine) -> bool {
        if !backend.dispatch(Command::PatchAppState(patch)) {
            return false;
        }
        self.app_state_writes.push_back(patch);
        true
    }

    pub fn current_main_window_size(&self) -> Option<WindowSize> {
        self.app_state_writes
            .iter()
            .rev()
            .find_map(|patch| match patch {
                AppStatePatch::MainWindowSize(size) => Some(*size),
                _ => None,
            })
            .or_else(|| self.app_state.and_then(|state| state.main_window_size))
    }

    fn current_bounds(&self) -> Option<WindowBounds> {
        self.app_state_writes
            .iter()
            .rev()
            .find_map(|patch| match patch {
                AppStatePatch::SettingsWindowBounds(bounds) => Some(*bounds),
                _ => None,
            })
            .unwrap_or_else(|| {
                self.app_state
                    .and_then(|state| state.settings_window_bounds)
            })
    }

    fn current_section(&self) -> kadr_engine::SettingsSection {
        self.app_state_writes
            .iter()
            .rev()
            .find_map(|patch| match patch {
                AppStatePatch::SettingsSection(section) => Some(*section),
                _ => None,
            })
            .or(self.app_state.map(|state| state.settings_section))
            .unwrap_or_default()
    }

    pub fn has_pending_writes(&self) -> bool {
        !self.pending.is_empty() || !self.app_state_writes.is_empty()
    }

    pub fn open_when_ready(&mut self) -> Option<Option<SettingsSection>> {
        self.open_on_ready.take()
    }

    fn model(&self, playback_active: bool) -> SettingsModel {
        let Some(snapshot) = &self.snapshot else {
            return SettingsModel {
                playback_active,
                ..SettingsModel::default()
            };
        };
        let saved_cache = cache_folder(snapshot, &snapshot.settings);
        let effective_cache = cache_folder(snapshot, &snapshot.effective);
        SettingsModel {
            values: values(&snapshot.settings),
            remote: self.remote.clone(),
            trakt: self.trakt.clone(),
            cache_stats: self
                .cache
                .map_or_else(SettingsCacheStats::default, |usage| SettingsCacheStats {
                    used_bytes: Some(usage.occupied_bytes),
                    limit_bytes: match usage.policy {
                        CacheLimit::Fixed(bytes) => Some(bytes),
                        CacheLimit::Auto => None,
                    },
                    free_bytes: Some(usage.available_bytes),
                }),
            cache_folder: Some(saved_cache.to_string_lossy().into_owned()),
            effective_cache_folder: (saved_cache != effective_cache)
                .then(|| effective_cache.to_string_lossy().into_owned()),
            downloads_folder: self
                .downloads_folder(&snapshot.settings)
                .map(|path| path.to_string_lossy().into_owned()),
            downloads_clear_available: self.downloads_available,
            config_path: Some(snapshot.file_path.to_string_lossy().into_owned()),
            config_error: snapshot.file_error.clone(),
            catalog_available: snapshot.catalog_available,
            playback_active,
            external_players: [
                kadr_engine::player_available(PlayerPreference::Mpv),
                kadr_engine::player_available(PlayerPreference::Vlc),
            ],
            version: env!("CARGO_PKG_VERSION").into(),
        }
    }

    fn downloads_folder<'a>(&'a self, settings: &'a UserSettings) -> Option<&'a Path> {
        settings
            .downloads_directory
            .as_deref()
            .or(self.default_downloads_directory.as_deref())
    }

    pub fn refresh(&mut self, playback_active: bool, cx: &mut App) {
        let Some(window) = self.window else { return };
        let model = self.model(playback_active);
        if self.model.as_ref() != Some(&model) {
            self.model = Some(model.clone());
            let _ = window.update(cx, |view, window, cx| {
                if view.language() != model.values.language {
                    window.set_window_title(settings_window_title(model.values.language));
                }
                view.update_model(model, cx);
            });
        }
        let deferred = self
            .snapshot
            .as_ref()
            .map_or_else(Vec::new, deferred_fields);
        if deferred != self.deferred {
            let _ = window.update(cx, |view, _, cx| view.set_deferred_fields(&deferred, cx));
            self.deferred = deferred;
        }
    }

    fn status(&self, target: Target, status: SettingsStatus, cx: &mut App) {
        if let Some(window) = self.window {
            let _ = window.update(cx, |view, _, cx| match target {
                Target::Field(field) => view.set_field_status(field, status, cx),
                Target::Action(action) => view.set_action_status(action, status, cx),
            });
        }
    }

    pub fn finish(&mut self, result: SettingsResult, playback_active: bool, cx: &mut App) {
        let SettingsResult {
            request,
            state,
            result,
        } = result;
        self.snapshot = Some(state);
        self.refresh(playback_active, cx);
        if let Some(target) = self.pending.remove(&request) {
            let next_session = match target {
                Target::Field(field) => self.deferred.contains(&field),
                Target::Action(_) => false,
            };
            let status = match result {
                Ok(()) if next_session => SettingsStatus::NextSession,
                Ok(()) => SettingsStatus::Applied,
                Err(message)
                    if self
                        .snapshot
                        .as_ref()
                        .and_then(|state| state.file_error.as_ref())
                        == Some(&message)
                        && matches!(target, Target::Field(_)) =>
                {
                    SettingsStatus::Idle
                }
                Err(message) => SettingsStatus::Error(message),
            };
            self.status(target, status, cx);
        }
    }

    pub fn disconnect(&mut self, cx: &mut App) {
        self.app_state_writes.clear();
        self.downloads_available = false;
        self.download_clear_confirmation = None;
        self.refresh(false, cx);
        for origin in std::mem::take(&mut self.download_clear_previews) {
            self.show_download_clear_preview(origin, Err(unavailable(cx).into()), cx);
        }
        while !self.download_clear_results.is_empty() {
            self.finish_download_clear(Err(unavailable(cx).into()), cx);
        }
        for (_, target) in std::mem::take(&mut self.pending) {
            self.status(target, SettingsStatus::Error(unavailable(cx).into()), cx);
        }
    }

    pub fn finish_download_clear_preview(
        &mut self,
        result: Result<DownloadRemoval, String>,
        cx: &mut App,
    ) {
        // The worker replies in command order. Keep closed windows in this queue
        // until their replies arrive, since a new window reuses UI request IDs.
        if let Some(origin) = self.download_clear_previews.pop_front() {
            self.show_download_clear_preview(origin, result, cx);
        }
    }

    fn show_download_clear_preview(
        &mut self,
        origin: DownloadClearRequest,
        result: Result<DownloadRemoval, String>,
        cx: &mut App,
    ) {
        if self.window != Some(origin.window) {
            return;
        }
        let display = result
            .as_ref()
            .map(|plan| SettingsDownloadClearPreview {
                films: plan.films,
                episodes: plan.episodes,
                bytes: plan.bytes,
            })
            .map_err(Clone::clone);
        let shown = origin.window.update(cx, |view, window, cx| {
            view.set_download_clear_preview(origin.request, display, window, cx)
        });
        if matches!(shown, Ok(true))
            && let Ok(plan) = result
        {
            self.download_clear_confirmation = Some((origin, plan));
        }
    }

    fn take_download_clear_confirmation(
        &mut self,
        origin: DownloadClearRequest,
    ) -> Option<DownloadRemoval> {
        let (confirmed, _) = self.download_clear_confirmation.as_ref()?;
        if *confirmed != origin {
            return None;
        }
        self.download_clear_confirmation
            .take()
            .map(|(_, plan)| plan)
    }

    pub fn finish_download_clear(&mut self, result: Result<(), String>, cx: &mut App) {
        if let Some(window) = self.download_clear_results.pop_front()
            && self.window == Some(window)
        {
            let status = match result {
                Ok(()) => SettingsStatus::Applied,
                Err(message) => SettingsStatus::Error(message),
            };
            self.status(CLEAR_DOWNLOADS_ACTION, status, cx);
        }
    }
}

fn cache_folder<'a>(snapshot: &'a SettingsState, settings: &'a UserSettings) -> &'a Path {
    settings
        .cache_directory
        .as_deref()
        .unwrap_or(&snapshot.default_cache_directory)
}

fn window_options(cx: &App, saved: Option<WindowBounds>, title: &'static str) -> WindowOptions {
    let bounds = saved
        .filter(|bounds| {
            [bounds.x, bounds.y, bounds.width, bounds.height]
                .into_iter()
                .all(f32::is_finite)
        })
        .map_or_else(
            || Bounds::centered(None, size(px(680.), px(560.)), cx),
            |bounds| {
                let origin = point(px(bounds.x), px(bounds.y));
                let size = size(px(bounds.width.max(410.)), px(bounds.height.max(370.)));
                if cx
                    .displays()
                    .iter()
                    .any(|display| display.bounds().contains(&origin))
                {
                    Bounds { origin, size }
                } else {
                    Bounds::centered(None, size, cx)
                }
            },
        );
    WindowOptions {
        window_bounds: Some(gpui::WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(px(410.), px(370.))),
        ..crate::desktop_window_options(cx, title)
    }
}

pub(super) fn open(
    state: &Rc<RefCell<Desktop>>,
    main: &Entity<KadrView>,
    section: Option<SettingsSection>,
    cx: &mut App,
) {
    let existing = {
        let mut desktop = state.borrow_mut();
        if desktop.quitting {
            return;
        }
        if desktop.preferences.app_state.is_none() {
            if desktop.closed {
                main.update(cx, |view, cx| {
                    view.set_status(UiStatus::error(unavailable(cx)), cx)
                });
            } else {
                desktop.preferences.open_on_ready = Some(section);
            }
            return;
        }
        desktop.preferences.window
    };
    if let Some(window) = existing
        && window
            .update(cx, |view, window, cx| {
                if let Some(section) = section {
                    view.select_section(section, cx);
                }
                window.activate_window();
            })
            .is_ok()
    {
        return;
    }
    let (model, bounds, section) = {
        let desktop = state.borrow();
        let settings = &desktop.preferences;
        (
            settings.model(
                desktop.active
                    || main.read(cx).is_preparing()
                    || main.read(cx).is_session_stopping(),
            ),
            settings.current_bounds(),
            section.unwrap_or_else(|| ui_section(settings.current_section())),
        )
    };
    let title = settings_window_title(model.values.language);
    let options = window_options(cx, bounds, title);
    let weak = Rc::downgrade(state);
    let result = cx.open_window(options, |window, cx| {
        window.set_window_title(title);
        let handle = WindowHandle::new(window.window_handle().window_id());
        window.on_next_frame(|window, _| window.activate_window());
        #[cfg(target_os = "macos")]
        window.on_next_frame(|window, cx| crate::sync_initial_backing_scale(window, cx, false));
        let view = cx.new(|cx: &mut gpui::Context<SettingsWindow>| {
            let weak = weak.clone();
            cx.observe_window_bounds(window, move |_, window, _| {
                if let Some(state) = weak.upgrade() {
                    persist_bounds(&mut state.borrow_mut(), window);
                }
            })
            .detach();
            SettingsWindow::new(model.clone()).with_section(section)
        });
        let weak_close = weak.clone();
        window.on_window_should_close(cx, move |window, cx| {
            if let Some(state) = weak_close.upgrade() {
                let mut desktop = state.borrow_mut();
                persist_bounds(&mut desktop, window);
                forget_window(&mut desktop, cx);
                restore_main_focus(&desktop, cx);
            }
            true
        });
        cx.subscribe(&view, move |_, intent, cx| {
            if let Some(state) = weak.upgrade() {
                handle_intent(&state, handle, intent, cx);
            }
        })
        .detach();
        view
    });
    match result {
        Ok(window) => {
            let mut desktop = state.borrow_mut();
            desktop.preferences.window = Some(window);
            desktop.remote.observe_settings(Some(window), cx);
            desktop.preferences.model = Some(model);
            desktop.preferences.deferred.clear();
            let busy = desktop.active
                || main.read(cx).is_preparing()
                || main.read(cx).is_session_stopping();
            desktop.preferences.refresh(busy, cx);
            for &target in desktop.preferences.pending.values() {
                desktop
                    .preferences
                    .status(target, SettingsStatus::Applying, cx);
            }
            store_section(&mut desktop, section);
            drop(desktop);
            super::remote::refresh_interfaces(state, cx);
        }
        Err(error) => {
            eprintln!("Не удалось открыть настройки: {error:#}");
            main.update(cx, |view, cx| {
                view.set_status(
                    UiStatus::error(kadr_ui::UiText::localized(
                        "Не удалось открыть окно настроек.",
                        "Couldn’t open the settings window.",
                    )),
                    cx,
                )
            });
        }
    }
}

fn forget_window(desktop: &mut Desktop, cx: &mut App) {
    desktop.preferences.window = None;
    desktop.remote.observe_settings(None, cx);
    desktop.preferences.cache_folder_change = None;
    desktop.preferences.download_clear_confirmation = None;
    desktop.preferences.model = None;
    desktop.preferences.deferred.clear();
}

pub(super) fn close(desktop: &mut Desktop, cx: &mut App) {
    if let Some(window) = desktop.preferences.window {
        let _ = window.update(cx, |_, window, _| {
            persist_bounds(desktop, window);
            window.remove_window();
        });
        forget_window(desktop, cx);
    }
}

fn restore_main_focus(desktop: &Desktop, cx: &mut App) {
    if !desktop.quitting {
        let main = desktop.main_window;
        cx.defer(move |cx| {
            let _ = main.update(cx, |_, window, _| window.activate_window());
        });
    }
}

fn persist_bounds(desktop: &mut Desktop, window: &Window) {
    let bounds = window.window_bounds().get_bounds();
    let bounds = WindowBounds {
        x: bounds.origin.x.into(),
        y: bounds.origin.y.into(),
        width: bounds.size.width.into(),
        height: bounds.size.height.into(),
    };
    if desktop.ready && !desktop.closed && desktop.preferences.current_bounds() != Some(bounds) {
        desktop.preferences.patch_app_state(
            AppStatePatch::SettingsWindowBounds(Some(bounds)),
            &mut desktop.backend,
        );
    }
}

fn store_section(desktop: &mut Desktop, section: SettingsSection) {
    let section = engine_section(section);
    if desktop.ready && !desktop.closed && desktop.preferences.current_section() != section {
        desktop.preferences.patch_app_state(
            AppStatePatch::SettingsSection(section),
            &mut desktop.backend,
        );
    }
}

fn submit(
    desktop: &mut Desktop,
    target: Target,
    command: impl FnOnce(u64) -> Command,
    cx: &mut App,
) {
    let request = desktop.preferences.next_request;
    if desktop.ready
        && !desktop.closed
        && !desktop.quitting
        && desktop.backend.dispatch(command(request))
    {
        desktop.preferences.next_request = request.wrapping_add(1);
        desktop.preferences.pending.insert(request, target);
        desktop
            .preferences
            .status(target, SettingsStatus::Applying, cx);
    } else {
        desktop
            .preferences
            .status(target, SettingsStatus::Error(unavailable(cx).into()), cx);
    }
}

fn handle_intent(
    state: &Rc<RefCell<Desktop>>,
    window: WindowHandle<SettingsWindow>,
    intent: &SettingsIntent,
    cx: &mut App,
) {
    if state.borrow().preferences.window != Some(window) {
        return;
    }
    if let SettingsIntent::Action(
        action @ (SettingsAction::ChooseCacheFolder | SettingsAction::ChooseDownloadsFolder),
    ) = *intent
    {
        choose_folder(state, window, action, cx);
        return;
    }
    let mut desktop = state.borrow_mut();
    match intent {
        SettingsIntent::Close => {
            close(&mut desktop, cx);
            restore_main_focus(&desktop, cx);
        }
        SettingsIntent::SectionSelected(section) => store_section(&mut desktop, *section),
        SettingsIntent::Change(change) => {
            let target = Target::Field(change.field());
            match patch(crate::interface_language(cx), change) {
                Ok(patch) => submit(
                    &mut desktop,
                    target,
                    |request| Command::PatchSettings { request, patch },
                    cx,
                ),
                Err(message) => {
                    desktop
                        .preferences
                        .status(target, SettingsStatus::Error(message.into()), cx)
                }
            }
        }
        SettingsIntent::Action(action) => run_action(&mut desktop, *action, cx),
        SettingsIntent::Remote(intent) => {
            drop(desktop);
            super::remote::settings_intent(state, *intent, cx);
        }
        SettingsIntent::CacheFolderChoice(choice) => finish_cache_folder(&mut desktop, *choice, cx),
        SettingsIntent::PreviewClearDownloads(request) => {
            preview_download_clear(
                &mut desktop,
                DownloadClearRequest {
                    window,
                    request: *request,
                },
                cx,
            );
        }
        SettingsIntent::ConfirmClearDownloads(request) => {
            confirm_download_clear(
                &mut desktop,
                DownloadClearRequest {
                    window,
                    request: *request,
                },
                cx,
            );
        }
        SettingsIntent::CancelClearDownloads(request) => {
            desktop
                .preferences
                .take_download_clear_confirmation(DownloadClearRequest {
                    window,
                    request: *request,
                });
        }
    }
}

fn preview_download_clear(desktop: &mut Desktop, origin: DownloadClearRequest, cx: &mut App) {
    if desktop.ready
        && !desktop.closed
        && !desktop.quitting
        && desktop.backend.dispatch(Command::PreviewClearDownloads)
    {
        desktop
            .preferences
            .download_clear_previews
            .push_back(origin);
    } else {
        desktop
            .preferences
            .show_download_clear_preview(origin, Err(unavailable(cx).into()), cx);
    }
}

fn confirm_download_clear(desktop: &mut Desktop, origin: DownloadClearRequest, cx: &mut App) {
    let plan = desktop.preferences.take_download_clear_confirmation(origin);
    if desktop.ready
        && !desktop.closed
        && !desktop.quitting
        && let Some(plan) = plan.filter(|plan| !plan.is_empty())
        && desktop.backend.dispatch(Command::ClearDownloads(plan))
    {
        desktop
            .preferences
            .download_clear_results
            .push_back(origin.window);
    } else {
        desktop.preferences.status(
            CLEAR_DOWNLOADS_ACTION,
            SettingsStatus::Error(unavailable(cx).into()),
            cx,
        );
    }
}

fn run_action(desktop: &mut Desktop, action: SettingsAction, cx: &mut App) {
    let target = Target::Action(action);
    let preferences = &desktop.preferences;
    let completed = SettingsStatus::Applied;
    let missing_path = SettingsStatus::Error(
        crate::interface_language(cx)
            .text("Путь недоступен.", "The path is unavailable.")
            .into(),
    );
    let status = match action {
        SettingsAction::TraktActivate => {
            if let Some(url) = &preferences.authorize_url {
                cx.open_url(url);
            }
            SettingsStatus::Idle
        }
        SettingsAction::TraktPaste => {
            if let Some(sender) = &preferences.callback
                && let Some(text) = cx
                    .read_from_clipboard()
                    .and_then(|item| item.text())
                    .filter(|s| s.len() <= 8192 && s.starts_with("https://"))
                && sender.try_send(text).is_ok()
            {
                SettingsStatus::Idle
            } else {
                SettingsStatus::Error(
                    crate::interface_language(cx)
                        .text(
                            "Скопируйте адрес страницы после входа.",
                            "Copy the page URL after signing in.",
                        )
                        .into(),
                )
            }
        }
        SettingsAction::TraktOption(..)
        | SettingsAction::TraktLogin(_)
        | SettingsAction::TraktCancel
        | SettingsAction::TraktDisconnect
        | SettingsAction::TraktMergeHistory
        | SettingsAction::TraktSync => {
            use kadr_engine::TraktAction;
            let intent = match action {
                SettingsAction::TraktOption(i, on) => TraktAction::Option(i, on),
                SettingsAction::TraktLogin(merge) => TraktAction::Login { merge },
                SettingsAction::TraktMergeHistory => TraktAction::MergeHistory,
                SettingsAction::TraktCancel => TraktAction::CancelLogin,
                SettingsAction::TraktDisconnect => TraktAction::Logout,
                _ => TraktAction::Sync,
            };
            if desktop.backend.dispatch(Command::Trakt(intent)) {
                SettingsStatus::Idle
            } else {
                SettingsStatus::Error(unavailable(cx).into())
            }
        }
        SettingsAction::Reset(section) => {
            return submit(
                desktop,
                target,
                |request| Command::PatchSettings {
                    request,
                    patch: SettingsPatch::ResetSection(engine_section(section)),
                },
                cx,
            );
        }
        SettingsAction::RecoverConfig => {
            return submit(
                desktop,
                target,
                |request| Command::ResetSettingsFile { request },
                cx,
            );
        }
        SettingsAction::ClearCache => {
            return submit(
                desktop,
                target,
                |request| Command::ClearSettingsCache { request },
                cx,
            );
        }
        SettingsAction::ClearHistory => {
            return submit(
                desktop,
                target,
                |request| Command::ClearSettingsHistory { request },
                cx,
            );
        }
        SettingsAction::ChooseCacheFolder
        | SettingsAction::ChooseDownloadsFolder
        | SettingsAction::ClearDownloads => return,
        SettingsAction::OpenCacheFolder => {
            if let Some(snapshot) = &preferences.snapshot {
                cx.open_with_system(cache_folder(snapshot, &snapshot.effective));
                completed
            } else {
                missing_path
            }
        }
        SettingsAction::OpenConfig | SettingsAction::CopyConfigPath => {
            if let Some(snapshot) = &preferences.snapshot {
                if action == SettingsAction::OpenConfig {
                    cx.open_with_system(&snapshot.file_path);
                } else {
                    cx.write_to_clipboard(ClipboardItem::new_string(
                        snapshot.file_path.to_string_lossy().into_owned(),
                    ));
                }
                completed
            } else {
                missing_path
            }
        }
        SettingsAction::CopyRemoteAddress => {
            match (preferences.snapshot.as_ref(), &preferences.remote.status) {
                (Some(snapshot), SettingsRemoteStatus::Listening { address })
                    if snapshot.settings.remote_enabled =>
                {
                    cx.write_to_clipboard(ClipboardItem::new_string(address.clone()));
                    completed
                }
                _ => SettingsStatus::Error(
                    crate::interface_language(cx)
                        .text(
                            "Адрес пульта недоступен.",
                            "The remote address is unavailable.",
                        )
                        .into(),
                ),
            }
        }
        SettingsAction::OpenThirdPartyNotices => {
            let files = cx.background_executor().spawn(async {
                let executable = std::env::current_exe().ok()?;
                let bin = executable.parent()?;
                // The AppImage invokes the dynamic loader as its executable.
                let appimage_notices = std::env::var_os("APPDIR")
                    .map(|dir| PathBuf::from(dir).join("usr/share/licenses/kadr/third-party"));
                appimage_notices
                    .into_iter()
                    .chain([
                        bin.join("../share/licenses/kadr/third-party"),
                        bin.join("../share/doc/kadr/third-party"),
                        bin.join("../Resources/licenses/third-party"),
                    ])
                    .find(|path| path.is_dir())
            });
            cx.spawn(async move |cx| {
                let found = files.await;
                let _ = cx.update(|cx| {
                    if let Some(path) = found {
                        cx.open_with_system(&path);
                    } else {
                        cx.open_url(concat!("https://github.com/mkrdnk/kadr", "/blob/master/docs/distribution.md#rust-vendored-gpui-and-native-notices"));
                    }
                });
            }).detach();
            completed
        }
        SettingsAction::OpenGitHub
        | SettingsAction::OpenLicense
        | SettingsAction::OpenProvider(_) => {
            cx.open_url(match action {
                SettingsAction::OpenGitHub => REPOSITORY,
                SettingsAction::OpenLicense => {
                    concat!("https://github.com/mkrdnk/kadr", "/blob/master/LICENSE")
                }
                SettingsAction::OpenProvider(SettingsProvider::Trakt) => "https://trakt.tv/",
                SettingsAction::OpenProvider(SettingsProvider::Popcorn) => concat!(
                    "https://github.com/mkrdnk/kadr",
                    "/blob/master/docs/catalog.md#optional-indexes-popcorn-and-yts"
                ),
                _ => unreachable!(),
            });
            completed
        }
    };
    preferences.status(target, status, cx);
}

fn choose_folder(
    state: &Rc<RefCell<Desktop>>,
    window: WindowHandle<SettingsWindow>,
    action: SettingsAction,
    cx: &mut App,
) {
    let prompt = match action {
        SettingsAction::ChooseCacheFolder => crate::interface_language(cx).text(
            "Каталог временного видеокэша",
            "Temporary video cache folder",
        ),
        SettingsAction::ChooseDownloadsFolder => {
            crate::interface_language(cx).text("Папка скачанного", "Download folder")
        }
        _ => unreachable!("directory picker action"),
    };
    let target = Target::Action(action);
    let paths = cx.prompt_for_paths(PathPromptOptions {
        files: false,
        directories: true,
        multiple: false,
        prompt: Some(prompt.into()),
    });
    let state = Rc::downgrade(state);
    cx.spawn(async move |cx| {
        let result = paths.await;
        let _ = cx.update(|cx| {
            let Some(state) = state.upgrade() else { return };
            let mut desktop = state.borrow_mut();
            if desktop.preferences.window != Some(window) {
                return;
            }
            match result {
                Ok(Ok(selection)) => match selection.and_then(|paths| paths.into_iter().next()) {
                    Some(path) if action == SettingsAction::ChooseCacheFolder => {
                        confirm_cache_folder(&mut desktop, window, path, cx);
                    }
                    Some(path) => save_downloads_folder(&mut desktop, path, cx),
                    None => desktop.preferences.status(target, SettingsStatus::Idle, cx),
                },
                _ => desktop.preferences.status(
                    target,
                    SettingsStatus::Error(
                        crate::interface_language(cx)
                            .text(
                                "Не удалось открыть диалог выбора каталога.",
                                "Couldn’t open the folder picker.",
                            )
                            .into(),
                    ),
                    cx,
                ),
            }
        });
    })
    .detach();
}

fn save_downloads_folder(desktop: &mut Desktop, selected: PathBuf, cx: &mut App) {
    let preferences = &desktop.preferences;
    let saved = preferences
        .snapshot
        .as_ref()
        .and_then(|snapshot| preferences.downloads_folder(&snapshot.settings));
    if saved == Some(selected.as_path()) {
        preferences.status(DOWNLOADS_FOLDER_ACTION, SettingsStatus::Idle, cx);
        return;
    }
    submit(
        desktop,
        DOWNLOADS_FOLDER_ACTION,
        |request| Command::PatchSettings {
            request,
            patch: SettingsPatch::DownloadsDirectory(Some(selected)),
        },
        cx,
    );
}

fn confirm_cache_folder(
    desktop: &mut Desktop,
    window: WindowHandle<SettingsWindow>,
    selected: PathBuf,
    cx: &mut App,
) {
    let preferences = &mut desktop.preferences;
    let Some(snapshot) = &preferences.snapshot else {
        preferences.status(
            CACHE_FOLDER_ACTION,
            SettingsStatus::Error(unavailable(cx).into()),
            cx,
        );
        return;
    };
    let effective = cache_folder(snapshot, &snapshot.effective);
    let saved = cache_folder(snapshot, &snapshot.settings);
    if selected == saved {
        preferences.status(CACHE_FOLDER_ACTION, SettingsStatus::Idle, cx);
        return;
    }
    if selected == effective {
        let directory = snapshot.effective.cache_directory.clone();
        submit_cache_folder(
            desktop,
            SettingsPatch::CacheDirectory {
                directory,
                clear_old: false,
            },
            cx,
        );
        return;
    }

    let opened = window.update(cx, |view, window, cx| {
        view.confirm_cache_folder(
            effective.to_string_lossy().into_owned(),
            selected.to_string_lossy().into_owned(),
            window,
            cx,
        )
    });
    if matches!(opened, Ok(true)) {
        preferences.cache_folder_change = Some(CacheFolderChange {
            effective: effective.to_owned(),
            saved: saved.to_owned(),
            selected,
        });
    } else {
        preferences.status(CACHE_FOLDER_ACTION, SettingsStatus::Idle, cx);
    }
}

fn finish_cache_folder(desktop: &mut Desktop, choice: SettingsCacheFolderChoice, cx: &mut App) {
    let preferences = &mut desktop.preferences;
    let Some(CacheFolderChange {
        effective,
        saved,
        selected,
    }) = preferences.cache_folder_change.take()
    else {
        return;
    };
    let Some(patch) = cache_folder_patch(selected, &effective, choice) else {
        preferences.status(CACHE_FOLDER_ACTION, SettingsStatus::Idle, cx);
        return;
    };
    if !preferences.snapshot.as_ref().is_some_and(|snapshot| {
        cache_folder(snapshot, &snapshot.effective) == effective
            && cache_folder(snapshot, &snapshot.settings) == saved
    }) {
        preferences.status(
            CACHE_FOLDER_ACTION,
            SettingsStatus::Error(
                crate::interface_language(cx)
                    .text(
                        "Папка кэша изменилась. Выберите папку снова.",
                        "The cache folder changed. Choose it again.",
                    )
                    .into(),
            ),
            cx,
        );
        return;
    }
    submit_cache_folder(desktop, patch, cx);
}

fn cache_folder_patch(
    selected: PathBuf,
    effective: &Path,
    choice: SettingsCacheFolderChoice,
) -> Option<SettingsPatch> {
    let directory = Some(selected);
    Some(match choice {
        SettingsCacheFolderChoice::Keep => SettingsPatch::CacheDirectory {
            directory,
            clear_old: false,
        },
        SettingsCacheFolderChoice::Clear => SettingsPatch::CacheDirectoryWithCleanup {
            directory,
            expected_effective_directory: effective.to_owned(),
        },
        SettingsCacheFolderChoice::Cancel => return None,
    })
}

fn submit_cache_folder(desktop: &mut Desktop, patch: SettingsPatch, cx: &mut App) {
    submit(
        desktop,
        CACHE_FOLDER_ACTION,
        |request| Command::PatchSettings { request, patch },
        cx,
    );
}

pub(super) fn remember_player(desktop: &mut Desktop, player: PlayerPreference, cx: &mut App) {
    submit(
        desktop,
        Target::Field(SettingsField::Player),
        |request| Command::PatchSettings {
            request,
            patch: SettingsPatch::DefaultPlayer(PlayerChoice::Explicit(player)),
        },
        cx,
    );
}

pub(super) fn values(settings: &UserSettings) -> SettingsValues {
    use PlayerChoice::{Auto, Explicit};
    SettingsValues {
        language: settings.language,
        theme: match settings.theme {
            EngineTheme::System => ThemePreference::System,
            EngineTheme::Light => ThemePreference::Light,
            EngineTheme::Dark => ThemePreference::Dark,
        },
        player: match settings.default_player {
            Auto => SettingsPlayer::Auto,
            Explicit(PlayerPreference::Kadr) => SettingsPlayer::Kadr,
            Explicit(PlayerPreference::Mpv) => SettingsPlayer::Mpv,
            Explicit(PlayerPreference::Vlc) => SettingsPlayer::Vlc,
        },
        quality: settings
            .preferred_resolution
            .map(|height| format!("{height}p")),
        audio: settings.preferred_language.clone(),
        subtitles_off: settings.subtitles == SubtitlePreference::Off,
        prefetch_next_episode: settings.prefetch_next_episode,
        catalog_enabled: settings.catalog_enabled,
        torrents_enabled: settings.network.torrents_enabled,
        download: ui_rate(settings.network.download),
        upload: ui_rate(settings.network.upload),
        max_peers: settings.network.max_connections,
        proxy: settings.catalog_proxy.clone(),
        cache_limit: match settings.cache_limit {
            CacheLimit::Auto => SettingsCacheLimit::Auto,
            CacheLimit::Fixed(bytes) => SettingsCacheLimit::Fixed(bytes),
        },
        remote_enabled: settings.remote_enabled,
        remote_interface: settings.remote_interface.clone(),
    }
}

fn patch(language: Language, change: &SettingsChange) -> Result<SettingsPatch, &'static str> {
    Ok(match change {
        SettingsChange::Theme(theme) => SettingsPatch::Theme(match theme {
            ThemePreference::System => EngineTheme::System,
            ThemePreference::Light => EngineTheme::Light,
            ThemePreference::Dark => EngineTheme::Dark,
        }),
        SettingsChange::Language(language) => SettingsPatch::Language(*language),
        SettingsChange::Player(player) => SettingsPatch::DefaultPlayer(match player {
            SettingsPlayer::Auto => PlayerChoice::Auto,
            SettingsPlayer::Kadr => PlayerChoice::Explicit(PlayerPreference::Kadr),
            SettingsPlayer::Mpv => PlayerChoice::Explicit(PlayerPreference::Mpv),
            SettingsPlayer::Vlc => PlayerChoice::Explicit(PlayerPreference::Vlc),
        }),
        SettingsChange::Quality(value) => SettingsPatch::PreferredResolution(
            value
                .as_ref()
                .map(|quality| {
                    quality
                        .strip_suffix('p')
                        .and_then(|height| height.parse().ok())
                        .ok_or(
                            language.text("Недопустимое качество видео.", "Invalid video quality."),
                        )
                })
                .transpose()?,
        ),
        SettingsChange::Audio(value) => SettingsPatch::PreferredLanguage(value.clone()),
        SettingsChange::SubtitlesOff(off) => SettingsPatch::Subtitles(if *off {
            SubtitlePreference::Off
        } else {
            SubtitlePreference::PlayerDefault
        }),
        SettingsChange::PrefetchNextEpisode(enabled) => {
            SettingsPatch::PrefetchNextEpisode(*enabled)
        }
        SettingsChange::CatalogEnabled(enabled) => SettingsPatch::CatalogEnabled(*enabled),
        SettingsChange::TorrentsEnabled(enabled) => SettingsPatch::TorrentsEnabled(*enabled),
        SettingsChange::Download(limit) => SettingsPatch::Download(engine_rate(*limit)),
        SettingsChange::Upload(limit) => SettingsPatch::Upload(engine_rate(*limit)),
        SettingsChange::MaxPeers(peers) => SettingsPatch::MaxConnections(*peers),
        SettingsChange::Proxy(proxy) => SettingsPatch::CatalogProxy(proxy.clone()),
        SettingsChange::CacheLimit(limit) => SettingsPatch::CacheLimit(match limit {
            SettingsCacheLimit::Auto => CacheLimit::Auto,
            SettingsCacheLimit::Fixed(bytes) => CacheLimit::Fixed(*bytes),
        }),
        SettingsChange::RemoteEnabled(enabled) => SettingsPatch::RemoteEnabled(*enabled),
        SettingsChange::RemoteInterface(interface) => {
            SettingsPatch::RemoteInterface(interface.clone())
        }
    })
}

fn deferred_fields(snapshot: &SettingsState) -> Vec<SettingsField> {
    let saved = &snapshot.settings;
    let running = &snapshot.effective;
    [
        (
            saved.default_player != running.default_player,
            SettingsField::Player,
        ),
        (
            saved.preferred_resolution != running.preferred_resolution,
            SettingsField::Quality,
        ),
        (
            saved.preferred_language != running.preferred_language,
            SettingsField::Audio,
        ),
        (
            saved.subtitles != running.subtitles,
            SettingsField::Subtitles,
        ),
        (
            saved.network.download != running.network.download,
            SettingsField::Download,
        ),
        (
            saved.network.upload != running.network.upload,
            SettingsField::Upload,
        ),
        (
            saved.network.max_connections != running.network.max_connections,
            SettingsField::MaxPeers,
        ),
        (
            saved.cache_limit != running.cache_limit,
            SettingsField::CacheLimit,
        ),
        (
            saved.cache_directory != running.cache_directory,
            SettingsField::CacheFolder,
        ),
    ]
    .into_iter()
    .filter_map(|(deferred, field)| deferred.then_some(field))
    .collect()
}

fn ui_section(section: kadr_engine::SettingsSection) -> SettingsSection {
    use kadr_engine::SettingsSection as Engine;
    match section {
        Engine::Playback => SettingsSection::Playback,
        Engine::Catalog => SettingsSection::Catalog,
        Engine::Network => SettingsSection::Network,
        Engine::Cache => SettingsSection::Cache,
        Engine::Remote => SettingsSection::Remote,
        Engine::About => SettingsSection::About,
    }
}

fn engine_section(section: SettingsSection) -> kadr_engine::SettingsSection {
    use kadr_engine::SettingsSection as Engine;
    match section {
        SettingsSection::Playback => Engine::Playback,
        SettingsSection::Catalog => Engine::Catalog,
        SettingsSection::Network => Engine::Network,
        SettingsSection::Cache => Engine::Cache,
        SettingsSection::Remote => Engine::Remote,
        SettingsSection::About => Engine::About,
    }
}

fn ui_rate(rate: RateLimit) -> kadr_ui::RateLimit {
    match rate {
        RateLimit::Paused => kadr_ui::RateLimit::Paused,
        RateLimit::Unlimited => kadr_ui::RateLimit::Unlimited,
        RateLimit::BytesPerSecond(bytes) => kadr_ui::RateLimit::Bps(bytes),
    }
}

fn engine_rate(rate: kadr_ui::RateLimit) -> RateLimit {
    match rate {
        kadr_ui::RateLimit::Paused => RateLimit::Paused,
        kadr_ui::RateLimit::Unlimited => RateLimit::Unlimited,
        kadr_ui::RateLimit::Bps(bytes) => RateLimit::BytesPerSecond(bytes),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_preferences_map_between_saved_settings_and_ui() {
        assert_eq!(
            values(&UserSettings::default()).theme,
            ThemePreference::System
        );
        for (engine, ui) in [
            (EngineTheme::System, ThemePreference::System),
            (EngineTheme::Light, ThemePreference::Light),
            (EngineTheme::Dark, ThemePreference::Dark),
        ] {
            let settings = UserSettings {
                theme: engine,
                ..UserSettings::default()
            };
            assert_eq!(values(&settings).theme, ui);
            assert_eq!(
                patch(Language::Russian, &SettingsChange::Theme(ui)),
                Ok(SettingsPatch::Theme(engine))
            );
        }
    }

    #[test]
    fn remote_preferences_and_section_map_to_settings_commands() {
        let defaults = values(&UserSettings::default());
        assert!(!defaults.remote_enabled);
        assert_eq!(defaults.remote_interface, None);
        let interface = Some("en0".into());
        let saved = values(&UserSettings {
            remote_enabled: true,
            remote_interface: interface.clone(),
            ..UserSettings::default()
        });
        assert!(saved.remote_enabled);
        assert_eq!(saved.remote_interface, interface);
        assert_eq!(
            patch(Language::English, &SettingsChange::RemoteEnabled(true)),
            Ok(SettingsPatch::RemoteEnabled(true))
        );
        assert_eq!(
            patch(
                Language::English,
                &SettingsChange::RemoteInterface(interface.clone())
            ),
            Ok(SettingsPatch::RemoteInterface(interface))
        );
        assert_eq!(
            ui_section(engine_section(SettingsSection::Remote)),
            SettingsSection::Remote
        );
    }

    #[test]
    fn cache_folder_confirmation_maps_each_choice() {
        let selected = PathBuf::from("new-cache");
        let effective = PathBuf::from("active-cache");
        assert_eq!(
            cache_folder_patch(
                selected.clone(),
                &effective,
                SettingsCacheFolderChoice::Keep
            ),
            Some(SettingsPatch::CacheDirectory {
                directory: Some(selected.clone()),
                clear_old: false
            }),
        );
        assert_eq!(
            cache_folder_patch(
                selected.clone(),
                &effective,
                SettingsCacheFolderChoice::Clear
            ),
            Some(SettingsPatch::CacheDirectoryWithCleanup {
                directory: Some(selected.clone()),
                expected_effective_directory: effective.clone()
            }),
        );
        assert_eq!(
            cache_folder_patch(selected, &effective, SettingsCacheFolderChoice::Cancel),
            None
        );
    }

    #[test]
    fn cache_folder_display_distinguishes_saved_destination_from_active_base() {
        let snapshot = SettingsState {
            settings: UserSettings {
                cache_directory: Some(PathBuf::from("new-cache")),
                ..UserSettings::default()
            },
            effective: UserSettings::default(),
            catalog_available: false,
            default_cache_directory: PathBuf::from("system-cache"),
            file_path: PathBuf::from("settings.toml"),
            file_error: None,
        };
        let controller = SettingsController {
            snapshot: Some(snapshot),
            ..SettingsController::default()
        };
        let model = controller.model(true);
        assert_eq!(model.cache_folder.as_deref(), Some("new-cache"));
        assert_eq!(
            model.effective_cache_folder.as_deref(),
            Some("system-cache")
        );
    }

    #[test]
    fn downloads_folder_display_uses_the_acknowledged_setting_or_engine_default() {
        let mut controller = SettingsController {
            default_downloads_directory: Some(PathBuf::from("default-downloads")),
            downloads_available: true,
            snapshot: Some(SettingsState {
                settings: UserSettings::default(),
                effective: UserSettings::default(),
                catalog_available: false,
                default_cache_directory: PathBuf::from("cache"),
                file_path: PathBuf::from("settings.toml"),
                file_error: None,
            }),
            ..SettingsController::default()
        };
        let model = controller.model(false);
        assert_eq!(model.downloads_folder.as_deref(), Some("default-downloads"));
        assert!(model.downloads_clear_available);

        controller
            .snapshot
            .as_mut()
            .unwrap()
            .settings
            .downloads_directory = Some(PathBuf::from("saved-downloads"));
        controller.downloads_available = false;
        let model = controller.model(false);
        assert_eq!(model.downloads_folder.as_deref(), Some("saved-downloads"));
        assert!(!model.downloads_clear_available);
    }
}

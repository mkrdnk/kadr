//! GPUI bridge. Only clipboard access and native dialogs happen on this thread.
//! Media storage, cache, network and process work belongs to `Engine`.

use std::{cell::RefCell, path::PathBuf, rc::Rc, time::Duration};

use futures_util::StreamExt;
use gpui::{AnyWindowHandle, App, Context, Entity, PathPromptOptions, Task, WeakEntity, Window};
use kadr_engine::{
    AppStatePatch, AsyncState, Command, Engine, Event, Level, PlaybackInput, PlaybackOverrides,
    PlayerPreference, SettingsState, WindowSize, source::ManualSource,
};
use kadr_ui::{
    DownloadAction, DownloadSourceState, KadrView, PlaybackSource, PlayerChoice, Section,
    SectionState, SourceDiscovery, SourcePreview, UiEvent, UiStatus,
};

#[cfg(any(target_os = "linux", target_os = "macos"))]
use crate::desktop_downloads::DesktopDownloads;
use crate::posters::PosterPolicy;

#[path = "desktop_models.rs"]
mod models;
#[path = "desktop_remote.rs"]
mod remote;
#[path = "desktop_settings.rs"]
mod settings;
#[path = "desktop_sources.rs"]
mod sources;
use sources::{MovieChoice, SourcePresentation, SourceRequests};

pub struct Desktop {
    backend: Engine,
    ready: bool,
    closed: bool,
    quitting: bool,
    quit_waiter: Option<tokio::sync::oneshot::Sender<()>>,
    active: bool,
    playable: bool,
    playing_download: bool,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    downloads: DesktopDownloads,
    preferences: settings::SettingsController,
    remote: remote::RemoteController,
    smoke_ui: bool,
    main: WeakEntity<KadrView>,
    main_window: AnyWindowHandle,
    main_window_size_save: Option<Task<()>>,
    source_requests: SourceRequests,
    suggested_filename: String,
    media_id: Option<String>,
    library_intent: Option<u64>,
    episode: Option<(u16, u16)>,
    sources: SourcePresentation,
    movie_choice: MovieChoice,
    watch_resume: bool,
    pending_playback: Option<PlaybackRequest>,
    session_player: Option<PlayerChoice>,
    catalog_requests: [Option<kadr_ui::CatalogRequest>; 2],
    genre_requested: [bool; 2],
    resuming_library: bool,
    source_input_invalid: bool,
    next_episode: NextEpisodeTransition,
}

#[derive(Clone)]
struct PlaybackRequest {
    input: PlaybackInput,
    resume: bool,
    overrides: PlaybackOverrides,
}

#[derive(Default, PartialEq, Eq, Debug)]
enum NextEpisodeTransition {
    #[default]
    Idle,
    Requested(String),
    Switching {
        source_available: Option<bool>,
    },
}

impl NextEpisodeTransition {
    fn acknowledge(&mut self, id: &str, accepted: bool) -> bool {
        if !matches!(self, Self::Requested(requested) if requested == id) {
            return false;
        }
        *self = if accepted {
            Self::Switching {
                source_available: None,
            }
        } else {
            Self::Idle
        };
        true
    }
}

impl Desktop {
    fn set_media_target(&mut self, media_id: Option<String>, episode: Option<(u16, u16)>) {
        if self.media_id != media_id {
            self.source_requests.begin();
            self.media_id = media_id;
        }
        self.episode = episode;
    }

    fn playback_available(&self) -> bool {
        self.ready && !self.closed && self.playable
    }

    fn set_playback_active(
        &mut self,
        active: bool,
        view: &mut KadrView,
        cx: &mut Context<KadrView>,
    ) {
        self.active = active;
        view.set_preparing(false, cx);
        view.set_playback_active(active, cx);
        view.set_playback_available(self.playback_available(), cx);
        if active {
            self.movie_choice = MovieChoice::Explicit;
        } else if !view.has_active_export() {
            view.set_transfer(None, cx);
        }
    }

    fn dispatch(
        &mut self,
        command: Command,
        view: &mut KadrView,
        cx: &mut Context<KadrView>,
    ) -> bool {
        if self.ready && !self.closed && !self.quitting && self.backend.dispatch(command) {
            true
        } else {
            view.set_status(
                UiStatus::error(kadr_ui::UiText::localized(
                    "Медиаядро недоступно или занято. Попробуйте снова.",
                    "The media engine is busy or unavailable. Try again.",
                )),
                cx,
            );
            false
        }
    }

    fn catalog_enabled(&self) -> bool {
        self.preferences
            .snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.catalog_available && snapshot.settings.catalog_enabled)
    }

    fn network_discovery_enabled(&self) -> bool {
        self.preferences.snapshot.as_ref().is_some_and(|snapshot| {
            snapshot.settings.catalog_enabled && snapshot.settings.network.torrents_enabled
        })
    }

    fn publish_settings(
        &mut self,
        snapshot: &SettingsState,
        view: &mut KadrView,
        cx: &mut Context<KadrView>,
    ) {
        crate::set_interface_language(snapshot.settings.language, cx);
        let catalog_enabled = snapshot.catalog_available && snapshot.settings.catalog_enabled;
        let catalog_changed = self.preferences.snapshot.as_ref().is_none_or(|old| {
            old.catalog_available != snapshot.catalog_available
                || old.settings.catalog_enabled != snapshot.settings.catalog_enabled
                || old.settings.catalog_proxy != snapshot.settings.catalog_proxy
        });
        if catalog_changed {
            self.catalog_requests = std::array::from_fn(|_| None);
            self.genre_requested = [false; 2];
        }
        let discovery_enabled =
            snapshot.settings.catalog_enabled && snapshot.settings.network.torrents_enabled;
        if discovery_enabled
            && !self.network_discovery_enabled()
            && !self.active
            && view.source_picker_visible()
            && self.movie_choice == MovieChoice::None
        {
            self.discover(false, view, cx);
        }
        if !discovery_enabled && self.sources.discovering() {
            self.invalidate_source(view, cx);
        }
        if self.preferences.snapshot.as_ref().is_some_and(|old| {
            catalog_changed
                || old.settings.network != snapshot.settings.network
                || old.settings.downloads_directory != snapshot.settings.downloads_directory
        }) && view.dismiss_download_dialog(cx)
        {
            view.set_status(
                UiStatus::info(kadr_ui::UiText::localized(
                    "Настройки изменились. Откройте подбор источников снова.",
                    "Settings changed. Reopen the source picker.",
                )),
                cx,
            );
        }
        let values = settings::values(&snapshot.settings);
        kadr_ui::set_theme(values.theme, cx);
        view.set_settings(snapshot.catalog_available, values, cx);
        if catalog_changed
            && catalog_enabled
            && !self.smoke_ui
            && self.dispatch(Command::Browse, view, cx)
        {
            view.set_browse_state(
                SectionState::Loading(kadr_ui::UiText::localized(
                    "Загружаем подборки…",
                    "Loading collections…",
                )),
                cx,
            );
        }
    }

    pub fn shutdown(&mut self, cx: &mut App) {
        self.remote.stop();
        settings::close(self, cx);
        self.closed = true;
        self.backend.cancel();
    }

    fn playback_busy(&self, view: &KadrView) -> bool {
        self.active || view.is_preparing() || view.is_session_stopping() || view.has_active_export()
    }

    fn download_action(
        &mut self,
        action: &DownloadAction,
        view: &mut KadrView,
        cx: &mut Context<KadrView>,
    ) {
        let Some(command) = models::download_command(action) else {
            view.set_status(
                UiStatus::error(kadr_ui::UiText::localized(
                    "Эта загрузка недоступна.",
                    "This download is unavailable.",
                )),
                cx,
            );
            return;
        };
        if let Command::PlayDownload { id, resume } = command {
            if !self.playback_busy(view)
                || view.browsing_during_playback() && !view.has_active_export()
            {
                self.request_playback(
                    PlaybackRequest {
                        input: PlaybackInput::Download(id),
                        resume,
                        overrides: models::playback_overrides(view.playback_options()),
                    },
                    view,
                    cx,
                );
            }
        } else {
            let dispatched = self.dispatch(command, view, cx);
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            if dispatched && matches!(action, DownloadAction::Refresh) {
                self.downloads.retry_artwork(cx);
            }
            #[cfg(windows)]
            let _ = dispatched;
        }
    }

    fn invalidate_source(&mut self, view: &mut KadrView, cx: &mut Context<KadrView>) {
        self.source_requests.begin();
        self.sources.clear();
        self.movie_choice = MovieChoice::None;
        view.set_movie_watch_pending(false, cx);
        self.resuming_library = false;
        self.library_intent = None;
        self.playable = false;
        self.source_input_invalid = false;
        self.suggested_filename.clear();
        view.set_source_discovery(None, cx);
        view.set_sources(Vec::new(), cx);
        view.set_source_preview(None, cx);
        view.set_torrent_files(Vec::new(), cx);
        view.set_playback_available(false, cx);
        view.set_section_state(
            Section::Sources,
            SectionState::Empty(kadr_ui::UiText::localized(
                "Вставьте свою ссылку, откройте .torrent или найдите источники.",
                "Paste a link, open a .torrent file, or find sources.",
            )),
            cx,
        );
    }

    fn discover(&mut self, force: bool, view: &mut KadrView, cx: &mut Context<KadrView>) {
        let Some(media_id) = self.media_id.clone() else {
            view.set_movie_watch_pending(false, cx);
            return;
        };
        self.invalidate_source(view, cx);
        let command = Command::FindPopcornSources { refresh: force };
        if self.dispatch(command, view, cx) {
            self.sources.discover(media_id, self.episode, force);
            view.begin_source_discovery(cx);
            view.set_section_state(
                Section::Sources,
                SectionState::Loading(kadr_ui::UiText::localized(
                    "Поиск источников…",
                    "Finding sources…",
                )),
                cx,
            );
        }
    }

    fn launch(&mut self, command: Command, view: &mut KadrView, cx: &mut Context<KadrView>) {
        if self.active && !view.browsing_during_playback() || !self.playback_available() {
            return;
        }
        self.start_player(command, view, cx);
    }

    fn watch(
        &mut self,
        resume: bool,
        overrides: PlaybackOverrides,
        view: &mut KadrView,
        cx: &mut Context<KadrView>,
    ) {
        if self.active && !view.browsing_during_playback() {
            view.set_movie_watch_pending(false, cx);
            return;
        }
        self.watch_resume = resume;
        view.reset_source_launch_player(cx);
        if self.movie_choice == MovieChoice::Explicit {
            view.set_movie_watch_pending(false, cx);
            if self.playback_available() {
                self.request_playback(
                    PlaybackRequest {
                        input: PlaybackInput::Prepared,
                        resume,
                        overrides,
                    },
                    view,
                    cx,
                );
            } else {
                self.refresh_playback_players(view, cx);
                view.show_source_overlay(cx);
            }
            return;
        }
        self.refresh_playback_players(view, cx);
        view.show_source_overlay(cx);
        if self.sources.complete {
            self.recommend_for_title(view);
        }
        if !self.sources.discovering()
            && !self.movie_choice.is_watching_release()
            && self.network_discovery_enabled()
        {
            self.discover(false, view, cx);
        }
    }

    fn recommend_for_title(&mut self, view: &KadrView) {
        let overrides = models::playback_overrides(view.playback_options());
        if overrides.preferred_resolution.is_some() || overrides.preferred_language.is_some() {
            self.backend
                .dispatch(Command::RecommendPlaybackWithOverrides(overrides));
        }
    }

    fn refresh_playback_players(&self, view: &mut KadrView, cx: &mut Context<KadrView>) {
        view.set_external_players(
            kadr_engine::player_available(PlayerPreference::Mpv),
            kadr_engine::player_available(PlayerPreference::Vlc),
            cx,
        );
    }

    fn request_playback(
        &mut self,
        request: PlaybackRequest,
        view: &mut KadrView,
        cx: &mut Context<KadrView>,
    ) {
        self.refresh_playback_players(view, cx);
        let selected = view.preferred_launch_player();
        if let Some(selected) = selected
            && let Some(player) = models::player_preference(selected)
            && view.player_is_available(selected)
        {
            self.launch_playback(request, selected, player, false, view, cx);
        } else {
            self.pending_playback = Some(request);
            view.show_playback_picker(selected, cx);
        }
    }

    fn confirm_playback(
        &mut self,
        source: PlaybackSource,
        selected: PlayerChoice,
        remember: bool,
        view: &mut KadrView,
        cx: &mut Context<KadrView>,
    ) {
        let Some(player) = models::player_preference(selected) else {
            return;
        };
        self.refresh_playback_players(view, cx);
        if !view.player_is_available(selected) {
            return;
        }
        let request = match source {
            PlaybackSource::Pending => self.pending_playback.clone(),
            PlaybackSource::Prepared if self.playback_available() => Some(PlaybackRequest {
                input: PlaybackInput::Prepared,
                resume: self.watch_resume,
                overrides: models::playback_overrides(view.playback_options()),
            }),
            PlaybackSource::Release(index) => Some(PlaybackRequest {
                input: PlaybackInput::Release(index),
                resume: self.watch_resume,
                overrides: models::playback_overrides(view.playback_options()),
            }),
            _ => None,
        };
        if let Some(request) = request {
            self.launch_playback(request, selected, player, remember, view, cx);
        }
    }

    fn launch_playback(
        &mut self,
        request: PlaybackRequest,
        selected: PlayerChoice,
        player: PlayerPreference,
        remember: bool,
        view: &mut KadrView,
        cx: &mut Context<KadrView>,
    ) {
        if self.active && !view.browsing_during_playback()
            || view.is_preparing()
            || view.is_session_stopping()
            || view.has_active_export()
        {
            return;
        }
        let PlaybackRequest {
            input,
            resume,
            overrides,
        } = request;
        if !self.start_player(
            Command::LaunchPlayback {
                input,
                resume,
                overrides,
                player,
            },
            view,
            cx,
        ) {
            return;
        }
        self.pending_playback = None;
        self.session_player = Some(selected);
        view.finish_playback_picker(cx);
        view.set_source_launch_player(selected, cx);
        view.consume_launch_player_override(cx);
        if let PlaybackInput::Release(_) = input {
            self.movie_choice = MovieChoice::Launching;
            view.set_source_preview(None, cx);
            view.set_torrent_files(Vec::new(), cx);
            self.show_source_preparation(
                SectionState::Loading(kadr_ui::UiText::localized(
                    "Получение источников и метаданных…",
                    "Getting sources and metadata…",
                )),
                view,
                cx,
            );
        }
        if remember {
            settings::remember_player(self, player, cx);
        }
    }

    fn start_player(
        &mut self,
        command: Command,
        view: &mut KadrView,
        cx: &mut Context<KadrView>,
    ) -> bool {
        self.source_requests.begin();
        let release = match &command {
            Command::LaunchPlayback {
                input: PlaybackInput::Release(index),
                ..
            } => Some(*index),
            _ => None,
        };
        let playing_download = matches!(
            command,
            Command::LaunchPlayback {
                input: PlaybackInput::Download(_),
                ..
            }
        );
        // Stop must work during metadata resolution and process launch, not just
        // after PlaybackActive(true) eventually arrives from the worker.
        self.active = true;
        view.set_playback_active(true, cx);
        if !self.dispatch(command, view, cx) {
            self.active = false;
            view.set_playback_active(false, cx);
            return false;
        }
        self.playing_download = playing_download;
        if playing_download {
            self.invalidate_source(view, cx);
            self.sources.prepare();
        }
        view.begin_session_preparation(
            crate::interface_language(cx).text("Подготовка видео…", "Preparing video…"),
            release,
            cx,
        );
        view.set_status(
            UiStatus::info(kadr_ui::UiText::localized(
                "Подготавливаем видео…",
                "Preparing video…",
            )),
            cx,
        );
        true
    }

    fn request_next_episode(&mut self, id: &str, view: &mut KadrView, cx: &mut Context<KadrView>) {
        if self.next_episode == NextEpisodeTransition::Idle
            && view.can_play_next_episode(id)
            && self.dispatch(Command::PlayNextEpisode(id.to_owned()), view, cx)
        {
            self.source_requests.begin();
            self.next_episode = NextEpisodeTransition::Requested(id.to_owned());
            view.set_preparing(true, cx);
        }
    }

    fn acknowledge_next_episode(
        &mut self,
        id: &str,
        accepted: bool,
        view: &mut KadrView,
        cx: &mut Context<KadrView>,
    ) {
        if !self.next_episode.acknowledge(id, accepted) {
            return;
        }
        if accepted {
            self.playing_download = false;
            self.invalidate_source(view, cx);
            self.watch_resume = false;
            self.sources.prepare();
            view.begin_session_preparation(
                crate::interface_language(cx)
                    .text("Переходим к следующей серии…", "Opening the next episode…"),
                None,
                cx,
            );
        } else {
            view.set_preparing(false, cx);
        }
    }

    fn show_source_preparation(
        &mut self,
        status: SectionState,
        view: &mut KadrView,
        cx: &mut Context<KadrView>,
    ) {
        self.sources.prepare();
        self.playable = false;
        view.set_source_discovery(None, cx);
        view.set_playback_available(false, cx);
        // The worker still owns these handles while preparing one of them.
        // A metadata failure can return to the same list.
        if !self.movie_choice.is_watching_release() {
            view.set_sources(Vec::new(), cx);
        }
        view.set_section_state(Section::Sources, status, cx);
    }

    pub fn join(&mut self) -> bool {
        self.backend.join()
    }

    fn persist_main_window_size(&mut self, window: &Window) {
        if self.closed || window.is_fullscreen() || window.is_maximized() {
            return;
        }
        let content = window.viewport_size();
        let size = WindowSize {
            width: content.width.into(),
            height: content.height.into(),
        };
        if self.preferences.current_main_window_size() != Some(size) {
            self.preferences
                .patch_app_state(AppStatePatch::MainWindowSize(size), &mut self.backend);
        }
    }
}

pub fn open_settings(state: &Rc<RefCell<Desktop>>, cx: &mut App) {
    // Defer until GPUI returns the currently dispatching window to the app.
    let state = Rc::downgrade(state);
    cx.defer(move |cx| {
        if let Some(state) = state.upgrade() {
            let main = state.borrow().main.upgrade();
            if let Some(main) = main {
                settings::open(&state, &main, None, cx);
            }
        }
    });
}

/// Queue the latest window sizes before waiting for pending settings writes.
pub fn request_quit(state: Rc<RefCell<Desktop>>, cx: &App) {
    {
        let mut desktop = state.borrow_mut();
        if desktop.quitting {
            return;
        }
        desktop.quitting = true;
        desktop.remote.stop();
    }
    cx.spawn(async move |cx| {
        let pending = cx
            .update(|cx| {
                let mut desktop = state.borrow_mut();
                desktop.main_window_size_save.take();
                let _ = desktop.main_window.update(cx, |_, window, _| {
                    desktop.persist_main_window_size(window);
                });
                settings::close(&mut desktop, cx);
                if desktop.preferences.has_pending_writes() {
                    let (done, pending) = tokio::sync::oneshot::channel();
                    desktop.quit_waiter = Some(done);
                    let deadline = cx
                        .background_executor()
                        .timer(std::time::Duration::from_millis(500));
                    Some((pending, deadline))
                } else {
                    None
                }
            })
            .ok()
            .flatten();
        if let Some((pending, deadline)) = pending {
            let _ = futures_util::future::select(Box::pin(pending), Box::pin(deadline)).await;
        }
        let _ = cx.update(|cx| cx.quit());
    })
    .detach();
}

pub fn attach(
    view: &Entity<KadrView>,
    window: &mut Window,
    poster_policy: PosterPolicy,
    smoke_ui: bool,
    cx: &mut App,
) -> std::io::Result<Rc<RefCell<Desktop>>> {
    let (backend, mut events) = Engine::start()?;
    let desktop = Rc::new(RefCell::new(Desktop {
        backend,
        ready: false,
        closed: false,
        quitting: false,
        quit_waiter: None,
        active: false,
        playable: false,
        playing_download: false,
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        downloads: DesktopDownloads::new(cx),
        preferences: settings::SettingsController::default(),
        remote: remote::RemoteController::default(),
        smoke_ui,
        main: view.downgrade(),
        main_window: window.window_handle(),
        main_window_size_save: None,
        source_requests: SourceRequests::default(),
        suggested_filename: String::new(),
        media_id: None,
        library_intent: None,
        episode: None,
        sources: SourcePresentation::default(),
        movie_choice: MovieChoice::None,
        watch_resume: true,
        pending_playback: None,
        session_player: None,
        catalog_requests: std::array::from_fn(|_| None),
        genre_requested: [false; 2],
        resuming_library: false,
        source_input_invalid: false,
        next_episode: NextEpisodeTransition::Idle,
    }));
    let state = Rc::downgrade(&desktop);
    view.update(cx, |_, cx| {
        cx.observe_window_bounds(window, move |_, window, cx| {
            let Some(desktop) = state.upgrade() else {
                return;
            };
            let mut desktop = desktop.borrow_mut();
            if desktop.closed || desktop.quitting {
                return;
            }
            let state = state.clone();
            let delay = cx.background_executor().timer(Duration::from_millis(200));
            desktop.main_window_size_save = Some(window.spawn(cx, async move |cx| {
                delay.await;
                if let Some(state) = state.upgrade() {
                    let _ = cx.update(|window, _| {
                        state.borrow_mut().persist_main_window_size(window);
                    });
                }
            }));
        })
        .detach();
    });
    let state = desktop.clone();
    cx.subscribe(view, move |view, event, cx| match event {
        UiEvent::PasteSource => {
            if state.borrow().active || !state.borrow().ready {
                return;
            }
            state.borrow_mut().source_requests.begin();
            let result = cx
                .read_from_clipboard()
                .and_then(|item| item.text())
                .ok_or_else(|| {
                    crate::interface_language(cx)
                        .text(
                            "Буфер обмена не содержит текстовую ссылку.",
                            "The clipboard doesn’t contain a link.",
                        )
                        .to_owned()
                })
                .and_then(|text| ManualSource::parse_link(text.trim()).map_err(|e| e.to_string()));
            select_source(&state, &view, result, cx);
        }
        UiEvent::OpenTorrent => {
            open_torrent(&state, &view, cx);
        }
        UiEvent::Save => save_to(&state, &view, cx),
        UiEvent::OpenSettings(section) => settings::open(&state, &view, *section, cx),
        _ => view.update(cx, |view, cx| {
            let mut state = state.borrow_mut();
            match event {
                UiEvent::Search { request, query } => {
                    if !(state.ready
                        && !state.closed
                        && !state.quitting
                        && state.catalog_enabled()
                        && state.backend.dispatch(Command::SearchTitles {
                            request: *request,
                            query: query.clone(),
                        }))
                    {
                        view.set_search_results(
                            *request,
                            Err(crate::interface_language(cx)
                                .text(
                                    "Не удалось начать поиск. Попробуйте снова.",
                                    "Couldn’t start the search. Try again.",
                                )
                                .into()),
                            cx,
                        );
                    }
                }
                UiEvent::CancelSearch { request } => {
                    state
                        .backend
                        .dispatch(Command::CancelTitleSearch { request: *request });
                }
                UiEvent::Browse => {
                    if state.catalog_enabled() && state.dispatch(Command::Browse, view, cx) {
                        view.set_browse_state(
                            SectionState::Loading(kadr_ui::UiText::localized(
                                "Загружаем каталог…",
                                "Loading catalog…",
                            )),
                            cx,
                        );
                    }
                }
                UiEvent::CatalogPage(request) => {
                    let slot = usize::from(request.query.kind == kadr_ui::MediaKind::Series);
                    if state.dispatch(models::catalog_request(request), view, cx) {
                        state.catalog_requests[slot] = Some(request.clone());
                    } else {
                        view.set_catalog_page(
                            request,
                            Err(crate::interface_language(cx)
                                .text(
                                    "Не удалось начать загрузку.",
                                    "Couldn’t start loading the catalog.",
                                )
                                .into()),
                            cx,
                        );
                    }
                }
                UiEvent::CatalogGenres(kind) => {
                    let slot = usize::from(*kind == kadr_ui::MediaKind::Series);
                    if !state.genre_requested[slot] {
                        if state.dispatch(
                            Command::CatalogGenres(models::catalog_kind(*kind)),
                            view,
                            cx,
                        ) {
                            state.genre_requested[slot] = true;
                            view.set_catalog_genres_loading(*kind, cx);
                        } else {
                            view.set_catalog_genres(
                                *kind,
                                Err(crate::interface_language(cx)
                                    .text("Не удалось загрузить жанры.", "Couldn’t load genres.")
                                    .into()),
                                cx,
                            );
                        }
                    }
                }
                UiEvent::OpenMedia(id) | UiEvent::OpenDownloadedMedia(id) => {
                    if state.playback_busy(view) && !view.browsing_during_playback() {
                        view.set_detail_error(
                            crate::interface_language(cx).text(
                                "Сначала остановите текущую сессию.",
                                "Stop the current session first.",
                            ),
                            cx,
                        );
                        return;
                    }
                    state.invalidate_source(view, cx);
                    let request = view.navigation_revision();
                    if state.dispatch(
                        Command::OpenMediaDetails {
                            id: id.clone(),
                            request,
                        },
                        view,
                        cx,
                    ) {
                        state.episode = None;
                    } else {
                        view.set_detail_error(
                            crate::interface_language(cx).text(
                                "Не удалось начать загрузку карточки.",
                                "Couldn’t start loading the title.",
                            ),
                            cx,
                        );
                    }
                }
                UiEvent::Download(action) => state.download_action(action, view, cx),
                UiEvent::FindDownloadSources {
                    request,
                    media_id,
                    selection,
                } => {
                    if !state.dispatch(
                        Command::FindDownloadSources {
                            request: *request,
                            media_id: media_id.clone(),
                            selection: models::download_selection(selection),
                        },
                        view,
                        cx,
                    ) {
                        view.set_download_source_options(
                            *request,
                            DownloadSourceState::Error(
                                crate::interface_language(cx)
                                    .text(
                                        "Не удалось начать поиск источников.",
                                        "Couldn’t start finding sources.",
                                    )
                                    .into(),
                            ),
                            cx,
                        );
                    }
                }
                UiEvent::CancelDownloadSources { request } => {
                    // Closing a dialog invalidates discovery even if the worker queue is full.
                    state
                        .backend
                        .dispatch(Command::CancelDownloadSources { request: *request });
                }
                UiEvent::PrepareDownload { request, choices } => {
                    if !state.dispatch(
                        Command::PrepareDownload {
                            request: *request,
                            choices: choices.clone(),
                        },
                        view,
                        cx,
                    ) {
                        view.set_download_source_review(
                            *request,
                            DownloadSourceState::Error(
                                crate::interface_language(cx)
                                    .text(
                                        "Не удалось начать проверку источников.",
                                        "Couldn’t start checking sources.",
                                    )
                                    .into(),
                            ),
                            cx,
                        );
                    }
                }
                UiEvent::ConfirmDownload {
                    request,
                    confirmation,
                } => {
                    if !state.dispatch(
                        Command::ConfirmDownload {
                            request: *request,
                            confirmation: *confirmation,
                        },
                        view,
                        cx,
                    ) {
                        view.set_download_enqueue_result(
                            *request,
                            Err(crate::interface_language(cx)
                                .text(
                                    "Не удалось добавить файлы в очередь.",
                                    "Couldn’t add files to the queue.",
                                )
                                .into()),
                            cx,
                        );
                    }
                }
                UiEvent::OpenLibrary(id)
                | UiEvent::OpenCollection(id)
                | UiEvent::ResumeLibrary(id)
                | UiEvent::OpenNextEpisode(id) => {
                    if state.active && !view.browsing_during_playback() {
                        return;
                    }
                    state.invalidate_source(view, cx);
                    let command = match event {
                        UiEvent::ResumeLibrary(_) => Command::PrepareLibraryPlayback(id.clone()),
                        UiEvent::OpenNextEpisode(_) => Command::OpenNextEpisode(id.clone()),
                        UiEvent::OpenCollection(_) => Command::OpenCollection(id.clone()),
                        _ => Command::OpenDesktopLibrary(id.clone()),
                    };
                    if state.dispatch(command, view, cx) {
                        state.episode = None;
                        state.watch_resume = !matches!(event, UiEvent::OpenNextEpisode(_));
                        state.sources.prepare();
                        // Library row IDs are opaque and need not equal a card ID.
                        state.library_intent = Some(view.navigation_revision());
                        state.resuming_library = matches!(
                            event,
                            UiEvent::ResumeLibrary(_) | UiEvent::OpenNextEpisode(_)
                        );
                        if state.resuming_library {
                            let message = if state.watch_resume {
                                crate::interface_language(cx).text(
                                    "Открываем сохранённый источник…",
                                    "Opening the saved source…",
                                )
                            } else {
                                crate::interface_language(cx).text(
                                    "Подготавливаем следующий эпизод…",
                                    "Preparing the next episode…",
                                )
                            };
                            view.begin_session_preparation(message, None, cx);
                            view.set_status(UiStatus::info(message), cx);
                        }
                    }
                }
                UiEvent::FindSources | UiEvent::ChoosePlaybackRelease => {
                    if !state.active {
                        state.watch_resume = true;
                        state.refresh_playback_players(view, cx);
                        view.reset_source_launch_player(cx);
                        view.show_source_overlay(cx);
                        if state.network_discovery_enabled()
                            && !state.sources.discovering()
                            && (state.movie_choice != MovieChoice::Explicit
                                || matches!(event, UiEvent::ChoosePlaybackRelease)
                                    && !state.sources.complete)
                            && !state.movie_choice.is_watching_release()
                        {
                            state.discover(false, view, cx);
                        }
                    }
                }
                UiEvent::PlayNextEpisode(id) => state.request_next_episode(id, view, cx),
                UiEvent::DiscoverSources => {
                    if !state.active
                        && state.network_discovery_enabled()
                        && (!state.sources.discovering() || state.sources.complete)
                        && state.movie_choice != MovieChoice::Explicit
                    {
                        let refresh = state.sources.complete;
                        state.discover(refresh, view, cx);
                    }
                }
                UiEvent::WatchMovie => {
                    state.watch(
                        true,
                        models::playback_overrides(view.playback_options()),
                        view,
                        cx,
                    );
                }
                UiEvent::WatchDetail {
                    resume,
                    preferences,
                } => {
                    state.watch(
                        *resume,
                        models::playback_overrides(preferences.clone()),
                        view,
                        cx,
                    );
                }
                UiEvent::ConfirmPlayback {
                    source,
                    player,
                    remember,
                } => {
                    state.confirm_playback(*source, *player, *remember, view, cx);
                }
                UiEvent::CancelPlaybackChoice => {
                    state.pending_playback = None;
                }
                UiEvent::SelectEpisode { season, number }
                | UiEvent::AssignEpisode { season, number } => {
                    if state.active && !view.browsing_during_playback() {
                        return;
                    }
                    state.source_requests.begin();
                    if matches!(event, UiEvent::SelectEpisode { .. }) {
                        state.invalidate_source(view, cx);
                        if state.dispatch(Command::SelectEpisode(*season, *number), view, cx) {
                            state.episode = Some((*season, *number));
                        }
                    } else if state.dispatch(Command::AssignEpisode(*season, *number), view, cx) {
                        state.episode = Some((*season, *number));
                    }
                }
                UiEvent::ChooseSource(index) | UiEvent::ChooseTorrentFile(index) => {
                    if state.active && !view.browsing_during_playback() {
                        return;
                    }
                    state.source_requests.begin();
                    state.playable = false;
                    view.set_playback_available(false, cx);
                    let command = if matches!(event, UiEvent::ChooseSource(_)) {
                        Command::ChooseSource(*index)
                    } else {
                        Command::ChooseTorrentFile(*index)
                    };
                    if state.dispatch(command, view, cx) {
                        state.movie_choice = MovieChoice::Explicit;
                        state.source_input_invalid = false;
                        state.sources.prepare();
                        view.set_source_discovery(None, cx);
                        if matches!(event, UiEvent::ChooseSource(_)) {
                            view.set_section_state(
                                Section::Sources,
                                SectionState::Loading(kadr_ui::UiText::localized(
                                    "Проверка источника…",
                                    "Checking source…",
                                )),
                                cx,
                            );
                        }
                    }
                }
                UiEvent::ToggleFavorite => {
                    let media_id = state.media_id.clone().unwrap_or_default();
                    state.dispatch(
                        Command::SetFavorite {
                            media_id,
                            favorite: None,
                        },
                        view,
                        cx,
                    );
                }
                UiEvent::Rate { id, score } => {
                    state.dispatch(
                        Command::Rate {
                            id: id.clone(),
                            score: *score,
                        },
                        view,
                        cx,
                    );
                }
                UiEvent::DismissRecommendation(id) => {
                    state.dispatch(Command::DismissRecommendation(id.clone()), view, cx);
                }
                UiEvent::CardMark {
                    media,
                    watchlist,
                    value,
                } => {
                    state.dispatch(
                        Command::CardMark {
                            id: media.id.clone(),
                            title: media.title.clone(),
                            poster: media.poster_url.clone(),
                            watchlist: *watchlist,
                            value: *value,
                        },
                        view,
                        cx,
                    );
                }
                UiEvent::HistoryPage(page) => {
                    state.dispatch(Command::HistoryPage(*page), view, cx);
                }
                UiEvent::DeletePlay(id, at) => {
                    state.dispatch(Command::DeletePlay(id.clone(), *at), view, cx);
                }
                UiEvent::Mark {
                    id,
                    episodes,
                    value,
                } => {
                    state.dispatch(
                        Command::Mark {
                            id: id.clone(),
                            episodes: episodes.clone(),
                            value: *value,
                        },
                        view,
                        cx,
                    );
                }
                UiEvent::SetFavorite { id, favorite } => {
                    state.dispatch(
                        Command::SetFavorite {
                            media_id: id.clone(),
                            favorite: Some(*favorite),
                        },
                        view,
                        cx,
                    );
                }
                UiEvent::RemoveCollection(id) => {
                    state.dispatch(Command::RemoveCollection(id.clone()), view, cx);
                }
                UiEvent::Play | UiEvent::PlayFromStart => {
                    let resume = matches!(event, UiEvent::Play) && state.watch_resume;
                    if state.playback_available() {
                        state.request_playback(
                            PlaybackRequest {
                                input: PlaybackInput::Prepared,
                                resume,
                                overrides: models::playback_overrides(view.playback_options()),
                            },
                            view,
                            cx,
                        );
                    }
                }
                UiEvent::Player { id, action } => {
                    let command = match action {
                        kadr_ui::PlayerAction::TorrentSubtitle(file) => Command::EmbeddedSubtitle {
                            id: *id,
                            file: *file,
                        },
                        action => Command::EmbeddedControl {
                            id: *id,
                            control: models::embedded_control(action),
                        },
                    };
                    state.dispatch(command, view, cx);
                }
                UiEvent::SetPlayerScale(scale) => {
                    let Desktop {
                        preferences,
                        backend,
                        ..
                    } = &mut *state;
                    preferences.patch_app_state(AppStatePatch::EmbeddedScale(*scale), backend);
                }
                UiEvent::RetryPlayer(id) => {
                    if view.failed_player() && !state.active && !view.is_preparing() {
                        state.start_player(Command::RetryEmbedded(*id), view, cx);
                    }
                }
                UiEvent::OpenInKadrFromAuto => {
                    state.dispatch(
                        Command::OpenIn(kadr_engine::PlayerPreference::Kadr),
                        view,
                        cx,
                    );
                }
                UiEvent::OpenIn(player) => {
                    let command = models::open_in(*player);
                    if state.active {
                        state.source_requests.begin();
                        if state.dispatch(command, view, cx) {
                            state.session_player =
                                Some(*player).filter(|player| *player != PlayerChoice::Auto);
                            view.set_status(
                                UiStatus::info(kadr_ui::UiText::localized(
                                    "Смена плеера…",
                                    "Switching players…",
                                )),
                                cx,
                            );
                        }
                    } else {
                        state.launch(command, view, cx);
                    }
                }
                UiEvent::Stop => {
                    if view.is_session_stopping() {
                        return;
                    }
                    state.resuming_library = false;
                    state.library_intent = None;
                    state.source_requests.begin();
                    if view.is_preparing() {
                        state.sources.preparing = false;
                        state.movie_choice = if state.playable {
                            MovieChoice::Explicit
                        } else {
                            MovieChoice::None
                        };
                        view.set_section_state(
                            Section::Sources,
                            SectionState::Empty(kadr_ui::UiText::localized(
                                "Выберите источник.",
                                "Select a source.",
                            )),
                            cx,
                        );
                    }
                    if state.dispatch(Command::Stop, view, cx) {
                        state.next_episode = NextEpisodeTransition::Idle;
                        view.set_session_stopping(cx);
                        view.set_status(
                            UiStatus::info(kadr_ui::UiText::localized(
                                "Остановка сессии…",
                                "Stopping playback…",
                            )),
                            cx,
                        );
                    } else if !state.active {
                        state.set_playback_active(false, view, cx);
                    }
                }
                UiEvent::Cancel(section) => {
                    if state.active || view.is_preparing() {
                        return;
                    }
                    state.source_requests.begin();
                    state.library_intent = None;
                    if !state.active && *section == Section::Sources {
                        // Engine cancellation drops idle selections as well as searches.
                        // Do not leave the previous preview launchable after ignoring
                        // its untagged cancellation replies.
                        state.invalidate_source(view, cx);
                    }
                    let command = match section {
                        Section::Sources => Command::CancelSources,
                        _ => Command::Cancel,
                    };
                    if state.dispatch(command, view, cx) {
                        view.set_status(
                            UiStatus::info(kadr_ui::UiText::localized(
                                "Отмена операции…",
                                "Cancelling…",
                            )),
                            cx,
                        );
                    }
                }
                UiEvent::CancelMoviePrefetch => {
                    // Speculative work must not clear a ready source or report
                    // errors when a card is simply dismissed.
                    state.backend.dispatch(Command::CancelMoviePrefetch);
                }
                UiEvent::SetSidebarCollapsed(collapsed) => {
                    if state.ready && !state.closed && !state.quitting {
                        let Desktop {
                            preferences,
                            backend,
                            ..
                        } = &mut *state;
                        if !preferences
                            .patch_app_state(AppStatePatch::SidebarCollapsed(*collapsed), backend)
                        {
                            view.set_status(
                                UiStatus::error(kadr_ui::UiText::localized(
                                    "Не удалось сохранить состояние боковой панели.",
                                    "Couldn’t save the sidebar state.",
                                )),
                                cx,
                            );
                        }
                    }
                }
                UiEvent::SetResumeHidden { media_id, hidden } => {
                    state.dispatch(
                        Command::SetResumeHidden {
                            media_id: media_id.clone(),
                            hidden: *hidden,
                        },
                        view,
                        cx,
                    );
                }
                UiEvent::AddImportedTorrent(title) => {
                    state.dispatch(Command::AddImportedTorrent(title.clone()), view, cx);
                }
                UiEvent::DownloadImportedTorrent => {
                    state.dispatch(Command::DownloadImportedTorrent, view, cx);
                }
                UiEvent::Retry(section) => match section {
                    Section::Sources if !state.active => {
                        if state.source_input_invalid && state.media_id.is_none() {
                            view.set_status(
                                UiStatus::warning(kadr_ui::UiText::localized(
                                    "Вставьте корректную ссылку или выберите .torrent.",
                                    "Paste a valid link or choose a .torrent file.",
                                )),
                                cx,
                            );
                            return;
                        }
                        if state.media_id.is_some() {
                            state.discover(true, view, cx);
                        } else {
                            state.source_requests.begin();
                            if state.dispatch(Command::RetrySources, view, cx) {
                                state.sources.prepare();
                                view.set_source_discovery(None, cx);
                            }
                        }
                    }
                    Section::Transfers => state.download_action(&DownloadAction::Refresh, view, cx),
                    _ => view.set_status(
                        UiStatus::info(kadr_ui::UiText::localized(
                            "Повторите действие в соответствующем разделе.",
                            "Retry the action from its section.",
                        )),
                        cx,
                    ),
                },
                UiEvent::PasteSource
                | UiEvent::OpenTorrent
                | UiEvent::Save
                | UiEvent::OpenSettings(_) => unreachable!(),
            }
            let busy = state.playback_busy(view);
            state.preferences.refresh(busy, cx);
        }),
    })
    .detach();

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        let artwork_state = Rc::downgrade(&desktop);
        let artwork_view = view.downgrade();
        cx.spawn(async move |cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_secs(60))
                    .await;
                let Some(desktop) = artwork_state.upgrade() else {
                    break;
                };
                let desktop = desktop.borrow();
                if desktop.closed || desktop.quitting {
                    break;
                }
                if artwork_view
                    .update(cx, |_, cx| desktop.downloads.retry_artwork(cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    let state = desktop.clone();
    let quit_poster_policy = poster_policy.clone();
    cx.on_app_quit(move |cx| {
        quit_poster_policy.set_enabled(false);
        state.borrow_mut().shutdown(cx);
        async {}
    })
    .detach();

    let state = desktop.clone();
    let view = view.downgrade();
    cx.spawn(async move |cx| {
        while let Some(event) = events.next().await {
            if smoke_ui && matches!(&event, Event::Ready { .. }) {
                eprintln!("kadr-ui-smoke: backend-ready");
            }
            let Ok(open_settings) = view.update(cx, |view, cx| {
                let mut desktop = state.borrow_mut();
                // Apply confirmed catalogue policy before rendering new poster URLs.
                let policy_changed = !desktop.quitting && poster_policy.apply_event(&event);
                #[cfg(windows)]
                let _ = policy_changed;
                let app_state_event = matches!(event, Event::AppState(_));
                let remote_preferences_changed =
                    matches!(event, Event::SettingsState(_) | Event::SettingsResult(_));
                apply_event(&mut desktop, view, event, cx);
                #[cfg(any(target_os = "linux", target_os = "macos"))]
                if policy_changed {
                    desktop.downloads.retry_artwork(cx);
                }
                let busy = desktop.playback_busy(view);
                desktop.preferences.refresh(busy, cx);
                if !desktop.preferences.has_pending_writes()
                    && let Some(done) = desktop.quit_waiter.take()
                {
                    let _ = done.send(());
                }
                (
                    app_state_event
                        .then(|| desktop.preferences.open_when_ready())
                        .flatten(),
                    remote_preferences_changed,
                )
            }) else {
                break;
            };
            let (open_settings, remote_preferences_changed) = open_settings;
            if remote_preferences_changed {
                let _ = cx.update(|cx| remote::sync_preferences(&state, cx));
            }
            if let Some(section) = open_settings {
                let _ = cx.update(|cx| {
                    if let Some(main) = view.upgrade() {
                        settings::open(&state, &main, section, cx);
                    }
                });
            }
        }
        poster_policy.set_enabled(false);
        // EOF is terminal: never leave usable launch controls after a worker
        // panic, failed initialization or orderly shutdown.
        {
            let mut state = state.borrow_mut();
            state.closed = true;
            state.remote.stop();
            state.ready = false;
            state.active = false;
            state.playable = false;
            state.quit_waiter.take();
            state.sources.clear();
            state.source_requests.begin();
        }
        let _ = view.update(cx, |view, cx| {
            let mut state = state.borrow_mut();
            state
                .preferences
                .update_remote(Default::default(), false, cx);
            state.preferences.disconnect(cx);
            view.dismiss_download_dialog(cx);
            view.set_detail_error(
                crate::interface_language(cx).text(
                    "Медиаядро завершило работу. Перезапустите приложение.",
                    "The media engine stopped. Restart Kadr.",
                ),
                cx,
            );
            view.set_source_discovery(None, cx);
            view.set_movie_watch_pending(false, cx);
            view.set_preparing(false, cx);
            view.set_playback_available(false, cx);
            view.set_playback_active(false, cx);
            view.set_next_episode(None, cx);
            view.set_transfer(None, cx);
            view.set_status(
                UiStatus::error(kadr_ui::UiText::localized(
                    "Медиаядро завершило работу. Перезапустите приложение.",
                    "The media engine stopped. Restart Kadr.",
                )),
                cx,
            );
        });
    })
    .detach();
    Ok(desktop)
}

fn apply_event(state: &mut Desktop, view: &mut KadrView, event: Event, cx: &mut Context<KadrView>) {
    match event {
        Event::Ready { cache, .. } => {
            if state.closed {
                return;
            }
            state.ready = true;
            state.preferences.cache = cache;
            state.preferences.downloads_available = true;
            view.set_catalog_years((1888..=models::current_year()).rev().collect(), cx);
            view.set_status(
                UiStatus::info(kadr_ui::UiText::localized(
                    "Готово. Найдите видео или откройте свой источник.",
                    "Ready. Find a video or open your own source.",
                )),
                cx,
            );
            view.set_playback_available(state.playback_available(), cx);
        }
        Event::PreferencesSaved(_)
        | Event::PreferencesRejected { .. }
        | Event::SourcePreferences(_) => {}
        Event::SettingsState(snapshot) => {
            state.refresh_playback_players(view, cx);
            state.publish_settings(&snapshot, view, cx);
            state.preferences.snapshot = Some(snapshot);
        }
        Event::SettingsResult(result) => {
            state.publish_settings(&result.state, view, cx);
            let busy = state.playback_busy(view);
            state.preferences.finish(result, busy, cx);
        }
        Event::AppState(app_state) => {
            state.preferences.acknowledge_app_state(app_state);
            view.set_sidebar_collapsed(app_state.sidebar_collapsed, cx);
            view.set_player_scale(app_state.embedded.scale, cx);
        }
        Event::Status(level, message) => {
            view.set_status(
                match level {
                    Level::Info => UiStatus::info(message),
                    Level::Warning => UiStatus::warning(message),
                    Level::Error => UiStatus::error(message),
                },
                cx,
            );
        }
        Event::SidebarCollapsed(_) => {}
        Event::PlaybackActive(active) => {
            if !view.is_session_stopping() {
                if !active && state.next_episode != NextEpisodeTransition::Idle {
                    // This may be the previous player exiting before the handoff completes.
                    state.active = false;
                    view.set_playback_active(false, cx);
                } else {
                    state.next_episode = NextEpisodeTransition::Idle;
                    state.set_playback_active(active, view, cx);
                }
            }
        }
        Event::PlaybackStopped => {
            view.dismiss_player(cx);
            state.next_episode = NextEpisodeTransition::Idle;
            state.playing_download = false;
            view.set_next_episode(None, cx);
            state.set_playback_active(false, view, cx);
        }
        Event::AutoPlayerUnavailable(unavailable) => {
            view.set_auto_player_unavailable(unavailable, cx)
        }
        Event::EmbeddedOpened(player) => {
            let frames = player.surface.clone();
            view.open_player(
                player.id,
                kadr_ui::PlayerMedia {
                    title: player.title,
                    id: player.media_id,
                    episode: player.episode,
                    source: player.source,
                },
                player
                    .subtitles
                    .into_iter()
                    .map(|subtitle| (subtitle.id, subtitle.name))
                    .collect(),
                move || {
                    frames.take_frame().map(|frame| kadr_ui::PlayerFrame {
                        width: frame.width,
                        height: frame.height,
                        bgra: frame.bgra,
                    })
                },
                move |visible| player.surface.set_visible(visible),
                cx,
            );
        }
        Event::EmbeddedUpdated {
            id,
            state,
            subtitle_pending,
        } => {
            view.update_player(id, models::embedded_state(state, subtitle_pending), cx);
        }
        Event::EmbeddedEnded { id, completed } => view.end_player(id, completed, cx),
        Event::NextEpisode(offer) => view.set_next_episode(offer.map(models::next_episode), cx),
        Event::NextEpisodeTransition { id, accepted } => {
            state.acknowledge_next_episode(&id, accepted, view, cx);
        }
        Event::PlaybackFailed(_) if view.is_session_stopping() => {}
        Event::PlaybackFailed(message) if state.playing_download => {
            state.playing_download = false;
            view.set_status(UiStatus::error(message), cx);
        }
        Event::PlaybackFailed(message) => {
            state.movie_choice = MovieChoice::Explicit;
            view.set_playback_error(message, cx);
            if !view.failed_player()
                && !matches!(state.next_episode, NextEpisodeTransition::Switching { .. })
            {
                view.show_source_overlay(cx);
            }
        }
        Event::MovieWatchNeedsInput(stamp) => {
            if stamp.is_current() && state.movie_choice.is_watching_release() {
                state.movie_choice = MovieChoice::Explicit;
                view.show_source_overlay(cx);
            }
        }
        Event::TitleSearch { request, result } => view.set_search_results(
            request,
            result.map(|media| media.into_iter().map(models::media_card).collect()),
            cx,
        ),
        Event::SearchState(_) => {}
        Event::BrowseState(result) => match result {
            AsyncState::Loading => {
                view.set_browse_state(
                    SectionState::Loading(kadr_ui::UiText::localized(
                        "Загружаем каталог…",
                        "Loading catalog…",
                    )),
                    cx,
                );
            }
            AsyncState::Ready(catalog) => {
                view.set_browse_catalog(
                    catalog.movies.into_iter().map(models::media_card).collect(),
                    catalog.shows.into_iter().map(models::media_card).collect(),
                    cx,
                );
                view.set_browse_state(
                    SectionState::Empty(kadr_ui::UiText::localized(
                        "Больше результатов нет.",
                        "No more results.",
                    )),
                    cx,
                );
            }
            AsyncState::Error(message) => {
                view.set_browse_state(SectionState::Error(message.into()), cx)
            }
        },
        Event::CachedCatalogPage { request, page } => {
            if let Some(pending) = state
                .catalog_requests
                .iter()
                .flatten()
                .find(|pending| pending.id == request)
            {
                view.preview_catalog_page(pending, models::catalog_page(page), cx);
            }
        }
        Event::CatalogPage { request, result } => {
            if let Some(slot) = state
                .catalog_requests
                .iter_mut()
                .find(|slot| slot.as_ref().is_some_and(|pending| pending.id == request))
                && let Some(pending) = slot.take()
            {
                view.set_catalog_page(&pending, result.map(models::catalog_page), cx);
            }
        }
        Event::CatalogGenres { kind, result } => {
            if state.catalog_enabled() {
                let kind = models::ui_kind(kind);
                state.genre_requested[usize::from(kind == kadr_ui::MediaKind::Series)] =
                    result.is_ok();
                view.set_catalog_genres(
                    kind,
                    result.map(|genres| {
                        genres
                            .into_iter()
                            .map(|genre| kadr_ui::CatalogGenre {
                                slug: genre.slug,
                                name: genre.name,
                            })
                            .collect()
                    }),
                    cx,
                );
            }
        }
        Event::MediaDetails { request, result } => {
            let Some(id) = view.loading_detail(request) else {
                return;
            };
            match result {
                Ok(opened) if opened.media.id == id => {
                    let is_series = opened.media.kind == kadr_engine::catalog::MediaKind::Series;
                    let card = if view.download_title(id).is_some() {
                        models::managed_media_card(*opened.media)
                    } else {
                        models::media_card(*opened.media)
                    };
                    state.set_media_target(Some(card.id.clone()), None);
                    view.finish_detail(card, cx);
                    view.set_media_favorite(opened.favorite, cx);
                    if is_series
                        && let Some((season, number)) = view.preferred_episode()
                        && state.dispatch(Command::SelectEpisode(season, number), view, cx)
                    {
                        state.episode = Some((season, number));
                        view.set_catalog_episode(state.episode, cx);
                    }
                }
                Ok(_) => view.set_detail_error(
                    crate::interface_language(cx).text(
                        "Каталог вернул другую карточку.",
                        "The catalog returned a different title.",
                    ),
                    cx,
                ),
                Err(message) => view.set_detail_error(message, cx),
            }
        }
        Event::MediaSelected {
            media,
            favorite,
            episode,
        } => {
            if view.has_detail_preview() {
                return;
            }
            state.set_media_target(media.as_ref().map(|media| media.id.clone()), episode);
            view.set_media_detail(
                media.map(|media| {
                    if view.download_title(&media.id).is_some() {
                        models::managed_media_card(*media)
                    } else {
                        models::media_card(*media)
                    }
                }),
                cx,
            );
            view.set_catalog_episode(episode, cx);
            if matches!(state.next_episode, NextEpisodeTransition::Switching { .. }) {
                view.remember_selected_episode();
            }
            view.set_media_favorite(favorite, cx);
        }
        Event::SourceDiscovery {
            media_id,
            episode,
            rows,
            pending,
            succeeded,
            failures,
            notices,
            stamp,
        } => {
            if !stamp.is_current()
                || state.source_input_invalid
                || !state.sources.accepts_discovery(&media_id, episode)
            {
                return;
            }
            state.sources.received_discovery = true;
            state.sources.preparing = false;
            view.set_sources(rows.into_iter().map(models::source_row).collect(), cx);
            view.set_source_discovery(
                Some(SourceDiscovery {
                    pending,
                    succeeded,
                    failures,
                    notices,
                }),
                cx,
            );
            state.sources.complete = pending == 0;
            if pending == 0 {
                state.recommend_for_title(view);
                view.set_section_state(
                    Section::Sources,
                    SectionState::Empty(kadr_ui::UiText::localized(
                        "Поиск завершён.",
                        "Search complete.",
                    )),
                    cx,
                );
            }
        }
        Event::PlaybackRecommendation { stamp, index }
            if stamp.is_current() && state.sources.discovering() && state.sources.complete =>
        {
            view.set_source_recommendation(index, cx);
        }
        Event::PlaybackRecommendation { .. } | Event::RuTrackerLogin { .. } => {}
        // Cancellation and queued metadata events must not erase a local
        // validation error or make a rejected replacement's old source usable.
        Event::SourcesState(_) | Event::SourceSelected { .. } | Event::TorrentFiles(_)
            if state.source_input_invalid => {}
        Event::SourceSelected { .. } | Event::TorrentFiles(_) if !state.sources.preparing => {}
        Event::SourcesState(result) if !state.sources.preparing => {
            // The engine can reject discovery before emitting its first snapshot.
            // Other untagged states belong to older preparation requests.
            if state.sources.discovering()
                && !state.sources.received_discovery
                && let AsyncState::Error(message) = result
            {
                state.sources.clear();
                view.set_source_discovery(None, cx);
                view.set_section_state(Section::Sources, SectionState::Error(message.into()), cx);
            }
        }
        Event::SourcesState(AsyncState::Ready(_)) if state.sources.discovering() => {}
        Event::SourcesState(result) => {
            match result {
                AsyncState::Loading => {
                    state.show_source_preparation(
                        SectionState::Loading(kadr_ui::UiText::localized(
                            "Получение источников и метаданных…",
                            "Getting sources and metadata…",
                        )),
                        view,
                        cx,
                    );
                }
                AsyncState::Ready(sources) => {
                    let empty = sources.is_empty();
                    view.set_sources(sources.into_iter().map(models::source_row).collect(), cx);
                    view.set_section_state(
                    Section::Sources,
                    SectionState::Empty(
                        if empty {
                            crate::interface_language(cx).text("Источники не найдены. Можно открыть свою ссылку или .torrent.", "No sources found. You can open your own link or .torrent file.")
                        } else {
                            crate::interface_language(cx).text("Выберите источник.", "Select a source.")
                        }
                        .into(),
                    ),
                    cx,
                );
                }
                AsyncState::Error(message) => {
                    if std::mem::take(&mut state.resuming_library) {
                        view.set_preparing(false, cx);
                        view.set_transfer(None, cx);
                        view.show_source_overlay(cx);
                    }
                    state.show_source_preparation(SectionState::Error(message.into()), view, cx);
                }
            }
        }
        Event::SourceSelected {
            kind,
            title,
            playable,
            suggested_filename,
            manual_torrent,
        } => {
            if state.sources.discovering() {
                if title.is_empty() && !playable {
                    return;
                }
                state.sources.prepare();
                view.set_source_discovery(None, cx);
            }
            state.playable = playable;
            view.set_manual_torrent(manual_torrent, cx);
            state.suggested_filename = models::suggested_filename(&suggested_filename);
            view.set_source_preview(
                if title.is_empty() && !playable {
                    None
                } else {
                    Some(SourcePreview {
                        kind: models::source_kind(kind),
                        title,
                    })
                },
                cx,
            );
            if state.resuming_library && !playable && kind.is_some() {
                view.begin_session_preparation(
                    crate::interface_language(cx).text(
                        "Подготовка сохранённого источника…",
                        "Preparing the saved source…",
                    ),
                    None,
                    cx,
                );
            }
            view.set_playback_available(state.playback_available(), cx);
            view.set_section_state(
                Section::Sources,
                SectionState::Empty(
                    if playable {
                        crate::interface_language(cx)
                            .text("Источник готов.", "The source is ready.")
                    } else {
                        crate::interface_language(cx)
                            .text("Выберите видеофайл.", "Select a video file.")
                    }
                    .into(),
                ),
                cx,
            );
            if playable && std::mem::take(&mut state.resuming_library) {
                view.set_preparing(false, cx);
                view.set_transfer(None, cx);
                state.request_playback(
                    PlaybackRequest {
                        input: PlaybackInput::Prepared,
                        resume: state.watch_resume,
                        overrides: models::playback_overrides(view.playback_options()),
                    },
                    view,
                    cx,
                );
            }
        }
        Event::TorrentFiles(files) => {
            if state.sources.discovering() && files.is_empty() {
                return;
            }
            view.set_torrent_files(files.into_iter().map(models::torrent_file).collect(), cx);
        }
        Event::Extras { id, related, cast } => view.set_extras(
            &id,
            related.into_iter().map(models::media_card).collect(),
            cast,
            cx,
        ),
        Event::Marks(marks) => view.set_marks(
            marks.ratings,
            marks.dismissed,
            marks.watched,
            marks.list.into_iter().map(models::media_card).collect(),
            cx,
        ),
        Event::Trakt(data) => {
            state.preferences.update_trakt(&data, state.active, cx);
            view.set_personal(
                data.name.is_some(),
                data.recommendations
                    .into_iter()
                    .map(models::media_card)
                    .collect(),
                data.next
                    .into_iter()
                    .map(|(m, s, e)| (models::media_card(m), s, e))
                    .collect(),
                cx,
            );
        }
        Event::Aired(id, keys) => view.set_aired(id, keys, cx),
        Event::History { page, more, rows } => {
            view.set_history(
                page,
                more,
                rows.into_iter()
                    .map(|(item, played, date)| {
                        let mut row = models::library_row(item);
                        row.completed |= played;
                        row.details = kadr_ui::UiText::from(row.episode.map_or_else(
                            || date.clone(),
                            |(s, e)| format!("S{s:02}E{e:02} · {date}"),
                        ));
                        row
                    })
                    .collect(),
                cx,
            );
        }
        Event::Library(items) => {
            view.set_library(items.into_iter().map(models::library_row).collect(), cx);
        }
        Event::Collection(items) => {
            view.set_collection(
                items
                    .into_iter()
                    .map(|entry| {
                        let mut row = models::library_row(entry.item);
                        if row.episode.is_none() && row.position.is_none() && !row.completed {
                            row.details = if entry.added {
                                kadr_ui::UiText::localized("Добавлено", "Added")
                            } else {
                                kadr_ui::UiText::localized("Скачано", "Downloaded")
                            };
                        }
                        row
                    })
                    .collect(),
                cx,
            );
        }
        Event::LibraryOpened { source_available } => {
            if let NextEpisodeTransition::Switching {
                source_available: available,
            } = &mut state.next_episode
            {
                *available = Some(source_available);
                if source_available {
                    state.movie_choice = MovieChoice::Explicit;
                }
                return;
            }
            let library_intent = state.library_intent.take();
            if state.resuming_library {
                if source_available {
                    state.movie_choice = MovieChoice::Explicit;
                } else {
                    state.resuming_library = false;
                    view.set_preparing(false, cx);
                    view.set_transfer(None, cx);
                    view.show_source_overlay(cx);
                    state.discover(false, view, cx);
                }
            } else if library_intent == Some(view.navigation_revision()) {
                if source_available {
                    state.movie_choice = MovieChoice::Explicit;
                }
                if state.media_id.is_none() {
                    view.show_source_overlay(cx);
                }
            }
        }
        Event::LibraryPreparationFinished(stamp) => {
            if !stamp.is_current() {
                return;
            }
            if let NextEpisodeTransition::Switching { source_available } = state.next_episode {
                state.next_episode = NextEpisodeTransition::Idle;
                state.set_playback_active(false, view, cx);
                view.show_next_episode_sources(cx);
                state.refresh_playback_players(view, cx);
                if let Some(player) = state.session_player {
                    view.set_source_launch_player(player, cx);
                }
                if source_available == Some(false) && state.network_discovery_enabled() {
                    state.discover(false, view, cx);
                }
            } else if std::mem::take(&mut state.resuming_library) {
                view.set_preparing(false, cx);
                view.set_transfer(None, cx);
                view.show_source_overlay(cx);
            }
        }
        Event::HiddenTitles(hidden) => view.set_hidden_titles(hidden, cx),
        Event::ResumeItems(items) => {
            view.set_resume_items(
                items.into_iter().filter_map(models::resume_row).collect(),
                cx,
            );
        }
        Event::ResumeHidden { media_id, hidden } => {
            view.set_resume_hidden(media_id, hidden, cx);
        }
        Event::Transfer(transfer) => {
            if transfer.is_some()
                || !matches!(state.next_episode, NextEpisodeTransition::Switching { .. })
            {
                view.set_transfer(transfer.map(models::transfer_view), cx);
            }
        }
        Event::CacheUsage(usage) => state.preferences.cache = Some(usage),
        Event::Downloads(downloads) => {
            state.preferences.default_downloads_directory =
                Some(downloads.default_directory.clone());
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            state
                .downloads
                .update_artwork(&downloads, downloads.queue_owner, view, cx);
            view.set_downloads(models::downloads(downloads), cx);
        }
        Event::DownloadSourceOptions {
            request,
            stamp,
            state,
        } if stamp.is_current() => {
            view.set_download_source_options(
                request,
                models::download_source_state(state, models::download_source_options),
                cx,
            );
        }
        Event::DownloadSourceReview {
            request,
            stamp,
            state,
        } if stamp.is_current() => {
            view.set_download_source_review(
                request,
                models::download_source_state(state, models::download_source_review),
                cx,
            );
        }
        Event::DownloadSourceOptions { .. } | Event::DownloadSourceReview { .. } => {}
        Event::DownloadEnqueueResult { request, result } => {
            view.set_download_enqueue_result(
                request,
                result.map(|ids| {
                    ids.into_iter()
                        .map(|id| kadr_ui::DownloadId::new(id.as_i64()))
                        .collect()
                }),
                cx,
            );
        }
        Event::DownloadClearPreview(result) => {
            state.preferences.finish_download_clear_preview(result, cx);
        }
        Event::DownloadClearResult(result) => state.preferences.finish_download_clear(result, cx),
        Event::DownloadAction(Err(message)) => view.set_status(UiStatus::error(message), cx),
        Event::DownloadAction(Ok(())) => {}
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        Event::DownloadMediaRemoved(ids) => state.downloads.remove_artwork(ids, view, cx),
        #[cfg(windows)]
        Event::DownloadMediaRemoved(_) => {}
    }
}

fn select_source(
    state: &Rc<RefCell<Desktop>>,
    view: &Entity<KadrView>,
    result: Result<ManualSource, String>,
    cx: &mut App,
) {
    view.update(cx, |view, cx| {
        let mut state = state.borrow_mut();
        if state.active || !state.ready || state.closed {
            return;
        }
        state.invalidate_source(view, cx);
        match result {
            Ok(source) => {
                if state.dispatch(Command::ImportSource(source), view, cx) {
                    state.watch_resume = true;
                    state.movie_choice = MovieChoice::Explicit;
                    state.sources.prepare();
                    view.set_section_state(
                        Section::Sources,
                        SectionState::Loading(kadr_ui::UiText::localized(
                            "Проверка источника…",
                            "Checking source…",
                        )),
                        cx,
                    );
                }
            }
            Err(message) => {
                // Cancel in-flight metadata too; an old source must not become
                // launchable after a failed replacement.
                state.dispatch(Command::CancelSources, view, cx);
                state.source_input_invalid = true;
                view.set_status(UiStatus::error(message.clone()), cx);
                view.set_section_state(Section::Sources, SectionState::Error(message.into()), cx);
            }
        }
    });
}

fn open_torrent(state: &Rc<RefCell<Desktop>>, view: &Entity<KadrView>, cx: &mut App) {
    if state.borrow().active || !state.borrow().ready {
        return;
    }
    let revision = state.borrow_mut().source_requests.begin();
    let navigation = view.read(cx).navigation_revision();
    let paths = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple: false,
        prompt: Some(
            crate::interface_language(cx)
                .text("Открыть .torrent", "Open .torrent")
                .into(),
        ),
    });
    let state = state.clone();
    let view = view.downgrade();
    cx.spawn(async move |cx| {
        let result = paths.await;
        let _ = cx.update(|cx| {
            let state_ref = state.borrow();
            if !state_ref.source_requests.is_current(revision)
                || !state_ref.ready
                || state_ref.closed
                || state_ref.active
            {
                return;
            }
            drop(state_ref);
            let Some(view) = view.upgrade() else { return };
            if view.read(cx).navigation_revision() != navigation {
                return;
            }
            match result {
                Ok(Ok(Some(paths))) => {
                    if let Some(path) = paths.into_iter().next() {
                        select_source(
                            &state,
                            &view,
                            ManualSource::torrent_file(path).map_err(|e| e.to_string()),
                            cx,
                        );
                    }
                }
                Ok(Ok(None)) => {}
                _ => view.update(cx, |view, cx| {
                    view.set_status(
                        UiStatus::error(kadr_ui::UiText::localized(
                            "Не удалось открыть диалог выбора файла.",
                            "Couldn’t open the file picker.",
                        )),
                        cx,
                    );
                }),
            }
        });
    })
    .detach();
}

fn save_to(state: &Rc<RefCell<Desktop>>, view: &Entity<KadrView>, cx: &mut App) {
    let state_ref = state.borrow();
    if !state_ref.playback_available() {
        return;
    }
    // Saving may run alongside playback; source replacement invalidates this
    // result. No private URL or torrent path enters the native dialog.
    let revision = state_ref.source_requests.current();
    let filename = state_ref.suggested_filename.clone();
    drop(state_ref);
    let path = cx.prompt_for_new_path(&home_directory(), Some(&filename));
    let state = state.clone();
    let view = view.downgrade();
    cx.spawn(async move |cx| {
        let result = path.await;
        let _ = view.update(cx, |view, cx| {
            let mut state = state.borrow_mut();
            if !state.ready || state.closed || !state.source_requests.is_current(revision) {
                return;
            }
            match result {
                Ok(Ok(Some(path))) => {
                    state.dispatch(Command::SaveTo(path), view, cx);
                }
                Ok(Ok(None)) => {}
                _ => view.set_status(
                    UiStatus::error(kadr_ui::UiText::localized(
                        "Не удалось открыть диалог сохранения.",
                        "Couldn’t open the save dialog.",
                    )),
                    cx,
                ),
            }
        });
    })
    .detach();
}

fn home_directory() -> PathBuf {
    // Environment lookup is not filesystem IO. Never canonicalize or inspect
    // the destination here; the native dialog and worker handle it.
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

#[cfg(test)]
mod tests {
    use super::{NextEpisodeTransition, SourceRequests};

    #[test]
    fn next_episode_acknowledgement_is_correlated_and_duplicate_rejection_is_ignored() {
        let mut transition = NextEpisodeTransition::Requested("episode".into());
        assert!(!transition.acknowledge("stale-id", false));
        assert_eq!(
            transition,
            NextEpisodeTransition::Requested("episode".into())
        );
        assert!(transition.acknowledge("episode", true));
        assert!(!transition.acknowledge("episode", false));
        assert_eq!(
            transition,
            NextEpisodeTransition::Switching {
                source_available: None
            }
        );

        let mut transition = NextEpisodeTransition::Requested("episode".into());
        assert!(transition.acknowledge("episode", false));
        assert_eq!(transition, NextEpisodeTransition::Idle);
    }

    #[test]
    fn old_picker_results_and_errors_cannot_replace_newer_paste_or_launch() {
        let mut requests = SourceRequests::default();
        let old_picker = requests.begin();
        assert!(requests.is_current(old_picker));
        let newer_paste = requests.begin();
        assert!(!requests.is_current(old_picker));
        assert!(requests.is_current(newer_paste));
        let next_picker = requests.begin();
        requests.begin(); // Starting playback invalidates pending selection.
        assert!(!requests.is_current(next_picker));
        // Stopping playback must not roll the generation back.
        assert!(!requests.is_current(old_picker));
    }
}

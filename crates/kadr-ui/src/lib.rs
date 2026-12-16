//! Controller-driven GPUI presentation layer for kadr.
//!
//! Subscribe to [`UiEvent`] before showing the view. The controller owns all
//! source clipboard/dialog access, validation, persistence, network and player work.
//! Setters and rendering perform no IO. Leaving Sources or an explicit movie
//! watch emits cancellation so the controller can discard stale responses.

mod cards;
mod catalog_page;
mod cinema;
mod detail;
mod dialogs;
mod download_source_dialog;
mod downloads;
mod icons;
mod input;
mod modal;
mod model;
mod navigation;
mod palette;
mod playback_picker;
mod player;
mod remote_navigation;
mod screens;
mod search;
pub mod settings_window;
mod source_dialog;
pub mod spatial;
pub mod usage_policy;
mod window_chrome;

pub use catalog_page::{CatalogGenre, CatalogPage, CatalogRequest, CatalogSort};
pub use detail::{DetailRating, EpisodeProgress, PlaybackProgress};
pub use downloads::{
    DownloadAction, DownloadId, DownloadItem, DownloadState, DownloadTarget, DownloadTitle,
    DownloadsView,
};
pub use icons::IconAssets;
pub use kadr_i18n::{language::Language, localized_format};
pub use model::*;
pub use palette::set_theme;
pub use player::remote::{
    RemotePlaybackAction, RemotePlaybackCommand, RemotePlaybackEpisode, RemotePlaybackError,
    RemotePlaybackSnapshot, RemotePlaybackTrack,
};
pub use player::{PlayerAction, PlayerFrame, PlayerMedia, PlayerState, PlayerTrack};
pub use remote_navigation::{RemoteNavigationCommand, RemoteNavigationSnapshot, RemoteTextInput};
pub use spatial::Direction;

use gpui::{
    Context, Div, ElementId, EventEmitter, FocusHandle, ImageSource, KeyDownEvent, ListState,
    ScrollHandle, Stateful, Subscription, Window, actions, div, prelude::*, px, rgb, rgba,
};
use icons::icon;
use model::ShellModel;
use palette::Palette;

use settings_window::{SettingsPlayer, SettingsSection, SettingsValues};

actions!(kadr, [Quit, OpenRelease]);

pub const MAIN_WINDOW_TITLE: &str = "kadr";

const CATALOG_UNAVAILABLE: UiText = UiText::localized(
    "В этой сборке каталог Trakt недоступен. Можно открыть свой источник или локальную библиотеку.",
    "Trakt is unavailable in this build. You can open your own source or use your local library.",
);

const CATALOG_NOT_LOADED: UiText =
    UiText::localized("Каталог ещё не загружен.", "The catalog hasn’t loaded yet.");

/// Reusable root view. Playback URIs remain controller-owned; configured
/// provider URLs are transient preferences input.
///
/// `new()` starts on Home with playback disabled. The application must
/// acknowledge requested setting changes using the setters after persistence.
#[derive(Default)]
pub struct KadrView {
    popup: Option<Popup>,
    recommendation_kind: Option<MediaKind>,
    recommendations_expanded: bool,
    model: ShellModel,
    language: Language,
    palette: Palette,
    keyboard_focus: bool,
    spatial: spatial::SpatialFocus,
    spatial_scrolls: std::cell::RefCell<std::collections::HashMap<ElementId, ScrollHandle>>,
    appearance_subscription: Option<Subscription>,
    focus: Option<FocusHandle>,
    search_shortcut_subscription: Option<Subscription>,
    spatial_focus_subscription: Option<Subscription>,
    inputs: Option<screens::Inputs>,
    library_scroll: [Option<ListState>; 3],
    settings: Option<SettingsValues>,
    catalog_available: bool,
    local_artwork: std::collections::HashMap<String, LocalArtwork>,
    detail_open: bool,
    detail_preview: Option<detail::DetailPreview>,
    detail_from: Section,
    modal_from: Option<Section>,
    modal_focus: modal::ModalFocus,
    source_dialog: source_dialog::SourceDialogState,
    playback_error: Option<String>,
    playback_picker: Option<playback_picker::PlayerPicker>,
    external_players: [bool; 2],
    sidebar_collapsed: bool,
    available_release: Option<String>,
    catalogs: catalog_page::CatalogState,
    detail: detail::DetailState,
    remembered_episodes: std::collections::HashMap<String, (u16, u16)>,
    search: search::Search,
    resume_scroll: ScrollHandle,
    resume_focus: std::collections::HashMap<String, FocusHandle>,
    resume_focused: Option<usize>,
    resume_undo_focus: Option<FocusHandle>,
    focus_resume_undo: bool,
    source_quality: SourceQuality,
    source_order_seeds: bool,
    navigation_revision: u64,
    collapsed_download_seasons: std::collections::HashSet<(String, u16)>,
    download_removal: Option<downloads::DownloadRemoval>,
    download_dialog: Option<download_source_dialog::DownloadDialog>,
    download_request_sequence: u64,
    session_details: bool,
    player: Option<player::Player>,
    player_focus: Option<FocusHandle>,
    player_image: Option<(u64, std::sync::Arc<gpui::RenderImage>)>,
    player_return_to_shell: bool,
    player_exit_fullscreen: bool,
    player_scale: player::Scale,
    auto_player_unavailable: bool,
}

impl EventEmitter<UiEvent> for KadrView {}

#[derive(Clone, PartialEq)]
enum Popup {
    Card(Box<MediaCard>, bool, Option<gpui::Point<gpui::Pixels>>),
    CardRating(Box<MediaCard>),
    Confirm(Box<UiEvent>),
    Ratings,
    Rate,
}

#[derive(Clone)]
enum Command {
    Popup(Option<Popup>),
    ConfirmRemoval,
    Navigate(Section),
    Emit(UiEvent),
    Search,
    RetrySearch,
    OpenSearch,
    HomeSearch,
    RecommendationKind(Option<MediaKind>),
    ToggleRecommendations,
    OpenSource,
    ToggleSidebar,
    CloseOverlay,
    Catalog(MediaKind, catalog_page::CatalogAction),
    SourceDialog(source_dialog::SourceDialogCommand),
    SelectDetailSeason(u16),
    ToggleDetailSeasons,
    ToggleDetailActions,
    TogglePlaybackOptions,
    SetDetailPlayer(Option<PlayerChoice>),
    PlaybackPicker(playback_picker::PickerCommand),
    SetDetailResolution(Option<Option<String>>),
    SetDetailLanguage(Option<Option<String>>),
    SetDetailSubtitlesOff(Option<bool>),
    CardAction(detail::CardAction),
    WatchDetail,
    WatchDetailFromStart,
    SourceQuality(SourceQuality),
    ToggleSourceOrder,
    AssignEpisode,
    ScrollResume(i8),
    BackToResults,
    RetryDetail,
    ToggleDownloadSeason((String, u16)),
    AskRemoveDownload(DownloadTarget),
    ConfirmRemoveDownload,
    DownloadDialog(download_source_dialog::DownloadDialogCommand),
    ToggleSessionDetails,
    OpenRelease,
    DismissRelease,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum SourceQuality {
    #[default]
    All,
    Hd,
    FullHd,
    UltraHd,
}

impl SourceQuality {
    const ALL: [Self; 4] = [Self::All, Self::Hd, Self::FullHd, Self::UltraHd];

    fn label(self, language: Language) -> &'static str {
        match self {
            Self::All => language.text("Все", "All"),
            Self::Hd => "720p",
            Self::FullHd => "1080p",
            Self::UltraHd => "4K",
        }
    }

    fn matches(self, row: &SourceRow) -> bool {
        if self == Self::All {
            return true;
        }
        row.quality.as_deref().is_some_and(|quality| {
            let quality = quality.to_ascii_lowercase();
            match self {
                Self::All => true,
                Self::Hd => quality.contains("720p"),
                Self::FullHd => quality.contains("1080p"),
                Self::UltraHd => quality.contains("2160p") || quality.contains("4k"),
            }
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SourceGroup {
    Suitable,
    Possible,
}

impl SourceGroup {
    const ALL: [Self; 2] = [Self::Suitable, Self::Possible];

    fn of(row: &SourceRow) -> Self {
        if row.possible_match {
            Self::Possible
        } else {
            Self::Suitable
        }
    }
}

impl KadrView {
    pub fn show_release(&mut self, version: String, cx: &mut Context<Self>) {
        self.available_release = Some(version);
        cx.notify();
    }

    fn release_notice(&self, cx: &mut Context<Self>) -> Option<Div> {
        let version = self.available_release.as_ref()?;
        let palette = self.palette;
        Some(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .px(px(22.))
                .py(px(6.))
                .border_b_1()
                .border_color(rgb(palette.border))
                .bg(rgb(palette.sidebar))
                .child(div().flex_1().child(crate::localized_format!(
                    self.language(),
                    "Доступна версия {version}",
                    "Version {version} is available"
                )))
                .child(self.button(
                    "open-release",
                    self.language().text("Открыть релиз", "Open release"),
                    Command::OpenRelease,
                    false,
                    true,
                    cx,
                ))
                .child(self.button(
                    "dismiss-release",
                    self.language().text("Закрыть", "Close"),
                    Command::DismissRelease,
                    false,
                    true,
                    cx,
                )),
        )
    }

    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_language(language: Language) -> Self {
        Self {
            language,
            ..Self::default()
        }
    }

    fn language(&self) -> Language {
        self.language
    }

    /// Capture when starting asynchronous work; only explicitly navigate on its
    /// completion if the user has not navigated elsewhere in the meantime.
    pub fn navigation_revision(&self) -> u64 {
        self.navigation_revision
    }

    /// Only a visible movie card can authorize speculative source warming.
    pub fn movie_card_open(&self) -> bool {
        self.detail_visible()
            && self
                .model
                .media
                .as_ref()
                .is_some_and(|media| media.kind == MediaKind::Movie)
    }

    pub fn detail_visible(&self) -> bool {
        self.detail_open && !self.modal_active()
    }

    fn modal_active(&self) -> bool {
        self.card_dialog_open()
            || self.search.quick_open
            || self.modal_from.is_some()
            || self.download_removal.is_some()
            || self.download_dialog.is_some()
            || self.playback_picker.is_some()
    }

    pub fn set_sidebar_collapsed(&mut self, collapsed: bool, cx: &mut Context<Self>) {
        self.sidebar_collapsed = collapsed;
        cx.notify();
    }

    /// Replace the validated poster and backdrop paths for one media ID.
    /// Pass empty artwork to remove the entry. Republishing a path reloads its image.
    pub fn set_local_artwork(
        &mut self,
        media_id: String,
        artwork: LocalArtwork,
        cx: &mut Context<Self>,
    ) {
        if let Some(previous) = self.local_artwork.remove(&media_id) {
            // Managed artwork can be rewritten at the same path.
            for path in [previous.poster, previous.backdrop].into_iter().flatten() {
                ImageSource::from(path).remove_asset(cx);
            }
        }
        if artwork.poster.is_some() || artwork.backdrop.is_some() {
            self.local_artwork.insert(media_id, artwork);
        }
        cx.notify();
    }

    pub fn set_catalog_years(&mut self, years: Vec<u16>, cx: &mut Context<Self>) {
        self.catalogs.set_years(years);
        cx.notify();
    }

    pub fn set_catalog_page(
        &mut self,
        request: &CatalogRequest,
        result: Result<CatalogPage, String>,
        cx: &mut Context<Self>,
    ) {
        let changed = match result {
            Ok(page) => self.catalogs.apply_page(request, page),
            Err(error) => self.catalogs.apply_failure(request, error),
        };
        if changed {
            cx.notify();
        }
    }

    pub fn preview_catalog_page(
        &mut self,
        request: &CatalogRequest,
        page: CatalogPage,
        cx: &mut Context<Self>,
    ) {
        if self.catalogs.preview_page(request, page) {
            cx.notify();
        }
    }

    pub fn set_catalog_genres_loading(&mut self, kind: MediaKind, cx: &mut Context<Self>) {
        self.catalogs.set_genres_loading(kind);
        cx.notify();
    }

    pub fn set_catalog_genres(
        &mut self,
        kind: MediaKind,
        result: Result<Vec<CatalogGenre>, String>,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(genres) => self.catalogs.set_genres(kind, genres),
            Err(error) => self.catalogs.set_genres_error(kind, error),
        }
        cx.notify();
    }

    pub fn playback_options(&self) -> PlaybackOptions {
        PlaybackOptions {
            preferred_resolution: self.detail.preferred_resolution.clone(),
            preferred_language: self.detail.preferred_language.clone(),
            subtitles_off: self.detail.subtitles_off,
        }
    }

    fn record_navigation(&mut self) {
        self.popup = None;
        self.detail.actions_open = false;
        self.detail_preview = None;
        self.navigation_revision = self.navigation_revision.wrapping_add(1);
    }

    pub fn set_status(&mut self, status: UiStatus, cx: &mut Context<Self>) {
        self.model.status = status;
        cx.notify();
    }

    pub fn set_default_player(&mut self, player: PlayerChoice, cx: &mut Context<Self>) {
        self.model.default_player = player;
        cx.notify();
    }

    pub fn set_source_preview(&mut self, source: Option<SourcePreview>, cx: &mut Context<Self>) {
        self.playback_error = None;
        if source.is_none() {
            self.model.manual_torrent = false;
        }
        self.model.source = source;
        cx.notify();
    }

    pub fn set_playback_error(&mut self, message: String, cx: &mut Context<Self>) {
        self.playback_error = Some(message);
        cx.notify();
    }

    /// Set true only if a controller can actually handle Play.
    pub fn set_playback_available(&mut self, available: bool, cx: &mut Context<Self>) {
        self.model.playback_available = available;
        cx.notify();
    }

    /// Set true before starting an asynchronous launch, not just after it.
    /// Keeps duplicate Play and source replacement disabled until stopped.
    pub fn set_playback_active(&mut self, active: bool, cx: &mut Context<Self>) {
        self.model.playback_active = active;
        if !active {
            self.model.session_stopping = false;
        }
        if !self.model.session_visible() {
            self.session_details = false;
        }
        cx.notify();
    }

    pub fn set_next_episode(&mut self, episode: Option<NextEpisode>, cx: &mut Context<Self>) {
        self.model.next_episode = episode;
        cx.notify();
    }

    pub fn can_play_next_episode(&self, id: &str) -> bool {
        self.model.can_play_next_episode(id)
    }

    pub fn begin_session_preparation(
        &mut self,
        message: &str,
        release: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        let torrent = if let Some(index) = release {
            self.model
                .sources
                .iter()
                .find(|row| row.index == index && row.kind.is_torrent())
                .map(|row| TorrentTransferView {
                    indexed_seeds: row.seeds,
                    ..TorrentTransferView::default()
                })
        } else {
            self.model
                .source
                .as_ref()
                .filter(|source| source.kind.is_torrent())
                .map(|_| TorrentTransferView::default())
        };
        self.set_transfer(
            Some(TransferView {
                stage: message.into(),
                viewing: true,
                torrent,
                ..TransferView::default()
            }),
            cx,
        );
        self.set_preparing(true, cx);
        self.close_source_after_launch(cx);
    }

    pub fn set_session_stopping(&mut self, cx: &mut Context<Self>) {
        self.model.session_stopping = true;
        cx.notify();
    }

    pub fn is_session_stopping(&self) -> bool {
        self.model.session_stopping
    }

    pub fn set_preparing(&mut self, preparing: bool, cx: &mut Context<Self>) {
        if preparing {
            self.playback_error = None;
        }
        self.model.preparing = preparing;
        cx.notify();
    }

    pub fn is_preparing(&self) -> bool {
        self.model.preparing
    }

    /// Acknowledge the explicit movie-watch intent. The UI sets this before
    /// emitting `WatchMovie`, without opening Sources or blocking navigation.
    /// Clear it on failure/cancellation, before showing fallback Sources, or
    /// when handing off to normal playback (`set_playback_active`/`set_preparing`).
    /// Discovery snapshots alone do not complete an explicit watch.
    pub fn set_movie_watch_pending(&mut self, pending: bool, cx: &mut Context<Self>) {
        self.model.movie_watch_pending = pending;
        cx.notify();
    }

    pub fn set_browse_catalog(
        &mut self,
        movies: Vec<MediaCard>,
        shows: Vec<MediaCard>,
        cx: &mut Context<Self>,
    ) {
        self.model.movies = movies;
        self.model.shows = shows;
        cx.notify();
    }

    pub fn set_browse_state(&mut self, state: SectionState, cx: &mut Context<Self>) {
        self.model.browse_state = state;
        cx.notify();
    }

    pub fn set_section_state(
        &mut self,
        section: Section,
        state: SectionState,
        cx: &mut Context<Self>,
    ) {
        if section == Section::Sources && !matches!(state, SectionState::Loading(_)) {
            self.model.source_discovery_starting = false;
        }
        self.model.states[section.index()] = state;
        cx.notify();
    }

    pub fn show_section(&mut self, section: Section, cx: &mut Context<Self>) {
        if section == Section::Watchlist && !self.model.trakt_connected {
            return;
        }
        if (section == Section::Search || catalog_kind(section).is_some())
            && !self.catalog_enabled()
        {
            return;
        }
        self.recommendations_expanded = false;
        self.dismiss_download_dialog(cx);
        self.download_removal = None;
        if section == Section::Sources {
            self.run_command(&Command::OpenSource, cx);
            return;
        }
        self.close_quick_search(cx);
        if self.page() == Section::Search && section != Section::Search {
            self.leave_search_page(cx);
        }
        if self.model.section == section {
            if self.detail_open {
                self.cancel_detail_sources(cx);
            }
            // Even before the details reply, navigating to the same section
            // invalidates the pending card's permission to prefetch.
            self.record_navigation();
        }
        self.modal_from = None;
        self.change_section(section, cx);
        self.detail_open = false;
        if section == Section::Search {
            self.show_search_page(cx);
        }
        if section == Section::Transfers {
            cx.emit(UiEvent::Download(DownloadAction::Refresh));
        }
    }

    fn change_section(&mut self, section: Section, cx: &mut Context<Self>) {
        // Also invalidate completed discovery: queued provider events may still arrive.
        if let Some(event) = self.source_exit_event(section) {
            self.model.movie_watch_pending = false;
            // Invalidate the controller's selected offer and any in-flight login.
            cx.emit(event);
        }
        self.record_section_change(section);
        cx.notify();
    }

    fn record_section_change(&mut self, section: Section) {
        if self.model.section != section {
            self.record_navigation();
            self.model.section = section;
        }
    }

    fn source_exit_event(&self, next: Section) -> Option<UiEvent> {
        if next == self.model.section
            || self.model.preparing
            || self.model.playback_active && !self.browsing_during_playback()
        {
            None
        } else if self.model.movie_watch_pending
            || (next != Section::Sources && self.source_work_active())
        {
            Some(UiEvent::Cancel(Section::Sources))
        } else if self.detail_open && next != Section::Sources {
            Some(UiEvent::CancelMoviePrefetch)
        } else {
            None
        }
    }

    fn source_work_active(&self) -> bool {
        self.model.movie_watch_pending
            || self.model.source_discovery_starting
            || self
                .model
                .source_discovery
                .as_ref()
                .is_some_and(|value| value.pending > 0)
            || (!self.model.discovering()
                && matches!(
                    self.model.states[Section::Sources.index()],
                    SectionState::Loading(_)
                ))
    }

    fn cancel_detail_sources(&mut self, cx: &mut Context<Self>) {
        if self.model.preparing || self.model.playback_active && !self.browsing_during_playback() {
            return;
        }
        if self.source_work_active() || self.model.discovering() {
            self.model.movie_watch_pending = false;
            cx.emit(UiEvent::Cancel(Section::Sources));
        } else if self.detail_open {
            cx.emit(UiEvent::CancelMoviePrefetch);
        }
    }

    fn show_overlay(&mut self, section: Section, cx: &mut Context<Self>) {
        self.dismiss_quick_search(cx);
        self.dismiss_download_dialog(cx);
        self.download_removal = None;
        if self.opens_overlay(section) {
            self.modal_from = Some(self.page());
            if self.model.section == section {
                self.record_navigation();
            }
            self.change_section(section, cx);
        }
    }

    fn opens_overlay(&self, section: Section) -> bool {
        self.model.section != section || (self.detail_open && self.modal_from.is_none())
    }

    fn page(&self) -> Section {
        self.modal_from.unwrap_or(self.model.section)
    }

    /// Hand control back to explicit source selection (including watch fallback).
    /// The controller must also clear its automatic watch intent before calling.
    pub fn show_source_overlay(&mut self, cx: &mut Context<Self>) {
        self.model.movie_watch_pending = false;
        self.source_dialog.show_picker();
        self.show_overlay(Section::Sources, cx);
        cx.notify();
    }

    pub fn show_next_episode_sources(&mut self, cx: &mut Context<Self>) {
        self.show_source_overlay(cx);
    }

    fn close_source_after_launch(&mut self, cx: &mut Context<Self>) {
        if self.model.section == Section::Sources
            && let Some(section) = self.modal_from.take()
        {
            self.record_section_change(section);
            cx.notify();
        }
    }

    fn dismiss_overlay(&mut self, cx: &mut Context<Self>) {
        if self.close_quick_search(cx) {
            return;
        }
        if let Some(section) = self.modal_from.take() {
            if self.keep_sources_on_dismiss() {
                // Closing the table is not leaving the movie. Keep its finished
                // lookup for Watch, but never leave a pending watch/login running.
                self.record_section_change(section);
                cx.notify();
                return;
            }
            self.change_section(section, cx);
        }
    }

    fn keep_sources_on_dismiss(&self) -> bool {
        self.model.section == Section::Sources
            && !self.source_work_active()
            && !self.model.preparing
    }

    pub fn set_media_detail(&mut self, media: Option<MediaCard>, cx: &mut Context<Self>) {
        let changed = self.model.media.as_ref().map(|media| &media.id)
            != media.as_ref().map(|media| &media.id);
        if changed {
            self.dismiss_download_dialog(cx);
            self.detail_open = media.is_some() && self.page() == self.detail_from;
            self.model.selected_episode = None;
            self.detail = detail::DetailState::default();
            self.model.related.clear();
            self.model.cast.clear();
            self.source_dialog.reset();
            self.source_dialog.player = Default::default();
        }
        self.model.media = media;
        self.model.media_favorite = false;
        self.refresh_detail_progress();
        cx.notify();
    }

    pub fn has_detail_preview(&self) -> bool {
        self.detail_preview.is_some()
    }

    pub fn loading_detail(&self, navigation: u64) -> Option<&str> {
        self.detail_preview.as_ref().and_then(|preview| {
            (self.navigation_revision == navigation && preview.error.is_none())
                .then_some(preview.id.as_str())
        })
    }

    pub fn set_detail_error(&mut self, message: impl Into<String>, cx: &mut Context<Self>) {
        if let Some(preview) = &mut self.detail_preview {
            preview.error = Some(message.into());
            cx.notify();
        }
    }

    pub fn finish_detail(&mut self, media: MediaCard, cx: &mut Context<Self>) {
        let action = self
            .detail_preview
            .take()
            .filter(|preview| preview.id == media.id && preview.error.is_none())
            .and_then(|preview| preview.action);
        self.set_media_detail(Some(media), cx);
        self.detail_open = true;
        if let Some(action) = action {
            // The desktop selects the preferred episode after installing the details.
            let view = cx.weak_entity();
            let revision = self.navigation_revision;
            cx.defer(move |cx| {
                let _ = view.update(cx, |this, cx| {
                    if this.navigation_revision != revision || !this.detail_visible() {
                        return;
                    }
                    let command = match action {
                        detail::CardAction::Watch => this
                            .model
                            .media
                            .as_ref()
                            .and_then(|m| this.primary_watch(m)),
                        detail::CardAction::Download => Some(Command::DownloadDialog(
                            download_source_dialog::DownloadDialogCommand::Open,
                        )),
                    };
                    if let Some(command) = command {
                        this.run_command(&command, cx);
                    }
                });
            });
        }
    }

    pub fn set_media_favorite(&mut self, favorite: bool, cx: &mut Context<Self>) {
        self.model.media_favorite = favorite;
        cx.notify();
    }

    pub fn set_catalog_episode(&mut self, episode: Option<(u16, u16)>, cx: &mut Context<Self>) {
        self.model.selected_episode = episode;
        if let Some(episode) = episode {
            self.detail.selected_season = Some(episode.0);
        }
        self.refresh_detail_progress();
        cx.notify();
    }

    pub fn set_aired(&mut self, id: String, keys: Option<Vec<(u16, u16)>>, cx: &mut Context<Self>) {
        self.model.airing_id = id;
        self.model.aired = keys.map(|v| v.into_iter().collect());
        cx.notify();
    }

    fn has_aired(&self, id: &str, key: (u16, u16)) -> bool {
        self.model.airing_id != id
            || self
                .model
                .aired
                .as_ref()
                .is_none_or(|keys| keys.contains(&key))
    }

    pub fn remember_selected_episode(&mut self) {
        if let (Some(media), Some(episode)) = (&self.model.media, self.model.selected_episode) {
            self.remembered_episodes.insert(media.id.clone(), episode);
        }
    }

    /// Prefer an explicit previous selection, then measured history, then a
    /// regular episode. Specials never become the implicit default.
    pub fn preferred_episode(&self) -> Option<(u16, u16)> {
        let media = self.model.media.as_ref()?;
        let valid = |key: (u16, u16)| {
            self.has_aired(&media.id, key)
                && media
                    .episodes
                    .iter()
                    .any(|row| (row.season, row.number) == key)
        };
        let regular = || {
            media
                .episodes
                .iter()
                .filter(|row| row.season > 0 && self.has_aired(&media.id, (row.season, row.number)))
                .map(|row| (row.season, row.number))
        };
        if let Some(key) = self
            .model
            .resume
            .iter()
            .filter(|row| {
                row.media_id == media.id
                    && matches!(row.action, model::ResumeAction::Continue { .. })
            })
            .filter_map(|row| row.episode)
            .find(|key| key.0 > 0 && valid(*key))
        {
            return Some(key);
        }
        if let Some((_, s, e)) = self.model.upcoming.iter().find(|(m, s, e)| {
            m.id == media.id && valid((*s, *e)) && !self.watched(&m.id, Some((*s, *e)))
        }) {
            return Some((*s, *e));
        }
        let next = |key| {
            regular()
                .filter(|candidate| *candidate != key && !self.watched(&media.id, Some(*candidate)))
                .min_by_key(|candidate| (*candidate < key, *candidate))
        };
        if let Some(key) = self
            .remembered_episodes
            .get(&media.id)
            .copied()
            .filter(|key| valid(*key))
        {
            if key.0 > 0
                && (self.watched(&media.id, Some(key))
                    || self.model.library.iter().any(|row| {
                        row.media_id == media.id && row.episode == Some(key) && row.completed
                    }))
            {
                return next(key).or(Some(key));
            }
            return Some(key);
        }
        let last = self
            .model
            .library
            .iter()
            .filter(|row| row.media_id == media.id && (row.can_resume() || row.completed))
            .filter(|row| row.episode.is_some_and(|key| key.0 > 0 && valid(key)))
            .max_by_key(|row| row.opened_at);
        if let Some(row) = last
            && let Some(key) = row.episode
        {
            if row.can_resume() {
                return Some(key);
            }
            return next(key).or(Some(key));
        }
        regular()
            .filter(|key| !self.watched(&media.id, Some(*key)))
            .min()
            .or_else(|| regular().min())
    }

    fn refresh_detail_progress(&mut self) {
        let Some(media) = &self.model.media else {
            return;
        };
        let progress = |row: &LibraryRow| PlaybackProgress {
            position: row.position,
            duration: row.duration,
            completed: row.completed,
        };
        self.detail.progress = self
            .model
            .library
            .iter()
            .find(|row| row.media_id == media.id && row.episode == self.model.selected_episode)
            .map(progress);
        self.detail.episode_progress = self
            .model
            .library
            .iter()
            .filter_map(|row| {
                let (season, number) = row.episode?;
                (row.media_id == media.id).then(|| EpisodeProgress {
                    season,
                    number,
                    progress: progress(row),
                })
            })
            .collect();
    }

    pub fn set_sources(&mut self, rows: Vec<SourceRow>, cx: &mut Context<Self>) {
        self.model.sources = rows;
        cx.notify();
    }

    pub fn set_source_recommendation(&mut self, index: Option<usize>, cx: &mut Context<Self>) {
        for row in &mut self.model.sources {
            row.recommended = Some(row.index) == index && !row.possible_match;
        }
        cx.notify();
    }

    /// Updates display state only; never opens Sources or changes navigation.
    pub fn set_source_discovery(
        &mut self,
        discovery: Option<SourceDiscovery>,
        cx: &mut Context<Self>,
    ) {
        self.model.source_discovery_starting = false;
        self.model.source_discovery = discovery;
        cx.notify();
    }

    /// Initial discovery before the controller knows how many providers will run.
    /// Unlike preparation, this keeps manual source actions and arrived rows usable.
    pub fn begin_source_discovery(&mut self, cx: &mut Context<Self>) {
        self.source_dialog.reset();
        self.model.status = UiStatus::info(crate::UiText::localized(
            "Поиск раздач…",
            "Finding releases…",
        ));
        self.model.source_discovery = None;
        self.model.source_discovery_starting = true;
        cx.notify();
    }

    pub fn set_torrent_files(&mut self, rows: Vec<TorrentFileRow>, cx: &mut Context<Self>) {
        if !rows.is_empty() {
            self.source_dialog.reset();
        }
        self.model.files = rows;
        self.model.selected_file = None;
        cx.notify();
    }

    pub fn set_extras(
        &mut self,
        id: &str,
        related: Vec<MediaCard>,
        cast: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        if self.model.media.as_ref().is_some_and(|m| m.id == id) {
            self.model.related = related;
            self.model.cast = cast;
            cx.notify();
        }
    }
    pub fn set_marks(
        &mut self,
        ratings: std::collections::HashMap<String, u8>,
        dismissed: std::collections::HashSet<String>,
        watched: std::collections::HashMap<String, std::collections::HashSet<Option<(u16, u16)>>>,
        list: Vec<MediaCard>,
        cx: &mut Context<Self>,
    ) {
        self.model.ratings = ratings;
        self.model.dismissed = dismissed;
        self.model.watched = watched;
        if self.detail_open
            && !self.model.playback_active
            && let Some(media) = &self.model.media
            && let Some(key) = self.model.selected_episode
            && self.watched(&media.id, Some(key))
            && let Some((season, number)) = self.preferred_episode()
            && (season, number) != key
            && !self.watched(&media.id, Some((season, number)))
        {
            cx.emit(UiEvent::SelectEpisode { season, number });
        }
        self.check_popup();
        self.model.watchlist = list;
        cx.notify();
    }
    pub fn set_personal(
        &mut self,
        trakt_connected: bool,
        recommendations: Vec<MediaCard>,
        upcoming: Vec<(MediaCard, u16, u16)>,
        cx: &mut Context<Self>,
    ) {
        if recommendations.is_empty() {
            self.recommendation_kind = None;
            self.recommendations_expanded = false;
        }
        if self.model.trakt_connected != trakt_connected && self.card_dialog_open() {
            self.popup = None;
        }
        self.model.trakt_connected = trakt_connected;
        if !trakt_connected {
            self.library_scroll[2] = None;
            if self.modal_from == Some(Section::Watchlist) {
                self.modal_from = Some(Section::Library);
            }
            if self.detail_from == Section::Watchlist {
                self.detail_from = Section::Library;
            }
            if self.model.section == Section::Watchlist {
                self.change_section(Section::Library, cx);
            }
        }
        self.model.recommendations = recommendations;
        self.check_popup();
        self.model.upcoming = upcoming;
        cx.notify();
    }
    fn watched(&self, id: &str, episode: Option<(u16, u16)>) -> bool {
        self.model
            .watched
            .get(id)
            .is_some_and(|set| set.contains(&episode))
    }
    pub fn set_history(
        &mut self,
        page: u32,
        more: bool,
        rows: Vec<LibraryRow>,
        cx: &mut Context<Self>,
    ) {
        if self.model.history_page != page {
            self.library_scroll[1] = None;
        }
        self.model.history_page = page;
        self.model.history_more = more;
        self.model.history = rows;
        cx.notify();
    }

    pub fn set_library(&mut self, rows: Vec<LibraryRow>, cx: &mut Context<Self>) {
        self.model.library = rows;
        self.refresh_detail_progress();
        cx.notify();
    }

    pub fn set_manual_torrent(&mut self, manual_torrent: bool, cx: &mut Context<Self>) {
        self.model.manual_torrent = manual_torrent;
        cx.notify();
    }

    pub fn set_collection(&mut self, rows: Vec<LibraryRow>, cx: &mut Context<Self>) {
        self.model.collection = rows;
        cx.notify();
    }

    pub fn set_resume_items(&mut self, rows: Vec<ResumeRow>, cx: &mut Context<Self>) {
        let mut focus = std::mem::take(&mut self.resume_focus);
        for row in &rows {
            let handle = focus
                .remove(&row.media_id)
                .unwrap_or_else(|| cx.focus_handle().tab_stop(true));
            self.resume_focus.insert(row.media_id.clone(), handle);
        }
        if self
            .model
            .resume_undo
            .as_ref()
            .is_some_and(|(id, _)| rows.iter().any(|row| row.media_id == *id))
        {
            self.model.resume_undo = None;
        }
        self.model.resume = rows;
        cx.notify();
    }

    pub fn set_hidden_titles(
        &mut self,
        hidden: std::collections::HashSet<String>,
        cx: &mut Context<Self>,
    ) {
        if self
            .model
            .resume_undo
            .as_ref()
            .is_some_and(|(id, _)| !hidden.contains(id))
        {
            self.model.resume_undo = None;
        }
        self.model.hidden_titles = hidden;
        self.check_popup();
        cx.notify();
    }

    pub fn set_resume_hidden(&mut self, media_id: String, hidden: bool, cx: &mut Context<Self>) {
        if hidden {
            if let Some(title) = self
                .model
                .resume
                .iter()
                .find(|row| row.media_id == media_id)
                .map(|row| row.title.as_str())
                .or_else(|| self.model.media_title(&media_id))
                .or_else(|| {
                    self.catalogs
                        .media(&media_id)
                        .or_else(|| self.search.media(&media_id))
                        .map(|m| m.title.as_str())
                })
            {
                self.model.resume_undo = Some((media_id, title.to_owned()));
                self.resume_undo_focus
                    .get_or_insert_with(|| cx.focus_handle().tab_stop(true));
                self.focus_resume_undo = true;
            }
        } else if self
            .model
            .resume_undo
            .as_ref()
            .is_some_and(|(id, _)| *id == media_id)
        {
            self.model.resume_undo = None;
        }
        cx.notify();
    }

    pub fn set_transfer(&mut self, transfer: Option<TransferView>, cx: &mut Context<Self>) {
        self.model.transfer = transfer;
        if !self.model.session_visible() {
            self.session_details = false;
        }
        cx.notify();
    }

    pub fn has_active_export(&self) -> bool {
        self.model.export_active()
    }

    fn catalog_enabled(&self) -> bool {
        self.catalog_available
            && self
                .settings
                .as_ref()
                .is_some_and(|settings| settings.catalog_enabled)
    }

    pub fn set_settings(
        &mut self,
        catalog_available: bool,
        settings: SettingsValues,
        cx: &mut Context<Self>,
    ) {
        if self.language != settings.language {
            self.language = settings.language;
            if let Some(inputs) = &self.inputs {
                inputs.set_language(self.language, cx);
            }
            self.source_dialog.set_language(self.language, cx);
        }
        let catalog_changed = self.catalog_available != catalog_available
            || self.settings.as_ref().is_none_or(|old| {
                old.catalog_enabled != settings.catalog_enabled || old.proxy != settings.proxy
            });
        self.catalog_available = catalog_available;
        self.set_default_player(
            match settings.player {
                SettingsPlayer::Auto => PlayerChoice::Auto,
                SettingsPlayer::Mpv => PlayerChoice::Mpv,
                SettingsPlayer::Kadr => PlayerChoice::Kadr,
                SettingsPlayer::Vlc => PlayerChoice::Vlc,
            },
            cx,
        );
        self.settings = Some(settings);
        if catalog_changed {
            if self
                .detail_preview
                .as_ref()
                .is_some_and(|preview| !preview.downloaded)
            {
                self.set_detail_error(
                    if self.catalog_enabled() {
                        self.language().text(
                            "Настройки каталога изменились. Повторите запрос.",
                            "Catalog settings have changed. Try again.",
                        )
                    } else {
                        self.language().text(
                            "Сетевой каталог отключён или недоступен.",
                            "The online catalog is disabled or unavailable.",
                        )
                    },
                    cx,
                );
            }
            self.catalogs.reset();
            self.model.movies.clear();
            self.model.shows.clear();
            self.search_settings_changed(cx);
            self.model.browse_state = if !catalog_available {
                SectionState::Unavailable(CATALOG_UNAVAILABLE)
            } else if self.catalog_enabled() {
                SectionState::Empty(CATALOG_NOT_LOADED)
            } else {
                SectionState::Unavailable(UiText::localized(
                    "Сетевой каталог отключён.",
                    "The online catalog is disabled.",
                ))
            };
            if !self.catalog_enabled() {
                if self.page() == Section::Search || catalog_kind(self.page()).is_some() {
                    if self.modal_from.is_some() {
                        self.modal_from = Some(Section::Home);
                        self.detail_from = Section::Home;
                    } else {
                        self.show_section(Section::Home, cx);
                    }
                }
            } else if let Some(kind) = catalog_kind(self.page()) {
                if let Some(request) = self.catalogs.ensure(kind) {
                    cx.emit(UiEvent::CatalogPage(request));
                }
                cx.emit(UiEvent::CatalogGenres(kind));
            }
        }
        cx.notify();
    }

    fn accepts(&self, event: &UiEvent) -> bool {
        match event {
            UiEvent::Browse => self.catalog_enabled() && self.model.accepts(event),
            UiEvent::OpenMedia(id) => self.model.can_open_media(id, || {
                self.search.media(id).is_some() || self.catalogs.contains(id)
            }),
            _ => self.model.accepts(event),
        }
    }

    fn run_command(&mut self, command: &Command, cx: &mut Context<Self>) {
        match command {
            Command::OpenRelease => cx.defer(|cx| cx.dispatch_action(&OpenRelease)),
            Command::DismissRelease => {
                self.available_release = None;
                cx.notify();
            }
            Command::Popup(menu) => {
                self.detail.actions_open = false;
                self.popup = if self.popup == *menu {
                    None
                } else {
                    menu.clone()
                };
                cx.notify();
            }
            Command::RecommendationKind(kind) => {
                self.recommendation_kind = *kind;
                cx.notify();
            }
            Command::ToggleRecommendations => {
                self.recommendations_expanded = !self.recommendations_expanded;
                cx.notify();
            }
            Command::HomeSearch => self.submit_home_search(cx),
            Command::OpenSearch => self.search_shortcut(cx),
            Command::Navigate(section) => {
                self.show_section(*section, cx);
                if self.catalog_enabled()
                    && let Some(kind) = catalog_kind(*section)
                {
                    if let Some(request) = self.catalogs.ensure(kind) {
                        cx.emit(UiEvent::CatalogPage(request));
                    }
                    cx.emit(UiEvent::CatalogGenres(kind));
                }
            }
            Command::OpenSource => {
                self.run_source_dialog_command(&source_dialog::SourceDialogCommand::OpenImport, cx)
            }
            Command::ToggleSidebar => {
                cx.emit(UiEvent::SetSidebarCollapsed(!self.sidebar_collapsed))
            }
            Command::CloseOverlay => {
                if self.card_dialog_open() {
                    self.popup = None;
                    cx.notify();
                    return;
                }
                if self.dismiss_playback_picker(cx) || self.dismiss_quick_search(cx) {
                    return;
                }
                if self.dismiss_download_dialog(cx) {
                    return;
                }
                if self.download_removal.take().is_some() {
                    cx.notify();
                } else {
                    self.source_dialog.player = Default::default();
                    self.record_navigation();
                    self.dismiss_overlay(cx);
                }
            }
            Command::ToggleDownloadSeason(key) => {
                if !self.collapsed_download_seasons.remove(key) {
                    self.collapsed_download_seasons.insert(key.clone());
                }
                cx.notify();
            }
            Command::AskRemoveDownload(target) => {
                self.download_removal = self
                    .model
                    .downloads
                    .as_ref()
                    .and_then(|view| downloads::DownloadRemoval::new(view, target.clone()));
                cx.notify();
            }
            Command::ConfirmRemoveDownload => {
                if self.download_removal.as_ref().is_some_and(|removal| {
                    self.model
                        .downloads
                        .as_ref()
                        .is_some_and(|view| removal.matches(view))
                }) && let Some(removal) = self.download_removal.take()
                {
                    cx.emit(UiEvent::Download(DownloadAction::Remove(removal.target)));
                    cx.notify();
                }
            }
            Command::ToggleSessionDetails => {
                self.session_details = self.model.session_visible() && !self.session_details;
                cx.notify();
            }
            Command::Catalog(kind, action) => {
                if self.catalog_enabled()
                    && let Some(request) = self.catalogs.dispatch(*kind, action.clone())
                {
                    cx.emit(UiEvent::CatalogPage(request));
                }
                cx.notify();
            }
            Command::SourceDialog(command) => self.run_source_dialog_command(command, cx),
            Command::DownloadDialog(command) => {
                self.detail.actions_open = false;
                self.run_download_dialog_command(command, cx);
            }
            Command::CardAction(action) => {
                let Some(Popup::Card(media, ..)) = &self.popup else {
                    return;
                };
                let open = UiEvent::OpenMedia(media.id.clone());
                if self.accepts(&open) {
                    self.run_command(&Command::Emit(open), cx);
                    if let Some(preview) = &mut self.detail_preview {
                        preview.action = Some(*action);
                    }
                }
            }
            Command::WatchDetail | Command::WatchDetailFromStart => {
                self.detail.actions_open = false;
                cx.notify();
                if let Some(media) = &self.model.media {
                    let event =
                        self.detail_watch_event(media, matches!(command, Command::WatchDetail));
                    if matches!(event, UiEvent::Download(_)) && self.accepts(&event) {
                        self.cancel_detail_sources(cx);
                    }
                    self.run_command(&Command::Emit(event), cx);
                }
            }
            Command::ToggleDetailActions => {
                self.popup = None;
                self.detail.actions_open = !self.detail.actions_open;
                cx.notify();
            }
            Command::PlaybackPicker(command) => self.run_picker_command(*command, cx),
            Command::SetDetailPlayer(player) => {
                self.detail.player_override = *player;
                cx.notify();
            }
            Command::TogglePlaybackOptions => {
                self.detail.actions_open = false;
                self.detail.options_open = !self.detail.options_open;
                cx.notify();
            }
            Command::SetDetailResolution(value) => {
                self.detail.preferred_resolution = value.clone();
                cx.notify();
            }
            Command::SetDetailLanguage(value) => {
                self.detail.preferred_language = value.clone();
                cx.notify();
            }
            Command::SetDetailSubtitlesOff(off) => {
                self.detail.subtitles_off = *off;
                cx.notify();
            }
            Command::SelectDetailSeason(season) => {
                self.detail.season_menu = false;
                if let Some(number) = self.model.media.as_ref().and_then(|media| {
                    media
                        .episodes
                        .iter()
                        .filter(|episode| episode.season == *season)
                        .map(|episode| episode.number)
                        .min()
                }) {
                    self.detail.selected_season = Some(*season);
                    if self.model.selected_episode.map(|key| key.0) != Some(*season) {
                        self.run_command(
                            &Command::Emit(UiEvent::SelectEpisode {
                                season: *season,
                                number,
                            }),
                            cx,
                        );
                    }
                    cx.notify();
                }
            }
            Command::ToggleDetailSeasons => {
                self.detail.season_menu = !self.detail.season_menu;
                cx.notify();
            }
            Command::SourceQuality(quality) => {
                self.source_quality = *quality;
                cx.notify();
            }
            Command::ToggleSourceOrder => {
                self.source_order_seeds = !self.source_order_seeds;
                cx.notify();
            }
            Command::ConfirmRemoval => {
                if let Some(Popup::Confirm(event)) = self.popup.take() {
                    if self.accepts(&event) {
                        cx.emit(*event);
                    }
                    cx.notify();
                }
            }
            Command::Emit(
                event @ (UiEvent::Mark {
                    episodes: Some(_),
                    value: false,
                    ..
                }
                | UiEvent::CardMark {
                    watchlist: false,
                    value: false,
                    ..
                }
                | UiEvent::DeletePlay(..)),
            ) => {
                self.popup = Some(Popup::Confirm(Box::new(event.clone())));
                cx.notify();
            }
            Command::Emit(event) if self.accepts(event) => {
                if self.popup.is_some() {
                    cx.notify();
                }
                self.popup = None;
                match event {
                    UiEvent::ToggleFavorite => {
                        self.detail.actions_open = false;
                        cx.notify();
                    }
                    UiEvent::WatchMovie
                    | UiEvent::WatchDetail { .. }
                    | UiEvent::ChoosePlaybackRelease
                    | UiEvent::FindSources => {
                        self.detail.actions_open = false;
                        self.model.movie_watch_pending =
                            matches!(event, UiEvent::WatchMovie | UiEvent::WatchDetail { .. });
                        if self.model.sources.is_empty() {
                            self.source_quality = SourceQuality::All;
                            self.source_order_seeds = false;
                        }
                        cx.notify();
                    }
                    UiEvent::Cancel(Section::Sources) => {
                        self.model.movie_watch_pending = false;
                        cx.notify();
                    }
                    UiEvent::OpenMedia(_)
                    | UiEvent::OpenDownloadedMedia(_)
                    | UiEvent::OpenLibrary(_)
                    | UiEvent::OpenCollection(_)
                    | UiEvent::ResumeLibrary(_)
                    | UiEvent::OpenNextEpisode(_) => {
                        self.dismiss_download_dialog(cx);
                        let preview = match event {
                            UiEvent::OpenMedia(id) => self
                                .search
                                .media(id)
                                .map(|media| media.title.as_str())
                                .or_else(|| self.model.media_title(id))
                                .or_else(|| {
                                    self.catalogs.media(id).map(|media| media.title.as_str())
                                })
                                .map(|title| (id, title)),
                            UiEvent::OpenDownloadedMedia(id) => self
                                .download_title(id)
                                .map(|title| (&title.media.id, title.media.title.as_str())),
                            _ => None,
                        }
                        .map(|(id, title)| detail::DetailPreview {
                            action: None,
                            id: id.clone(),
                            title: title.to_owned(),
                            error: None,
                            downloaded: matches!(event, UiEvent::OpenDownloadedMedia(_)),
                        });
                        // Opening another card can keep the same section.
                        if self.model.section != Section::Sources || self.detail_open {
                            self.cancel_detail_sources(cx);
                        }
                        self.record_navigation();
                        self.detail_from =
                            if self.search.quick_open && matches!(event, UiEvent::OpenMedia(_)) {
                                self.promote_quick_search(cx);
                                Section::Search
                            } else {
                                self.close_quick_search(cx);
                                self.page()
                            };
                        self.modal_from = None;
                        self.detail_open = false;
                        self.model.media = None;
                        self.change_section(self.detail_from, cx);
                        self.detail_preview = preview;
                    }
                    UiEvent::Retry(Section::Transfers) => {
                        cx.emit(UiEvent::Download(DownloadAction::Refresh));
                        return;
                    }
                    UiEvent::SelectEpisode { season, number } => {
                        self.model.movie_watch_pending = false;
                        self.set_catalog_episode(Some((*season, *number)), cx);
                        self.remember_selected_episode();
                    }
                    // A retry can re-open the file without erasing manual episode edits.
                    UiEvent::ChooseTorrentFile(index)
                        if self.model.selected_file != Some(*index) =>
                    {
                        self.model.selected_file = Some(*index);
                        if let Some(file) =
                            self.model.files.iter().find(|file| file.index == *index)
                            && let Some(inputs) = &self.inputs
                        {
                            inputs.season.update(cx, |input, cx| {
                                input.set_value(
                                    file.season.map(|n| n.to_string()).unwrap_or_default(),
                                    cx,
                                )
                            });
                            inputs.episode.update(cx, |input, cx| {
                                input.set_value(
                                    file.episode.map(|n| n.to_string()).unwrap_or_default(),
                                    cx,
                                )
                            });
                        }
                        cx.notify();
                    }
                    _ => {}
                }
                cx.emit(event.clone());
            }
            Command::Emit(_) => {}
            Command::Search => self.submit_search(cx),
            Command::RetrySearch => self.retry_search(cx),
            Command::AssignEpisode => self.submit_episode(cx),
            Command::ScrollResume(direction) => {
                let mut offset = self.resume_scroll.offset();
                let width = self.resume_scroll.bounds().size.width;
                let step = (width - px(100.)).max(px(100.));
                offset.x = (offset.x - step * f32::from(*direction))
                    .clamp(-self.resume_scroll.max_offset().width, px(0.));
                self.resume_scroll.set_offset(offset);
                cx.notify();
            }
            Command::BackToResults => {
                self.dismiss_download_dialog(cx);
                self.cancel_detail_sources(cx);
                self.record_navigation();
                self.detail_open = false;
                cx.notify();
            }
            Command::RetryDetail => {
                if self
                    .detail_preview
                    .as_ref()
                    .is_some_and(|preview| self.can_retry_detail(preview))
                    && let Some(mut preview) = self
                        .detail_preview
                        .take_if(|preview| preview.error.is_some())
                {
                    self.record_navigation();
                    preview.error = None;
                    cx.emit(preview.open_event());
                    self.detail_preview = Some(preview);
                    cx.notify();
                }
            }
        }
    }

    fn can_retry_detail(&self, preview: &detail::DetailPreview) -> bool {
        self.model.can_open_resume()
            && (!preview.downloaded || self.download_title(&preview.id).is_some())
    }

    fn button(
        &self,
        id: impl Into<ElementId>,
        label: impl Into<String>,
        command: Command,
        primary: bool,
        enabled: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let palette = self.palette;
        self.labeled_action(id, label, command, enabled, cx)
            .bg(rgb(if primary {
                palette.primary
            } else {
                palette.elevated
            }))
            .text_color(rgb(if primary {
                palette.primary_text
            } else {
                palette.text
            }))
            .when(enabled, |button| {
                button.hover(move |style| {
                    style.bg(rgb(if primary {
                        palette.primary_hover
                    } else {
                        palette.hover
                    }))
                })
            })
            .when(primary && enabled && self.keyboard_focus, |button| {
                button.focus(move |style| style.border_color(rgb(palette.primary_text)))
            })
    }

    fn choice(
        &self,
        id: impl Into<ElementId>,
        label: impl Into<String>,
        command: Command,
        selected: bool,
        enabled: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let palette = self.palette;
        self.labeled_action(id, label, command, enabled, cx)
            .when(selected, |button| button.bg(rgb(palette.selected)))
            .text_color(rgb(if selected {
                palette.accent
            } else {
                palette.muted
            }))
            .when(enabled, |button| {
                button.hover(move |style| {
                    style
                        .bg(rgb(if selected {
                            palette.selected_hover
                        } else {
                            palette.hover
                        }))
                        .text_color(rgb(if selected {
                            palette.accent
                        } else {
                            palette.text
                        }))
                })
            })
    }

    fn labeled_action(
        &self,
        id: impl Into<ElementId>,
        label: impl Into<String>,
        command: Command,
        enabled: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        self.action(id, command, enabled, cx)
            .flex()
            .items_center()
            .justify_center()
            .h(px(38.))
            .px(px(16.))
            .text_size(px(13.))
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .child(label.into())
    }

    fn action(
        &self,
        id: impl Into<ElementId>,
        command: Command,
        enabled: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let palette = self.palette;
        let id = id.into();
        let keyboard_command = command.clone();
        let spatial_command = command.clone();
        div()
            .id(id.clone())
            .rounded(px(5.))
            .border_1()
            .border_color(rgba(0))
            .when(!enabled, |button| button.opacity(0.45))
            .when(enabled, |button| {
                let button = button
                    .tab_index(0)
                    .cursor_pointer()
                    .when(self.keyboard_focus, |button| {
                        button.focus(move |style| style.border_color(rgb(palette.focus)))
                    })
                    .on_click(cx.listener(move |this, event, _, cx| {
                        // GPUI also synthesizes a click on Enter/Space key-up.
                        // Handle those keys below so they take priority over shell shortcuts.
                        if matches!(event, gpui::ClickEvent::Mouse(_)) {
                            set_keyboard_focus(&mut this.keyboard_focus, false, cx);
                            this.run_command(&command, cx);
                        }
                    }))
                    .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space")
                            && !event.is_held
                        {
                            cx.stop_propagation();
                            this.run_command(&keyboard_command, cx);
                        }
                    }));
                let remote = spatial_command.remote_allowed()
                    && !(matches!(
                        spatial_command,
                        Command::DownloadDialog(
                            download_source_dialog::DownloadDialogCommand::Request(
                                _,
                                download_source_dialog::RequestCommand::Confirm(_)
                            )
                        )
                    ) && self.download_would_replace_copy());
                let run = std::rc::Rc::new(
                    move |view: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
                        view.run_command(&spatial_command, cx)
                    },
                );
                let existing_focus = match &id {
                    ElementId::NamedChild(role, media_id) => match role.as_ref() {
                        ElementId::Name(role) if role.as_ref() == "resume-card" => {
                            self.resume_focus.get(media_id.as_ref())
                        }
                        _ => None,
                    },
                    ElementId::Name(name) if name.as_ref() == "resume-undo" => {
                        self.resume_undo_focus.as_ref()
                    }
                    _ => None,
                };
                self.spatial_activation(button, id, existing_focus, remote, run, cx)
            })
    }

    fn state_card(&self, section: Section, cx: &mut Context<Self>) -> Div {
        let palette = self.palette;
        let state = &self.model.states[section.index()];
        let color = match state {
            SectionState::Error(_) => palette.error,
            SectionState::Loading(_) => palette.accent,
            _ => palette.muted,
        };
        tonal_panel(palette)
            .items_start()
            .child(
                div()
                    .text_lg()
                    .text_color(rgb(color))
                    .child(state.heading(self.language())),
            )
            .child(body(palette, state.message(self.language())))
            .when(
                section == Section::Sources && !matches!(state, SectionState::Loading(_)),
                |card| {
                    card.when_some(self.source_search_notice(), |card, (notice, _)| {
                        card.child(body(palette, notice))
                    })
                },
            )
            .when(matches!(state, SectionState::Error(_)), |card| {
                card.child(self.button(
                    "retry-section",
                    self.language().text("Повторить", "Retry"),
                    Command::Emit(UiEvent::Retry(section)),
                    false,
                    true,
                    cx,
                ))
            })
            .when(
                section != Section::Transfers && matches!(state, SectionState::Loading(_)),
                |card| {
                    card.child(self.button(
                        "cancel-section",
                        self.language().text("Отменить", "Cancel"),
                        Command::Emit(UiEvent::Cancel(section)),
                        false,
                        true,
                        cx,
                    ))
                },
            )
    }

    fn visible_sources(&self) -> Vec<&SourceRow> {
        let mut rows: Vec<_> = self
            .model
            .sources
            .iter()
            .filter(|row| self.source_quality.matches(row))
            .collect();
        if self.source_order_seeds {
            rows.sort_by_key(|row| std::cmp::Reverse(row.seeds));
        }
        rows
    }

    fn visible_source_groups(&self) -> Vec<(SourceGroup, Vec<&SourceRow>)> {
        let rows = self.visible_sources();
        SourceGroup::ALL
            .into_iter()
            .filter_map(|group| {
                let sources: Vec<_> = rows
                    .iter()
                    .copied()
                    .filter(|row| SourceGroup::of(row) == group)
                    .collect();
                (!sources.is_empty()).then_some((group, sources))
            })
            .collect()
    }
}

impl Render for KadrView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.palette = Palette::for_window(window, cx);
        let palette = self.palette;
        self.appearance_subscription.get_or_insert_with(|| {
            cx.observe_window_appearance(window, |_, window, _| window.refresh())
        });
        if self.inputs.is_none() {
            self.init_inputs(cx);
            remote_navigation::bind_spatial_keys(cx);
        }
        self.spatial.begin_frame(self.spatial_base());
        self.spatial.set_scope(self.spatial_scope());
        if self.focus.is_none() {
            let focus = cx.focus_handle();
            window.focus(&focus);
            self.search_shortcut_subscription = Some(self.observe_search_shortcut(window, cx));
            self.observe_form_inputs(window, cx);
            self.spatial_focus_subscription = Some(cx.on_focus_lost(window, |view, window, cx| {
                // Auto-hiding player controls can remove the focused button.
                if view.player_expanded() || view.spatial.is_active() {
                    let focus = if view.player_expanded() {
                        view.player_focus.as_ref()
                    } else if view.modal_active() {
                        view.modal_focus.handle()
                    } else {
                        view.focus.as_ref()
                    };
                    if let Some(focus) = focus {
                        window.focus(focus);
                        cx.notify();
                    }
                }
            }));
            self.focus = Some(focus);
        }
        if std::mem::take(&mut self.player_return_to_shell) {
            if std::mem::take(&mut self.player_exit_fullscreen) && window.is_fullscreen() {
                window.toggle_fullscreen();
            }
            if let Some(focus) = &self.focus {
                window.focus(focus);
            }
        }
        let player_expanded = self.player.as_ref().is_some_and(|player| player.expanded);
        if self.player.is_none()
            && let Some((_, image)) = self.player_image.take()
        {
            let _ = window.drop_image(image);
        }
        if player_expanded {
            self.modal_focus.update(false, window, cx);
            let player = self.render_player(window, cx);
            return window_chrome::resize_frame(
                window,
                div()
                    .relative()
                    .size_full()
                    .child(self.spatial.frame(player)),
            );
        }
        self.sync_source_dialog();
        let modal_active = self.modal_active();
        self.modal_focus.update(modal_active, window, cx);
        let viewport = window.viewport_size();
        let width = f32::from(viewport.width);
        let collapsed = self.sidebar_collapsed || navigation::sidebar_is_automatic(width);
        let content_width = (width - navigation::sidebar_width(width, collapsed)).max(1.);
        let section = self.page();
        let detail =
            self.detail_preview.is_some() || self.detail_open && self.model.media.is_some();
        if self.search.focus {
            self.focus_search(window, cx);
        }
        if !modal_active && !detail {
            if self.model.resume_undo.is_none()
                && self
                    .resume_undo_focus
                    .as_ref()
                    .is_some_and(|focus| focus.is_focused(window))
            {
                window.focus(self.focus.as_ref().expect("focus initialized above"));
            }
            if matches!(section, Section::Home | Section::Sources) {
                self.reveal_resume_focus(window);
            }
            if section == Section::Home
                && std::mem::take(&mut self.focus_resume_undo)
                && self.model.resume_undo.is_some()
                && let Some(focus) = &self.resume_undo_focus
            {
                window.focus(focus);
            }
        }
        let content = if detail {
            self.detail_page(content_width, cx)
        } else {
            match section {
                Section::Home | Section::Sources => self.home(content_width, cx),
                Section::Search => self.search_page(content_width, cx),
                Section::Movies | Section::Shows => {
                    self.render_catalog_page(section, content_width, cx)
                }
                Section::Library | Section::Watchlist | Section::History => {
                    self.library(section, content_width, cx)
                }
                Section::Transfers => self.downloads_page(content_width, cx),
            }
        };
        let status_color = match self.model.status.level {
            StatusLevel::Info => palette.muted,
            StatusLevel::Warning => palette.warning,
            StatusLevel::Error => palette.error,
        };

        let mini_player = self.render_mini_player(window, cx);
        let mini_clearance = if mini_player.is_some() {
            self.mini_clearance(width)
        } else {
            0.
        };
        let session_visible = self.model.session_visible();
        let session_details = session_visible && self.session_details && !modal_active;
        let next_episode = self.model.next_episode.as_ref().filter(|episode| {
            !self.model.playback_active || episode.state != NextEpisodeState::Available
        });
        let panel_visible = session_visible || next_episode.is_some();
        let modal_clearance = if panel_visible {
            16. + if session_visible {
                dialogs::SESSION_HEIGHT
            } else {
                0.
            } + if next_episode.is_some() {
                dialogs::NEXT_EPISODE_HEIGHT
            } else {
                0.
            }
        } else {
            0.
        };
        let overlay = self.overlay(
            width,
            window_chrome::content_height(window),
            modal_clearance,
            cx,
        );
        let content = div()
            .id("kadr-shell")
            .track_focus(self.focus.as_ref().expect("focus initialized above"))
            .tab_group()
            .tab_stop(false)
            .capture_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "tab" {
                    view.spatial.clear(window);
                }
                set_keyboard_focus(&mut view.keyboard_focus, true, cx);
            }))
            .capture_any_mouse_down(cx.listener(|view, _, window, cx| {
                view.spatial.clear(window);
                set_keyboard_focus(&mut view.keyboard_focus, false, cx);
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let key = event.keystroke.key.as_str();
                let modal_active = this.modal_active();
                if key == "tab" && modal_active {
                    this.modal_focus
                        .cycle(event.keystroke.modifiers.shift, window, cx);
                } else if key == "escape" {
                    if !event.is_held && !this.navigation_back(window, cx) {
                        return;
                    }
                } else if this.download_removal.is_some() || this.download_dialog.is_some() {
                    if !this.spatial_key(event, window, cx) {
                        return;
                    }
                } else if !modal_active
                    && !this.model.preparing
                    && key == "o"
                    && event.keystroke.modifiers.secondary()
                    && !event.is_held
                {
                    this.run_command(&Command::OpenSource, cx);
                } else if this.search.quick_open
                    && (!this.spatial.is_active() || this.shell_text_focused(window, cx))
                {
                    match key {
                        "up" | "down" => this.move_search_cursor(key == "down", cx),
                        "enter" if !event.is_held => this.submit_quick_search(cx),
                        _ => return,
                    }
                } else if key == "tab" && event.keystroke.modifiers.shift {
                    window.focus_prev();
                } else if key == "tab" {
                    window.focus_next();
                } else if !this.spatial_key(event, window, cx) {
                    return;
                }
                cx.stop_propagation();
            }))
            .relative()
            .size_full()
            .bg(rgb(palette.background))
            .text_color(rgb(palette.text))
            .text_size(px(13.))
            .child(
                div()
                    .size_full()
                    .flex()
                    .child(self.spatial_scroll(self.navigation(width, collapsed, cx)))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .children(self.release_notice(cx))
                            .child({
                                let scroll = div()
                                    .id((
                                        "section-scroll",
                                        section.index() * 2 + usize::from(detail),
                                    ))
                                    .flex_1()
                                    .min_w_0()
                                    .min_h_0()
                                    .child(content);
                                if detail
                                    || !matches!(
                                        section,
                                        Section::Search
                                            | Section::Library
                                            | Section::Watchlist
                                            | Section::History
                                            | Section::Movies
                                            | Section::Shows
                                    )
                                {
                                    self.spatial_scroll(scroll.overflow_y_scroll())
                                        .into_any_element()
                                } else {
                                    scroll.into_any_element()
                                }
                            })
                            .when(
                                self.model.status.level != StatusLevel::Info && overlay.is_none(),
                                |page| {
                                    page.child(
                                        div()
                                            .px(px(22.))
                                            .py(px(7.))
                                            .border_t_1()
                                            .border_color(rgb(palette.border))
                                            .text_size(px(11.))
                                            .text_color(rgb(status_color))
                                            .child(
                                                self.model
                                                    .status
                                                    .message
                                                    .as_str(self.language())
                                                    .to_owned(),
                                            ),
                                    )
                                },
                            ),
                    ),
            )
            .when(self.model.preparing, |root| {
                root.child(div().absolute().inset_0().bg(gpui::rgba(0x08080a18)))
            })
            .when_some(overlay, |root, layer| root.child(layer))
            .when(panel_visible, |root| {
                root.child(
                    self.playback_panel(
                        width - mini_clearance,
                        session_visible,
                        session_details,
                        next_episode,
                        cx,
                    )
                    .right(px(12. + mini_clearance)),
                )
            })
            .when_some(mini_player, |root, mini| root.child(mini));
        window_chrome::frame(
            window,
            palette,
            MAIN_WINDOW_TITLE,
            self.spatial.frame(self.spatial_actions(content, cx)),
            |_, window, cx| {
                window.dispatch_action(Box::new(Quit), cx);
            },
        )
    }
}

fn catalog_kind(section: Section) -> Option<MediaKind> {
    match section {
        Section::Movies => Some(MediaKind::Movie),
        Section::Shows => Some(MediaKind::Series),
        _ => None,
    }
}

fn utility_page(
    palette: Palette,
    layout: cinema::Layout,
    language: Language,
    section: Section,
    content: Div,
) -> Div {
    cinema::page(palette, layout)
        .flex()
        .flex_col()
        .gap(px(20.))
        .child(page_title(section.title(language)))
        .child(content)
}

fn scroll_list_item(
    content: Div,
    index: usize,
    scroll: &ListState,
    cx: &mut Context<KadrView>,
) -> Stateful<Div> {
    let focus = cx.focus_handle();
    let state = scroll.clone();
    div()
        .id(("list-item", index))
        .track_focus(&focus)
        .tab_stop(false)
        .on_key_down(cx.listener(move |view, event: &KeyDownEvent, window, cx| {
            if event.keystroke.key != "tab" || view.modal_active() {
                return;
            }
            let backwards = event.keystroke.modifiers.shift;
            let adjacent = if backwards {
                window.focus_prev();
                index.saturating_sub(1)
            } else {
                window.focus_next();
                (index + 1).min(state.item_count() - 1)
            };
            let row = if focus.contains_focused(window, cx) {
                index
            } else {
                adjacent
            };
            let previous = state.logical_scroll_top();
            state.scroll_to_reveal_item(row);
            let current = state.logical_scroll_top();
            if (previous.item_ix, previous.offset_in_item)
                != (current.item_ix, current.offset_in_item)
            {
                // Keep the edge of the neighboring row mounted for the next Tab.
                state.scroll_by(px(if backwards { -40. } else { 40. }));
            }
            window.refresh();
            cx.stop_propagation();
        }))
        .child(content)
}

fn page_title(text: &'static str) -> Div {
    div()
        .text_size(px(27.))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .child(text)
}

fn section_heading(text: &'static str) -> Div {
    div()
        .text_size(px(17.))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .child(text)
}

fn column() -> Div {
    div().flex().flex_col().gap_4().w_full()
}

fn set_keyboard_focus<T: 'static>(visible: &mut bool, keyboard: bool, cx: &mut Context<T>) {
    if *visible != keyboard {
        *visible = keyboard;
        cx.notify();
    }
}

fn tonal_panel(palette: Palette) -> Div {
    column()
        .p(px(16.))
        .gap(px(10.))
        .rounded(px(7.))
        .bg(rgb(palette.panel))
}

fn panel(palette: Palette) -> Div {
    tonal_panel(palette)
        .border_1()
        .border_color(rgb(palette.border))
}

fn eyebrow(palette: Palette, text: &'static str) -> Div {
    div()
        .text_size(px(10.))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(rgb(palette.muted))
        .child(text)
}

fn body(palette: Palette, text: impl Into<String>) -> Div {
    div()
        .text_size(px(12.))
        .text_color(rgb(palette.muted))
        .child(text.into())
}

#[cfg(test)]
mod shell_tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn watchlist_navigation_requires_trakt_and_returns_to_library_on_logout() {
        gpui::Application::headless().run(|cx| {
            let view = cx.new(|_| KadrView::new());
            view.update(cx, |view, cx| {
                view.show_section(Section::Watchlist, cx);
                assert_eq!(view.page(), Section::Home);
                view.set_personal(true, vec![], vec![], cx);
                view.show_section(Section::Watchlist, cx);
                assert_eq!(view.page(), Section::Watchlist);
                view.set_personal(false, vec![], vec![], cx);
                assert_eq!(view.page(), Section::Library);
            });
            cx.spawn(async |cx| cx.update(|cx| cx.quit()).unwrap())
                .detach();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn preparing_session_releases_the_picker_and_keeps_navigation_and_stop_available() {
        gpui::Application::headless().run(|cx| {
            let view = cx.new(|_| KadrView::new());
            let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
            let _subscription = cx.subscribe(&view, {
                let events = events.clone();
                move |_, event, _| events.borrow_mut().push(event.clone())
            });
            view.update(cx, |view, cx| {
                view.set_settings(true, SettingsValues::default(), cx);
                view.show_source_overlay(cx);
                view.set_sources(vec![source(7, Some("1080p"), Some(17))], cx);
                view.set_playback_active(true, cx);
                view.begin_session_preparation("Подготовка видео…", Some(7), cx);
                view.set_section_state(
                    Section::Sources,
                    SectionState::Loading("Метаданные".into()),
                    cx,
                );
                assert!(view.modal_from.is_none());
                assert!(view.model.session_visible());
                assert_eq!(
                    view.model
                        .transfer
                        .as_ref()
                        .unwrap()
                        .torrent
                        .as_ref()
                        .unwrap()
                        .indexed_seeds,
                    Some(17)
                );
                view.show_section(Section::Movies, cx);
                view.run_command(&Command::OpenSearch, cx);
                assert!(view.search.quick_open);
                view.run_command(&Command::CloseOverlay, cx);
                assert_eq!(view.page(), Section::Movies);
                assert!(view.model.session_visible());
                view.run_command(&Command::Emit(UiEvent::Stop), cx);
                view.set_session_stopping(cx);
                view.run_command(&Command::Emit(UiEvent::Stop), cx);

                view.set_preparing(false, cx);
                view.set_playback_active(false, cx);
                assert!(!view.model.session_visible());
                assert!(!view.model.accepts(&UiEvent::Stop));
            });
            assert_eq!(events.borrow().as_slice(), [UiEvent::Stop]);
            cx.spawn(async |cx| cx.update(|cx| cx.quit()).unwrap())
                .detach();
        });
    }

    #[test]
    fn cards_from_catalog_pages_can_open_without_home_shelves_or_search_results() {
        let mut view = KadrView::new();
        let movie = "trakt:movie:123";
        let show = "trakt:show:456";
        for (kind, id) in [(MediaKind::Movie, movie), (MediaKind::Series, show)] {
            let request = view.catalogs.ensure(kind).unwrap();
            assert!(view.catalogs.apply_page(
                &request,
                CatalogPage {
                    items: vec![MediaCard {
                        id: id.into(),
                        kind,
                        ..MediaCard::default()
                    }],
                    next_page: None,
                },
            ));
        }
        let open_movie = UiEvent::OpenMedia(movie.into());
        let open_show = UiEvent::OpenMedia(show.into());
        assert!(!view.model.accepts(&open_movie));
        assert!(view.accepts(&open_movie));
        assert!(view.accepts(&open_show));
        assert!(!view.accepts(&UiEvent::OpenMedia("trakt:movie:999".into())));

        view.model.playback_active = true;
        assert!(!view.accepts(&open_movie));
        assert!(!view.accepts(&open_show));

        view.model.playback_active = false;
        view.catalogs.reset();
        assert!(!view.accepts(&open_movie));
        assert!(!view.accepts(&open_show));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn acknowledged_language_updates_existing_view_and_inputs() {
        gpui::Application::headless().run(|cx| {
            let view = cx.new(|_| KadrView::new());
            view.update(cx, |view, cx| {
                view.init_inputs(cx);
                let search = view.inputs.as_ref().unwrap().home_search.clone();
                search.update(cx, |input, cx| input.set_value("Solaris".into(), cx));

                view.set_settings(false, SettingsValues::default(), cx);
                view.set_settings(
                    false,
                    SettingsValues {
                        language: Language::English,
                        ..SettingsValues::default()
                    },
                    cx,
                );
                assert_eq!(view.language(), Language::English);
                assert_eq!(Section::Home.title(view.language()), "Home");
                assert_eq!(search.read(cx).value(), "Solaris");
                assert!(
                    view.model
                        .browse_state
                        .message(view.language())
                        .starts_with("Trakt is unavailable")
                );

                view.set_settings(false, SettingsValues::default(), cx);
                assert_eq!(Section::Home.title(view.language()), "Главная");
                assert_eq!(search.read(cx).value(), "Solaris");
            });
            cx.spawn(async |cx| cx.update(|cx| cx.quit()).unwrap())
                .detach();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn catalog_navigation_tracks_settings_and_preserves_a_manual_source_overlay() {
        gpui::Application::headless().run(|cx| {
            let view = cx.new(|_| KadrView::new());
            view.update(cx, |view, cx| {
                let settings = SettingsValues::default();
                view.set_settings(false, settings.clone(), cx);
                view.show_section(Section::Movies, cx);
                view.run_command(&Command::OpenSearch, cx);
                assert_eq!(view.model.section, Section::Home);

                view.set_settings(true, settings.clone(), cx);
                view.set_browse_state(SectionState::Error("Превышено время ожидания".into()), cx);
                view.show_section(Section::Movies, cx);
                view.run_command(&Command::OpenSearch, cx);
                assert!(view.search.quick_open);
                assert_eq!(view.model.section, Section::Movies);
                assert_eq!(view.page(), Section::Movies);

                let disabled = SettingsValues {
                    catalog_enabled: false,
                    ..settings.clone()
                };
                view.set_settings(true, disabled.clone(), cx);
                assert_eq!(view.model.section, Section::Home);
                assert!(!view.search.quick_open);
                assert!(view.modal_from.is_none());

                view.set_settings(true, settings, cx);
                view.show_section(Section::Shows, cx);
                view.run_command(&Command::OpenSource, cx);
                view.set_settings(true, disabled, cx);
                assert_eq!(view.model.section, Section::Sources);
                assert_eq!(view.page(), Section::Home);
                view.run_command(&Command::CloseOverlay, cx);
                assert_eq!(view.model.section, Section::Home);
            });
            cx.spawn(async |cx| cx.update(|cx| cx.quit()).unwrap())
                .detach();
        });
    }

    fn source(index: usize, quality: Option<&str>, seeds: Option<u32>) -> SourceRow {
        SourceRow {
            index,
            recommended: false,
            possible_match: false,
            title: format!("Source {index}"),
            kind: SourceKind::Magnet,
            quality: quality.map(str::to_owned),
            language: None,
            languages: Vec::new(),
            resolution: None,
            origin: "RuTracker".into(),
            video_codec: None,
            audio_codec: None,
            peers: None,
            license: None,
            size: None,
            seeds,
            rutracker: true,
        }
    }

    #[test]
    fn source_tabs_and_seed_order_preserve_engine_indices() {
        let mut view = KadrView::new();
        view.model.sources = vec![
            source(3, Some("2160p"), Some(5)),
            source(5, None, None),
            source(8, Some("4K"), Some(12)),
            source(13, Some("1080p"), Some(20)),
        ];
        let indices = |view: &KadrView| {
            view.visible_sources()
                .into_iter()
                .map(|row| row.index)
                .collect::<Vec<_>>()
        };
        assert_eq!(indices(&view), [3, 5, 8, 13]);
        view.source_order_seeds = true;
        assert_eq!(indices(&view), [13, 8, 3, 5]);
        view.source_quality = SourceQuality::UltraHd;
        assert_eq!(indices(&view), [8, 3]);
        assert!(view.model.accepts(&UiEvent::ChooseSource(8)));
    }

    #[test]
    fn popcorn_rows_keep_origin_and_use_existing_manual_selection() {
        let mut view = KadrView::new();
        let mut popcorn = source(53, Some("1080p"), Some(8));
        popcorn.rutracker = false;
        popcorn.origin = "Popcorn API · YTS".into();
        view.model.sources = vec![popcorn];
        let rows = view.visible_sources();
        assert_eq!(rows[0].origin, "Popcorn API · YTS");
        assert_eq!(rows[0].index, 53);
        assert!(view.model.accepts(&UiEvent::ChooseSource(53)));
        assert!(!view.model.accepts(&UiEvent::ChooseSource(0)));
        assert!(view.model.source.is_none());
        assert!(!view.model.can_play(), "discovery must not start playback");
    }

    #[test]
    fn possible_rutracker_matches_are_separate_without_reordering_other_providers() {
        let mut view = KadrView::new();
        let mut possible = source(71, Some("1080p"), Some(100));
        possible.possible_match = true;
        let mut commons = source(42, None, None);
        commons.rutracker = false;
        commons.kind = SourceKind::Http;
        commons.origin = "Wikimedia Commons".into();
        let mut torznab = source(98, Some("1080p"), Some(20));
        torznab.rutracker = false;
        torznab.origin = "Indexer".into();
        view.model.sources = vec![
            possible,
            commons,
            source(7, Some("1080p"), Some(10)),
            torznab,
        ];
        let groups = |view: &KadrView| {
            view.visible_source_groups()
                .into_iter()
                .map(|(group, rows)| {
                    (
                        group,
                        rows.into_iter().map(|row| row.index).collect::<Vec<_>>(),
                    )
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(
            groups(&view),
            [
                (SourceGroup::Suitable, vec![42, 7, 98]),
                (SourceGroup::Possible, vec![71]),
            ]
        );
        view.source_order_seeds = true;
        assert_eq!(
            groups(&view),
            [
                (SourceGroup::Suitable, vec![98, 7, 42]),
                (SourceGroup::Possible, vec![71]),
            ]
        );
        view.source_quality = SourceQuality::FullHd;
        assert_eq!(
            groups(&view),
            [
                (SourceGroup::Suitable, vec![98, 7]),
                (SourceGroup::Possible, vec![71]),
            ]
        );
        assert!(view.model.accepts(&UiEvent::ChooseSource(71)));
        assert!(!view.model.accepts(&UiEvent::ChooseSource(0)));
        assert!(view.model.source.is_none());
        assert!(!view.model.can_play());
        view.source_quality = SourceQuality::UltraHd;
        assert!(groups(&view).is_empty(), "do not render empty groups");
    }

    #[test]
    fn match_confidence_is_not_inferred_from_other_providers_titles_or_names() {
        let mut row = source(7, None, None);
        row.rutracker = false;
        row.origin = "RuTracker via indexer".into();
        row.title = "Возможное совпадение".into();
        row.possible_match = false;
        assert_eq!(SourceGroup::of(&row), SourceGroup::Suitable);
        row.possible_match = true;
        assert_eq!(SourceGroup::of(&row), SourceGroup::Possible);
        row.possible_match = false;
        assert_eq!(SourceGroup::of(&row), SourceGroup::Suitable);
    }

    #[test]
    fn recommendation_is_controller_owned_and_does_not_select_or_reorder_rows() {
        let mut view = KadrView::new();
        let mut recommended = source(42, Some("720p"), None);
        recommended.recommended = true;
        view.model.sources = vec![source(7, Some("1080p"), Some(10)), recommended];
        assert_eq!(
            view.visible_sources()
                .iter()
                .map(|row| row.index)
                .collect::<Vec<_>>(),
            [7, 42]
        );
        assert!(view.visible_sources()[1].recommended);
        assert!(view.model.source.is_none());
        assert!(!view.model.can_play());
        assert!(view.model.accepts(&UiEvent::ChooseSource(7)));
        assert!(view.model.accepts(&UiEvent::ChooseSource(42)));
        view.source_quality = SourceQuality::FullHd;
        assert_eq!(view.visible_sources().len(), 1);
        assert!(!view.visible_sources()[0].recommended);
    }

    #[test]
    fn explicit_watch_can_be_cancelled_without_a_source_overlay() {
        let mut view = KadrView::new();
        view.detail_open = true;
        view.model.movie_watch_pending = true;
        assert!(view.modal_from.is_none());
        assert!(view.source_work_active(), "card dismissal must cancel too");
        for current in Section::ALL {
            view.model.section = current;
            for next in Section::ALL {
                assert_eq!(
                    view.source_exit_event(next),
                    (current != next).then_some(UiEvent::Cancel(Section::Sources))
                );
            }
        }
        view.model.movie_watch_pending = false;
        view.model.source = Some(SourcePreview {
            kind: SourceKind::Http,
            title: "Chosen source".into(),
        });
        view.model.playback_available = true;
        assert!(!view.source_work_active());
        assert!(view.model.can_play());
        assert_eq!(
            view.source_exit_event(Section::Home),
            Some(UiEvent::CancelMoviePrefetch),
            "idle card exit cancels warming without discarding the source"
        );
    }

    #[test]
    fn idle_card_exit_cancels_only_prefetch_and_sources_overlay_keeps_it() {
        let mut view = KadrView::new();
        view.detail_open = true;
        for current in Section::ALL {
            view.model.section = current;
            for next in Section::ALL {
                assert_eq!(
                    view.source_exit_event(next),
                    (current != next && next != Section::Sources)
                        .then_some(UiEvent::CancelMoviePrefetch)
                );
            }
        }
        assert!(!view.model.movie_watch_pending);
        assert!(!view.model.discovering());
        assert!(!view.model.playback_active);
        assert!(!view.source_work_active());
        view.detail_open = false;
        view.model.section = Section::Home;
        assert_eq!(view.source_exit_event(Section::History), None);
    }

    #[test]
    fn prefetch_requires_visible_movie_card_not_overlay_or_series() {
        let mut view = KadrView::new();
        view.model.media = Some(MediaCard {
            id: "movie".into(),
            title: "Film".into(),
            original_title: None,
            year: None,
            description: None,
            poster_url: None,
            backdrop_url: None,
            aired_episodes: None,
            rating_tenths: None,
            runtime_minutes: None,
            certification: None,
            genres: Vec::new(),
            external_ratings: Vec::new(),
            kind: MediaKind::Movie,
            episodes: vec![],
            attribution: UiText::default(),
        });
        assert!(!view.movie_card_open());
        view.detail_open = true;
        assert!(view.movie_card_open());
        view.modal_from = Some(Section::Home);
        assert!(!view.movie_card_open());
        view.model.section = Section::Sources;
        view.model.source_discovery = Some(SourceDiscovery::default());
        assert!(
            view.keep_sources_on_dismiss(),
            "dismissing settled Sources returns to the same movie and keeps prepared links"
        );
        view.model.source_discovery.as_mut().unwrap().pending = 1;
        assert!(!view.keep_sources_on_dismiss());
        view.model.source_discovery.as_mut().unwrap().pending = 0;
        view.model.movie_watch_pending = true;
        assert!(!view.keep_sources_on_dismiss());
        view.model.movie_watch_pending = false;
        view.modal_from = None;
        view.model.media.as_mut().unwrap().kind = MediaKind::Series;
        assert!(!view.movie_card_open());
        view.model.media = None;
        assert!(!view.movie_card_open());
    }

    #[test]
    fn source_fallback_opens_over_a_card_even_when_the_card_came_from_sources() {
        let mut view = KadrView::new();
        view.model.section = Section::Sources;
        assert!(!view.opens_overlay(Section::Sources));
        view.detail_open = true;
        assert!(view.opens_overlay(Section::Sources));
        view.modal_from = Some(Section::Sources);
        assert!(!view.opens_overlay(Section::Sources));
        view.model.source_discovery = Some(SourceDiscovery {
            pending: 1,
            ..SourceDiscovery::default()
        });
        assert!(
            view.source_work_active(),
            "same-section dismiss must cancel discovery"
        );
        view.model.source_discovery = None;
        view.model.playback_available = true;
        view.model.source = Some(SourcePreview {
            kind: SourceKind::Http,
            title: "Explicit choice".into(),
        });
        assert!(!view.source_work_active(), "ready choice survives dismiss");
        assert!(view.model.can_play());
    }

    #[test]
    fn leaving_sources_cancels_pending_search_but_keeps_completed_lookup() {
        let mut view = KadrView::new();
        view.model.section = Section::Sources;
        view.model.source_discovery = Some(SourceDiscovery {
            pending: 0,
            succeeded: 1,
            failures: Vec::new(),
            notices: Vec::new(),
        });
        for state in [
            SectionState::Empty("Complete".into()),
            SectionState::Loading("Searching".into()),
            SectionState::Error("All failed".into()),
            SectionState::Unavailable("Disabled".into()),
        ] {
            view.model.states[Section::Sources.index()] = state;
            assert_eq!(view.source_exit_event(Section::Home), None);
        }
        view.model.source_discovery.as_mut().unwrap().pending = 1;
        assert_eq!(
            view.source_exit_event(Section::Home),
            Some(UiEvent::Cancel(Section::Sources))
        );
        view.model.source_discovery = None;
        view.model.states[Section::Sources.index()] = SectionState::Empty("Источник готов.".into());
        assert_eq!(
            view.source_exit_event(Section::Home),
            None,
            "do not discard a prepared manual source"
        );
        view.model.section = Section::Home;
        assert_eq!(view.source_exit_event(Section::History), None);
    }

    #[test]
    fn closing_import_cancels_unfinished_metadata_but_keeps_a_ready_source() {
        let mut view = KadrView::new();
        view.model.section = Section::Sources;
        view.model.states[Section::Sources.index()] = SectionState::Loading("Checking".into());
        assert!(!view.keep_sources_on_dismiss());
        assert_eq!(
            view.source_exit_event(Section::Home),
            Some(UiEvent::Cancel(Section::Sources))
        );

        view.model.states[Section::Sources.index()] = SectionState::Empty("Ready".into());
        assert!(view.keep_sources_on_dismiss());
        assert_eq!(view.source_exit_event(Section::Home), None);
        view.model.preparing = true;
        assert!(!view.keep_sources_on_dismiss());
    }

    #[test]
    fn refreshing_current_media_is_available_after_success_and_empty_results() {
        let mut view = KadrView::new();
        view.model.media = Some(MediaCard {
            id: "media".into(),
            title: "Film".into(),
            original_title: None,
            year: None,
            description: None,
            poster_url: None,
            backdrop_url: None,
            aired_episodes: None,
            rating_tenths: None,
            runtime_minutes: None,
            certification: None,
            genres: Vec::new(),
            external_ratings: Vec::new(),
            kind: MediaKind::Movie,
            episodes: vec![],
            attribution: UiText::default(),
        });
        for state in [
            SectionState::Empty("No sources".into()),
            SectionState::Empty("Complete".into()),
            SectionState::Error("All failed".into()),
        ] {
            view.model.states[Section::Sources.index()] = state;
            assert!(view.model.accepts(&UiEvent::Retry(Section::Sources)));
        }
        view.model.sources = vec![source(42, None, None)];
        assert!(view.model.accepts(&UiEvent::Retry(Section::Sources)));
        view.model.states[Section::Sources.index()] = SectionState::Loading("Searching".into());
        view.model.source_discovery_starting = true;
        assert!(view.model.accepts(&UiEvent::Retry(Section::Sources)));
        view.model.playback_active = true;
        assert!(!view.model.accepts(&UiEvent::Retry(Section::Sources)));
    }

    #[test]
    fn episode_defaults_skip_future_specials_and_watched_episodes() {
        let mut view = KadrView::new();
        let id = String::from("trakt:show:56");
        view.model.media = Some(MediaCard {
            id: id.clone(),
            kind: MediaKind::Series,
            episodes: [(0, 1), (1, 1), (1, 2), (1, 3)]
                .into_iter()
                .map(|(season, number)| EpisodeRow {
                    season,
                    number,
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        });
        view.model.airing_id = id.clone();
        view.model.aired = Some([(0, 1)].into());
        assert_eq!(view.preferred_episode(), None);
        view.model.aired = Some([(0, 1), (1, 1), (1, 2)].into());
        view.model.watched.insert(id.clone(), [Some((1, 1))].into());
        assert_eq!(view.preferred_episode(), Some((1, 2)));
        view.model.watched.insert(id.clone(), [Some((1, 2))].into());
        view.remembered_episodes.insert(id, (1, 2));
        assert_eq!(view.preferred_episode(), Some((1, 1)));
    }

    #[test]
    fn episode_defaults_use_measured_history_and_preserve_explicit_specials() {
        let mut view = KadrView::new();
        view.model.media = Some(MediaCard {
            id: "series".into(),
            kind: MediaKind::Series,
            episodes: [(0, 1), (1, 1), (1, 2), (2, 1)]
                .into_iter()
                .map(|(season, number)| EpisodeRow {
                    season,
                    number,
                    ..EpisodeRow::default()
                })
                .collect(),
            ..MediaCard::default()
        });
        assert_eq!(view.preferred_episode(), Some((1, 1)));
        view.model.library = vec![LibraryRow {
            media_id: "series".into(),
            episode: Some((1, 2)),
            position: Some(42),
            ..LibraryRow::default()
        }];
        assert_eq!(view.preferred_episode(), Some((1, 2)));
        view.model.library[0].completed = true;
        assert_eq!(view.preferred_episode(), Some((2, 1)));
        view.remembered_episodes.insert("series".into(), (0, 1));
        assert_eq!(view.preferred_episode(), Some((0, 1)));
        view.remembered_episodes.insert("series".into(), (99, 1));
        assert_eq!(view.preferred_episode(), Some((2, 1)));
    }

    #[test]
    fn navigation_revision_changes_for_navigation_not_data_updates() {
        let mut view = KadrView::new();
        let initial = view.navigation_revision();
        view.record_section_change(Section::Home);
        assert_eq!(view.navigation_revision(), initial);
        view.record_section_change(Section::Sources);
        let sources = view.navigation_revision();
        assert_ne!(sources, initial);
        view.model.sources = vec![source(42, None, None)];
        view.model.source_discovery = Some(SourceDiscovery::default());
        assert_eq!(view.navigation_revision(), sources);
        view.record_navigation(); // A detail/overlay navigation within the same section.
        assert_ne!(view.navigation_revision(), sources);
    }
}

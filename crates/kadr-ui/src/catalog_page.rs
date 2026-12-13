//! Server-ordered catalog pages. The desktop adapter owns IO and maps these DTOs.
//!
//! Each listing retains its filters and scroll position across navigation.

#[cfg(test)]
#[path = "catalog_page_tests.rs"]
mod tests;

use std::collections::HashSet;

use gpui::{
    Context, Div, ListAlignment, ListOffset, ListState, Pixels, div, list, prelude::*, px, rgb,
};

use super::{
    CATALOG_UNAVAILABLE, Command, KadrView, Language, MediaCard, MediaKind, Section,
    SettingsSection, UiEvent, UiText,
    cinema::{Layout, page},
    page_title, scroll_list_item, tonal_panel,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CatalogSort {
    #[default]
    Popular,
    Trending,
}

impl CatalogSort {
    fn label(self, language: Language) -> &'static str {
        match self {
            Self::Popular => language.text("Популярное", "Popular"),
            Self::Trending => language.text("В тренде", "Trending"),
        }
    }
}

/// Single genre and exact year controls map to the backend's genre list/year range.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatalogQuery {
    pub kind: MediaKind,
    pub sort: CatalogSort,
    pub genre: Option<String>,
    pub year: Option<u16>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatalogRequest {
    /// Monotonic across both kinds and opt-out resets, for stale-response rejection.
    pub id: u64,
    pub query: CatalogQuery,
    pub page: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatalogPage {
    pub items: Vec<MediaCard>,
    /// Only the server decides whether another page exists, never the item count.
    pub next_page: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatalogGenre {
    pub slug: String,
    pub name: String,
}

#[derive(Clone, Debug)]
pub enum CatalogAction {
    Sort(CatalogSort),
    Genre(Option<String>),
    Year(Option<u16>),
    ToggleGenres,
    ToggleYears,
    CloseFilters,
    LoadMore,
    Retry,
    CheckScroll { near_end: bool },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FilterMenu {
    Genres,
    Years,
}

#[derive(Default)]
enum GenresStatus {
    #[default]
    Unloaded,
    Loading,
    Ready,
    Error(String),
}

pub struct CatalogListing {
    query: CatalogQuery,
    items: Vec<MediaCard>,
    ids: HashSet<String>,
    next_page: Option<u32>,
    pending: Option<CatalogRequest>,
    cached_start: Option<usize>,
    error: Option<UiText>,
    loaded: bool,
    scroll: ListState,
    columns: usize,
    last_scroll: (usize, Pixels),
    menu: Option<FilterMenu>,
    genres: Vec<CatalogGenre>,
    genres_status: GenresStatus,
}

impl CatalogListing {
    fn new(kind: MediaKind) -> Self {
        Self {
            query: CatalogQuery {
                kind,
                sort: CatalogSort::Popular,
                genre: None,
                year: None,
            },
            items: Vec::new(),
            ids: HashSet::new(),
            next_page: Some(1),
            pending: None,
            cached_start: None,
            error: None,
            loaded: false,
            scroll: ListState::new(2, ListAlignment::Top, px(320.)),
            columns: 0,
            last_scroll: (0, px(0.)),
            menu: None,
            genres: Vec::new(),
            genres_status: GenresStatus::Unloaded,
        }
    }

    fn is_empty_result(&self) -> bool {
        self.loaded && self.items.is_empty() && self.next_page.is_none()
    }

    fn reset_results(&mut self) {
        self.items.clear();
        self.ids.clear();
        self.next_page = Some(1);
        self.pending = None;
        self.cached_start = None;
        self.error = None;
        self.loaded = false;
        self.scroll.reset(2);
        self.last_scroll = (0, px(0.));
        self.menu = None;
    }

    fn append(&mut self, items: Vec<MediaCard>) {
        self.items.extend(
            items
                .into_iter()
                .filter(|item| self.ids.insert(item.id.clone())),
        );
    }

    fn clear_cached_page(&mut self) {
        if let Some(start) = self.cached_start.take() {
            for item in self.items.drain(start..) {
                self.ids.remove(&item.id);
            }
        }
    }
}

/// Independent movie/show state survives detail navigation and tab switches.
pub struct CatalogState {
    movies: CatalogListing,
    shows: CatalogListing,
    years: Vec<u16>,
    next_id: u64,
}

impl Default for CatalogState {
    fn default() -> Self {
        Self {
            movies: CatalogListing::new(MediaKind::Movie),
            shows: CatalogListing::new(MediaKind::Series),
            years: Vec::new(),
            next_id: 0,
        }
    }
}

impl CatalogState {
    pub fn listing(&self, kind: MediaKind) -> &CatalogListing {
        match kind {
            MediaKind::Movie => &self.movies,
            MediaKind::Series => &self.shows,
        }
    }

    fn listing_mut(&mut self, kind: MediaKind) -> &mut CatalogListing {
        match kind {
            MediaKind::Movie => &mut self.movies,
            MediaKind::Series => &mut self.shows,
        }
    }

    pub fn contains(&self, id: &str) -> bool {
        self.movies.ids.contains(id) || self.shows.ids.contains(id)
    }

    pub fn media(&self, id: &str) -> Option<&MediaCard> {
        self.movies
            .items
            .iter()
            .chain(&self.shows.items)
            .find(|media| media.id == id)
    }

    /// Opt-out invalidates pending work without reusing request identities.
    pub fn reset(&mut self) {
        self.movies = CatalogListing::new(MediaKind::Movie);
        self.shows = CatalogListing::new(MediaKind::Series);
    }

    /// Supported selectable years are supplied by the adapter, not inferred from
    /// whichever titles happened to be returned in the current page.
    pub fn set_years(&mut self, years: Vec<u16>) {
        self.years = years;
    }

    pub fn set_genres_loading(&mut self, kind: MediaKind) {
        self.listing_mut(kind).genres_status = GenresStatus::Loading;
    }

    pub fn set_genres(&mut self, kind: MediaKind, genres: Vec<CatalogGenre>) {
        let listing = self.listing_mut(kind);
        listing.genres = genres;
        listing.genres_status = GenresStatus::Ready;
    }

    pub fn set_genres_error(&mut self, kind: MediaKind, message: impl Into<String>) {
        self.listing_mut(kind).genres_status = GenresStatus::Error(message.into());
    }

    /// Entering a cached or failed listing never silently refetches it.
    pub fn ensure(&mut self, kind: MediaKind) -> Option<CatalogRequest> {
        let listing = self.listing(kind);
        if listing.loaded || listing.error.is_some() {
            return None;
        }
        self.request(kind)
    }

    fn request(&mut self, kind: MediaKind) -> Option<CatalogRequest> {
        let listing = self.listing(kind);
        if listing.pending.is_some() {
            return None;
        }
        let page = listing.next_page?;
        self.next_id += 1;
        let id = self.next_id;
        let listing = self.listing_mut(kind);
        let request = CatalogRequest {
            id,
            query: listing.query.clone(),
            page,
        };
        listing.error = None;
        listing.pending = Some(request.clone());
        Some(request)
    }

    pub fn dispatch(&mut self, kind: MediaKind, action: CatalogAction) -> Option<CatalogRequest> {
        let listing = self.listing_mut(kind);
        match action {
            CatalogAction::Sort(sort) => {
                if listing.query.sort == sort {
                    return None;
                }
                listing.query.sort = sort;
            }
            CatalogAction::Genre(genre) => {
                listing.menu = None;
                if listing.query.genre == genre {
                    return None;
                }
                listing.query.genre = genre;
            }
            CatalogAction::Year(year) => {
                listing.menu = None;
                if listing.query.year == year {
                    return None;
                }
                listing.query.year = year;
            }
            CatalogAction::ToggleGenres | CatalogAction::ToggleYears => {
                let menu = if matches!(action, CatalogAction::ToggleGenres) {
                    FilterMenu::Genres
                } else {
                    FilterMenu::Years
                };
                listing.menu = (listing.menu != Some(menu)).then_some(menu);
                return None;
            }
            CatalogAction::CloseFilters => {
                listing.menu = None;
                return None;
            }
            CatalogAction::Retry => {
                return if listing.error.is_some() {
                    self.request(kind)
                } else {
                    None
                };
            }
            CatalogAction::LoadMore => {
                return if listing.loaded && listing.error.is_none() {
                    self.request(kind)
                } else {
                    None
                };
            }
            CatalogAction::CheckScroll { near_end } => {
                let top = listing.scroll.logical_scroll_top();
                let offset = (top.item_ix, top.offset_in_item);
                let down = offset > listing.last_scroll;
                listing.last_scroll = offset;
                return if down && near_end && listing.loaded && listing.error.is_none() {
                    self.request(kind)
                } else {
                    None
                };
            }
        }
        listing.reset_results();
        self.request(kind)
    }

    pub fn preview_page(&mut self, request: &CatalogRequest, page: CatalogPage) -> bool {
        let listing = self.listing_mut(request.query.kind);
        if listing.pending.as_ref() != Some(request) {
            return false;
        }
        listing.clear_cached_page();
        listing.cached_start = Some(listing.items.len());
        listing.append(page.items);
        true
    }

    pub fn apply_page(&mut self, request: &CatalogRequest, page: CatalogPage) -> bool {
        if self.listing(request.query.kind).pending.as_ref() != Some(request) {
            return false;
        }
        if page.next_page.is_some_and(|next| next <= request.page) {
            return self.apply_failure(
                request,
                UiText::localized(
                    "Каталог вернул некорректную следующую страницу. Повторите загрузку.",
                    "The catalog returned an invalid next page. Try loading it again.",
                ),
            );
        }
        let listing = self.listing_mut(request.query.kind);
        // Popular/trending can shift between requests. Keep the first occurrence
        // of each title while preserving the provider's encounter order.
        listing.clear_cached_page();
        listing.append(page.items);
        listing.next_page = page.next_page;
        listing.loaded = true;
        listing.pending = None;
        listing.error = None;
        true
    }

    /// An append error keeps existing cards and retries the same server page.
    pub fn apply_failure(&mut self, request: &CatalogRequest, message: impl Into<UiText>) -> bool {
        let listing = self.listing_mut(request.query.kind);
        if listing.pending.as_ref() != Some(request) {
            return false;
        }
        listing.clear_cached_page();
        listing.pending = None;
        listing.error = Some(message.into());
        true
    }
}

impl KadrView {
    pub(super) fn catalog_filter_open(&self) -> Option<MediaKind> {
        let kind = super::catalog_kind(self.page())?;
        (!self.detail_open
            && self.detail_preview.is_none()
            && self.catalogs.listing(kind).menu.is_some())
        .then_some(kind)
    }

    pub(super) fn render_catalog_page(
        &mut self,
        section: Section,
        width: f32,
        cx: &mut Context<Self>,
    ) -> Div {
        let palette = self.palette;
        let kind = if section == Section::Shows {
            MediaKind::Series
        } else {
            MediaKind::Movie
        };
        let layout = Layout::new(width);
        let enabled = self.catalog_enabled();
        let listing = self.catalogs.listing_mut(kind);
        let poster_rows = if enabled {
            listing.items.len().div_ceil(layout.columns)
        } else {
            0
        };
        let count = poster_rows + 2;
        if listing.columns != layout.columns {
            let top = listing.scroll.logical_scroll_top();
            let item_ix = if top.item_ix == 0 {
                0
            } else {
                (top.item_ix - 1) * listing.columns / layout.columns + 1
            };
            listing.scroll.reset(count);
            listing.scroll.scroll_to(ListOffset {
                item_ix: item_ix.min(count - 1),
                offset_in_item: top.offset_in_item,
            });
            let top = listing.scroll.logical_scroll_top();
            listing.last_scroll = (top.item_ix, top.offset_in_item);
            listing.columns = layout.columns;
        } else {
            let old_count = listing.scroll.item_count();
            if count > old_count {
                listing
                    .scroll
                    .splice(old_count - 1..old_count - 1, count - old_count);
            } else if count < old_count {
                listing.scroll.splice(count - 1..old_count - 1, 0);
            }
        }

        let scroll = listing.scroll.clone();
        let view = cx.weak_entity();
        scroll.set_scroll_handler(move |event, _, cx| {
            let near_end = event.visible_range.end + 2 >= event.count;
            let view = view.clone();
            cx.defer(move |cx| {
                let _ = view.update(cx, |this, cx| {
                    this.run_command(
                        &Command::Catalog(kind, CatalogAction::CheckScroll { near_end }),
                        cx,
                    );
                });
            });
        });
        let scroll_for_row = scroll.clone();
        let view = cx.weak_entity();
        div().size_full().child(
            list(scroll, move |index, _, cx| {
                view.update(cx, |this, cx| {
                    let row = if index == 0 {
                        this.catalog_header(section, kind, enabled, cx)
                            .pt(px(29.))
                            .when(poster_rows > 0, |row| row.pb(px(24.)))
                    } else if index <= poster_rows {
                        let start = (index - 1) * layout.columns;
                        div()
                            .grid()
                            .grid_cols(layout.columns as u16)
                            .gap_x(px(14.))
                            .when(index < poster_rows, |row| row.pb(px(24.)))
                            .children(
                                this.catalogs
                                    .listing(kind)
                                    .items
                                    .iter()
                                    .enumerate()
                                    .skip(start)
                                    .take(layout.columns)
                                    .map(|(_, media)| {
                                        this.cinema_card(
                                            media,
                                            layout.card_width(),
                                            false,
                                            UiEvent::OpenMedia(media.id.clone()),
                                            cx,
                                        )
                                    }),
                            )
                    } else {
                        this.catalog_feedback(kind, enabled, cx).pb(px(48.))
                    };
                    this.spatial
                        .virtual_row(
                            "catalog-list",
                            &scroll_for_row,
                            index,
                            scroll_list_item(
                                page(palette, layout).pt_0().pb_0().child(row),
                                index,
                                &scroll_for_row,
                                cx,
                            ),
                        )
                        .into_any_element()
                })
                .unwrap_or_else(|_| div().into_any_element())
            })
            .size_full(),
        )
    }

    fn catalog_header(
        &self,
        section: Section,
        kind: MediaKind,
        enabled: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let listing = self.catalogs.listing(kind);
        let genre = listing
            .query
            .genre
            .as_deref()
            .map(|slug| {
                listing
                    .genres
                    .iter()
                    .find(|genre| genre.slug == slug)
                    .map_or(slug, |genre| genre.name.as_str())
            })
            .unwrap_or(self.language().text("Все жанры", "All genres"));
        let mut sort_options = div().flex().flex_wrap().items_center().gap_2();
        for (index, sort) in [CatalogSort::Popular, CatalogSort::Trending]
            .into_iter()
            .enumerate()
        {
            sort_options = sort_options.child(self.choice(
                ("catalog-sort", index),
                sort.label(self.language()),
                Command::Catalog(kind, CatalogAction::Sort(sort)),
                listing.query.sort == sort,
                enabled,
                cx,
            ));
        }
        let filters = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(self.button(
                "catalog-genres",
                crate::localized_format!(self.language(), "Жанр: {genre} ▾", "Genre: {genre} ▾"),
                Command::Catalog(kind, CatalogAction::ToggleGenres),
                listing.menu == Some(FilterMenu::Genres),
                enabled,
                cx,
            ))
            .child(self.button(
                "catalog-years",
                listing.query.year.map_or_else(
                    || self.language().text("Год: любой ▾", "Year: any ▾").into(),
                    |year| {
                        crate::localized_format!(self.language(), "Год: {year} ▾", "Year: {year} ▾")
                    },
                ),
                Command::Catalog(kind, CatalogAction::ToggleYears),
                listing.menu == Some(FilterMenu::Years),
                enabled,
                cx,
            ));

        div()
            .child(page_title(section.title(self.language())).mb_4())
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_x(px(24.))
                    .gap_y(px(8.))
                    .child(sort_options)
                    .child(filters),
            )
            .when(enabled && listing.menu.is_some(), |page| {
                page.child(self.spatial.scoped(
                    super::remote_navigation::CATALOG_FILTER,
                    self.catalog_filters(kind, cx),
                ))
            })
    }

    fn catalog_filters(&self, kind: MediaKind, cx: &mut Context<Self>) -> Div {
        let palette = self.palette;
        let listing = self.catalogs.listing(kind);
        let Some(menu) = listing.menu else {
            return div();
        };
        let mut options = div()
            .id("catalog-filter-options")
            .max_h(px(220.))
            .overflow_y_scroll()
            .flex()
            .flex_wrap()
            .gap_2()
            .child(self.choice(
                "catalog-filter-all",
                if menu == FilterMenu::Genres {
                    self.language().text("Все жанры", "All genres")
                } else {
                    self.language().text("Любой год", "Any year")
                },
                Command::Catalog(
                    kind,
                    if menu == FilterMenu::Genres {
                        CatalogAction::Genre(None)
                    } else {
                        CatalogAction::Year(None)
                    },
                ),
                if menu == FilterMenu::Genres {
                    listing.query.genre.is_none()
                } else {
                    listing.query.year.is_none()
                },
                true,
                cx,
            ));
        if menu == FilterMenu::Genres {
            for (index, genre) in listing.genres.iter().enumerate() {
                options = options.child(self.choice(
                    ("catalog-genre", index),
                    &genre.name,
                    Command::Catalog(kind, CatalogAction::Genre(Some(genre.slug.clone()))),
                    listing.query.genre.as_deref() == Some(genre.slug.as_str()),
                    true,
                    cx,
                ));
            }
        } else {
            for (index, year) in self.catalogs.years.iter().enumerate() {
                options = options.child(self.choice(
                    ("catalog-year", index),
                    year.to_string(),
                    Command::Catalog(kind, CatalogAction::Year(Some(*year))),
                    listing.query.year == Some(*year),
                    true,
                    cx,
                ));
            }
        }
        let mut panel = tonal_panel(palette)
            .items_start()
            .mt_3()
            .child(self.spatial_scroll(options));
        if menu == FilterMenu::Genres {
            let message = match &listing.genres_status {
                GenresStatus::Loading => {
                    Some(self.language().text("Загружаем жанры…", "Loading genres…"))
                }
                GenresStatus::Error(message) => Some(message.as_str()),
                GenresStatus::Unloaded => Some(
                    self.language()
                        .text("Жанры ещё не загружены.", "Genres haven’t loaded yet."),
                ),
                GenresStatus::Ready if listing.genres.is_empty() => Some(self.language().text(
                    "Каталог не вернул жанры.",
                    "The catalog returned no genres.",
                )),
                GenresStatus::Ready => None,
            };
            if let Some(message) = message {
                panel = panel.child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgb(palette.muted))
                        .child(message.to_owned()),
                );
                if !matches!(listing.genres_status, GenresStatus::Loading) {
                    panel = panel.child(self.button(
                        "catalog-retry-genres",
                        self.language().text("Загрузить жанры", "Load genres"),
                        Command::Emit(UiEvent::CatalogGenres(kind)),
                        false,
                        true,
                        cx,
                    ));
                }
            }
        } else if self.catalogs.years.is_empty() {
            panel = panel.child(
                div()
                    .text_size(px(12.))
                    .text_color(rgb(palette.muted))
                    .child(self.language().text(
                        "Список годов пока недоступен.",
                        "The year list is unavailable.",
                    )),
            );
        }
        panel.child(self.button(
            "catalog-close-filters",
            self.language().text("Закрыть фильтр", "Close filter"),
            Command::Catalog(kind, CatalogAction::CloseFilters),
            false,
            true,
            cx,
        ))
    }

    fn catalog_feedback(&self, kind: MediaKind, enabled: bool, cx: &mut Context<Self>) -> Div {
        let palette = self.palette;
        let listing = self.catalogs.listing(kind);
        let panel = div()
            .mt_5()
            .flex()
            .flex_col()
            .gap_3()
            .text_size(px(12.))
            .text_color(rgb(palette.muted));
        if self.settings.is_none() {
            return panel.child(
                self.language()
                    .text("Загружаем настройки…", "Loading settings…"),
            );
        }
        if !self.catalog_available {
            return panel.child(CATALOG_UNAVAILABLE.as_str(self.language()).to_owned());
        }
        if !enabled {
            return panel
                .child(self.language().text(
                    "Каталог отключён. Включите его в настройках, чтобы смотреть подборки.",
                    "Enable the catalog in Settings to browse collections.",
                ))
                .child(
                    self.button(
                        "catalog-open-settings",
                        self.language()
                            .text("Настройки каталога", "Catalog settings"),
                        Command::Emit(UiEvent::OpenSettings(Some(SettingsSection::Catalog))),
                        false,
                        true,
                        cx,
                    ),
                );
        }
        if listing.pending.is_some() {
            return panel.child(if listing.cached_start.is_some() {
                self.language()
                    .text("Обновляем каталог…", "Refreshing catalog…")
            } else if listing.items.is_empty() {
                self.language()
                    .text("Загружаем каталог…", "Loading catalog…")
            } else {
                self.language()
                    .text("Загружаем следующую страницу…", "Loading the next page…")
            });
        }
        if let Some(error) = &listing.error {
            return panel
                .child(
                    div()
                        .text_color(rgb(palette.text))
                        .child(if listing.items.is_empty() {
                            self.language()
                                .text("Не удалось загрузить каталог", "Couldn’t load the catalog")
                        } else {
                            self.language().text(
                                "Не удалось загрузить следующую страницу",
                                "Couldn’t load the next page",
                            )
                        }),
                )
                .child(error.as_str(self.language()).to_owned())
                .child(self.button(
                    "catalog-retry",
                    self.language().text("Повторить", "Retry"),
                    Command::Catalog(kind, CatalogAction::Retry),
                    true,
                    true,
                    cx,
                ));
        }
        let panel = if listing.is_empty_result() {
            panel
                .child(self.language().text(
                    "По этим фильтрам ничего не найдено.",
                    "No results for these filters.",
                ))
                .child(self.language().text(
                    "Попробуйте другой жанр или год.",
                    "Try a different genre or year.",
                ))
        } else if listing.loaded && listing.items.is_empty() {
            panel.child(self.language().text(
                "На этой странице нет доступных карточек. Можно загрузить следующую.",
                "There are no available titles on this page. You can load the next page.",
            ))
        } else {
            panel
        };
        if listing.loaded && listing.next_page.is_some() {
            panel.child(self.button(
                "catalog-load-more",
                self.language().text("Загрузить ещё", "Load more"),
                Command::Catalog(kind, CatalogAction::LoadMore),
                false,
                true,
                cx,
            ))
        } else if listing.loaded && !listing.items.is_empty() {
            panel.child(self.language().text(
                "Вы дошли до конца каталога.",
                "You’ve reached the end of the catalog.",
            ))
        } else {
            panel
        }
    }
}

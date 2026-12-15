//! Screen composition and form validation. No application services or IO.
use super::*;
use crate::input::TextInput;
use gpui::{Entity, ListAlignment, ListState, list};

pub(super) struct Inputs {
    pub home_search: Entity<TextInput>,
    pub quick_search: Entity<TextInput>,
    pub page_search: Entity<TextInput>,
    pub season: Entity<TextInput>,
    pub episode: Entity<TextInput>,
}

impl Inputs {
    fn search_placeholder(language: Language) -> &'static str {
        language.text("Найти фильм или сериал", "Find a movie or TV show")
    }

    pub fn new(language: Language, cx: &mut Context<KadrView>) -> Self {
        Self {
            home_search: cx.new(|cx| TextInput::search(Self::search_placeholder(language), cx)),
            quick_search: cx.new(|cx| TextInput::search(Self::search_placeholder(language), cx)),
            page_search: cx.new(|cx| TextInput::search(Self::search_placeholder(language), cx)),
            season: cx.new(|cx| TextInput::new("", language.text("Сезон", "Season"), cx)),
            episode: cx.new(|cx| TextInput::new("", language.text("Эпизод", "Episode"), cx)),
        }
    }

    pub fn set_language(&self, language: Language, cx: &mut Context<KadrView>) {
        for (input, placeholder) in [
            (&self.home_search, Self::search_placeholder(language)),
            (&self.quick_search, Self::search_placeholder(language)),
            (&self.page_search, Self::search_placeholder(language)),
            (&self.season, language.text("Сезон", "Season")),
            (&self.episode, language.text("Эпизод", "Episode")),
        ] {
            input.update(cx, |input, cx| input.set_placeholder(placeholder, cx));
        }
    }
}

impl KadrView {
    pub(super) fn source_search_notice(&self) -> Option<(&'static str, Option<SettingsSection>)> {
        let Some(settings) = &self.settings else {
            return Some((
                self.language()
                    .text("Загружаем настройки…", "Loading settings…"),
                None,
            ));
        };
        if !settings.catalog_enabled {
            return Some((
                self.language().text(
                    "Для поиска раздач Popcorn включите внешний каталог.",
                    "Enable the catalog to find Popcorn releases.",
                ),
                Some(SettingsSection::Catalog),
            ));
        }
        if !settings.torrents_enabled {
            return Some((
                self.language().text("Для просмотра раздач разрешите BitTorrent. kadr сможет передавать части файла другим участникам.", "Enable BitTorrent to play releases. Kadr may share parts of the file with other peers."),
                Some(SettingsSection::Network),
            ));
        }
        None
    }

    pub(super) fn submit_episode(&mut self, cx: &mut Context<Self>) {
        if self.model.selected_file.is_none() {
            return;
        }
        if let Some(inputs) = &self.inputs {
            let season = inputs.season.read(cx).value().trim().parse::<u16>();
            let number = inputs.episode.read(cx).value().trim().parse::<u16>();
            match (season, number) {
                (Ok(season), Ok(number)) if number > 0 => self.run_command(
                    &Command::Emit(UiEvent::AssignEpisode { season, number }),
                    cx,
                ),
                _ => self.set_status(
                    UiStatus::error(crate::UiText::localized(
                        "Введите сезон 0–65535 и эпизод 1–65535.",
                        "Enter a season from 0 to 65535 and an episode from 1 to 65535.",
                    )),
                    cx,
                ),
            }
        }
    }

    pub(super) fn torrent_files(&self, cx: &mut Context<Self>) -> Div {
        let palette = self.palette;
        if self.model.files.is_empty() {
            return column();
        }
        let inputs = self.inputs.as_ref().expect("inputs initialized");
        column()
            .gap_2()
            .mt_4()
            .child(section_heading(self.language().text("Видеофайлы торрента", "Torrent video files")))
            .child(body(
                palette,
                self.language().text("Выберите файл. Неоднозначную нумерацию можно исправить ниже.", "Choose a file. You can correct ambiguous episode numbering below."),
            ))
            .children(self.model.files.iter().map(|file| {
                let selected = self.model.selected_file == Some(file.index);
                let event = UiEvent::ChooseTorrentFile(file.index);
                let enabled = self.model.accepts(&event);
                self.action(("choose-file", file.index), Command::Emit(event), enabled, cx)
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .when(selected, |row| row.bg(rgb(palette.selected)))
                    .when(enabled, |row| row.hover(move |style| {
                        style.bg(rgb(if selected { palette.selected_hover } else { palette.hover }))
                    }))
                    .child(icon(
                        "film",
                        18.,
                        if selected {
                            palette.accent
                        } else {
                            palette.muted
                        },
                    ))
                    .child(
                        column()
                            .gap_1()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_sm().child(file.name.clone()))
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(rgb(if file.ambiguous {
                                        palette.warning
                                    } else {
                                        palette.muted
                                    }))
                                    .child(match (file.season, file.episode) {
                                        (Some(s), Some(e)) => format!(
                                            "S{s:02}E{e:02}{}",
                                            if file.ambiguous {
                                                self.language().text(" · нужна проверка", " · needs review")
                                            } else {
                                                ""
                                            }
                                        ),
                                        _ => {
                                            self.language().text("Сезон и эпизод не определены — укажите вручную", "Season and episode couldn’t be detected. Enter them manually.").into()
                                        }
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(palette.muted))
                            .child(bytes(self.language(), file.size)),
                    )
                    .child(if selected {
                        icon("check", 18., palette.accent)
                    } else {
                        icon("chevron", 18., palette.muted)
                    })
            }))
            .when(self.model.selected_file.is_some(), |content| {
                content.child(
                    column()
                        .pt_4()
                        .child(section_heading(self.language().text("Исправить сезон и эпизод", "Edit season and episode")))
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap_4()
                                .on_key_down(cx.listener(|view, event: &KeyDownEvent, _, cx| {
                                    if event.keystroke.key == "enter" && !event.is_held {
                                        view.submit_episode(cx);
                                        cx.stop_propagation();
                                    }
                                }))
                                .child(
                                    field(
                                        palette,
                                        self.language().text("Сезон (0 — спецвыпуски)", "Season (0 for specials)"),
                                        self.spatial_input(div().id("source-season-input"), &inputs.season, true, cx),
                                    )
                                    .flex_1()
                                    .min_w(px(180.)),
                                )
                                .child(
                                    field(palette, self.language().text("Номер эпизода", "Episode number"), self.spatial_input(div().id("source-episode-input"), &inputs.episode, true, cx))
                                        .flex_1()
                                        .min_w(px(180.)),
                                ),
                        )
                        .child(self.button(
                            "assign-episode",
                            self.language().text("Применить нумерацию", "Apply episode numbering"),
                            Command::AssignEpisode,
                            false,
                            self.model.can_assign_episode(),
                            cx,
                        )),
                )
            })
    }

    pub(super) fn library(&mut self, section: Section, width: f32, cx: &mut Context<Self>) -> Div {
        let layout = cinema::Layout::new(width);
        let rows: Vec<_> = if section == Section::History {
            self.model
                .history
                .iter()
                .enumerate()
                .filter_map(|(index, row)| row.has_history().then_some(index))
                .collect()
        } else {
            (0..self.model.collection.len()).collect()
        };
        let mut watchlist = Vec::new();
        if section == Section::Library {
            let local: std::collections::HashSet<_> = self
                .model
                .collection
                .iter()
                .map(|row| &row.media_id)
                .collect();
            watchlist.extend(
                self.model
                    .watchlist
                    .iter()
                    .enumerate()
                    .filter_map(|(i, media)| (!local.contains(&media.id)).then_some(i)),
            );
        }
        let list_count = watchlist.len();
        if rows.is_empty() && list_count == 0 {
            return div().size_full().child(
                self.spatial_scroll(
                    div()
                        .id(("library-content", section.index()))
                        .size_full()
                        .overflow_y_scroll()
                        .child(utility_page(
                            self.palette,
                            layout,
                            self.language(),
                            section,
                            self.empty_library(section, cx),
                        )),
                ),
            );
        }

        let slot = usize::from(section == Section::History);
        let count = rows.len() + list_count + 2;
        let scroll = self.library_scroll[slot]
            .get_or_insert_with(|| ListState::new(count, ListAlignment::Top, px(240.)));
        if scroll.item_count() != count {
            scroll.reset(count);
        }
        let scroll = scroll.clone();
        let scroll_for_row = scroll.clone();
        let view = cx.weak_entity();
        div().size_full().child(
            list(scroll, move |index, _, cx| {
                view.update(cx, |this, cx| {
                    let row = if index == 0 {
                        column()
                            .child(page_title(section.title(this.language())))
                            .pt(px(29.))
                            .pb(px(20.))
                    } else if let Some(&row) = rows.get(index - 1) {
                        this.library_row(section, row, layout.inner, cx).mb_3()
                    } else {
                        let offset = index - 1 - rows.len();
                        if offset < list_count
                            && let Some(media) = this.model.watchlist.get(watchlist[offset])
                        {
                            column()
                                .when(offset == 0, |c| {
                                    c.mt_4().mb_2().child(section_heading(
                                        this.language().text("Посмотреть позже", "Watchlist"),
                                    ))
                                })
                                .child(
                                    div()
                                        .flex()
                                        .gap_3()
                                        .items_center()
                                        .child(
                                            this.page_tooltip(
                                                this.action(
                                                    ("watchlist-open", offset),
                                                    Command::Emit(UiEvent::OpenMedia(
                                                        media.id.clone(),
                                                    )),
                                                    this.catalog_enabled(),
                                                    cx,
                                                )
                                                .flex_1()
                                                .min_w_0()
                                                .px_3()
                                                .py_2()
                                                .bg(rgb(this.palette.elevated))
                                                .when(this.catalog_enabled(), |button| {
                                                    let hover = this.palette.hover;
                                                    button.hover(move |style| style.bg(rgb(hover)))
                                                })
                                                .child(div().truncate().child(media.title.clone())),
                                                media.title.clone(),
                                            ),
                                        )
                                        .child(this.button(
                                            ("watchlist-remove", offset),
                                            this.language().text("Убрать", "Remove"),
                                            Command::Emit(UiEvent::Mark {
                                                id: media.id.clone(),
                                                episodes: None,
                                                value: false,
                                            }),
                                            false,
                                            true,
                                            cx,
                                        )),
                                )
                                .mb_2()
                        } else {
                            this.library_footer(section, cx)
                        }
                    };
                    this.spatial
                        .virtual_row(
                            "library-list",
                            &scroll_for_row,
                            index,
                            super::scroll_list_item(
                                cinema::page(this.palette, layout).pt_0().pb_0().child(row),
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

    fn empty_library(&self, section: Section, cx: &mut Context<Self>) -> Div {
        if !matches!(self.model.states[section.index()], SectionState::Empty(_)) {
            return self.state_card(section, cx);
        }
        self.empty_collection(section, cx)
    }

    pub(super) fn empty_collection(&self, section: Section, cx: &mut Context<Self>) -> Div {
        let palette = self.palette;
        let l = self.language();
        let catalog = self.catalog_enabled();
        let (symbol, heading, message) = match section {
            Section::History => (
                "clock",
                l.text("История пока пуста", "No history yet"),
                l.text("Здесь появятся источники, которые вы открыли, даже если просмотр ещё не начался.", "Sources appear here when you open them, even before playback starts."),
            ),
            Section::Library => (
                "bookmark",
                l.text("Библиотека пока пуста", "Your library is empty"),
                if catalog {
                    l.text("Добавьте фильм или сериал из каталога или сохраните свой торрент под выбранным названием.", "Add a movie or show from the catalog, or save a torrent under a name you choose.")
                } else {
                    l.text("Откройте .torrent или magnet-ссылку, укажите название и нажмите «Добавить в библиотеку».", "Open a .torrent file or magnet link, enter a title and select Add to library.")
                },
            ),
            Section::Transfers => (
                "download",
                l.text("Загрузок пока нет", "No downloads yet"),
                if catalog {
                    l.text("Нажмите «Скачать» в карточке фильма или сериала, чтобы смотреть без сети.", "Select Download on a movie or TV show page to watch offline.")
                } else {
                    l.text("Откройте .torrent или magnet-ссылку, выберите видео и нажмите «Скачать».", "Open a .torrent file or magnet link, choose a video and select Download.")
                },
            ),
            _ => unreachable!("only collection pages have an empty state"),
        };
        column()
            .items_center()
            .justify_center()
            .py(px(48.))
            .gap_3()
            .child(icon(symbol, 28., palette.muted))
            .child(
                div()
                    .text_lg()
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_center()
                    .child(heading),
            )
            .child(
                div()
                    .max_w(px(370.))
                    .text_size(px(12.))
                    .text_color(rgb(palette.muted))
                    .text_center()
                    .child(message),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .justify_center()
                    .gap_2()
                    .pt_2()
                    .when(catalog, |actions| {
                        actions.child(self.button(
                            "library-browse",
                            l.text("Поиск по каталогу", "Search catalog"),
                            Command::OpenSearch,
                            true,
                            true,
                            cx,
                        ))
                    })
                    .child(self.button(
                        "collection-open-source",
                        l.text("Открыть источник…", "Open Source…"),
                        Command::OpenSource,
                        !catalog,
                        true,
                        cx,
                    )),
            )
    }

    fn library_footer(&self, section: Section, cx: &mut Context<Self>) -> Div {
        let palette = self.palette;
        column()
            .pb(px(48.))
            .when(
                !matches!(self.model.states[section.index()], SectionState::Empty(_)),
                |content| content.child(self.state_card(section, cx)),
            )
            .when(section == Section::History, |content| {
                let page = self.model.history_page;
                content
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .when(page > 0, |bar| {
                                bar.child(self.button(
                                    "history-prev",
                                    self.language().text("Назад", "Previous"),
                                    Command::Emit(UiEvent::HistoryPage(page - 1)),
                                    false,
                                    true,
                                    cx,
                                ))
                            })
                            .when(self.model.history_more, |bar| {
                                bar.child(self.button(
                                    "history-next",
                                    self.language().text("Далее", "Next"),
                                    Command::Emit(UiEvent::HistoryPage(page + 1)),
                                    false,
                                    true,
                                    cx,
                                ))
                            }),
                    )
                    .child(
                        div()
                            .text_size(px(10.))
                            .text_color(rgb(palette.muted))
                            .child(self.language().text(
                                "Kadr сохраняет позицию просмотра во встроенном плеере и mpv.",
                                "Kadr saves watch progress in the built-in player and mpv.",
                            )),
                    )
            })
    }

    fn library_row(
        &self,
        section: Section,
        index: usize,
        width: f32,
        cx: &mut Context<Self>,
    ) -> Div {
        let palette = self.palette;
        let (row, open) = if section == Section::History {
            let row = &self.model.history[index];
            (row, UiEvent::OpenLibrary(row.id.clone()))
        } else {
            let row = &self.model.collection[index];
            (row, UiEvent::OpenCollection(row.id.clone()))
        };
        tonal_panel(palette)
            .gap_2()
            .child(
                self.poster_action(
                    ("library-card", index),
                    Command::Emit(open.clone()),
                    self.model.can_open_resume(),
                    cx,
                )
                .flex()
                .items_center()
                .gap_4()
                .child(self.poster_image(
                    &row.media_id,
                    row.poster_url.as_deref(),
                    if row.episode.is_some() || row.media_id.starts_with("trakt:show:") {
                        MediaKind::Series
                    } else {
                        MediaKind::Movie
                    },
                    76.,
                ))
                .child(
                    column()
                        .gap_2()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .text_size(px(15.))
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .child(row.title.clone()),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(palette.muted))
                                .child(row.details.as_str(self.language()).to_owned()),
                        )
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(rgb(palette.muted))
                                .child(if row.completed {
                                    self.language()
                                        .text("Просмотр завершён", "Finished watching")
                                        .into()
                                } else {
                                    match (row.position, row.duration) {
                                        (Some(p), Some(d)) => {
                                            crate::localized_format!(
                                                self.language(),
                                                "Позиция {} / {}",
                                                "At {} / {}",
                                                time(p),
                                                time(d)
                                            )
                                        }
                                        (Some(p), None) => {
                                            crate::localized_format!(
                                                self.language(),
                                                "Позиция {} · длительность неизвестна",
                                                "At {} · duration unknown",
                                                time(p)
                                            )
                                        }
                                        _ => self
                                            .language()
                                            .text(
                                                "Позиция просмотра неизвестна",
                                                "Watch position unknown",
                                            )
                                            .into(),
                                    }
                                }),
                        )
                        .when_some(
                            measured_fraction(row.position, row.duration),
                            |card, fraction| card.child(progress_track(palette, fraction)),
                        ),
                ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .when(width >= 480., |actions| actions.pl(px(92.)))
                    .pt_1()
                    .child(self.button(
                        ("open-library", index),
                        self.language().text("Открыть", "Open"),
                        Command::Emit(open),
                        true,
                        self.model.can_open_resume(),
                        cx,
                    ))
                    .when(section == Section::History, |actions| {
                        actions.when_some(row.opened_at, |actions, at| {
                            actions.child(self.button(
                                ("delete-play", index),
                                self.language().text("Удалить запись", "Delete entry"),
                                Command::Emit(UiEvent::DeletePlay(row.id.clone(), at)),
                                false,
                                true,
                                cx,
                            ))
                        })
                    })
                    .when(section == Section::Library, |actions| {
                        actions
                            .when(
                                self.model.watchlist.iter().any(|m| m.id == row.media_id),
                                |actions| {
                                    actions.child(self.button(
                                        ("unlist-local", index),
                                        self.language().text(
                                            "Убрать из списка просмотра",
                                            "Remove from watchlist",
                                        ),
                                        Command::Emit(UiEvent::Mark {
                                            id: row.media_id.clone(),
                                            episodes: None,
                                            value: false,
                                        }),
                                        false,
                                        true,
                                        cx,
                                    ))
                                },
                            )
                            .child(
                                self.button(
                                    ("remove-collection", index),
                                    self.language()
                                        .text("Убрать из библиотеки", "Remove from library"),
                                    Command::Emit(UiEvent::RemoveCollection(row.id.clone())),
                                    false,
                                    true,
                                    cx,
                                ),
                            )
                    })
                    .when(
                        section == Section::History
                            && (!row.media_id.starts_with("source:") || row.favorite),
                        |actions| {
                            actions.child(self.button(
                                ("favorite-library", index),
                                if row.favorite {
                                    self.language()
                                        .text("Убрать из библиотеки", "Remove from library")
                                } else {
                                    self.language().text("В библиотеку", "Add to library")
                                },
                                Command::Emit(UiEvent::SetFavorite {
                                    id: row.id.clone(),
                                    favorite: !row.favorite,
                                }),
                                false,
                                true,
                                cx,
                            ))
                        },
                    ),
            )
    }
}

fn field(palette: Palette, label: &'static str, input: impl IntoElement) -> Div {
    column()
        .gap_2()
        .child(
            div()
                .text_size(px(12.))
                .text_color(rgb(palette.text))
                .child(label),
        )
        .child(input)
}

pub(super) fn metric(value: Option<impl ToString>) -> String {
    value.map_or_else(|| "—".into(), |value| value.to_string())
}

pub(super) fn rate_metric(language: Language, bps: Option<u64>) -> String {
    bps.map_or_else(
        || "—".into(),
        |bps| crate::localized_format!(language, "{}/с", "{}/s", bytes(language, bps)),
    )
}

pub(super) fn transfer_progress(
    language: Language,
    done: Option<u64>,
    total: Option<u64>,
) -> String {
    match (done, total) {
        (Some(done), Some(total)) if total > 0 => format!(
            "{} / {} · {:.1}%",
            bytes(language, done),
            bytes(language, total),
            (done as f64 / total as f64 * 100.).clamp(0., 100.)
        ),
        (Some(done), _) => crate::localized_format!(
            language,
            "{} · общий размер неизвестен",
            "{} · total size unknown",
            bytes(language, done)
        ),
        (None, Some(total)) => crate::localized_format!(
            language,
            "Загружено · нет данных · всего {}",
            "Downloaded · unknown · total {}",
            bytes(language, total)
        ),
        (None, None) => language
            .text("Объём загрузки неизвестен", "Downloaded size unknown")
            .into(),
    }
}

pub(super) fn measured_fraction(done: Option<u64>, total: Option<u64>) -> Option<f32> {
    match (done, total) {
        (Some(done), Some(total)) if total > 0 => {
            Some((done as f64 / total as f64).clamp(0., 1.) as f32)
        }
        _ => None,
    }
}

pub(super) fn progress_track(palette: Palette, fraction: f32) -> Div {
    progress_track_background(palette).child(
        div()
            .h_full()
            .w(gpui::relative(fraction))
            .bg(rgb(palette.accent)),
    )
}

pub(super) fn progress_track_background(palette: Palette) -> Div {
    div()
        .w_full()
        .h(px(3.))
        .rounded_full()
        .overflow_hidden()
        .bg(rgb(palette.control_border))
}

pub(super) fn bytes(language: Language, value: u64) -> String {
    for (scale, suffix) in [
        (1_u64 << 30, language.text("ГиБ", "GiB")),
        (1 << 20, language.text("МиБ", "MiB")),
        (1 << 10, language.text("КиБ", "KiB")),
    ] {
        if value >= scale {
            return format!("{:.1} {suffix}", value as f64 / scale as f64);
        }
    }
    crate::localized_format!(language, "{value} Б", "{value} B")
}

fn time(seconds: u64) -> String {
    format!(
        "{}:{:02}:{:02}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn reselecting_a_file_preserves_manual_numbering() {
        gpui::Application::headless().run(|cx| {
            let view = cx.new(|_| KadrView::new());
            view.update(cx, |view, cx| {
                view.init_inputs(cx);
                let files = [1, 2]
                    .into_iter()
                    .map(|number| TorrentFileRow {
                        index: usize::from(number),
                        name: format!("Episode {number}"),
                        size: 1024,
                        season: Some(1),
                        episode: Some(number),
                        ambiguous: false,
                    })
                    .collect();
                view.set_torrent_files(files, cx);
                let select = |index| Command::Emit(UiEvent::ChooseTorrentFile(index));
                view.run_command(&select(1), cx);
                let episode = view.inputs.as_ref().unwrap().episode.clone();
                assert_eq!(episode.read(cx).value(), "1");
                episode.update(cx, |input, cx| input.set_value("7".into(), cx));
                view.run_command(&select(1), cx);
                assert_eq!(episode.read(cx).value(), "7");
                view.run_command(&select(2), cx);
                assert_eq!(episode.read(cx).value(), "2");
            });
            cx.spawn(async |cx| cx.update(|cx| cx.quit()).unwrap())
                .detach();
        });
    }

    #[test]
    fn stored_titles_can_use_popcorn_without_trakt_when_network_is_allowed() {
        let mut view = KadrView {
            settings: Some(SettingsValues {
                torrents_enabled: true,
                ..SettingsValues::default()
            }),
            ..KadrView::default()
        };
        assert!(!view.catalog_enabled());
        assert_eq!(view.source_search_notice(), None);

        view.settings.as_mut().unwrap().catalog_enabled = false;
        assert_eq!(
            view.source_search_notice().and_then(|(_, section)| section),
            Some(SettingsSection::Catalog),
        );
    }

    #[test]
    fn progress_requires_measured_values_and_nonzero_total() {
        assert_eq!(measured_fraction(None, Some(100)), None);
        assert_eq!(measured_fraction(Some(20), None), None);
        assert_eq!(measured_fraction(Some(20), Some(0)), None);
        assert_eq!(measured_fraction(Some(0), Some(100)), Some(0.));
        assert_eq!(measured_fraction(Some(25), Some(100)), Some(0.25));
        assert_eq!(measured_fraction(Some(120), Some(100)), Some(1.));
    }

    #[test]
    fn history_depends_on_open_time() {
        let mut row = LibraryRow {
            id: "local:item".into(),
            media_id: "local:item".into(),
            episode: None,
            title: "Own video".into(),
            poster_url: None,
            details: UiText::default(),
            favorite: true,
            opened_at: None,
            completed: false,
            position: None,
            duration: None,
        };
        assert!(!row.has_history());
        row.position = Some(25);
        row.duration = Some(100);
        assert!(!row.has_history());

        row.opened_at = Some(100);
        assert!(row.has_history());
    }

    #[test]
    fn presentation_units_are_explicit() {
        assert_eq!(bytes(Language::Russian, 1024), "1.0 КиБ");
        assert_eq!(bytes(Language::Russian, 0), "0 Б");
        assert_eq!(time(3661), "1:01:01");
    }
}

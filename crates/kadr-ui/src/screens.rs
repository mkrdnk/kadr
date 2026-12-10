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
    pub fn new(cx: &mut Context<KadrView>) -> Self {
        Self {
            home_search: cx.new(|cx| TextInput::new("", "Найти фильм или сериал", cx)),
            quick_search: cx.new(|cx| TextInput::new("", "Найти фильм или сериал", cx)),
            page_search: cx.new(|cx| TextInput::new("", "Найти фильм или сериал", cx)),
            season: cx.new(|cx| TextInput::new("", "Сезон", cx)),
            episode: cx.new(|cx| TextInput::new("", "Эпизод", cx)),
        }
    }
}

impl KadrView {
    pub(super) fn source_search_notice(&self) -> Option<(&'static str, Option<SettingsSection>)> {
        let Some(settings) = &self.settings else {
            return Some(("Загружаем настройки…", None));
        };
        if !settings.catalog_enabled {
            return Some((
                "Для поиска раздач Popcorn включите внешний каталог.",
                Some(SettingsSection::Catalog),
            ));
        }
        if !settings.torrents_enabled {
            return Some((
                "Для просмотра раздач разрешите BitTorrent. kadr сможет передавать части файла другим участникам.",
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
                (Ok(season), Ok(number)) if number > 0 => {
                    cx.emit(UiEvent::AssignEpisode { season, number })
                }
                _ => self.set_status(
                    UiStatus::error("Введите сезон 0–65535 и эпизод 1–65535."),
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
            .child(section_heading("Видеофайлы торрента"))
            .child(body(
                palette,
                "Выберите файл. Неоднозначную нумерацию можно исправить ниже.",
            ))
            .children(self.model.files.iter().enumerate().map(|(index, file)| {
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .when(self.model.selected_file == Some(file.index), |row| {
                        row.bg(rgb(palette.selected))
                    })
                    .child(icon(
                        "film",
                        18.,
                        if self.model.selected_file == Some(file.index) {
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
                                                " · нужна проверка"
                                            } else {
                                                ""
                                            }
                                        ),
                                        _ => {
                                            "Сезон и эпизод не определены — укажите вручную".into()
                                        }
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(palette.muted))
                            .child(bytes(file.size)),
                    )
                    .child(self.button(
                        ("choose-file", index),
                        if self.model.selected_file == Some(file.index) {
                            "Выбран"
                        } else {
                            "Выбрать"
                        },
                        Command::Emit(UiEvent::ChooseTorrentFile(file.index)),
                        self.model.selected_file == Some(file.index),
                        self.model.accepts(&UiEvent::ChooseTorrentFile(file.index)),
                        cx,
                    ))
            }))
            .when(self.model.selected_file.is_some(), |content| {
                content.child(
                    column()
                        .pt_4()
                        .child(section_heading("Исправить сезон и эпизод"))
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap_4()
                                .child(
                                    field(
                                        palette,
                                        "Сезон (0 — спецвыпуски)",
                                        inputs.season.clone(),
                                    )
                                    .flex_1()
                                    .min_w(px(180.)),
                                )
                                .child(
                                    field(palette, "Номер эпизода", inputs.episode.clone())
                                        .flex_1()
                                        .min_w(px(180.)),
                                ),
                        )
                        .child(self.button(
                            "assign-episode",
                            "Применить нумерацию",
                            Command::AssignEpisode,
                            false,
                            true,
                            cx,
                        )),
                )
            })
    }

    pub(super) fn library(&mut self, section: Section, cx: &mut Context<Self>) -> Div {
        let rows: Vec<_> = if section == Section::History {
            self.model
                .library
                .iter()
                .enumerate()
                .filter_map(|(index, row)| row.has_history().then_some(index))
                .collect()
        } else {
            (0..self.model.collection.len()).collect()
        };
        if rows.is_empty() {
            return div().size_full().child(
                div()
                    .id(("library-content", section.index()))
                    .size_full()
                    .overflow_y_scroll()
                    .child(utility_page(section, self.empty_library(section, cx))),
            );
        }

        let slot = usize::from(section == Section::History);
        let count = rows.len() + 2;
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
                            .child(page_title(section.title()))
                            .pt(px(28.))
                            .pb(px(20.))
                    } else if let Some(&row) = rows.get(index - 1) {
                        this.library_row(section, row, cx).mb_3()
                    } else {
                        this.library_footer(section, cx)
                    };
                    super::scroll_list_item(row, index, &scroll_for_row, cx)
                        .max_w(px(1400.))
                        .mx_auto()
                        .px(px(30.))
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
        let palette = self.palette;
        let history = section == Section::History;
        let (heading, message) = if history {
            (
                "История пока пуста",
                "Здесь появятся успешно открытые источники. Само открытие не подтверждает просмотр.",
            )
        } else {
            (
                "Библиотека пока пуста",
                "Добавьте фильм или сериал из каталога, сохраните свой торрент с названием или скачайте видео.",
            )
        };
        column()
            .items_center()
            .justify_center()
            .py(px(80.))
            .gap_3()
            .child(icon(
                if history { "clock" } else { "bookmark" },
                28.,
                palette.muted,
            ))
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
            .when(self.catalog_enabled(), |content| {
                content.child(div().pt_3().child(self.button(
                    "library-browse",
                    "Открыть каталог",
                    Command::OpenSearch,
                    true,
                    true,
                    cx,
                )))
            })
    }

    fn library_footer(&self, section: Section, cx: &mut Context<Self>) -> Div {
        let palette = self.palette;
        column()
            .pb(px(48.))
            .when(
                !matches!(self.model.states[section.index()], SectionState::Empty(_)),
                |content| content.child(self.state_card(section, cx)),
            )
            .when(section == Section::History, |content| content.child(div().text_size(px(10.)).text_color(rgb(palette.muted)).child(
                "Точная позиция доступна при телеметрии mpv. Открытие в браузере не подтверждает просмотр.",
            )))
    }

    fn library_row(&self, section: Section, index: usize, cx: &mut Context<Self>) -> Div {
        let palette = self.palette;
        let (row, open) = if section == Section::History {
            let row = &self.model.library[index];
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
                    MediaKind::Movie,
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
                                .child(row.details.clone()),
                        )
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(rgb(palette.muted))
                                .child(if row.completed {
                                    "Просмотр завершён".into()
                                } else {
                                    match (row.position, row.duration) {
                                        (Some(p), Some(d)) => {
                                            format!("Позиция {} / {}", time(p), time(d))
                                        }
                                        (Some(p), None) => {
                                            format!("Позиция {} · длительность неизвестна", time(p))
                                        }
                                        _ => "Позиция просмотра неизвестна".into(),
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
                    .pl(px(92.))
                    .pt_1()
                    .child(self.button(
                        ("open-library", index),
                        if row.can_resume() {
                            "Продолжить / открыть"
                        } else {
                            "Открыть"
                        },
                        Command::Emit(open),
                        true,
                        self.model.can_open_resume(),
                        cx,
                    ))
                    .when(section == Section::Library, |actions| {
                        actions.child(self.button(
                            ("remove-collection", index),
                            "Убрать из библиотеки",
                            Command::Emit(UiEvent::RemoveCollection(row.id.clone())),
                            false,
                            true,
                            cx,
                        ))
                    })
                    .when(
                        section == Section::History
                            && (!row.media_id.starts_with("source:") || row.favorite),
                        |actions| {
                            actions.child(self.button(
                                ("favorite-library", index),
                                if row.favorite {
                                    "Убрать из библиотеки"
                                } else {
                                    "В библиотеку"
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

fn field(palette: Palette, label: &'static str, input: Entity<TextInput>) -> Div {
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

pub(super) fn rate_metric(bps: Option<u64>) -> String {
    bps.map_or_else(|| "—".into(), |bps| format!("{}/с", bytes(bps)))
}

pub(super) fn transfer_progress(done: Option<u64>, total: Option<u64>) -> String {
    match (done, total) {
        (Some(done), Some(total)) if total > 0 => format!(
            "{} / {} · {:.1}%",
            bytes(done),
            bytes(total),
            (done as f64 / total as f64 * 100.).clamp(0., 100.)
        ),
        (Some(done), _) => format!("{} · общий размер неизвестен", bytes(done)),
        (None, Some(total)) => format!("Загружено · нет данных · всего {}", bytes(total)),
        (None, None) => "Объём загрузки неизвестен".into(),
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

pub(super) fn bytes(value: u64) -> String {
    for (scale, suffix) in [(1_u64 << 30, "ГиБ"), (1 << 20, "МиБ"), (1 << 10, "КиБ")] {
        if value >= scale {
            return format!("{:.1} {suffix}", value as f64 / scale as f64);
        }
    }
    format!("{value} Б")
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
            details: String::new(),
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
        assert_eq!(bytes(1024), "1.0 КиБ");
        assert_eq!(bytes(0), "0 Б");
        assert_eq!(time(3661), "1:01:01");
    }
}

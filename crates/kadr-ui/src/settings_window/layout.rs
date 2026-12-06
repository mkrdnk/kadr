use gpui::{
    Context, Div, ElementId, FontWeight, KeyDownEvent, Render, SharedString, Stateful, Window, div,
    prelude::*, px, rgb, rgba,
};

use crate::RateLimit;
use crate::{Palette, set_keyboard_focus, window_chrome};

use super::{
    Command, Confirmation, DownloadClearPreviewState, EditField, SETTINGS_WINDOW_TITLE, Setting,
    SettingsAction, SettingsCacheLimit, SettingsChange, SettingsField, SettingsIntent,
    SettingsPlayer, SettingsProvider, SettingsSection, SettingsStatus, SettingsWindow,
    ThemePreference,
    fields::{disk_value, matching, settings},
};

impl Render for SettingsWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.palette = Palette::for_window(window, cx);
        let palette = self.palette;
        self.initialize(window, cx);
        if let Some(edit) = self.focus_editor.take() {
            let input = self.controls().editors[&edit].input.clone();
            cx.focus_view(&input, window);
        }
        let narrow = window.viewport_size().width < px(550.);
        let body = self.workspace(narrow, cx);
        let content = div()
            .id("settings-window")
            .relative()
            .size_full()
            .bg(rgb(palette.background))
            .text_color(rgb(palette.text))
            .text_size(px(13.))
            .track_focus(&self.controls().root)
            .tab_group()
            .tab_stop(false)
            .capture_key_down(cx.listener(|view, _: &KeyDownEvent, _, cx| {
                set_keyboard_focus(&mut view.keyboard_focus, true, cx);
            }))
            .capture_any_mouse_down(cx.listener(|view, _, _, cx| {
                set_keyboard_focus(&mut view.keyboard_focus, false, cx);
            }))
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                view.on_key_down(event, window, cx)
            }))
            .child(body)
            .when_some(self.confirmation.as_ref(), |root, confirmation| {
                root.child(self.confirmation_view(confirmation, cx))
            });
        window_chrome::frame(
            window,
            palette,
            SETTINGS_WINDOW_TITLE,
            content,
            cx.listener(|_, _, _, cx| cx.emit(SettingsIntent::Close)),
        )
    }
}

impl SettingsWindow {
    fn workspace(&mut self, narrow: bool, cx: &mut Context<Self>) -> Div {
        let navigation = self.navigation(narrow, cx);
        let content = self.content(narrow, cx);
        div()
            .size_full()
            .flex()
            .when(narrow, |workspace| workspace.flex_col())
            .child(navigation)
            .child(content)
    }

    fn navigation(&self, narrow: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        let palette = self.palette;
        let controls = self.controls();
        let rail = button_bar()
            .gap(px(2.))
            .when(!narrow, |rail| rail.flex_col())
            .children(SettingsSection::ALL.into_iter().map(|section| {
                let selected = self.query.trim().is_empty() && section == self.section;
                let button = self
                    .button(
                        section.id(),
                        section.title(),
                        ButtonKind::Choice(selected),
                        true,
                        Command::Section(section),
                        cx,
                    )
                    .track_focus(&controls.navigation[&section]);
                if narrow {
                    button
                } else {
                    button.justify_start().w_full()
                }
            }));

        column()
            .id("settings-navigation")
            .flex_shrink_0()
            .gap(px(14.))
            .p(px(12.))
            .bg(rgb(palette.sidebar))
            .border_color(rgb(palette.border))
            .when(narrow, |rail| rail.w_full().max_h(px(180.)).border_b_1())
            .when(!narrow, |rail| rail.w(px(184.)).border_r_1())
            .overflow_y_scroll()
            .child(controls.search.clone())
            .child(rail)
    }

    fn content(&mut self, narrow: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        let palette = self.palette;
        let searching = !self.query.trim().is_empty();
        let mut content = column()
            .id("settings-content")
            .flex_1()
            .min_h_0()
            .min_w_0()
            .px(px(if narrow { 14. } else { 23. }))
            .py(px(15.))
            .overflow_y_scroll()
            .track_scroll(&self.scroll);
        let mut index = 0;
        if let Some(error) = &self.model.config_error {
            content = content.child(
                column()
                    .flex_shrink_0()
                    .gap_2()
                    .mb_3()
                    .p_3()
                    .rounded(px(6.))
                    .bg(rgb(palette.panel))
                    .child(div().text_color(rgb(palette.error)).child(error.clone()))
                    .child(self.actions(
                        &[(
                            "recover-config",
                            "Восстановить настройки…",
                            SettingsAction::RecoverConfig,
                        )],
                        cx,
                    )),
            );
            index += 1;
        }

        self.visible_rows.clear();
        for section in SettingsSection::ALL {
            let rows = if searching {
                matching(section, &self.query)
            } else if section == self.section {
                settings(section).to_vec()
            } else {
                continue;
            };
            if rows.is_empty() {
                continue;
            }
            content = content.child(
                div()
                    .flex_shrink_0()
                    .pt(px(if index == 0 { 0. } else { 9. }))
                    .pb(px(7.))
                    .text_size(px(19.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(section.title()),
            );
            index += 1;
            for row in rows {
                self.visible_rows.push((index, row));
                content = content.child(self.row(row, narrow, cx));
                index += 1;
            }
        }
        if self.visible_rows.is_empty() {
            content = content.child(body(palette, "Настройки не найдены."));
        }
        content
    }

    fn row(&self, setting: Setting, narrow: bool, cx: &mut Context<Self>) -> Div {
        let palette = self.palette;
        let title = div().font_weight(FontWeight::MEDIUM).child(setting.title());
        let mut row = column()
            .flex_shrink_0()
            .track_focus(&self.controls().rows[&setting])
            .tab_stop(false)
            .gap(px(6.))
            .py(px(10.))
            .border_t_1()
            .border_color(rgb(palette.border))
            .when(self.keyboard_focus, |row| {
                row.focus(move |style| style.border_color(rgb(palette.focus)))
            });
        if setting == Setting::Field(SettingsField::Theme) {
            let controls = self.field(SettingsField::Theme, cx);
            return row
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .when(narrow, |line| line.flex_col().items_start())
                        .when(!narrow, |line| line.items_center().justify_between())
                        .child(title)
                        .child(controls),
                )
                .children(status(
                    palette,
                    self.field_status(SettingsField::Theme),
                    "Сохранено",
                ));
        }
        row = row.child(title);
        match setting {
            Setting::Field(field) => row = row.child(self.field(field, cx)),
            Setting::Providers => {
                row = row.child(body(palette, "Trakt предоставляет карточки фильмов и сериалов, рейтинги и изображения. Popcorn ищет раздачи по идентификатору IMDb выбранного фильма или сериала."))
                    .child(body(palette, "kadr uses Trakt but is not endorsed or certified by Trakt."))
                    .child(self.actions(&[
                        ("about-trakt", "Trakt", SettingsAction::OpenProvider(SettingsProvider::Trakt)),
                        ("about-popcorn", "О данных Popcorn", SettingsAction::OpenProvider(SettingsProvider::Popcorn)),
                    ], cx));
            }
            Setting::Disk => {
                let stats = &self.model.cache_stats;
                let limit = match (stats.limit_bytes, stats.used_bytes) {
                    (None, Some(_)) => "Авто".into(),
                    (limit, _) => disk_value(limit),
                };
                row = row.child(
                    button_bar()
                        .gap(px(16.))
                        .child(disk_stat(
                            palette,
                            "Занято кэшем",
                            disk_value(stats.used_bytes),
                        ))
                        .child(disk_stat(palette, "Лимит кэша", limit))
                        .child(disk_stat(
                            palette,
                            "Свободно на диске",
                            disk_value(stats.free_bytes),
                        )),
                );
            }
            Setting::ClearCache => {
                row = row.child(body(palette, "Освобождает место, занятое временными файлами. Активный кэш и сохранённые видео остаются."))
                    .child(self.actions(&[("clear-cache", "Очистить кэш…", SettingsAction::ClearCache)], cx));
            }
            Setting::DownloadsFolder => {
                row = row
                    .child(body(
                        palette,
                        self.model
                            .downloads_folder
                            .as_deref()
                            .unwrap_or("Путь к папке скачанного недоступен.")
                            .to_owned(),
                    ))
                    .child(self.actions(
                        &[(
                            "choose-downloads-folder",
                            "Выбрать папку…",
                            SettingsAction::ChooseDownloadsFolder,
                        )],
                        cx,
                    ));
            }
            Setting::ClearDownloads => {
                let message = match self.download_clear_preview {
                    DownloadClearPreviewState::Pending(_) => Some("Проверка скачанных видео…"),
                    _ if !self.model.downloads_clear_available => {
                        Some("Очистка скачанного сейчас недоступна.")
                    }
                    DownloadClearPreviewState::Empty => Some("Нет скачанных видео для удаления."),
                    DownloadClearPreviewState::Idle => None,
                };
                row = row
                    .child(self.actions(
                        &[(
                            "clear-downloads",
                            "Очистить скачанное…",
                            SettingsAction::ClearDownloads,
                        )],
                        cx,
                    ))
                    .when_some(message, |row, message| row.child(body(palette, message)));
            }
            Setting::ClearHistory => {
                row = row
                    .child(body(
                        palette,
                        "Удаляет записи о просмотрах и сохранённые позиции воспроизведения.",
                    ))
                    .when(self.model.playback_active, |row| {
                        row.child(body(palette, "Доступно после остановки воспроизведения."))
                    })
                    .child(self.actions(
                        &[(
                            "clear-history",
                            "Очистить историю…",
                            SettingsAction::ClearHistory,
                        )],
                        cx,
                    ));
            }
            Setting::Application => {
                row = row
                    .child(body(
                        palette,
                        format!("Версия {} · GPL-3.0-only", self.model.version),
                    ))
                    .child(self.actions(
                        &[
                            ("open-github", "GitHub", SettingsAction::OpenGitHub),
                            ("open-license", "Лицензия Kadr", SettingsAction::OpenLicense),
                        ],
                        cx,
                    ));
            }
            Setting::Notices => {
                row = row.child(self.actions(
                    &[(
                        "third-party-notices",
                        "Открыть уведомления",
                        SettingsAction::OpenThirdPartyNotices,
                    )],
                    cx,
                ));
            }
            Setting::Config => {
                row = row
                    .child(body(
                        palette,
                        self.model
                            .config_path
                            .as_deref()
                            .unwrap_or("Путь к файлу недоступен.")
                            .to_owned(),
                    ))
                    .child(self.actions(
                        &[
                            (
                                "open-config",
                                "Открыть settings.toml",
                                SettingsAction::OpenConfig,
                            ),
                            (
                                "copy-config-path",
                                "Скопировать путь",
                                SettingsAction::CopyConfigPath,
                            ),
                        ],
                        cx,
                    ));
            }
            Setting::Reset(section) => {
                row = row.child(self.actions(
                    &[(
                        section.id(),
                        "Восстановить значения…",
                        SettingsAction::Reset(section),
                    )],
                    cx,
                ));
            }
        }
        row
    }

    fn field(&self, field: SettingsField, cx: &mut Context<Self>) -> Div {
        let palette = self.palette;
        let values = &self.model.values;
        let enabled = self.field_available(field);
        let controls = match field {
            SettingsField::Theme => return self.theme(cx),
            SettingsField::Player => self.player(cx),
            SettingsField::Quality => self.quality(cx),
            SettingsField::Audio => column()
                .gap_2()
                .child(body(palette, "Укажите код языка дорожки, например ru или en. Пустое поле оставляет выбор плееру."))
                .child(self.editor(EditField::Audio, "apply-audio", cx)),
            SettingsField::Subtitles => column()
                .gap_2()
                .child(body(palette, "Начальный режим субтитров в mpv и VLC."))
                .child(self.choices([
                    ("subtitles-auto", "Как в плеере", !values.subtitles_off, SettingsChange::SubtitlesOff(false)),
                    ("subtitles-off", "Выключены", values.subtitles_off, SettingsChange::SubtitlesOff(true)),
                ], cx)),
            SettingsField::PrefetchNextEpisode => column()
                .gap_2()
                .child(body(palette, "Готовит начальный буфер следующей серии во время просмотра с учётом места на диске и сетевых лимитов."))
                .child(self.toggle("prefetch", values.prefetch_next_episode, enabled, SettingsChange::PrefetchNextEpisode(!values.prefetch_next_episode), cx)),
            SettingsField::CatalogEnabled => column()
                .gap_2()
                .child(body(palette, "Загружает каталог и изображения Trakt и ищет раздачи Popcorn. Ручные источники и локальная библиотека доступны отдельно."))
                .child(self.toggle("external-catalog", values.catalog_enabled, enabled, SettingsChange::CatalogEnabled(!values.catalog_enabled), cx))
                .when(!self.model.catalog_available, |row| {
                    row.child(div().text_color(rgb(palette.warning)).child("Каталог Trakt недоступен в этой сборке. Поиск раздач Popcorn доступен для сохранённых карточек с IMDb."))
                }),
            SettingsField::TorrentsEnabled => column()
                .gap_2()
                .child(body(palette, "Нужен для просмотра раздач. BitTorrent может передавать загруженные части файла другим участникам."))
                .child(button_bar().child(self.button(
"torrent-consent",
                    if values.torrents_enabled { "Отключить BitTorrent" } else { "Разрешить BitTorrent…" },
                    ButtonKind::Action,
                    enabled,
                    Command::Change(SettingsChange::TorrentsEnabled(!values.torrents_enabled)),
                    cx,
                ))),
            SettingsField::Download => self.rate(EditField::Download, values.download, cx),
            SettingsField::Upload => self.rate(EditField::Upload, values.upload, cx),
            SettingsField::MaxPeers => column()
                .gap_2()
                .child(body(palette, "Максимум одновременных соединений BitTorrent."))
                .child(self.editor(EditField::MaxPeers, "apply-peers", cx)),
            SettingsField::Proxy => column()
                .gap_2()
                .child(body(palette, "Используется для Trakt, постеров и Popcorn. Поддерживаются http://, https://, socks5:// и socks5h:// без логина и пароля. Пустое поле включает прямое соединение."))
                .child(body(palette, "BitTorrent, HTTP-видео и внешние плееры используют свои соединения. Если прокси недоступен, запросы каталога завершаются ошибкой."))
                .child(self.editor(EditField::Proxy, "apply-proxy", cx)),
            SettingsField::CacheLimit => self.cache_limit(cx),
            SettingsField::CacheFolder => column()
                .gap_2()
                .child(body(palette, self.model.cache_folder.as_deref().unwrap_or("Папка кэша недоступна.").to_owned()))
                .when_some(self.model.effective_cache_folder.as_deref(), |row, folder| {
                    row.child(body(palette, format!("Действующая папка · {folder}")))
                })
                .child(self.actions(&[
                    ("choose-cache-folder", "Выбрать папку…", SettingsAction::ChooseCacheFolder),
                    ("open-cache-folder", if self.model.effective_cache_folder.is_some() {
                        "Открыть действующую папку"
                    } else {
                        "Открыть папку"
                    }, SettingsAction::OpenCacheFolder),
                ], cx)),
        };
        controls.children(status(palette, self.field_status(field), "Сохранено"))
    }

    fn theme(&self, cx: &mut Context<Self>) -> Div {
        let current = self.model.values.theme;
        self.choices(
            [
                ("theme-system", "Системная", ThemePreference::System),
                ("theme-light", "Светлая", ThemePreference::Light),
                ("theme-dark", "Тёмная", ThemePreference::Dark),
            ]
            .map(|(id, label, theme)| (id, label, theme == current, SettingsChange::Theme(theme))),
            cx,
        )
        .gap(px(2.))
        .p(px(2.))
        .rounded(px(6.))
        .bg(rgb(self.palette.panel))
    }

    fn player(&self, cx: &mut Context<Self>) -> Div {
        let palette = self.palette;
        let player = self.model.values.player;
        column()
            .gap_2()
            .child(body(palette, "Авто запускает mpv, а при его отсутствии — VLC."))
            .child(self.choices([
                ("player-auto", "Авто", player == SettingsPlayer::Auto, SettingsChange::Player(SettingsPlayer::Auto)),
                ("player-mpv", "mpv", player == SettingsPlayer::Mpv, SettingsChange::Player(SettingsPlayer::Mpv)),
                ("player-vlc", "VLC", player == SettingsPlayer::Vlc, SettingsChange::Player(SettingsPlayer::Vlc)),
                ("player-browser", "Браузер", player == SettingsPlayer::Browser, SettingsChange::Player(SettingsPlayer::Browser)),
            ], cx))
            .when(player == SettingsPlayer::Browser, |row| {
                row.child(div().text_color(rgb(palette.warning)).child("Ограничения браузера"))
                    .child(body(palette, "Возможность просмотра зависит от контейнера и кодеков. Браузер не сообщает Kadr позицию просмотра; настройки дорожек и субтитров Kadr не применяются. Для просмотра рекомендуются mpv или VLC."))
            })
    }

    fn quality(&self, cx: &mut Context<Self>) -> Div {
        let palette = self.palette;
        let current = self.model.values.quality.as_deref();
        let choices = [
            ("quality-auto", "Авто", None),
            ("quality-480", "480p", Some("480p")),
            ("quality-720", "720p", Some("720p")),
            ("quality-1080", "1080p", Some("1080p")),
            ("quality-1440", "1440p", Some("1440p")),
            ("quality-2160", "2160p", Some("2160p")),
        ];
        let custom =
            current.filter(|quality| !choices.iter().any(|(_, _, value)| *value == Some(quality)));
        column()
            .gap_2()
            .child(body(
                palette,
                "Предпочтительное разрешение при выборе раздачи.",
            ))
            .child(self.choices(
                choices.map(|(id, label, value)| {
                    (
                        id,
                        label,
                        current == value,
                        SettingsChange::Quality(value.map(str::to_owned)),
                    )
                }),
                cx,
            ))
            .when_some(custom, |row, quality| {
                row.child(body(palette, format!("Текущее разрешение: {quality}")))
            })
    }

    fn choices<'a>(
        &self,
        choices: impl IntoIterator<Item = (&'static str, &'a str, bool, SettingsChange)>,
        cx: &mut Context<Self>,
    ) -> Div {
        button_bar().children(choices.into_iter().map(|(id, label, selected, change)| {
            self.button(
                id,
                label.to_owned(),
                ButtonKind::Choice(selected),
                self.field_available(change.field()),
                Command::Change(change),
                cx,
            )
        }))
    }

    fn rate(&self, edit: EditField, rate: RateLimit, cx: &mut Context<Self>) -> Div {
        let custom = self.custom.contains(&edit) || matches!(rate, RateLimit::Bps(_));
        let change = |rate| {
            if edit == EditField::Download {
                SettingsChange::Download(rate)
            } else {
                SettingsChange::Upload(rate)
            }
        };
        let (paused, unlimited, limited, save) = if edit == EditField::Download {
            (
                "download-paused",
                "download-unlimited",
                "download-custom",
                "apply-download",
            )
        } else {
            (
                "upload-paused",
                "upload-unlimited",
                "upload-custom",
                "apply-upload",
            )
        };
        let switches = self.choices(
            [
                (
                    paused,
                    "Пауза",
                    !custom && rate == RateLimit::Paused,
                    change(RateLimit::Paused),
                ),
                (
                    unlimited,
                    "Без лимита",
                    !custom && rate == RateLimit::Unlimited,
                    change(RateLimit::Unlimited),
                ),
            ],
            cx,
        );
        column()
            .gap_2()
            .child(switches.child(self.button(
                limited,
                "Вручную",
                ButtonKind::Choice(custom),
                self.field_available(edit.field()),
                Command::Custom(edit),
                cx,
            )))
            .when(custom, |row| row.child(self.editor(edit, save, cx)))
    }

    fn cache_limit(&self, cx: &mut Context<Self>) -> Div {
        let palette = self.palette;
        let edit = EditField::CacheLimit;
        let custom = self.custom.contains(&edit)
            || matches!(self.model.values.cache_limit, SettingsCacheLimit::Fixed(_));
        column()
            .gap_2()
            .child(body(
                palette,
                "Авто подбирает размер кэша с учётом свободного места на диске.",
            ))
            .child(
                self.choices(
                    [(
                        "cache-auto",
                        "Авто",
                        !custom,
                        SettingsChange::CacheLimit(SettingsCacheLimit::Auto),
                    )],
                    cx,
                )
                .child(self.button(
                    "cache-fixed",
                    "Фиксированный",
                    ButtonKind::Choice(custom),
                    self.field_available(edit.field()),
                    Command::Custom(edit),
                    cx,
                )),
            )
            .when(custom, |row| {
                row.child(self.editor(edit, "apply-cache-limit", cx))
            })
    }

    fn editor(&self, edit: EditField, id: &'static str, cx: &mut Context<Self>) -> Div {
        let palette = self.palette;
        let unit = match edit {
            EditField::Download | EditField::Upload => Some("МиБ/с"),
            EditField::CacheLimit => Some("ГиБ"),
            _ => None,
        };
        if self.model.config_error.is_some() {
            return body(palette, edit.value(&self.model));
        }
        let input = self.controls().editors[&edit].input.clone();
        button_bar()
            .child(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .w(px(if edit == EditField::Proxy { 230. } else { 103. }))
                            .max_w_full()
                            .child(input),
                    )
                    .children(unit.map(|unit| body(palette, unit))),
            )
            .child(self.button(
                id,
                "Сохранить",
                ButtonKind::Action,
                self.field_available(edit.field()),
                Command::Save(edit),
                cx,
            ))
    }

    fn actions(
        &self,
        actions: &[(&'static str, &'static str, SettingsAction)],
        cx: &mut Context<Self>,
    ) -> Div {
        let palette = self.palette;
        column()
            .gap_1()
            .child(
                button_bar().children(actions.iter().map(|&(id, label, action)| {
                    let id = ElementId::Name(format!("action-{id}").into());
                    self.button(
                        id,
                        label,
                        ButtonKind::Action,
                        self.action_available(action),
                        Command::Action(action),
                        cx,
                    )
                })),
            )
            .children(actions.iter().filter_map(|&(_, _, action)| {
                let label = match action {
                    SettingsAction::CopyConfigPath => "Путь скопирован",
                    SettingsAction::ChooseDownloadsFolder => "Папка сохранена",
                    SettingsAction::ClearDownloads => "Скачанные видео удалены",
                    _ => "Готово",
                };
                status(palette, self.action_status.get(&action), label)
            }))
    }

    fn confirmation_view(&self, confirmation: &Confirmation, cx: &mut Context<Self>) -> Div {
        let palette = self.palette;
        let (title, description, accept) = match confirmation {
            Confirmation::CacheFolder { .. } => (
                "Сменить папку кэша?",
                "При очистке приложение удалит только неактивные временные данные из прежнего кэша. Сохранённые видео останутся.",
                "Оставить данные",
            ),
            Confirmation::Torrents(true) => (
                "Разрешить обмен BitTorrent?",
                "Во время работы BitTorrent приложение может отдавать загруженные части файла другим участникам. Лимиты загрузки и отдачи можно изменить в разделе «Сеть».",
                "Разрешить",
            ),
            Confirmation::Torrents(false) => (
                "Отключить обмен BitTorrent?",
                "Текущий просмотр остановится, если он использует BitTorrent.",
                "Отключить",
            ),
            Confirmation::ClearDownloads { .. } => (
                "Очистить скачанное?",
                "Приложение удалит скачанные копии с диска.",
                "Удалить скачанное",
            ),
            Confirmation::Action(SettingsAction::ClearCache) => (
                "Очистить кэш?",
                "Приложение удалит временные файлы, которые сейчас не используются. Сохранённые видео останутся.",
                "Очистить кэш",
            ),
            Confirmation::Action(SettingsAction::ClearHistory) => (
                "Очистить историю просмотров?",
                "Приложение удалит записи о просмотрах и сохранённые позиции воспроизведения.",
                "Очистить историю",
            ),
            Confirmation::Action(SettingsAction::Reset(SettingsSection::Network))
                if self.model.playback_active && self.model.values.torrents_enabled =>
            {
                (
                    "Сбросить настройки сети?",
                    "Будут восстановлены значения по умолчанию. BitTorrent отключится. Если он используется для текущего просмотра, просмотр остановится.",
                    "Сбросить",
                )
            }
            Confirmation::Action(SettingsAction::Reset(_)) => (
                "Сбросить настройки раздела?",
                "Приложение вернёт настройкам раздела значения по умолчанию.",
                "Сбросить",
            ),
            Confirmation::Action(SettingsAction::RecoverConfig) => (
                "Восстановить файл настроек?",
                "Приложение запишет настройки по умолчанию в settings.toml. Проверьте содержимое файла, если вы редактировали его вручную.",
                "Восстановить",
            ),
            Confirmation::Action(_) => unreachable!("confirmation action"),
        };
        let cancel = self
            .button(
                "confirm-cancel",
                "Отмена",
                ButtonKind::Action,
                true,
                Command::Cancel,
                cx,
            )
            .track_focus(&self.controls().cancel);
        let can_confirm = !matches!(confirmation, Confirmation::ClearDownloads { .. })
            || self.action_available(SettingsAction::ClearDownloads);
        let confirm = self
            .button(
                "confirm-submit",
                accept,
                ButtonKind::Primary,
                can_confirm,
                Command::Confirm,
                cx,
            )
            .track_focus(&self.controls().confirm);
        let (paths, buttons) = if let Confirmation::CacheFolder {
            effective,
            selected,
        } = confirmation
        {
            let paths = [
                body(palette, format!("Текущая папка\n{effective}")),
                body(palette, format!("Новая папка\n{selected}")),
            ];
            let clear = self
                .button(
                    "confirm-clear-old-cache",
                    "Очистить прежний кэш",
                    ButtonKind::Action,
                    true,
                    Command::ClearOldCache,
                    cx,
                )
                .track_focus(&self.controls().clear_old_cache);
            (
                Some(paths),
                button_bar().child(confirm).child(clear).child(cancel),
            )
        } else {
            (None, button_bar().child(cancel).child(confirm))
        };
        let deferred = paths.is_some() && self.model.playback_active;
        div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .p_4()
            .flex()
            .items_center()
            .justify_center()
            .bg(rgba(0x000000a0))
            .occlude()
            .child(
                column()
                    .id("settings-confirmation")
                    .w_full()
                    .max_w(px(448.))
                    .max_h_full()
                    .overflow_y_scroll()
                    .gap_3()
                    .p_4()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(rgb(palette.border))
                    .bg(rgb(palette.dialog))
                    .child(
                        div()
                            .text_size(px(19.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .children(paths.into_iter().flatten())
                    .when(deferred, |dialog| {
                        dialog.child(body(
                            palette,
                            "Папка сменится после завершения текущего сеанса.",
                        ))
                    })
                    .child(body(palette, description))
                    .when_some(
                        match confirmation {
                            Confirmation::ClearDownloads { preview, .. } => Some(preview),
                            _ => None,
                        },
                        |dialog, preview| {
                            dialog.child(
                                button_bar()
                                    .gap(px(16.))
                                    .child(disk_stat(palette, "Фильмы", preview.films.to_string()))
                                    .child(disk_stat(
                                        palette,
                                        "Серии",
                                        preview.episodes.to_string(),
                                    ))
                                    .child(disk_stat(
                                        palette,
                                        "Размер, байт",
                                        preview.bytes.to_string(),
                                    )),
                            )
                        },
                    )
                    .when(!can_confirm, |dialog| {
                        dialog.child(body(palette, "Очистка скачанного сейчас недоступна."))
                    })
                    .child(buttons),
            )
    }
    fn toggle(
        &self,
        id: &'static str,
        on: bool,
        enabled: bool,
        change: SettingsChange,
        cx: &mut Context<Self>,
    ) -> Div {
        let kind = if on {
            ButtonKind::Choice(true)
        } else {
            ButtonKind::Action
        };
        button_bar().child(self.button(
            id,
            if on {
                "Включено"
            } else {
                "Выключено"
            },
            kind,
            enabled,
            Command::Change(change),
            cx,
        ))
    }

    fn button(
        &self,
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        kind: ButtonKind,
        enabled: bool,
        command: Command,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let palette = self.palette;
        let (background, foreground, hover, focus) = match kind {
            ButtonKind::Action => (
                Some(palette.elevated),
                palette.text,
                palette.hover,
                palette.focus,
            ),
            ButtonKind::Choice(false) => (None, palette.muted, palette.hover, palette.focus),
            ButtonKind::Choice(true) => (
                Some(palette.selected),
                palette.accent,
                palette.selected_hover,
                palette.focus,
            ),
            ButtonKind::Primary => (
                Some(palette.primary),
                palette.primary_text,
                palette.primary_hover,
                palette.primary_text,
            ),
        };
        div()
            .id(id)
            .min_h(px(30.))
            .px(px(9.))
            .py(px(4.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(5.))
            .border_1()
            .border_color(rgba(0))
            .when_some(background, |button, color| button.bg(rgb(color)))
            .text_color(rgb(foreground))
            .tab_index(0)
            .tab_stop(enabled)
            .when(!enabled, |button| button.opacity(0.65))
            .when(enabled, |button| {
                button
                    .cursor_pointer()
                    .hover(move |style| style.bg(rgb(hover)))
                    .when(self.keyboard_focus, |button| {
                        button.focus(move |style| style.border_color(rgb(focus)))
                    })
                    .on_click(cx.listener(move |view, event, window, cx| {
                        if matches!(event, gpui::ClickEvent::Mouse(_)) {
                            set_keyboard_focus(&mut view.keyboard_focus, false, cx);
                        }
                        view.dispatch(command.clone(), window, cx);
                    }))
            })
            .child(label.into())
    }
}

enum ButtonKind {
    Action,
    Choice(bool),
    Primary,
}

fn column() -> Div {
    div().flex().flex_col().min_w_0()
}

fn body(palette: Palette, text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(12.))
        .line_height(px(17.))
        .text_color(rgb(palette.muted))
        .child(text.into())
}

fn button_bar() -> Div {
    div().flex().flex_wrap().items_center().gap(px(6.))
}

fn status(palette: Palette, status: Option<&SettingsStatus>, applied: &'static str) -> Option<Div> {
    let (label, color): (SharedString, _) = match status {
        None | Some(SettingsStatus::Idle) => return None,
        Some(SettingsStatus::Applying) => ("Применяется…".into(), palette.muted),
        Some(SettingsStatus::Applied) => (applied.into(), palette.accent),
        Some(SettingsStatus::NextSession) => (
            "Сохранено. Вступит в силу со следующего сеанса.".into(),
            palette.warning,
        ),
        Some(SettingsStatus::Error(message)) => (message.clone().into(), palette.error),
    };
    Some(div().text_size(px(12.)).text_color(rgb(color)).child(label))
}

fn disk_stat(palette: Palette, label: &'static str, value: String) -> Div {
    column()
        .gap_1()
        .child(body(palette, label))
        .child(div().child(value))
}

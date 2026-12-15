use std::rc::Rc;

use gpui::{
    Context, Div, ElementId, Focusable, FontWeight, KeyDownEvent, Render, SharedString, Stateful,
    Window, div, prelude::*, px, rgb, rgba,
};

use crate::RateLimit;
use crate::{
    Language, Palette, set_keyboard_focus,
    spatial::{Direction, MoveDown, MoveLeft, MoveRight, MoveUp, Select},
    window_chrome,
};

use super::{
    Command, Confirmation, DownloadClearPreviewState, EditField, Setting, SettingsAction,
    SettingsCacheLimit, SettingsChange, SettingsField, SettingsIntent, SettingsPlayer,
    SettingsProvider, SettingsSection, SettingsStatus, SettingsWindow, ThemePreference,
    fields::{disk_value, matching, settings},
    navigation::{CONFIRMATION_SCOPE, SETTINGS_SCOPE},
    settings_window_title,
};

impl Render for SettingsWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.palette = Palette::for_window(window, cx);
        let palette = self.palette;
        self.initialize(window, cx);
        self.spatial.begin_frame(SETTINGS_SCOPE);
        if self.confirmation.is_some() {
            self.spatial.set_scope(CONFIRMATION_SCOPE);
        }
        if let Some(edit) = self.focus_editor.take() {
            let input = self.controls().editors[&edit].input.clone();
            cx.focus_view(&input, window);
        }
        let narrow = window.viewport_size().width < px(550.);
        let body = self.workspace(narrow, cx);
        let content = div()
            .id("settings-window")
            .key_context("KadrSpatial")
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
            .capture_any_mouse_down(cx.listener(|view, _, window, cx| {
                view.spatial.clear(window);
                set_keyboard_focus(&mut view.keyboard_focus, false, cx);
            }))
            .on_action(cx.listener(|view, _: &MoveUp, window, cx| {
                view.keyboard_navigate(Direction::Up, window, cx);
            }))
            .on_action(cx.listener(|view, _: &MoveDown, window, cx| {
                view.keyboard_navigate(Direction::Down, window, cx);
            }))
            .on_action(cx.listener(|view, _: &MoveLeft, window, cx| {
                view.keyboard_navigate(Direction::Left, window, cx);
            }))
            .on_action(cx.listener(|view, _: &MoveRight, window, cx| {
                view.keyboard_navigate(Direction::Right, window, cx);
            }))
            .on_action(cx.listener(|view, _: &Select, window, cx| {
                view.spatial.select(false, window, cx);
            }))
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                view.on_key_down(event, window, cx)
            }))
            .child(body)
            .when_some(self.confirmation.as_ref(), |root, confirmation| {
                let dialog = self.confirmation_view(confirmation, cx);
                root.child(self.spatial.scoped(CONFIRMATION_SCOPE, dialog))
            });
        window_chrome::frame(
            window,
            palette,
            settings_window_title(self.language()),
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
            .child(self.spatial.scroll(navigation, &self.navigation_scroll))
            .child(self.spatial.scroll(content, &self.scroll))
    }

    fn navigation(&self, narrow: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        let palette = self.palette;
        let controls = self.controls();
        let rail = button_bar()
            .gap(px(2.))
            .when(!narrow, |rail| rail.flex_col())
            .children(SettingsSection::ALL.into_iter().map(|section| {
                let selected = self.query.trim().is_empty() && section == self.section;
                let button = self.button(
                    section.id(),
                    section.title(self.language()),
                    ButtonKind::Choice(selected),
                    true,
                    Command::Section(section),
                    cx,
                );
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
            .child(
                self.spatial.observe_focus(
                    div()
                        .id("settings-search-focus")
                        .child(controls.search.clone()),
                    "settings-search-focus",
                    &controls.search.read(cx).focus_handle(cx),
                    false,
                    |_, _| {},
                ),
            )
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
            .overflow_y_scroll();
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
                    .child(
                        self.actions(
                            &[(
                                "recover-config",
                                self.language()
                                    .text("Восстановить настройки…", "Recover settings…"),
                                SettingsAction::RecoverConfig,
                            )],
                            cx,
                        ),
                    ),
            );
            index += 1;
        }

        self.visible_rows.clear();
        for section in SettingsSection::ALL {
            let rows = if searching {
                matching(self.language(), section, &self.query)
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
                    .child(section.title(self.language())),
            );
            index += 1;
            for row in rows {
                self.visible_rows.push((index, row));
                content = content.child(self.row(row, narrow, cx));
                index += 1;
            }
        }
        if self.visible_rows.is_empty() {
            content = content.child(body(
                palette,
                self.language()
                    .text("Настройки не найдены.", "No settings found."),
            ));
        }
        content
    }

    fn row(&self, setting: Setting, narrow: bool, cx: &mut Context<Self>) -> Div {
        let palette = self.palette;
        let title = div()
            .font_weight(FontWeight::MEDIUM)
            .child(setting.title(self.language()));
        let mut row = column()
            .flex_shrink_0()
            .track_focus(&self.controls().rows[&setting])
            .tab_stop(false)
            .gap(px(6.))
            .py(px(10.))
            .border_t_1()
            .border_color(rgb(palette.border))
            .when(self.keyboard_focus && !self.spatial.is_active(), |row| {
                row.focus(move |style| style.border_color(rgb(palette.focus)))
            });
        if let Setting::Field(field @ (SettingsField::Theme | SettingsField::Language)) = setting {
            let controls = self.field(field, cx);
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
                    self.language(),
                    palette,
                    self.field_status(field),
                    self.language().text("Сохранено", "Saved"),
                ));
        }
        row = row.child(title);
        match setting {
            Setting::Field(field) => row = row.child(self.field(field, cx)),
            Setting::RemotePairing => row = row.child(self.remote_pairing(cx)),
            Setting::RemoteDevices => row = row.child(self.remote_devices(cx)),
            Setting::Providers => {
                row = row.child(body(palette, self.language().text("Trakt предоставляет карточки фильмов и сериалов, рейтинги и изображения. Popcorn ищет раздачи по идентификатору IMDb выбранного фильма или сериала.", "Trakt provides movie and TV metadata, ratings, and images. Popcorn finds releases by the selected title’s IMDb ID.")))
                    .child(body(palette, "kadr uses Trakt but is not endorsed or certified by Trakt."))
                    .child(self.actions(&[
                        ("about-trakt", "Trakt", SettingsAction::OpenProvider(SettingsProvider::Trakt)),
                        ("about-popcorn", self.language().text("О данных Popcorn", "About Popcorn data"), SettingsAction::OpenProvider(SettingsProvider::Popcorn)),
                    ], cx));
            }
            Setting::Disk => {
                let stats = &self.model.cache_stats;
                let limit = match (stats.limit_bytes, stats.used_bytes) {
                    (None, Some(_)) => self.language().text("Авто", "Auto").into(),
                    (limit, _) => disk_value(self.language(), limit),
                };
                row = row.child(
                    button_bar()
                        .gap(px(16.))
                        .child(disk_stat(
                            palette,
                            self.language().text("Занято кэшем", "Cache used"),
                            disk_value(self.language(), stats.used_bytes),
                        ))
                        .child(disk_stat(
                            palette,
                            self.language().text("Лимит кэша", "Cache limit"),
                            limit,
                        ))
                        .child(disk_stat(
                            palette,
                            self.language().text("Свободно на диске", "Free disk space"),
                            disk_value(self.language(), stats.free_bytes),
                        )),
                );
            }
            Setting::ClearCache => {
                row = row.child(body(palette, self.language().text("Освобождает место, занятое временными файлами. Активный кэш и сохранённые видео остаются.", "Free up space by deleting unused temporary files. This keeps active cache files and saved videos.")))
                    .child(self.actions(&[("clear-cache", self.language().text("Очистить кэш…", "Clear cache…"), SettingsAction::ClearCache)], cx));
            }
            Setting::DownloadsFolder => {
                row = row
                    .child(body(
                        palette,
                        self.model
                            .downloads_folder
                            .as_deref()
                            .unwrap_or(self.language().text(
                                "Путь к папке скачанного недоступен.",
                                "The download folder path is unavailable.",
                            ))
                            .to_owned(),
                    ))
                    .child(self.actions(
                        &[(
                            "choose-downloads-folder",
                            self.language().text("Выбрать папку…", "Choose folder…"),
                            SettingsAction::ChooseDownloadsFolder,
                        )],
                        cx,
                    ));
            }
            Setting::ClearDownloads => {
                let message = match self.download_clear_preview {
                    DownloadClearPreviewState::Pending(_) => Some(
                        self.language()
                            .text("Проверка скачанных видео…", "Checking downloaded videos…"),
                    ),
                    _ if !self.model.downloads_clear_available => Some(self.language().text(
                        "Очистка скачанного сейчас недоступна.",
                        "Download cleanup is unavailable right now.",
                    )),
                    DownloadClearPreviewState::Empty => Some(self.language().text(
                        "Нет скачанных видео для удаления.",
                        "There are no downloaded videos to delete.",
                    )),
                    DownloadClearPreviewState::Idle => None,
                };
                row = row
                    .child(
                        self.actions(
                            &[(
                                "clear-downloads",
                                self.language()
                                    .text("Очистить скачанное…", "Delete downloads…"),
                                SettingsAction::ClearDownloads,
                            )],
                            cx,
                        ),
                    )
                    .when_some(message, |row, message| row.child(body(palette, message)));
            }
            Setting::ClearHistory => {
                row = row
                    .child(body(
                        palette,
                        self.language().text(
                            "Удаляет записи о просмотрах и сохранённые позиции воспроизведения.",
                            "Deletes watch history and saved playback positions.",
                        ),
                    ))
                    .when(self.model.playback_active, |row| {
                        row.child(body(
                            palette,
                            self.language().text(
                                "Доступно после остановки воспроизведения.",
                                "Available after playback stops.",
                            ),
                        ))
                    })
                    .child(self.actions(
                        &[(
                            "clear-history",
                            self.language().text("Очистить историю…", "Clear history…"),
                            SettingsAction::ClearHistory,
                        )],
                        cx,
                    ));
            }
            Setting::Application => {
                row = row
                    .child(body(
                        palette,
                        crate::localized_format!(
                            self.language(),
                            "Версия {} · GPL-3.0-only",
                            "Version {} · GPL-3.0-only",
                            self.model.version
                        ),
                    ))
                    .child(self.actions(
                        &[
                            ("open-github", "GitHub", SettingsAction::OpenGitHub),
                            (
                                "open-license",
                                self.language().text("Лицензия Kadr", "Kadr license"),
                                SettingsAction::OpenLicense,
                            ),
                        ],
                        cx,
                    ));
            }
            Setting::Notices => {
                row = row.child(self.actions(
                    &[(
                        "third-party-notices",
                        self.language().text("Открыть уведомления", "Open notices"),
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
                            .unwrap_or(
                                self.language().text(
                                    "Путь к файлу недоступен.",
                                    "The file path is unavailable.",
                                ),
                            )
                            .to_owned(),
                    ))
                    .child(
                        self.actions(
                            &[
                                (
                                    "open-config",
                                    self.language()
                                        .text("Открыть settings.toml", "Open settings.toml"),
                                    SettingsAction::OpenConfig,
                                ),
                                (
                                    "copy-config-path",
                                    self.language().text("Скопировать путь", "Copy path"),
                                    SettingsAction::CopyConfigPath,
                                ),
                            ],
                            cx,
                        ),
                    );
            }
            Setting::Reset(section) => {
                row = row.child(
                    self.actions(
                        &[(
                            section.id(),
                            self.language()
                                .text("Восстановить значения…", "Restore defaults…"),
                            SettingsAction::Reset(section),
                        )],
                        cx,
                    ),
                );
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
            SettingsField::Language => return self.language_choices(cx),
            SettingsField::Player => self.player(cx),
            SettingsField::Quality => self.quality(cx),
            SettingsField::Audio => column()
                .gap_2()
                .child(body(palette, self.language().text("Укажите код языка дорожки, например ru или en. Пустое поле оставляет выбор плееру.", "Enter a track language code, such as ru or en. Leave it blank to let the player choose.")))
                .child(self.editor(EditField::Audio, "apply-audio", cx)),
            SettingsField::Subtitles => column()
                .gap_2()
                .child(body(palette, self.language().text("Начальный режим субтитров в mpv и VLC.", "Default subtitle behavior in mpv and VLC.")))
                .child(self.choices([
                    ("subtitles-auto", self.language().text("Как в плеере", "Player default"), !values.subtitles_off, SettingsChange::SubtitlesOff(false)),
                    ("subtitles-off", self.language().text("Выключены", "Off"), values.subtitles_off, SettingsChange::SubtitlesOff(true)),
                ], cx)),
            SettingsField::PrefetchNextEpisode => column()
                .gap_2()
                .child(body(palette, self.language().text("Готовит начальный буфер следующей серии во время просмотра с учётом места на диске и сетевых лимитов.", "Buffers the next episode during playback, subject to available disk space and network limits.")))
                .child(self.toggle("prefetch", values.prefetch_next_episode, enabled, SettingsChange::PrefetchNextEpisode(!values.prefetch_next_episode), cx)),
            SettingsField::CatalogEnabled => column()
                .gap_2()
                .child(body(palette, self.language().text("Загружает каталог и изображения Trakt и ищет раздачи Popcorn. Ручные источники и локальная библиотека доступны отдельно.", "Loads the Trakt catalog and artwork and searches Popcorn for releases. You can also use manual sources and your local library.")))
                .child(self.toggle("external-catalog", values.catalog_enabled, enabled, SettingsChange::CatalogEnabled(!values.catalog_enabled), cx))
                .child(self.trakt_panel(cx))
                .when(!self.model.catalog_available, |row| {
                    row.child(div().text_color(rgb(palette.warning)).child(self.language().text("Каталог Trakt недоступен в этой сборке. Поиск раздач Popcorn доступен для сохранённых карточек с IMDb.", "Trakt is unavailable in this build. Popcorn can find releases for saved titles with an IMDb ID.")))
                }),
            SettingsField::TorrentsEnabled => column()
                .gap_2()
                .child(body(palette, self.language().text("Нужен для просмотра раздач. BitTorrent может передавать загруженные части файла другим участникам.", "Required to play releases. BitTorrent may share downloaded parts of a file with other peers.")))
                .child(button_bar().child(self.button(
"torrent-consent",
                    if values.torrents_enabled { self.language().text("Отключить BitTorrent", "Disable BitTorrent") } else { self.language().text("Разрешить BitTorrent…", "Enable BitTorrent…") },
                    ButtonKind::Action,
                    enabled,
                    Command::Change(SettingsChange::TorrentsEnabled(!values.torrents_enabled)),
                    cx,
                ))),
            SettingsField::Download => self.rate(EditField::Download, values.download, cx),
            SettingsField::Upload => self.rate(EditField::Upload, values.upload, cx),
            SettingsField::MaxPeers => column()
                .gap_2()
                .child(body(palette, self.language().text("Максимум одновременных соединений BitTorrent.", "Maximum simultaneous BitTorrent connections.")))
                .child(self.editor(EditField::MaxPeers, "apply-peers", cx)),
            SettingsField::Proxy => column()
                .gap_2()
                .child(body(palette, self.language().text("Используется для Trakt, постеров и Popcorn. Поддерживаются http://, https://, socks5:// и socks5h:// без логина и пароля. Пустое поле включает прямое соединение.", "Applies to Trakt, artwork, and Popcorn. Supports http://, https://, socks5://, and socks5h:// without credentials. Leave blank for a direct connection.")))
                .child(body(palette, self.language().text("BitTorrent, HTTP-видео и внешние плееры используют свои соединения. Если прокси недоступен, запросы каталога завершаются ошибкой.", "BitTorrent, HTTP video, and external players use their own connections. Catalog requests fail if the proxy is unavailable.")))
                .child(self.editor(EditField::Proxy, "apply-proxy", cx)),
            SettingsField::CacheLimit => self.cache_limit(cx),
            SettingsField::RemoteEnabled => self.remote_access(cx),
            SettingsField::RemoteInterface => self.remote_interfaces(cx),
            SettingsField::CacheFolder => column()
                .gap_2()
                .child(body(palette, self.model.cache_folder.as_deref().unwrap_or(self.language().text("Папка кэша недоступна.", "The cache folder is unavailable.")).to_owned()))
                .when_some(self.model.effective_cache_folder.as_deref(), |row, folder| {
                    row.child(body(palette, crate::localized_format!(self.language(), "Действующая папка · {folder}", "Active folder · {folder}")))
                })
                .child(self.actions(&[
                    ("choose-cache-folder", self.language().text("Выбрать папку…", "Choose folder…"), SettingsAction::ChooseCacheFolder),
                    ("open-cache-folder", if self.model.effective_cache_folder.is_some() {
                        self.language().text("Открыть действующую папку", "Open active folder")
                    } else {
                        self.language().text("Открыть папку", "Open folder")
                    }, SettingsAction::OpenCacheFolder),
                ], cx)),
        };
        controls.children(status(
            self.language(),
            palette,
            self.field_status(field),
            self.language().text("Сохранено", "Saved"),
        ))
    }

    fn language_choices(&self, cx: &mut Context<Self>) -> Div {
        let current = self.language();
        self.choices(
            [
                ("interface-language-ru", "Русский", Language::Russian),
                ("interface-language-en", "English", Language::English),
            ]
            .map(|(id, label, language)| {
                (
                    id,
                    label,
                    language == current,
                    SettingsChange::Language(language),
                )
            }),
            cx,
        )
    }

    fn theme(&self, cx: &mut Context<Self>) -> Div {
        let current = self.model.values.theme;
        self.choices(
            [
                (
                    "theme-system",
                    self.language().text("Системная", "System"),
                    ThemePreference::System,
                ),
                (
                    "theme-light",
                    self.language().text("Светлая", "Light"),
                    ThemePreference::Light,
                ),
                (
                    "theme-dark",
                    self.language().text("Тёмная", "Dark"),
                    ThemePreference::Dark,
                ),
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
        use crate::PlayerChoice;
        let language = self.language();
        button_bar().children(
            [
                ("player-auto", PlayerChoice::Auto, SettingsPlayer::Auto),
                ("player-kadr", PlayerChoice::Kadr, SettingsPlayer::Kadr),
                ("player-mpv", PlayerChoice::Mpv, SettingsPlayer::Mpv),
                ("player-vlc", PlayerChoice::Vlc, SettingsPlayer::Vlc),
            ]
            .into_iter()
            .map(|(id, choice, value)| {
                let available = choice.available(self.model.external_players);
                let button = self.button(
                    id,
                    choice.playback_label(language),
                    ButtonKind::Choice(self.model.values.player == value),
                    available && self.field_available(SettingsField::Player),
                    Command::Change(SettingsChange::Player(value)),
                    cx,
                );
                if available {
                    button
                } else {
                    crate::navigation::with_tooltip(button, choice.unavailable_label(language))
                }
            }),
        )
    }

    fn quality(&self, cx: &mut Context<Self>) -> Div {
        let palette = self.palette;
        let current = self.model.values.quality.as_deref();
        let choices = [
            ("quality-auto", self.language().text("Авто", "Auto"), None),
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
                self.language().text(
                    "Предпочтительное разрешение при выборе раздачи.",
                    "Preferred resolution when choosing a release.",
                ),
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
                row.child(body(
                    palette,
                    crate::localized_format!(
                        self.language(),
                        "Текущее разрешение: {quality}",
                        "Current resolution: {quality}"
                    ),
                ))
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
        let custom = self.editor_visible(edit);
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
                    self.language().text("Пауза", "Pause"),
                    !custom && rate == RateLimit::Paused,
                    change(RateLimit::Paused),
                ),
                (
                    unlimited,
                    self.language().text("Без лимита", "Unlimited"),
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
                self.language().text("Вручную", "Custom"),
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
        let custom = self.editor_visible(edit);
        column()
            .gap_2()
            .child(body(
                palette,
                self.language().text(
                    "Авто подбирает размер кэша с учётом свободного места на диске.",
                    "Auto sizes the cache based on free disk space.",
                ),
            ))
            .child(
                self.choices(
                    [(
                        "cache-auto",
                        self.language().text("Авто", "Auto"),
                        !custom,
                        SettingsChange::CacheLimit(SettingsCacheLimit::Auto),
                    )],
                    cx,
                )
                .child(self.button(
                    "cache-fixed",
                    self.language().text("Фиксированный", "Fixed"),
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
            EditField::Download | EditField::Upload => Some(self.language().text("МиБ/с", "MiB/s")),
            EditField::CacheLimit => Some(self.language().text("ГиБ", "GiB")),
            _ => None,
        };
        if self.model.config_error.is_some() {
            return body(palette, edit.value(&self.model));
        }
        let input = self.controls().editors[&edit].input.clone();
        let focus = input.read(cx).focus_handle(cx);
        let field_id = ElementId::Name(format!("{id}-field").into());
        let text = self.spatial.observe_focus(
            div()
                .id(field_id.clone())
                .w(px(if edit == EditField::Proxy { 230. } else { 103. }))
                .max_w_full()
                .child(input),
            field_id,
            &focus,
            edit.remote_text_id().is_some() && self.field_available(edit.field()),
            |_, _| {},
        );
        button_bar()
            .child(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .child(text)
                    .children(unit.map(|unit| body(palette, unit))),
            )
            .child(self.button(
                id,
                self.language().text("Сохранить", "Save"),
                ButtonKind::Action,
                self.field_available(edit.field()),
                Command::Save(edit),
                cx,
            ))
    }

    fn trakt_panel(&self, cx: &mut Context<Self>) -> Div {
        let t = &self.model.trakt;
        let l = self.language();
        let mut panel = column().gap_2().mt_3().child(
            div()
                .flex()
                .gap_2()
                .items_center()
                .child(crate::icon("trakt", 20., self.palette.text))
                .font_weight(FontWeight::SEMIBOLD)
                .child("Trakt"),
        );
        if let Some(name) = &t.name {
            let mut row = div().flex().items_center().gap_2();
            if let Some(bytes) = &t.avatar {
                let format = if bytes.starts_with(b"RIFF") {
                    gpui::ImageFormat::Webp
                } else if bytes.starts_with(b"\x89PNG") {
                    gpui::ImageFormat::Png
                } else {
                    gpui::ImageFormat::Jpeg
                };
                row = row.child(
                    gpui::img(std::sync::Arc::new(gpui::Image::from_bytes(
                        format,
                        bytes.as_ref().clone(),
                    )))
                    .size(px(32.))
                    .rounded_full(),
                );
            }
            panel = panel.child(row.child(name.clone()));
            if let Some(time) = &t.synced {
                panel = panel.child(body(
                    self.palette,
                    format!("{} · {time}", l.text("Синхронизировано", "Last synced")),
                ));
            }
        }
        if !t.status.0.is_empty() {
            panel = panel.child(body(self.palette, l.text(t.status.0, t.status.1)));
        }
        let mut actions = vec![];
        if t.authorizing {
            if t.paste_callback {
                actions.push((
                    "trakt-paste",
                    l.text("Вставить ссылку", "Paste link"),
                    SettingsAction::TraktPaste,
                ));
            }
            actions.push((
                "activate",
                l.text("Открыть Trakt", "Open Trakt"),
                SettingsAction::TraktActivate,
            ));
        } else if self.model.values.catalog_enabled && !t.unavailable {
            if t.name.is_some() {
                if t.options[0] && t.local_plays > 0 {
                    let n = t.local_plays;
                    panel=panel.child(body(self.palette,crate::localized_format!(l,
                        "Просмотров только в Kadr — {n}. Их можно добавить в историю Trakt с исходными датами.",
                        "{n} plays are only in Kadr. You can add them to Trakt with their original dates.")));
                    actions.push((
                        "merge-history",
                        l.text("Отправить просмотры в Trakt", "Send plays to Trakt"),
                        SettingsAction::TraktMergeHistory,
                    ));
                }
                actions.push((
                    "sync",
                    l.text("Синхронизировать сейчас", "Sync now"),
                    SettingsAction::TraktSync,
                ));
                actions.push((
                    "login",
                    l.text("Войти повторно", "Sign in again"),
                    SettingsAction::TraktLogin(false),
                ));
            } else if !self.choose_trakt_import {
                panel=panel.child(body(self.palette,l.text("Синхронизируйте просмотры, оценки и список просмотра между устройствами. Получайте персональные рекомендации.","Sync history, ratings and your watchlist across devices and get personal recommendations.")))
                   .child(button_bar().child(self.button("connect-trakt",l.text("Подключить аккаунт","Connect account"),ButtonKind::Action,true,Command::ConnectTrakt,cx)));
            } else {
                panel=panel.child(body(self.palette,l.text("При первом входе можно отправить историю, прогресс и список «Посмотреть позже» или только загрузить данные Trakt.","On first sign-in, merge local history, progress and watchlist or import Trakt data only.")));
                actions.push((
                    "merge",
                    l.text("Войти и объединить", "Sign in and merge"),
                    SettingsAction::TraktLogin(true),
                ));
                actions.push((
                    "import",
                    l.text("Только импорт", "Import only"),
                    SettingsAction::TraktLogin(false),
                ));
            }
        }
        if t.authorizing {
            actions.push((
                "cancel-login",
                l.text("Отмена", "Cancel"),
                SettingsAction::TraktCancel,
            ));
        } else if t.name.is_some() {
            actions.push((
                "logout",
                l.text("Отключить", "Disconnect"),
                SettingsAction::TraktDisconnect,
            ));
        }
        let mut panel = panel.child(self.actions(&actions, cx));
        if t.name.is_some() && !t.authorizing {
            let labels = [
                ("history", l.text("История просмотров", "Watch history")),
                (
                    "progress",
                    l.text("Прогресс просмотра", "Playback progress"),
                ),
                (
                    "scrobble",
                    l.text("Автоматический скробблинг", "Automatic scrobbling"),
                ),
                ("watchlist", l.text("Список просмотра", "Watchlist")),
                ("ratings", l.text("Мои оценки", "My ratings")),
                (
                    "personal",
                    l.text("Персональные рекомендации", "Personal recommendations"),
                ),
            ];
            for (i, (id, label)) in labels.into_iter().enumerate() {
                let on = t.options[i];
                panel = panel.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(body(self.palette, label))
                        .child(self.button(
                            id,
                            if on {
                                l.text("Включено", "On")
                            } else {
                                l.text("Выключено", "Off")
                            },
                            ButtonKind::Choice(on),
                            true,
                            Command::Action(SettingsAction::TraktOption(i, !on)),
                            cx,
                        )),
                );
            }
        }
        panel
    }
    pub(super) fn actions(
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
                    SettingsAction::CopyConfigPath => {
                        self.language().text("Путь скопирован", "Path copied")
                    }
                    SettingsAction::CopyRemoteAddress => {
                        self.language().text("Адрес скопирован", "Address copied")
                    }
                    SettingsAction::ChooseDownloadsFolder => {
                        self.language().text("Папка сохранена", "Folder saved")
                    }
                    SettingsAction::ClearDownloads => self
                        .language()
                        .text("Скачанные видео удалены", "Downloaded videos deleted"),
                    _ => self.language().text("Готово", "Ready"),
                };
                status(
                    self.language(),
                    palette,
                    self.action_status.get(&action),
                    label,
                )
            }))
    }

    fn confirmation_view(&self, confirmation: &Confirmation, cx: &mut Context<Self>) -> Div {
        let palette = self.palette;
        let (title, description, accept) = match confirmation {
            Confirmation::CacheFolder { .. } => (
                self.language().text("Сменить папку кэша?", "Change cache folder?"),
                self.language().text("При очистке приложение удалит только неактивные временные данные из прежнего кэша. Сохранённые видео останутся.", "Cleanup deletes only unused temporary files in the old cache. Saved videos are kept."),
                self.language().text("Оставить данные", "Keep files"),
            ),
            Confirmation::Torrents(true) => (
                self.language().text("Разрешить обмен BitTorrent?", "Allow BitTorrent sharing?"),
                self.language().text("Во время работы BitTorrent приложение может отдавать загруженные части файла другим участникам. Лимиты загрузки и отдачи можно изменить в разделе «Сеть».", "BitTorrent may upload downloaded parts of a file to other peers. You can change download and upload limits under Network."),
                self.language().text("Разрешить", "Allow"),
            ),
            Confirmation::Torrents(false) => (
                self.language().text("Отключить обмен BitTorrent?", "Disable BitTorrent sharing?"),
                self.language().text("Текущий просмотр остановится, если он использует BitTorrent.", "Any current BitTorrent playback will stop."),
                self.language().text("Отключить", "Disable"),
            ),
            Confirmation::ClearDownloads { .. } => (
                self.language().text("Очистить скачанное?", "Delete downloads?"),
                self.language().text("Приложение удалит скачанные копии с диска.", "Kadr will delete the downloaded copies from disk."),
                self.language().text("Удалить скачанное", "Delete downloads"),
            ),
            Confirmation::Action(SettingsAction::ClearCache) => (
                self.language().text("Очистить кэш?", "Clear cache?"),
                self.language().text("Приложение удалит временные файлы, которые сейчас не используются. Сохранённые видео останутся.", "Kadr will delete unused temporary files and keep saved videos."),
                self.language().text("Очистить кэш", "Clear cache"),
            ),
            Confirmation::Action(SettingsAction::ClearHistory) => (
                self.language().text("Очистить историю просмотров?", "Clear watch history?"),
                self.language().text("Приложение удалит записи о просмотрах и сохранённые позиции воспроизведения.", "Kadr will delete watch history and saved playback positions."),
                self.language().text("Очистить историю", "Clear history"),
            ),
            Confirmation::Action(SettingsAction::Reset(SettingsSection::Network))
                if self.model.playback_active && self.model.values.torrents_enabled =>
            {
                (
                    self.language().text("Сбросить настройки сети?", "Reset network settings?"),
                    self.language().text("Будут восстановлены значения по умолчанию. BitTorrent отключится. Если он используется для текущего просмотра, просмотр остановится.", "Restoring defaults disables BitTorrent and stops any current BitTorrent playback."),
                    self.language().text("Сбросить", "Reset"),
                )
            }
            Confirmation::Action(SettingsAction::Reset(_)) => (
                self.language().text("Сбросить настройки раздела?", "Reset section settings?"),
                self.language().text("Приложение вернёт настройкам раздела значения по умолчанию.", "Kadr will restore the default settings for this section."),
                self.language().text("Сбросить", "Reset"),
            ),
            Confirmation::Action(SettingsAction::RecoverConfig) => (
                self.language().text("Восстановить файл настроек?", "Recover the settings file?"),
                self.language().text("Приложение запишет настройки по умолчанию в settings.toml. Проверьте содержимое файла, если вы редактировали его вручную.", "Kadr will write the default settings to settings.toml. Check the file first if you edited it manually."),
                self.language().text("Восстановить", "Recover"),
            ),
            Confirmation::Action(_) => unreachable!("confirmation action"),
        };
        let cancel = self.button(
            "confirm-cancel",
            self.language().text("Отмена", "Cancel"),
            ButtonKind::Action,
            true,
            Command::Cancel,
            cx,
        );
        let can_confirm = !matches!(confirmation, Confirmation::ClearDownloads { .. })
            || self.action_available(SettingsAction::ClearDownloads);
        let confirm = self.button(
            "confirm-submit",
            accept,
            ButtonKind::Primary,
            can_confirm,
            Command::Confirm,
            cx,
        );
        let (paths, buttons) = if let Confirmation::CacheFolder {
            effective,
            selected,
        } = confirmation
        {
            let paths = [
                body(
                    palette,
                    crate::localized_format!(
                        self.language(),
                        "Текущая папка\n{effective}",
                        "Current folder\n{effective}"
                    ),
                ),
                body(
                    palette,
                    crate::localized_format!(
                        self.language(),
                        "Новая папка\n{selected}",
                        "New folder\n{selected}"
                    ),
                ),
            ];
            let clear = self.button(
                "confirm-clear-old-cache",
                self.language()
                    .text("Очистить прежний кэш", "Clear old cache"),
                ButtonKind::Action,
                true,
                Command::ClearOldCache,
                cx,
            );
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
                self.spatial.scroll(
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
                                self.language().text(
                                    "Папка сменится после завершения текущего сеанса.",
                                    "The folder will change when the current session ends.",
                                ),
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
                                        .child(disk_stat(
                                            palette,
                                            self.language().text("Фильмы", "Movies"),
                                            preview.films.to_string(),
                                        ))
                                        .child(disk_stat(
                                            palette,
                                            self.language().text("Серии", "Episodes"),
                                            preview.episodes.to_string(),
                                        ))
                                        .child(disk_stat(
                                            palette,
                                            self.language().text("Размер, байт", "Size in bytes"),
                                            preview.bytes.to_string(),
                                        )),
                                )
                            },
                        )
                        .when(!can_confirm, |dialog| {
                            dialog.child(body(
                                palette,
                                self.language().text(
                                    "Очистка скачанного сейчас недоступна.",
                                    "Download cleanup is unavailable right now.",
                                ),
                            ))
                        })
                        .child(buttons),
                    &self.confirmation_scroll,
                ),
            )
    }
    pub(super) fn toggle(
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
                self.language().text("Включено", "On")
            } else {
                self.language().text("Выключено", "Off")
            },
            kind,
            enabled,
            Command::Change(change),
            cx,
        ))
    }

    pub(super) fn button(
        &self,
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        kind: ButtonKind,
        enabled: bool,
        command: Command,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let id = id.into();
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
        let click = command.clone();
        let button = div()
            .id(id.clone())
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
                    .when(self.keyboard_focus && !self.spatial.is_active(), |button| {
                        button.focus(move |style| style.border_color(rgb(focus)))
                    })
                    .on_click(cx.listener(move |view, event, window, cx| {
                        if matches!(event, gpui::ClickEvent::Mouse(_)) {
                            set_keyboard_focus(&mut view.keyboard_focus, false, cx);
                        }
                        view.dispatch(click.clone(), window, cx);
                    }))
            })
            .child(label.into());
        if !enabled {
            return button;
        }
        let handle = match &command {
            Command::Section(section) => Some(&self.controls().navigation[section]),
            Command::ToggleRemoteInterfaces => Some(&self.controls().remote_interface_selector),
            Command::Cancel => Some(&self.controls().cancel),
            Command::Confirm => Some(&self.controls().confirm),
            Command::ClearOldCache => Some(&self.controls().clear_old_cache),
            _ => None,
        };
        let remote = command.remote_allowed();
        let payload = Rc::new(command.clone());
        let view = cx.weak_entity();
        let activate = move |window: &mut Window, cx: &mut gpui::App| {
            let _ = view.update(cx, |view, cx| view.dispatch(command.clone(), window, cx));
        };
        if let Some(handle) = handle {
            self.spatial
                .target_with_focus_payload(button, id, handle, remote, activate, payload)
        } else {
            self.spatial
                .target_payload(button, id, remote, activate, payload, cx)
        }
    }
}

pub(super) enum ButtonKind {
    Action,
    Choice(bool),
    Primary,
}

pub(super) fn column() -> Div {
    div().flex().flex_col().min_w_0()
}

pub(super) fn body(palette: Palette, text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(12.))
        .line_height(px(17.))
        .text_color(rgb(palette.muted))
        .child(text.into())
}

pub(super) fn button_bar() -> Div {
    div().flex().flex_wrap().items_center().gap(px(6.))
}

fn status(
    language: Language,
    palette: Palette,
    status: Option<&SettingsStatus>,
    applied: &'static str,
) -> Option<Div> {
    let (label, color): (SharedString, _) = match status {
        None | Some(SettingsStatus::Idle) => return None,
        Some(SettingsStatus::Applying) => (
            language.text("Применяется…", "Applying…").into(),
            palette.muted,
        ),
        Some(SettingsStatus::Applied) => (applied.into(), palette.accent),
        Some(SettingsStatus::NextSession) => (
            language
                .text(
                    "Сохранено. Вступит в силу со следующего сеанса.",
                    "Saved. Takes effect next session.",
                )
                .into(),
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

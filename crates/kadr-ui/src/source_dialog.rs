//! Explicit source selection and manual import. Playback locators stay in the controller.
use super::*;
use gpui::{Entity, FontWeight};

#[derive(Default)]
pub(super) struct SourceDialogState {
    importing: bool,
    pub(super) title: Option<Entity<super::input::TextInput>>,
    selected: Option<usize>,
    manual_selection: bool,
    expanded: Option<usize>,
    pub(super) player: playback_picker::PlayerPicker,
}

impl SourceDialogState {
    fn title_placeholder(language: Language) -> &'static str {
        language.text("Название фильма или сериала", "Movie or TV show title")
    }

    pub(super) fn set_language(&self, language: Language, cx: &mut Context<KadrView>) {
        if let Some(title) = &self.title {
            title.update(cx, |input, cx| {
                input.set_placeholder(Self::title_placeholder(language), cx)
            });
        }
    }

    pub(super) fn show_picker(&mut self) {
        self.importing = false;
    }

    pub(super) fn reset(&mut self) {
        self.selected = None;
        self.manual_selection = false;
        self.expanded = None;
    }

    fn reconcile(&mut self, rows: &[&SourceRow]) {
        if !self.manual_selection || !rows.iter().any(|row| Some(row.index) == self.selected) {
            self.manual_selection = false;
            self.selected = rows
                .iter()
                .find(|row| row.recommended && !row.possible_match)
                .or_else(|| rows.iter().find(|row| !row.possible_match))
                .map(|row| row.index);
        }
        if !rows.iter().any(|row| Some(row.index) == self.expanded) {
            self.expanded = None;
        }
    }
}

#[derive(Clone)]
pub(super) enum SourceDialogCommand {
    OpenImport,
    Select(usize),
    ToggleDetails(usize),
    AddToLibrary,
    ImportClipboard,
    ImportTorrent,
}

impl KadrView {
    pub fn source_picker_visible(&self) -> bool {
        self.modal_from.is_some()
            && self.model.section == Section::Sources
            && !self.source_dialog.importing
    }

    pub(super) fn sync_source_dialog(&mut self) {
        if !self.model.files.is_empty() && !self.source_dialog.manual_selection {
            self.source_dialog.selected = None;
            return;
        }
        // Preserve engine indices across sorting, filtering and partial results.
        let rows: Vec<_> = self
            .model
            .sources
            .iter()
            .filter(|row| self.source_quality.matches(row))
            .collect();
        self.source_dialog.reconcile(&rows);
    }

    pub(super) fn run_source_dialog_command(
        &mut self,
        command: &SourceDialogCommand,
        cx: &mut Context<Self>,
    ) {
        match command {
            SourceDialogCommand::OpenImport => {
                self.source_dialog.title = Some(cx.new(|cx| {
                    super::input::TextInput::new(
                        "",
                        SourceDialogState::title_placeholder(self.language()),
                        cx,
                    )
                }));
                self.source_dialog.importing = true;
                self.source_dialog.player = playback_picker::PlayerPicker::default();
                self.show_overlay(Section::Sources, cx);
            }
            SourceDialogCommand::Select(index) => {
                if self.visible_sources().iter().any(|row| row.index == *index)
                    && self.model.accepts(&UiEvent::ChooseSource(*index))
                {
                    self.source_dialog.selected = Some(*index);
                    self.source_dialog.manual_selection = true;
                }
            }
            SourceDialogCommand::ToggleDetails(index) => {
                self.source_dialog.expanded =
                    (self.source_dialog.expanded != Some(*index)).then_some(*index);
            }
            SourceDialogCommand::AddToLibrary => {
                if let Some(input) = &self.source_dialog.title {
                    let title = input.read(cx).value().trim().to_owned();
                    self.run_command(&Command::Emit(UiEvent::AddImportedTorrent(title)), cx);
                }
            }
            SourceDialogCommand::ImportClipboard | SourceDialogCommand::ImportTorrent => {
                if self.source_dialog.importing {
                    if let Some(input) = &self.source_dialog.title {
                        input.update(cx, |input, cx| input.set_value(String::new(), cx));
                    }
                    let event = match command {
                        SourceDialogCommand::ImportTorrent => UiEvent::OpenTorrent,
                        _ => UiEvent::PasteSource,
                    };
                    self.run_command(&Command::Emit(event), cx);
                }
            }
        }
        cx.notify();
    }

    pub(super) fn sources_dialog(&self, width: f32, height: f32, cx: &mut Context<Self>) -> Div {
        let palette = self.palette;
        if self.source_dialog.importing {
            return self.import_dialog(width, height, cx);
        }
        let has_rows = !self.model.sources.is_empty();
        let subtitle = self.source_target_label();
        let header = self.source_header(
            Some("POPCORN"),
            self.language().text("Выберите раздачу", "Choose a release"),
            subtitle.as_deref(),
            cx,
        );
        let content = div()
            .id("source-picker-body")
            .overflow_y_scroll()
            .px(px(20.))
            .pt(px(6.))
            .pb(px(20.))
            .flex()
            .flex_col()
            .gap(px(14.))
            .when_some(self.source_search_notice(), |content, (notice, section)| {
                content
                    .child(body(palette, notice))
                    .when_some(section, |content, section| {
                        content.child(self.button(
                            "source-discovery-settings",
                            section.title(self.language()),
                            Command::Emit(UiEvent::OpenSettings(Some(section))),
                            true,
                            true,
                            cx,
                        ))
                    })
            })
            .when(self.source_search_notice().is_none(), |content| {
                content.child(self.compact_discovery_status(cx))
            })
            .when_some(self.source_feedback(), |content, (message, color)| {
                content.child(metric(self.language(), message, color))
            })
            .when(self.player_retry_available(), |content| {
                content.child(self.retry_player_choices(cx))
            })
            .when(has_rows, |body| body.child(self.compact_source_toolbar(cx)))
            .children(
                self.visible_source_groups()
                    .into_iter()
                    .map(|(group, rows)| {
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .when(group == SourceGroup::Possible, |group| {
                                group.mt_3().child(
                                    column()
                                        .gap_1()
                                        .pb_2()
                                        .child(section_heading(self.language().text("Возможные совпадения", "Possible matches")))
                                        .child(body(
                                            palette,
                                            self.language().text("Проверьте название, год и выпуск перед просмотром.", "Check the title, year, and release before watching."),
                                        )),
                                )
                            })
                            .children(rows.into_iter().map(|row| self.compact_source_row(row, cx)))
                    }),
            )
            .when(has_rows && self.visible_sources().is_empty(), |content| {
                content.child(body(
                    palette,
                    self.language().text("Нет источников с выбранным качеством. Выберите «Все».", "No sources match this quality. Select “All”."),
                ))
            })
            .when(!self.model.files.is_empty(), |content| {
                content.child(self.torrent_files(cx))
            })
            .when(self.model.source.is_some(), |content| {
                content.child(body(
                    palette,
                    if self.player_retry_available() {
                        self.language().text("Источник готов к повторному запуску.", "The source is ready to reopen.")
                    } else if self.model.can_play() {
                        self.language().text("Источник готов. Нажмите «Смотреть».", "The source is ready. Select Watch.")
                    } else if !self.model.files.is_empty() {
                        self.language().text("Выберите видеофайл для просмотра.", "Choose a video file to watch.")
                    } else {
                        self.language().text("Источник проверяется. Дождитесь готовности или выберите другой.", "The source is being checked. Wait for it to be ready or choose another.")
                    },
                ))
            });
        let footer = self.playback_picker_footer(
            &self.source_dialog.player,
            self.picker_playback_source(),
            cx,
        );
        modal::surface(
            palette,
            width,
            height,
            (840., 640.),
            header,
            self.spatial_scroll(content),
            footer,
        )
    }

    pub(super) fn picker_playback_source(&self) -> Option<PlaybackSource> {
        if let Some(index) = self.source_dialog.selected
            && (self.model.files.is_empty() || self.source_dialog.manual_selection)
            && self.model.accepts(&UiEvent::ChooseSource(index))
        {
            Some(PlaybackSource::Release(index))
        } else if self.model.can_play() {
            Some(PlaybackSource::Prepared)
        } else {
            None
        }
    }

    pub fn set_source_launch_player(&mut self, player: PlayerChoice, cx: &mut Context<Self>) {
        self.source_dialog.player = playback_picker::PlayerPicker::new(Some(player));
        cx.notify();
    }

    pub fn reset_source_launch_player(&mut self, cx: &mut Context<Self>) {
        self.source_dialog.player = playback_picker::PlayerPicker::default();
        cx.notify();
    }

    fn source_target_label(&self) -> Option<String> {
        let media = self.model.media.as_ref()?;
        Some(
            match self
                .model
                .selected_episode
                .filter(|_| media.kind == MediaKind::Series)
            {
                Some((season, episode)) => format!("{} · S{season:02}E{episode:02}", media.title),
                None => media.title.clone(),
            },
        )
    }

    fn source_loading(&self) -> bool {
        self.model.source_discovery_starting
            || self
                .model
                .source_discovery
                .as_ref()
                .is_some_and(|d| d.pending > 0)
            || matches!(
                self.model.states[Section::Sources.index()],
                SectionState::Loading(_)
            )
    }

    pub(super) fn source_header(
        &self,
        label: Option<&'static str>,
        title: &str,
        subtitle: Option<&str>,
        cx: &mut Context<Self>,
    ) -> Div {
        let palette = self.palette;
        div()
            .flex()
            .items_center()
            .gap(px(12.))
            .px(px(20.))
            .py(px(18.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .when_some(label, |header, label| header.child(eyebrow(palette, label)))
                    .child(
                        div()
                            .truncate()
                            .text_size(px(21.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(public_label(self.language(), title)),
                    )
                    .when_some(subtitle, |header, subtitle| {
                        header.child(
                            div()
                                .truncate()
                                .text_size(px(12.))
                                .text_color(rgb(palette.muted))
                                .child(public_label(self.language(), subtitle)),
                        )
                    }),
            )
            .child(
                self.choice(
                    "close-source-dialog",
                    self.language().text("Esc · Закрыть", "Esc · Close"),
                    Command::CloseOverlay,
                    false,
                    true,
                    cx,
                )
                .text_size(px(11.)),
            )
    }

    pub(super) fn source_footer(&self) -> Div {
        let palette = self.palette;
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(8.))
            .px(px(20.))
            .py(px(14.))
            .bg(rgb(palette.panel))
    }

    fn compact_discovery_heading(&self) -> &'static str {
        let discovery = self.model.source_discovery.as_ref();
        let has_rows = !self.model.sources.is_empty();
        let state = &self.model.states[Section::Sources.index()];
        let all_failed = discovery.is_some_and(|discovery| {
            discovery.pending == 0
                && discovery.succeeded == 0
                && !discovery.failures.is_empty()
                && !has_rows
        });
        let empty_partial = discovery.is_some_and(|discovery| {
            discovery.pending == 0
                && discovery.succeeded > 0
                && !discovery.failures.is_empty()
                && !has_rows
        });
        if matches!(state, SectionState::Error(_) | SectionState::Unavailable(_)) {
            state.heading(self.language())
        } else if self.source_loading() {
            self.language().text(
                "Поиск и проверка источников…",
                "Finding and checking sources…",
            )
        } else if all_failed {
            self.language()
                .text("Popcorn недоступен", "Popcorn is unavailable")
        } else if empty_partial {
            self.language().text(
                "Часть провайдеров недоступна · источники не найдены",
                "Some providers are unavailable · no sources found",
            )
        } else if let Some(discovery) = discovery {
            discovery.heading(has_rows, self.language())
        } else if has_rows {
            self.language().text(
                "Выберите источник для просмотра",
                "Choose a source to watch",
            )
        } else if self.model.source.is_some() || !self.model.files.is_empty() {
            self.language().text("Ручной источник", "Manual source")
        } else {
            self.language()
                .text("Источники не найдены", "No sources found")
        }
    }

    fn compact_discovery_status(&self, cx: &mut Context<Self>) -> Div {
        let palette = self.palette;
        let discovery = self.model.source_discovery.as_ref();
        let heading = self.compact_discovery_heading();
        div()
            .flex()
            .flex_col()
            .gap(px(7.))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.))
                    .child(div().flex_1().text_size(px(12.)).child(heading))
                    .child(self.button(
                        "retry-source-dialog",
                        if self.model.media.is_some() {
                            self.language().text("Обновить список", "Refresh list")
                        } else {
                            self.language().text("Повторить", "Retry")
                        },
                        Command::Emit(UiEvent::Retry(Section::Sources)),
                        false,
                        self.model.accepts(&UiEvent::Retry(Section::Sources)),
                        cx,
                    )),
            )
            .when_some(discovery, |status, discovery| {
                status
                    .children(
                        discovery
                            .notices
                            .iter()
                            .map(|message| body(palette, message.clone())),
                    )
                    .children(
                        discovery
                            .failures
                            .iter()
                            .map(|message| body(palette, message.clone())),
                    )
            })
    }

    fn source_feedback(&self) -> Option<(&str, u32)> {
        let palette = self.palette;
        let status = &self.model.status;
        match &self.model.states[Section::Sources.index()] {
            SectionState::Error(message) => Some((message.as_str(self.language()), palette.error)),
            SectionState::Unavailable(message) => {
                Some((message.as_str(self.language()), palette.warning))
            }
            _ => self
                .playback_error
                .as_deref()
                .map(|message| (message, palette.error))
                .or(match status.level {
                    StatusLevel::Error => {
                        Some((status.message.as_str(self.language()), palette.error))
                    }
                    StatusLevel::Warning => {
                        Some((status.message.as_str(self.language()), palette.warning))
                    }
                    StatusLevel::Info
                        if self.model.preparing
                            || self.source_dialog.importing && self.model.manual_torrent =>
                    {
                        Some((status.message.as_str(self.language()), palette.muted))
                    }
                    StatusLevel::Info => None,
                }),
        }
    }

    fn player_retry_available(&self) -> bool {
        self.model.can_play() && self.playback_error.is_some()
    }

    fn retry_player_choices(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        self.button(
            "source-player-settings",
            self.language().text("Настройки плеера", "Player settings"),
            Command::Emit(UiEvent::OpenSettings(Some(SettingsSection::Playback))),
            false,
            true,
            cx,
        )
    }

    fn compact_source_toolbar(&self, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .children(
                SourceQuality::ALL
                    .into_iter()
                    .enumerate()
                    .map(|(i, quality)| {
                        self.choice(
                            ("picker-quality", i),
                            quality.label(self.language()),
                            Command::SourceQuality(quality),
                            quality == self.source_quality,
                            true,
                            cx,
                        )
                        .h(px(29.))
                        .px(px(10.))
                        .text_size(px(11.))
                    }),
            )
            .child(
                self.choice(
                    "picker-source-order",
                    if self.source_order_seeds {
                        self.language().text("По сидам ↓", "Seeds ↓")
                    } else {
                        self.language().text("Порядок Popcorn", "Popcorn order")
                    },
                    Command::ToggleSourceOrder,
                    self.source_order_seeds,
                    true,
                    cx,
                )
                .h(px(29.))
                .px(px(10.))
                .text_size(px(11.)),
            )
    }

    fn compact_source_row(&self, row: &SourceRow, cx: &mut Context<Self>) -> Div {
        let palette = self.palette;
        let selected = self.source_dialog.selected == Some(row.index);
        let expanded = self.source_dialog.expanded == Some(row.index);
        let enabled = self.model.accepts(&UiEvent::ChooseSource(row.index));
        div()
            .rounded(px(5.))
            .when(selected, |row| row.bg(rgb(palette.selected)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .child(
                        self.action(
                            ("picker-source", row.index),
                            Command::SourceDialog(SourceDialogCommand::Select(row.index)),
                            enabled,
                            cx,
                        )
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(10.))
                        .p(px(11.))
                        .when(enabled, |row| {
                            row.hover(move |style| style.bg(rgb(if selected { palette.selected_hover } else { palette.hover })))
                        })
                        .child(icon(if selected { "check" } else { "film" }, 15., if selected { palette.accent } else { palette.muted }))
                        .children(source_metrics(self.language(), row, palette))
                        .when(row.recommended, |row| row.child(metric(self.language(), self.language().text("Рекомендуемый", "Recommended"), palette.accent))),
                    )
                    .child(
                        self.choice(
                            ("picker-source-details", row.index),
                            if expanded { self.language().text("Свернуть", "Collapse") } else { self.language().text("Детали", "Details") },
                            Command::SourceDialog(SourceDialogCommand::ToggleDetails(row.index)),
                            expanded, true, cx,
                        ).h(px(29.)).px(px(8.)).mr(px(8.)).text_size(px(10.)),
                    ),
            )
            .when(expanded, |details| {
                details.child(
                    div()
                        .px(px(14.))
                        .pb(px(12.))
                        .flex()
                        .flex_col()
                        .gap(px(5.))
                        .child(div().text_size(px(12.)).child(public_label(self.language(), &row.title)))
                        .child(body(palette, crate::localized_format!(self.language(), "{} · Аудио: {} · Пиры: {}", "{} · Audio: {} · Peers: {}",
                            row.kind.label(self.language()), public_label(self.language(), row.audio_codec.as_deref().unwrap_or("—")),
                            row.peers.map_or_else(|| "—".into(), |n| n.to_string())
                        )))
                        .when_some(row.license.as_ref(), |details, credit| details.child(body(palette, credit.clone())))
                        .when(row.rutracker || row.possible_match, |details| {
                            details.child(body(palette, self.language().text("Метаданные не проверены. Совпадение и права на просмотр подтвердите самостоятельно.", "Metadata is unverified. Confirm that the release matches and that you have permission to watch it.")))
                        }),
                )
            })
    }

    fn import_dialog(&self, width: f32, height: f32, cx: &mut Context<Self>) -> Div {
        let palette = self.palette;
        let content = div()
            .id("manual-import-body")
            .overflow_y_scroll()
            .p(px(20.))
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(body(palette, self.language().text("Добавьте HTTP(S) / magnet-ссылку из буфера обмена или выберите .torrent на компьютере. Ссылка не отображается в интерфейсе.", "Paste an HTTP(S) or magnet link from the clipboard, or select a .torrent file. The link stays hidden.")))
            .child(
                div().flex().flex_wrap().gap(px(8.))
                    .child(self.button(
                        "import-clipboard", crate::localized_format!(self.language(), "Вставить ссылку · {}", "Paste link · {}", navigation::shortcut("V")),
                        Command::SourceDialog(SourceDialogCommand::ImportClipboard), true,
                        self.model.accepts(&UiEvent::PasteSource), cx,
                    ))
                    .child(self.button(
                        "import-torrent", self.language().text("Выбрать .torrent", "Choose .torrent"),
                        Command::SourceDialog(SourceDialogCommand::ImportTorrent), false,
                        self.model.accepts(&UiEvent::OpenTorrent), cx,
                    )),
            )
            .when(self.source_loading(), |content| {
                content.child(body(palette, self.language().text("Проверяем источник… Можно отменить операцию.", "Checking the source… You can cancel this operation.")))
            })
            .when_some(self.source_feedback(), |content, (message, color)| {
                content.child(metric(self.language(), message, color))
            })
            .when(self.player_retry_available(), |content| {
                content.child(self.retry_player_choices(cx))
            })
            .when(self.model.source.is_some(), |content| {
                // SourcePreview.title may be derived from a private locator.
                content.child(body(palette, self.language().text("Источник открыт.", "Source opened.")))
                    .when(!self.model.files.is_empty(), |content| {
                        content.child(self.torrent_files(cx))
                    })
            });
        let content = content.when(self.model.can_add_imported_torrent(), |content| {
            content.when_some(self.source_dialog.title.clone(), |content, input| {
                content.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .items_center()
                        .child(
                            self.spatial_input(
                                div()
                                    .id("source-title-input")
                                    .flex_1()
                                    .min_w(px(220.))
                                    .on_key_down(cx.listener(
                                        |view, event: &KeyDownEvent, _, cx| {
                                            if event.keystroke.key == "enter" && !event.is_held {
                                                view.run_source_dialog_command(
                                                    &SourceDialogCommand::AddToLibrary,
                                                    cx,
                                                );
                                                cx.stop_propagation();
                                            }
                                        },
                                    )),
                                &input,
                                false,
                                cx,
                            ),
                        )
                        .child(
                            self.button(
                                "add-imported-torrent",
                                self.language()
                                    .text("Добавить в библиотеку", "Add to library"),
                                Command::SourceDialog(SourceDialogCommand::AddToLibrary),
                                false,
                                true,
                                cx,
                            ),
                        ),
                )
            })
        });
        let footer = self
            .source_footer()
            .when(self.model.manual_torrent, |footer| {
                footer.child(self.button(
                    "download-imported-torrent",
                    self.language().text("Скачать", "Download"),
                    Command::Emit(UiEvent::DownloadImportedTorrent),
                    false,
                    self.model.accepts(&UiEvent::DownloadImportedTorrent),
                    cx,
                ))
            })
            .child(div().flex_1())
            .child(self.button(
                "cancel-import",
                self.language().text("Отмена", "Cancel"),
                Command::CloseOverlay,
                false,
                true,
                cx,
            ))
            .child(self.button(
                "watch-import",
                if self.player_retry_available() {
                    self.language().text("Повторить запуск", "Retry playback")
                } else {
                    self.language().text("Смотреть", "Watch")
                },
                Command::Emit(UiEvent::Play),
                true,
                self.model.can_play(),
                cx,
            ));
        modal::surface(
            palette,
            width,
            height,
            (640., 520.),
            self.source_header(
                None,
                self.language().text("Открыть источник", "Open source"),
                None,
                cx,
            ),
            self.spatial_scroll(content),
            footer,
        )
        .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
            if event.keystroke.key == "v"
                && event.keystroke.modifiers.secondary()
                && !event.is_held
                && !view.shell_text_focused(window, cx)
                && view.model.accepts(&UiEvent::PasteSource)
            {
                view.run_source_dialog_command(&SourceDialogCommand::ImportClipboard, cx);
                cx.stop_propagation();
            }
        }))
    }
}

fn metric(language: Language, value: &str, color: u32) -> Div {
    div()
        .text_size(px(11.))
        .text_color(rgb(color))
        .child(public_label(language, value))
}

pub(super) fn source_metrics(language: Language, row: &SourceRow, palette: Palette) -> Vec<Div> {
    let mut metrics = vec![metric(
        language,
        row.quality
            .as_deref()
            .unwrap_or(language.text("Качество —", "Quality —")),
        palette.text,
    )];
    if let Some(codec) = row.video_codec.as_deref() {
        metrics.push(metric(language, codec, palette.muted));
    }
    metrics.extend([
        metric(
            language,
            row.language
                .as_deref()
                .unwrap_or(language.text("Язык —", "Language —")),
            palette.muted,
        ),
        metric(
            language,
            &row.size
                .map(|size| format_size(language, size))
                .unwrap_or_else(|| language.text("Размер —", "Size —").into()),
            palette.muted,
        ),
        metric(
            language,
            &row.seeds.map_or_else(
                || language.text("Сиды —", "Seeds —").into(),
                |n| crate::localized_format!(language, "Сиды {n}", "{n} seeds"),
            ),
            if row.seeds.is_some_and(|n| n > 0) {
                palette.accent
            } else {
                palette.muted
            },
        ),
        metric(language, &row.origin, palette.muted),
    ]);
    metrics
}

pub(super) fn public_label(language: Language, value: &str) -> String {
    let normalized = value.to_ascii_lowercase();
    if ["http:", "https:", "magnet:", "file:", "://"]
        .iter()
        .any(|scheme| normalized.contains(scheme))
    {
        language
            .text("Скрытые данные источника", "Hidden source details")
            .into()
    } else {
        value.to_owned()
    }
}

fn format_size(language: Language, bytes: u64) -> String {
    if bytes >= 1_000_000_000 {
        crate::localized_format!(
            language,
            "{:.1} ГБ",
            "{:.1} GB",
            bytes as f64 / 1_000_000_000.
        )
    } else {
        crate::localized_format!(language, "{:.0} МБ", "{:.0} MB", bytes as f64 / 1_000_000.)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(index: usize, recommended: bool, possible_match: bool) -> SourceRow {
        SourceRow {
            index,
            recommended,
            possible_match,
            title: "Release".into(),
            kind: SourceKind::Magnet,
            quality: None,
            video_codec: None,
            audio_codec: None,
            language: None,
            resolution: None,
            languages: vec![],
            origin: "Provider".into(),
            license: None,
            size: None,
            seeds: None,
            peers: None,
            rutracker: false,
        }
    }

    #[test]
    fn selection_uses_engine_indices_and_preserves_explicit_choice() {
        let rows = [row(41, false, false), row(9, true, false)];
        let mut state = SourceDialogState::default();
        state.reconcile(&rows.iter().collect::<Vec<_>>());
        assert_eq!(state.selected, Some(9));
        state.selected = Some(41);
        state.manual_selection = true;
        state.reconcile(&[&rows[1], &rows[0]]);
        assert_eq!(state.selected, Some(41));
        state.reconcile(&[&rows[1]]);
        assert_eq!(state.selected, Some(9));
        state.reconcile(&[]);
        assert_eq!(state.selected, None);
    }

    #[test]
    fn possible_matches_require_explicit_selection() {
        let rows = [row(12, true, true)];
        let mut state = SourceDialogState::default();
        state.reconcile(&[&rows[0]]);
        assert_eq!(state.selected, None);
        state.selected = Some(12);
        state.manual_selection = true;
        state.reconcile(&[&rows[0]]);
        assert_eq!(state.selected, Some(12));
    }

    #[test]
    fn recommendation_arriving_later_updates_only_automatic_preselection() {
        let rows = [row(41, false, false), row(9, true, false)];
        let mut state = SourceDialogState::default();
        state.reconcile(&[&rows[0]]);
        assert_eq!(state.selected, Some(41));
        state.reconcile(&[&rows[0], &rows[1]]);
        assert_eq!(state.selected, Some(9));
        state.reset();
        state.reconcile(&[&rows[0]]);
        state.manual_selection = true;
        state.reconcile(&[&rows[0], &rows[1]]);
        assert_eq!(state.selected, Some(41));
    }

    #[test]
    fn source_target_label_uses_actual_media_and_series_episode() {
        let mut view = KadrView::default();
        assert_eq!(view.source_target_label(), None);
        view.model.media = Some(MediaCard {
            title: "Title".into(),
            kind: MediaKind::Series,
            ..MediaCard::default()
        });
        assert_eq!(view.source_target_label().as_deref(), Some("Title"));
        view.model.selected_episode = Some((1, 2));
        assert_eq!(
            view.source_target_label().as_deref(),
            Some("Title · S01E02")
        );
        view.model.selected_episode = Some((0, 3));
        assert_eq!(
            view.source_target_label().as_deref(),
            Some("Title · S00E03")
        );
        view.model.media.as_mut().unwrap().kind = MediaKind::Movie;
        assert_eq!(view.source_target_label().as_deref(), Some("Title"));
    }

    #[test]
    fn settled_discovery_does_not_hide_later_source_errors_or_loading() {
        let mut view = KadrView::default();
        for (succeeded, failures, settled_heading) in [
            (1, vec![], "Источники не найдены"),
            (
                1,
                vec!["Provider failed".into()],
                "Часть провайдеров недоступна · источники не найдены",
            ),
            (0, vec!["Provider failed".into()], "Popcorn недоступен"),
        ] {
            view.model.source_discovery = Some(SourceDiscovery {
                succeeded,
                failures,
                ..SourceDiscovery::default()
            });
            for state in [
                SectionState::Error("Selected source failed".into()),
                SectionState::Unavailable("Sources disabled".into()),
            ] {
                let expected = state.heading(Language::Russian);
                view.model.states[Section::Sources.index()] = state;
                assert_eq!(view.compact_discovery_heading(), expected);
                assert!(!view.source_loading());
            }
            view.model.states[Section::Sources.index()] =
                SectionState::Loading("Checking source".into());
            assert_eq!(
                view.compact_discovery_heading(),
                "Поиск и проверка источников…"
            );
            assert!(view.source_loading());
            view.model.states[Section::Sources.index()] = SectionState::Empty("Complete".into());
            assert_eq!(view.compact_discovery_heading(), settled_heading);
            assert!(!view.source_loading());
        }
    }

    #[test]
    fn source_loading_tracks_start_pending_and_manual_preparation_not_settled_discovery() {
        let mut view = KadrView::default();
        assert!(!view.source_loading());
        view.model.source_discovery_starting = true;
        assert!(view.source_loading());
        view.model.source_discovery_starting = false;
        view.model.source_discovery = Some(SourceDiscovery {
            pending: 1,
            ..SourceDiscovery::default()
        });
        assert!(view.source_loading());
        view.model.source_discovery.as_mut().unwrap().pending = 0;
        assert!(!view.source_loading());
        view.model.states[Section::Sources.index()] =
            SectionState::Loading("Checking source".into());
        assert!(view.source_loading());
        view.model.source_discovery = None;
        assert!(view.source_loading());
        view.model.states[Section::Sources.index()] = SectionState::Error("Source failed".into());
        assert!(!view.source_loading());
    }

    #[test]
    fn empty_release_search_keeps_refresh_and_manual_import_available() {
        let mut view = KadrView::new();
        view.model.media = Some(MediaCard {
            kind: MediaKind::Series,
            ..MediaCard::default()
        });
        view.model.selected_episode = Some((2, 4));
        view.model.source_discovery = Some(SourceDiscovery {
            succeeded: 1,
            ..SourceDiscovery::default()
        });
        view.model.states[Section::Sources.index()] = SectionState::Empty("Поиск завершён.".into());
        assert_eq!(view.compact_discovery_heading(), "Источники не найдены");
        assert!(view.model.accepts(&UiEvent::Retry(Section::Sources)));
        assert!(view.model.accepts(&UiEvent::PasteSource));
        assert!(view.model.accepts(&UiEvent::OpenTorrent));
        assert!(!view.model.accepts(&UiEvent::Play));
        assert_eq!(view.model.selected_episode, Some((2, 4)));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn opening_a_manual_source_from_next_episode_uses_standalone_import() {
        gpui::Application::headless().run(|cx| {
            let view = cx.new(|_| KadrView::new());
            let actions = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
            let _subscription = cx.subscribe(&view, {
                let actions = actions.clone();
                move |_, event, _| actions.borrow_mut().push(event.clone())
            });
            view.update(cx, |view, cx| {
                view.set_media_detail(
                    Some(MediaCard {
                        id: "series".into(),
                        title: "Series".into(),
                        kind: MediaKind::Series,
                        ..MediaCard::default()
                    }),
                    cx,
                );
                view.set_catalog_episode(Some((2, 1)), cx);
                view.show_section(Section::Transfers, cx);
                assert!(!view.detail_open);
                view.show_next_episode_sources(cx);
                assert_eq!(
                    view.source_target_label().as_deref(),
                    Some("Series · S02E01")
                );
                view.begin_source_discovery(cx);
                view.run_source_dialog_command(&SourceDialogCommand::OpenImport, cx);
                assert!(view.source_dialog.importing);
                assert!(!view.model.can_play());
                view.run_source_dialog_command(&SourceDialogCommand::ImportClipboard, cx);
            });
            assert!(actions.borrow().contains(&UiEvent::PasteSource));
            assert!(!actions.borrow().contains(&UiEvent::Play));
            cx.spawn(async |cx| cx.update(|cx| cx.quit()).unwrap())
                .detach();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn metadata_timeout_returns_to_the_same_picker_and_allows_another_release() {
        gpui::Application::headless().run(|cx| {
            let view = cx.new(|_| KadrView::new());
            let selected = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
            let _subscription = cx.subscribe(&view, {
                let selected = selected.clone();
                move |_, event, _| {
                    if let UiEvent::ConfirmPlayback {
                        source: PlaybackSource::Release(index), ..
                    } = event {
                        selected.borrow_mut().push(*index);
                    }
                }
            });
            view.update(cx, |view, cx| {
                view.set_media_detail(
                    Some(MediaCard {
                        id: "series".into(),
                        title: "Series".into(),
                        kind: MediaKind::Series,
                        ..MediaCard::default()
                    }),
                    cx,
                );
                view.set_catalog_episode(Some((2, 4)), cx);
                view.set_default_player(PlayerChoice::Auto, cx);
                view.show_source_overlay(cx);
                view.set_sources(vec![row(41, false, false), row(9, true, false)], cx);
                view.run_source_dialog_command(&SourceDialogCommand::Select(41), cx);
                view.run_picker_command(playback_picker::PickerCommand::Confirm, cx);
                view.set_playback_active(true, cx);
                view.set_preparing(true, cx);
                view.set_section_state(
                    Section::Sources,
                    SectionState::Loading("Получение источников и метаданных…".into()),
                    cx,
                );
                assert!(!view.model.accepts(&UiEvent::ChooseSource(9)));

                let timeout =
                    "За 45 секунд не удалось получить список файлов от пиров. Выберите другую раздачу.";
                view.set_section_state(Section::Sources, SectionState::Error(timeout.into()), cx);
                view.set_preparing(false, cx);
                view.set_playback_active(false, cx);
                view.show_source_overlay(cx);
                view.sync_source_dialog();
                assert_eq!(view.source_feedback(), Some((timeout, view.palette.error)));
                assert_eq!(view.source_dialog.selected, Some(41));
                assert_eq!(
                    view.source_target_label().as_deref(),
                    Some("Series · S02E04")
                );
                assert!(!view.model.accepts(&UiEvent::Play));
                view.run_source_dialog_command(&SourceDialogCommand::Select(9), cx);
                view.run_picker_command(playback_picker::PickerCommand::Confirm, cx);
                view.run_source_dialog_command(&SourceDialogCommand::Select(41), cx);
            });
            assert_eq!(selected.borrow().as_slice(), [41, 9]);
            cx.spawn(async |cx| cx.update(|cx| cx.quit()).unwrap())
                .detach();
        });
    }

    #[test]
    fn unrelated_catalog_error_does_not_offer_player_recovery() {
        let mut view = KadrView::new();
        view.model.source = Some(SourcePreview {
            kind: SourceKind::Magnet,
            title: "Popcorn".into(),
        });
        view.model.playback_available = true;
        assert!(view.model.accepts(&UiEvent::Play));
        view.model.status = UiStatus::error("Каталог недоступен.");
        assert!(!view.player_retry_available());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn missing_mpv_keeps_the_prepared_file_available_after_player_change() {
        gpui::Application::headless().run(|cx| {
            let view = cx.new(|_| KadrView::new());
            let actions = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
            let _subscription = cx.subscribe(&view, {
                let actions = actions.clone();
                move |_, event, _| match event {
                    UiEvent::OpenSettings(Some(SettingsSection::Playback)) => {
                        actions.borrow_mut().push("settings")
                    }
                    UiEvent::Play => actions.borrow_mut().push("play"),
                    _ => {}
                }
            });
            view.update(cx, |view, cx| {
                view.set_source_preview(
                    Some(SourcePreview {
                        kind: SourceKind::Magnet,
                        title: "Popcorn".into(),
                    }),
                    cx,
                );
                view.set_catalog_episode(Some((2, 4)), cx);
                view.model.selected_file = Some(3);
                view.set_playback_available(true, cx);
                view.set_preparing(true, cx);
                assert!(!view.model.accepts(&UiEvent::Play));

                view.set_preparing(false, cx);
                let missing = "Плеер не найден. Установите выбранный mpv/VLC или выберите другой.";
                view.set_playback_error(missing.into(), cx);
                assert_eq!(view.source_feedback(), Some((missing, view.palette.error)));
                assert!(view.player_retry_available());
                view.run_command(
                    &Command::Emit(UiEvent::OpenSettings(Some(SettingsSection::Playback))),
                    cx,
                );
                assert_eq!(view.model.default_player, PlayerChoice::Mpv);

                // Apply the newly acknowledged player without discarding the prepared file.
                view.set_default_player(PlayerChoice::Vlc, cx);
                assert!(view.player_retry_available());
                assert_eq!(view.model.selected_episode, Some((2, 4)));
                assert_eq!(view.model.selected_file, Some(3));
                assert_eq!(view.model.source.as_ref().unwrap().title, "Popcorn");
                view.run_command(&Command::Emit(UiEvent::Play), cx);
            });
            assert_eq!(actions.borrow().as_slice(), ["settings", "play"]);
            cx.spawn(async |cx| cx.update(|cx| cx.quit()).unwrap())
                .detach();
        });
    }

    #[test]
    fn labels_never_render_private_locators() {
        for value in [
            "https://private.invalid/movie?token=secret",
            "Release MAGNET:?xt=urn:btih:private",
            "http://user:password@private.invalid/",
            "file:///private/video.mp4",
        ] {
            assert_eq!(
                public_label(Language::Russian, value),
                "Скрытые данные источника"
            );
        }
        assert_eq!(
            public_label(Language::Russian, "1080p · H.265 · ru"),
            "1080p · H.265 · ru"
        );
    }
}

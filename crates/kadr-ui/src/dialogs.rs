use gpui::{FontWeight, MouseButton, rgba};

use super::*;
use crate::screens::{
    bytes, measured_fraction, metric, progress_track, rate_metric, transfer_progress,
};

pub(super) const SESSION_HEIGHT: f32 = 60.;
const SESSION_DETAILS_HEIGHT: f32 = 190.;
pub(super) const NEXT_EPISODE_HEIGHT: f32 = 44.;

impl KadrView {
    pub(super) fn card_dialog_open(&self) -> bool {
        matches!(
            self.popup,
            Some(Popup::Card(..) | Popup::CardRating(_) | Popup::Confirm(_))
        )
    }

    fn card_dialog(&self, cx: &mut Context<Self>) -> Option<Div> {
        let p = self.palette;
        let l = self.language();
        let panel = div()
            .max_w_full()
            .w(px(340.))
            .flex()
            .flex_col()
            .p_4()
            .gap_2()
            .rounded_md()
            .shadow_md()
            .bg(rgb(p.dialog))
            .text_color(rgb(p.text))
            .text_size(px(13.));
        let panel = match self.popup.as_ref()? {
            Popup::Confirm(event) => {
                let text = match event.as_ref() {
                    UiEvent::DeletePlay(..) => l.text(
                        "Удалить только эту запись из истории? Остальные просмотры сохранятся.",
                        "Delete just this history entry? Other plays will be kept.",
                    ),
                    UiEvent::CardMark { media, .. } if media.kind == MediaKind::Series => l.text(
                        "Сбросить историю просмотра сериала? Все эпизоды станут непросмотренными. Все записи о просмотрах, включая повторные, будут удалены.",
                        "Reset watch history for this show? All episodes will be marked unwatched and all plays, including rewatches, will be deleted.",
                    ),
                    UiEvent::CardMark { .. } => l.text(
                        "Сбросить историю просмотра фильма? Фильм станет непросмотренным. Все записи о просмотрах, включая повторные, будут удалены.",
                        "Reset watch history for this movie? It will be marked unwatched and all plays, including rewatches, will be deleted.",
                    ),
                    _ => l.text(
                        "Снять отметку и удалить все повторные просмотры выбранного фильма или эпизодов из истории?",
                        "Mark unwatched and delete all plays of the selected movie or episodes from history?",
                    ),
                };
                panel
                    .child(text)
                    .when(self.model.trakt_connected, |panel| {
                        panel.child(body(
                            p,
                            l.text(
                                "При синхронизации истории записи будут удалены и в Trakt.",
                                "History sync will also remove these entries from Trakt.",
                            ),
                        ))
                    })
                    .child(self.button(
                        "confirm-history",
                        l.text("Удалить", "Delete"),
                        Command::ConfirmRemoval,
                        false,
                        true,
                        cx,
                    ))
            }
            Popup::CardRating(media) => panel.child(media.title.clone()).child(self.score_choices(
                div().flex().flex_wrap().gap_2(),
                media,
                cx,
            )),
            Popup::Card(media, personal, position) => {
                let listed = self.model.watchlist.iter().any(|m| m.id == media.id);
                let watched = self.model.watched.contains_key(&media.id);
                let mark = |watchlist, value| {
                    Command::Emit(UiEvent::CardMark {
                        media: media.clone(),
                        watchlist,
                        value,
                    })
                };
                let compact = position.is_some();
                let can_open = self.accepts(&UiEvent::OpenMedia(media.id.clone()));
                let mut item = |id: &'static str, label: &'static str, command| {
                    let enabled = !matches!(command, Command::CardAction(_)) || can_open;
                    if compact {
                        self.action(id, command, enabled, cx)
                            .flex()
                            .items_center()
                            .h(px(30.))
                            .px_3()
                            .hover(move |style| style.bg(rgb(p.hover)))
                            .child(label)
                    } else {
                        self.button(id, label, command, false, enabled, cx)
                    }
                };
                let panel = if compact {
                    div()
                        .w(px(272.))
                        .flex()
                        .flex_col()
                        .p_1()
                        .rounded_md()
                        .border_1()
                        .border_color(rgb(p.border))
                        .shadow_lg()
                        .bg(rgb(p.dialog))
                        .text_color(rgb(p.text))
                        .text_size(px(13.))
                } else {
                    panel.child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(media.title.clone()),
                    )
                };
                let hidden = self.model.hidden_titles.contains(&media.id);
                let drop_action = || {
                    Command::Emit(UiEvent::SetResumeHidden {
                        media_id: media.id.clone(),
                        hidden: !hidden,
                    })
                };
                let drop_label = if hidden {
                    l.text("Вернуть к просмотру", "Resume watching")
                } else {
                    l.text("Бросить просмотр", "Drop title")
                };
                let panel = if !media.id.starts_with("trakt:") {
                    panel.child(item("card-drop", drop_label, drop_action()))
                } else {
                    panel
                        .child(item(
                            "card-watch",
                            l.text("Смотреть", "Watch"),
                            Command::CardAction(detail::CardAction::Watch),
                        ))
                        .child(item(
                            "card-download",
                            l.text("Скачать", "Download"),
                            Command::CardAction(detail::CardAction::Download),
                        ))
                        .when(compact, |menu| {
                            menu.child(div().h(px(1.)).mx_2().my_1().bg(rgb(p.border)))
                        })
                        .child(item(
                            "card-list",
                            if listed {
                                l.text("Убрать из списка просмотра", "Remove from watchlist")
                            } else {
                                l.text("Посмотреть позже", "Add to watchlist")
                            },
                            mark(true, !listed),
                        ))
                        .child(item(
                            "card-watched",
                            if watched {
                                l.text("Сбросить историю просмотра", "Reset watch history")
                            } else if media.kind == MediaKind::Series {
                                l.text("Отметить вышедшие эпизоды", "Mark aired episodes watched")
                            } else {
                                l.text("Отметить просмотренным", "Mark watched")
                            },
                            mark(false, !watched),
                        ))
                        .when(
                            hidden
                                || (self.model.can_drop(&media.id)
                                    && (!self.poster_watched(media)
                                        || self
                                            .model
                                            .resume
                                            .iter()
                                            .any(|row| row.media_id == media.id))),
                            |menu| menu.child(item("card-drop", drop_label, drop_action())),
                        )
                        .child(item(
                            "card-rate",
                            if self.model.ratings.contains_key(&media.id) {
                                l.text("Изменить оценку", "Change rating")
                            } else {
                                l.text("Оценить", "Rate")
                            },
                            Command::Popup(Some(Popup::CardRating(media.clone()))),
                        ))
                        .when(*personal, |panel| {
                            panel.child(item(
                                "dismiss-recommendation",
                                l.text("Не интересно", "Not interested"),
                                Command::Emit(UiEvent::DismissRecommendation(media.id.clone())),
                            ))
                        })
                };
                if compact {
                    return Some(panel);
                }
                panel
            }
            _ => return None,
        };
        Some(panel.child(self.button(
            "close-card",
            l.text("Отмена", "Cancel"),
            Command::CloseOverlay,
            false,
            true,
            cx,
        )))
    }

    pub(super) fn overlay(
        &self,
        width: f32,
        height: f32,
        clearance: f32,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let height = (height - clearance).max(0.);
        if let Some(dialog) = self.card_dialog(cx) {
            if let Some(Popup::Card(_, _, Some(point))) = &self.popup {
                let menu = dialog
                    .occlude()
                    .when_some(self.modal_focus.handle(), |d, focus| {
                        d.track_focus(focus).tab_group().tab_stop(false)
                    });
                return Some(
                    div()
                        .absolute()
                        .inset_0()
                        .child(
                            div()
                                .absolute()
                                .inset_0()
                                .occlude()
                                .on_any_mouse_down(cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.run_command(&Command::CloseOverlay, cx);
                                })),
                        )
                        .child(
                            gpui::anchored()
                                .position(*point)
                                .child(self.spatial.scoped(self.overlay_spatial_scope(), menu)),
                        ),
                );
            }
            return Some(self.modal_layer(clearance, dialog, cx));
        }
        if let Some(picker) = &self.playback_picker {
            return Some(self.modal_layer(
                clearance,
                self.playback_picker_dialog(picker, width, height, cx),
                cx,
            ));
        }
        if let Some(dialog) = &self.download_dialog {
            return Some(self.modal_layer(
                clearance,
                self.download_source_dialog(dialog, width, height, cx),
                cx,
            ));
        }
        if let Some(removal) = &self.download_removal {
            return Some(self.modal_layer(
                clearance,
                self.download_removal_dialog(removal, width, height, cx),
                cx,
            ));
        }
        let dialog = if self.search.quick_open {
            self.search_dialog(width, height, cx)
        } else {
            self.modal_from?;
            self.sources_dialog(width, height, cx)
        };
        Some(self.modal_layer(clearance, dialog, cx))
    }

    fn modal_layer(&self, clearance: f32, dialog: Div, cx: &mut Context<Self>) -> Div {
        div()
            .absolute()
            .inset_0()
            .bottom(px(clearance))
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .id("scrim")
                    .absolute()
                    .inset_0()
                    .bg(rgba(0x08080ad1))
                    .occlude()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.run_command(&Command::CloseOverlay, cx);
                        }),
                    ),
            )
            .child(
                self.spatial.scoped(
                    self.overlay_spatial_scope(),
                    dialog
                        .relative()
                        .occlude()
                        .when_some(self.modal_focus.handle(), |dialog, focus| {
                            dialog.track_focus(focus).tab_group().tab_stop(false)
                        }),
                ),
            )
    }

    pub(super) fn playback_panel(
        &self,
        width: f32,
        session_visible: bool,
        expanded: bool,
        next_episode: Option<&NextEpisode>,
        cx: &mut Context<Self>,
    ) -> Div {
        let palette = self.palette;
        let max_width = if self.player.is_some() { 640. } else { 500. };
        div()
            .flex()
            .flex_col()
            .absolute()
            .right(px(12.))
            .bottom(px(10.))
            .w(px((width - 24.).clamp(0., max_width)))
            .rounded(px(7.))
            .bg(rgb(palette.elevated))
            .shadow_md()
            .occlude()
            .when(session_visible, |panel| {
                panel.child(self.session_bar(expanded, cx))
            })
            .when(expanded, |panel| panel.child(self.session_details(cx)))
            .when_some(next_episode, |panel, episode| {
                panel.child(self.next_episode_row(episode, session_visible, cx))
            })
    }

    fn session_bar(&self, expanded: bool, cx: &mut Context<Self>) -> Div {
        let palette = self.palette;
        let transfer = self.model.transfer.as_ref();
        let stage = if self.model.session_stopping {
            self.language()
                .text("Останавливаем сеанс…", "Stopping playback…")
        } else {
            transfer.map_or(
                self.language()
                    .text("Подготовка видео…", "Preparing video…"),
                |transfer| transfer.stage.as_str(),
            )
        };
        let title = self
            .model
            .media
            .as_ref()
            .map(|media| media.title.as_str())
            .or_else(|| {
                self.model
                    .source
                    .as_ref()
                    .map(|source| source.title.as_str())
            });
        let label = match (title, self.model.selected_episode) {
            (Some(title), Some((season, number))) => {
                format!("{stage} · S{season:02}E{number:02} · {title}")
            }
            (Some(title), None) => format!("{stage} · {title}"),
            _ => stage.to_owned(),
        };
        div()
            .h(px(SESSION_HEIGHT))
            .px(px(12.))
            .flex()
            .items_center()
            .gap(px(10.))
            .child(
                column()
                    .min_w_0()
                    .flex_1()
                    .gap(px(3.))
                    .child(
                        div()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(label),
                    )
                    .when_some(
                        transfer.and_then(|transfer| export_summary(self.language(), transfer)),
                        |content, summary| content.child(body(palette, summary).truncate()),
                    ),
            )
            .when(self.auto_player_unavailable, |bar| {
                bar.child(
                    self.button(
                        "auto-open-in-kadr",
                        self.language().text("Открыть в Kadr", "Open in Kadr"),
                        Command::Emit(UiEvent::OpenInKadrFromAuto),
                        true,
                        !self.model.session_stopping,
                        cx,
                    )
                    .px(px(8.))
                    .h(px(32.))
                    .flex_shrink_0(),
                )
            })
            .child(
                self.button(
                    "session-details",
                    if expanded {
                        self.language().text("Свернуть", "Collapse")
                    } else {
                        self.language().text("Детали", "Details")
                    },
                    Command::ToggleSessionDetails,
                    false,
                    true,
                    cx,
                )
                .px(px(10.))
                .flex_shrink_0()
                .h(px(32.)),
            )
            .when(self.player.is_none() || self.model.export_active(), |bar| {
                bar.child(
                    self.button(
                        "stop-session",
                        self.language().text("Стоп", "Stop"),
                        Command::Emit(UiEvent::Stop),
                        false,
                        self.model.accepts(&UiEvent::Stop),
                        cx,
                    )
                    .flex_shrink_0()
                    .bg(rgb(palette.panel))
                    .h(px(32.)),
                )
            })
    }

    fn session_details(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let palette = self.palette;
        let transfer = self.model.transfer.as_ref();
        div()
            .id("stream-details")
            .h(px(SESSION_DETAILS_HEIGHT))
            .overflow_y_scroll()
            .border_t_1()
            .border_color(rgb(palette.border))
            .child(
                column()
                    .gap(px(7.))
                    .p(px(12.))
                    .when_some(transfer, |content, transfer| {
                        content
                            .when(
                                transfer.torrent.is_some()
                                    || transfer.total.is_some()
                                    || transfer.done.is_some(),
                                |content| {
                                    content.child(body(
                                        palette,
                                        transfer_progress(
                                            self.language(),
                                            transfer.done,
                                            transfer.total,
                                        ),
                                    ))
                                },
                            )
                            .when_some(
                                measured_fraction(transfer.done, transfer.total),
                                |content, fraction| {
                                    content.child(progress_track(palette, fraction))
                                },
                            )
                            .child(
                                div()
                                    .grid()
                                    .grid_cols(2)
                                    .gap_x(px(12.))
                                    .gap_y(px(3.))
                                    .children(
                                        session_metrics(self.language(), transfer)
                                            .into_iter()
                                            .map(|label| body(palette, label)),
                                    ),
                            )
                    })
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(px(6.))
                            .child(body(
                                palette,
                                self.language().text("Открыть в…", "Open With…"),
                            ))
                            .children(PlayerChoice::ALL.into_iter().enumerate().map(
                                |(index, player)| {
                                    let event = UiEvent::OpenIn(player);
                                    let enabled = self.model.accepts(&event);
                                    self.button(
                                        ("session-player", index),
                                        player.label(self.language()),
                                        Command::Emit(event),
                                        false,
                                        enabled,
                                        cx,
                                    )
                                    .h(px(30.))
                                    .px(px(8.))
                                },
                            ))
                            .child(
                                self.button(
                                    "session-save",
                                    self.language().text("Сохранить…", "Save…"),
                                    Command::Emit(UiEvent::Save),
                                    false,
                                    self.model.accepts(&UiEvent::Save),
                                    cx,
                                )
                                .h(px(30.))
                                .px(px(8.)),
                            ),
                    ),
            )
    }

    fn next_episode_row(
        &self,
        episode: &NextEpisode,
        session_visible: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let palette = self.palette;
        div()
            .h(px(NEXT_EPISODE_HEIGHT))
            .px(px(12.))
            .flex()
            .items_center()
            .gap(px(10.))
            .when(session_visible, |row| {
                row.border_t_1().border_color(rgb(palette.border))
            })
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .truncate()
                    .child(next_episode_text(self.language(), episode)),
            )
            .when(!self.model.playback_active, |row| {
                let event = UiEvent::PlayNextEpisode(episode.id.clone());
                let enabled = self.model.accepts(&event);
                row.child(
                    self.button(
                        "play-next-episode",
                        self.language().text("Следующая серия", "Next episode"),
                        Command::Emit(event),
                        true,
                        enabled,
                        cx,
                    )
                    .flex_shrink_0()
                    .h(px(30.)),
                )
            })
    }
}

fn next_episode_text(language: Language, episode: &NextEpisode) -> String {
    let mut label = format!("S{:02}E{:02}", episode.season, episode.number);
    label.push_str(match episode.state {
        NextEpisodeState::Available => "",
        NextEpisodeState::Preparing => language.text(" · Готовится", " · Preparing"),
        NextEpisodeState::Ready => language.text(" · Готова", " · Ready"),
    });
    label
}

fn export_summary(language: Language, transfer: &TransferView) -> Option<String> {
    if let Some(export) = transfer.export {
        Some(crate::localized_format!(
            language,
            "Сохранение · {}",
            "Saving · {}",
            transfer_progress(language, Some(export.written_bytes), export.total_bytes)
        ))
    } else {
        (!transfer.saving.is_empty()).then(|| transfer.saving.clone())
    }
}

pub(super) fn session_metrics(language: Language, transfer: &TransferView) -> Vec<String> {
    let volume = |bytes_received: Option<u64>| {
        bytes_received.map_or_else(|| "—".into(), |value| bytes(language, value))
    };
    let mut metrics = Vec::new();
    if let Some(torrent) = &transfer.torrent {
        metrics.extend([
            crate::localized_format!(
                language,
                "Сиды по индексу · {}",
                "Indexed seeds · {}",
                metric(torrent.indexed_seeds)
            ),
            crate::localized_format!(
                language,
                "Подключённые пиры · {}",
                "Connected peers · {}",
                metric(torrent.peers)
            ),
            crate::localized_format!(
                language,
                "Загрузка · {}",
                "Download · {}",
                rate_metric(language, torrent.download_bps)
            ),
            crate::localized_format!(
                language,
                "Отдача · {}",
                "Upload · {}",
                rate_metric(language, torrent.upload_bps)
            ),
            crate::localized_format!(
                language,
                "Осталось в файле · {}",
                "File remaining · {}",
                volume(transfer.remaining())
            ),
        ]);
    }
    if transfer.torrent.is_some() || transfer.buffered.is_some() {
        metrics.push(crate::localized_format!(
            language,
            "В буфере · {}",
            "Buffered · {}",
            volume(transfer.buffered)
        ));
    }
    metrics
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_episode_row_shows_only_confirmed_preparation_status() {
        let mut offer = NextEpisode {
            id: "known-target".into(),
            season: 2,
            number: 1,
            state: NextEpisodeState::Preparing,
        };
        assert_eq!(
            next_episode_text(Language::Russian, &offer),
            "S02E01 · Готовится"
        );
        offer.state = NextEpisodeState::Ready;
        assert_eq!(
            next_episode_text(Language::Russian, &offer),
            "S02E01 · Готова"
        );
        offer.state = NextEpisodeState::Available;
        assert_eq!(next_episode_text(Language::Russian, &offer), "S02E01");
    }

    #[test]
    fn session_metrics_distinguish_indexed_seeds_live_peers_and_selected_file_bytes() {
        let mut transfer = TransferView {
            done: Some(1_024),
            total: Some(3_072),
            ..TransferView::default()
        };
        assert!(session_metrics(Language::Russian, &transfer).is_empty());

        transfer.torrent = Some(TorrentTransferView {
            indexed_seeds: None,
            peers: Some(0),
            download_bps: Some(512),
            ..TorrentTransferView::default()
        });
        assert_eq!(
            session_metrics(Language::Russian, &transfer),
            [
                "Сиды по индексу · —",
                "Подключённые пиры · 0",
                "Загрузка · 512 Б/с",
                "Отдача · —",
                "Осталось в файле · 2.0 КиБ",
                "В буфере · —",
            ]
        );
        transfer.done = transfer.total;
        assert_eq!(
            session_metrics(Language::Russian, &transfer)[4],
            "Осталось в файле · 0 Б"
        );
        transfer.done = None;
        assert_eq!(
            session_metrics(Language::Russian, &transfer)[4],
            "Осталось в файле · —"
        );
    }

    #[test]
    fn export_progress_uses_written_bytes_independently_of_stream_progress() {
        let mut transfer = TransferView {
            done: Some(2048),
            total: Some(2048),
            saving: "Сохранение файла".into(),
            export: Some(ExportProgress {
                written_bytes: 512,
                total_bytes: Some(2048),
            }),
            ..TransferView::default()
        };
        assert_eq!(
            export_summary(Language::Russian, &transfer).unwrap(),
            "Сохранение · 512 Б / 2.0 КиБ · 25.0%"
        );
        transfer.export = None;
        assert_eq!(
            export_summary(Language::Russian, &transfer).unwrap(),
            "Сохранение файла"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn playback_panel_can_open_and_stop_an_export_after_the_player_closes() {
        use std::{cell::RefCell, rc::Rc};

        gpui::Application::headless()
            .with_assets(IconAssets)
            .run(|cx| {
                let view = cx.new(|_| KadrView::new());
                let events = Rc::new(RefCell::new(Vec::new()));
                let _subscription = cx.subscribe(&view, {
                    let events = events.clone();
                    move |_, event, _| events.borrow_mut().push(event.clone())
                });
                view.update(cx, |view, cx| {
                    view.set_source_preview(
                        Some(SourcePreview {
                            kind: SourceKind::Http,
                            title: "Видео".into(),
                        }),
                        cx,
                    );
                    view.set_playback_active(true, cx);
                    view.set_transfer(
                        Some(TransferView {
                            stage: "Воспроизведение".into(),
                            viewing: true,
                            ..TransferView::default()
                        }),
                        cx,
                    );
                    view.run_command(&Command::ToggleSessionDetails, cx);
                    assert!(view.session_details);
                    view.run_command(&Command::Emit(UiEvent::Save), cx);

                    view.set_transfer(
                        Some(TransferView {
                            stage: "Сохранение файла".into(),
                            export: Some(ExportProgress {
                                written_bytes: 4096,
                                total_bytes: None,
                            }),
                            ..TransferView::default()
                        }),
                        cx,
                    );
                    view.set_playback_active(false, cx);
                    assert!(view.model.session_visible());
                    let _panel = view.playback_panel(760., true, view.session_details, None, cx);
                    view.run_command(&Command::Emit(UiEvent::OpenIn(PlayerChoice::Vlc)), cx);
                    view.run_command(&Command::Emit(UiEvent::Save), cx);
                    view.run_command(&Command::Emit(UiEvent::Stop), cx);
                    view.set_session_stopping(cx);
                    view.run_command(&Command::Emit(UiEvent::Stop), cx);

                    view.set_transfer(
                        Some(TransferView {
                            saving: "Файл сохранён".into(),
                            ..TransferView::default()
                        }),
                        cx,
                    );
                    assert!(!view.model.session_visible());
                    assert!(!view.session_details);
                    view.set_transfer(None, cx);
                    view.run_command(&Command::Emit(UiEvent::Stop), cx);
                });
                assert_eq!(
                    events.borrow().as_slice(),
                    [
                        UiEvent::Save,
                        UiEvent::OpenIn(PlayerChoice::Vlc),
                        UiEvent::Stop
                    ]
                );
                cx.spawn(async |cx| cx.update(|cx| cx.quit()).unwrap())
                    .detach();
            });
    }
}

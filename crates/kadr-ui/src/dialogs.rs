use gpui::{FontWeight, MouseButton, rgba};

use super::*;
use crate::screens::{bytes, metric, rate_metric};

pub(super) const SESSION_HEIGHT: f32 = 72.;
pub(super) const NEXT_EPISODE_HEIGHT: f32 = 44.;

impl KadrView {
    pub(super) fn run_search(&mut self, open_result: bool, cx: &mut Context<Self>) {
        let Some(inputs) = &self.inputs else { return };
        let query = inputs.search.read(cx).value().trim().to_owned();
        if open_result
            && query == self.search_last
            && let Some(result) = self.model.results.get(self.search_cursor)
        {
            self.run_command(&Command::Emit(UiEvent::OpenMedia(result.id.clone())), cx);
            return;
        }
        self.search_last = query;
        self.submit_search(cx);
    }

    pub(super) fn move_search_cursor(&mut self, down: bool, cx: &mut Context<Self>) {
        let count = self.model.results.len();
        if count == 0 {
            return;
        }
        self.search_cursor = if down {
            (self.search_cursor + 1).min(count - 1)
        } else {
            self.search_cursor.saturating_sub(1)
        };
        let state_visible = self.show_state(Section::Search, !self.model.results.is_empty());
        self.search_scroll
            .scroll_to_item(self.search_cursor + 1 + usize::from(state_visible));
        cx.notify();
    }

    pub(super) fn overlay(
        &self,
        width: f32,
        height: f32,
        clearance: f32,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let height = (height - clearance).max(0.);
        self.modal_from?;
        let dialog = match self.model.section {
            Section::Search => self.search_dialog(width, height, cx),
            Section::Sources => self.sources_dialog(width, height, cx),
            _ => return None,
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
                dialog
                    .relative()
                    .occlude()
                    .when_some(self.modal_focus.handle(), |dialog, focus| {
                        dialog.track_focus(focus).tab_group().tab_stop(false)
                    }),
            )
    }

    fn search_dialog(&self, width: f32, height: f32, cx: &mut Context<Self>) -> Div {
        let palette = self.palette;
        let inputs = self
            .inputs
            .as_ref()
            .expect("inputs initialized before rendering");
        let state = &self.model.states[Section::Search.index()];
        let results = &self.model.results;
        let message = match state {
            SectionState::Loading(_) => "ПОИСК…".into(),
            SectionState::Error(_) => "ОШИБКА ПОИСКА".into(),
            SectionState::Unavailable(_) => "КАТАЛОГ НЕДОСТУПЕН".into(),
            SectionState::Empty(_) if !results.is_empty() => {
                format!("РЕЗУЛЬТАТЫ · {}", results.len())
            }
            SectionState::Empty(_) => "ФИЛЬМЫ И СЕРИАЛЫ".into(),
        };
        let header = div()
            .flex()
            .items_center()
            .gap(px(11.))
            .h(px(56.))
            .px(px(16.))
            .child(icon("search", 20., palette.muted))
            .child(div().flex_1().min_w_0().child(inputs.search.clone()))
            .child(
                self.action("close-search", Command::CloseOverlay, true, cx)
                    .child(keycap(palette, "Esc")),
            )
            .child(
                self.action("submit-search", Command::Search, true, cx)
                    .child(keycap(palette, "Найти")),
            );
        let content = div()
            .id("search-results")
            .track_scroll(&self.search_scroll)
            .overflow_y_scroll()
            .px(px(7.))
            .pb(px(8.))
            .child(
                div()
                    .px(px(9.))
                    .py(px(12.))
                    .text_size(px(10.))
                    .text_color(rgb(palette.muted))
                    .child(message),
            )
            .when(
                self.show_state(Section::Search, !results.is_empty()),
                |content| {
                    if matches!(state, SectionState::Empty(_)) {
                        content.child(
                            div()
                                .px(px(9.))
                                .pb(px(14.))
                                .child(body(palette, state.message())),
                        )
                    } else {
                        content.child(
                            div()
                                .px(px(7.))
                                .pb(px(8.))
                                .child(self.state_card(Section::Search, cx)),
                        )
                    }
                },
            )
            .children(results.iter().enumerate().map(|(index, media)| {
                let selected = index == self.search_cursor;
                let event = UiEvent::OpenMedia(media.id.clone());
                let enabled = self.accepts(&event);
                self.action(("search-result", index), Command::Emit(event), enabled, cx)
                    .flex()
                    .items_center()
                    .gap(px(11.))
                    .h(px(58.))
                    .px(px(9.))
                    .rounded(px(5.))
                    .when(enabled, |row| {
                        row.hover(move |style| {
                            style.bg(rgb(if selected {
                                palette.selected_hover
                            } else {
                                palette.hover
                            }))
                        })
                    })
                    .when(selected, |row| row.bg(rgb(palette.selected)))
                    .child(self.poster_image(media.poster_url.as_deref(), media.kind, 31.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(media.title.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(10.))
                                    .text_color(rgb(palette.muted))
                                    .child(
                                        media
                                            .year
                                            .map(|year| format!("{year} · "))
                                            .unwrap_or_default()
                                            + match media.kind {
                                                MediaKind::Movie => "Фильм",
                                                MediaKind::Series => "Сериал",
                                            },
                                    ),
                            ),
                    )
                    .when(selected, |row| {
                        row.child(
                            div()
                                .text_color(rgb(palette.muted))
                                .text_size(px(10.))
                                .child("↵ Открыть"),
                        )
                    })
            }));
        let footer = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(16.))
            .min_h(px(35.))
            .px(px(14.))
            .py(px(7.))
            .bg(rgb(palette.panel))
            .child(hint(palette, "↑ ↓", "Выбрать"))
            .child(hint(palette, "↵", "Найти / открыть"))
            .child(hint(palette, "Esc", "Закрыть"));
        modal::surface(
            palette,
            width,
            height,
            (640., 480.),
            header,
            content,
            footer,
        )
    }

    pub(super) fn playback_panel(
        &self,
        width: f32,
        session_visible: bool,
        next_episode: Option<&NextEpisode>,
        cx: &mut Context<Self>,
    ) -> Div {
        let palette = self.palette;
        div()
            .flex()
            .flex_col()
            .absolute()
            .right(px(12.))
            .bottom(px(10.))
            .w(px((width - 24.).clamp(0., 500.)))
            .rounded(px(7.))
            .bg(rgb(palette.elevated))
            .shadow_md()
            .occlude()
            .when(session_visible, |panel| panel.child(self.session_bar(cx)))
            .when_some(next_episode, |panel, episode| {
                panel.child(self.next_episode_row(episode, session_visible, cx))
            })
    }

    fn session_bar(&self, cx: &mut Context<Self>) -> Div {
        let palette = self.palette;
        let transfer = self.model.transfer.as_ref();
        let stage = if self.model.session_stopping {
            "Останавливаем сеанс…"
        } else {
            transfer.map_or("Подготовка видео…", |transfer| {
                transfer.stage.as_str()
            })
        };
        let title = self.model.media.as_ref().map(|media| media.title.as_str());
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
                    .when_some(transfer.and_then(session_metrics), |content, metrics| {
                        content.child(
                            div()
                                .grid()
                                .grid_cols(2)
                                .gap_x(px(12.))
                                .text_size(px(11.))
                                .text_color(rgb(palette.muted))
                                .children(metrics.into_iter().map(|text| div().child(text))),
                        )
                    }),
            )
            .child(
                self.button(
                    "stop-session",
                    "Стоп",
                    Command::Emit(UiEvent::Stop),
                    false,
                    self.model.accepts(&UiEvent::Stop),
                    cx,
                )
                .flex_shrink_0()
                .bg(rgb(palette.panel))
                .h(px(32.)),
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
                    .child(next_episode_text(episode)),
            )
            .when(!self.model.playback_active, |row| {
                let event = UiEvent::PlayNextEpisode(episode.id.clone());
                let enabled = self.model.accepts(&event);
                row.child(
                    self.button(
                        "play-next-episode",
                        "Следующая серия",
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

fn next_episode_text(episode: &NextEpisode) -> String {
    let mut label = format!("S{:02}E{:02}", episode.season, episode.number);
    label.push_str(match episode.state {
        NextEpisodeState::Available => "",
        NextEpisodeState::Preparing => " · Готовится",
        NextEpisodeState::Ready => " · Готова",
    });
    label
}

fn session_metrics(transfer: &TransferView) -> Option<[String; 4]> {
    let torrent = transfer.torrent.as_ref()?;
    let remaining = transfer.remaining().map_or_else(|| "—".into(), bytes);
    Some([
        format!("Сиды по индексу: {}", metric(torrent.indexed_seeds)),
        format!("Подключённые пиры: {}", metric(torrent.peers)),
        format!("Загрузка: {}", rate_metric(torrent.download_bps)),
        format!("Осталось в файле: {remaining}"),
    ])
}

fn keycap(palette: Palette, label: &'static str) -> Div {
    div()
        .rounded(px(3.))
        .bg(rgb(palette.elevated))
        .border_1()
        .border_color(rgb(palette.border))
        .px(px(5.))
        .py(px(2.))
        .text_size(px(10.))
        .text_color(rgb(palette.muted))
        .child(label)
}

fn hint(palette: Palette, key: &'static str, label: &'static str) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(4.))
        .text_size(px(10.))
        .text_color(rgb(palette.muted))
        .child(keycap(palette, key))
        .child(label)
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
        assert_eq!(next_episode_text(&offer), "S02E01 · Готовится");
        offer.state = NextEpisodeState::Ready;
        assert_eq!(next_episode_text(&offer), "S02E01 · Готова");
        offer.state = NextEpisodeState::Available;
        assert_eq!(next_episode_text(&offer), "S02E01");
    }

    #[test]
    fn session_metrics_distinguish_indexed_seeds_live_peers_and_selected_file_bytes() {
        let mut transfer = TransferView {
            done: Some(1_024),
            total: Some(3_072),
            ..TransferView::default()
        };
        assert_eq!(session_metrics(&transfer), None);

        transfer.torrent = Some(TorrentTransferView {
            indexed_seeds: None,
            peers: Some(0),
            download_bps: Some(512),
            ..TorrentTransferView::default()
        });
        assert_eq!(
            session_metrics(&transfer).unwrap(),
            [
                "Сиды по индексу: —",
                "Подключённые пиры: 0",
                "Загрузка: 512 Б/с",
                "Осталось в файле: 2.0 КиБ",
            ]
        );
        transfer.done = transfer.total;
        assert_eq!(
            session_metrics(&transfer).unwrap()[3],
            "Осталось в файле: 0 Б"
        );
        transfer.done = None;
        assert_eq!(
            session_metrics(&transfer).unwrap()[3],
            "Осталось в файле: —"
        );
    }
}

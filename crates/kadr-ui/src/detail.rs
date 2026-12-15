//! Movie and series details. Playback capabilities and watch history are controller-owned.

use gpui::{Context, Div, FontWeight, Stateful, div, prelude::*, px, relative, rgb};

use super::{
    Command, DownloadAction, DownloadId, DownloadState, EpisodeRow, KadrView, Language, MediaCard,
    MediaKind, Palette, PlayerChoice, Popup, SourceRow, UiEvent, icon, screens::measured_fraction,
    section_heading, tonal_panel,
};

/// A provider-labelled, already formatted rating. Missing ratings are omitted.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DetailRating {
    pub provider: String,
    pub value: String,
}

/// Actual player measurements in seconds, or an explicitly stored completion.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PlaybackProgress {
    pub position: Option<u64>,
    pub duration: Option<u64>,
    pub completed: bool,
}

impl PlaybackProgress {
    fn is_resumable(&self) -> bool {
        !self.completed
            && self.position.is_some_and(|position| {
                position > 0 && self.duration.is_none_or(|duration| position < duration)
            })
    }

    fn measured(&self) -> Option<(u64, u64)> {
        match (self.position, self.duration) {
            (Some(position), Some(duration))
                if !self.completed && position > 0 && position < duration =>
            {
                Some((position, duration))
            }
            _ => None,
        }
    }

    fn label(&self, language: Language) -> Option<String> {
        if self.completed {
            Some(language.text("Просмотрено", "Watched").into())
        } else {
            self.measured().map(|(position, duration)| {
                crate::localized_format!(
                    language,
                    "{} из {}",
                    "{} of {}",
                    time_label(language, position),
                    time_label(language, duration)
                )
            })
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EpisodeProgress {
    pub season: u16,
    pub number: u16,
    pub progress: PlaybackProgress,
}

/// Transient watch overrides for the current title. Missing choices inherit global settings.
#[derive(Default)]
pub(super) struct DetailState {
    pub selected_season: Option<u16>,
    pub season_menu: bool,
    pub actions_open: bool,
    pub options_open: bool,
    pub player_override: Option<PlayerChoice>,
    pub progress: Option<PlaybackProgress>,
    pub episode_progress: Vec<EpisodeProgress>,
    pub preferred_resolution: Option<Option<String>>,
    pub preferred_language: Option<Option<String>>,
    pub subtitles_off: Option<bool>,
}

#[derive(Clone, Copy)]
pub(super) enum CardAction {
    Watch,
    Download,
}

pub(super) struct DetailPreview {
    pub action: Option<CardAction>,
    pub id: String,
    pub title: String,
    pub error: Option<String>,
    pub downloaded: bool,
}

impl DetailPreview {
    pub(super) fn open_event(&self) -> UiEvent {
        if self.downloaded {
            UiEvent::OpenDownloadedMedia(self.id.clone())
        } else {
            UiEvent::OpenMedia(self.id.clone())
        }
    }
}

impl KadrView {
    pub(super) fn detail_page(&self, width: f32, cx: &mut Context<Self>) -> Div {
        let palette = self.palette;
        let layout = super::cinema::Layout::new(width);
        let narrow = layout.inner < 620.;
        let page = super::cinema::page(palette, layout).relative();
        let back = self.button(
            "detail-back",
            format!("‹ {}", self.detail_from.title(self.language())),
            Command::BackToResults,
            false,
            true,
            cx,
        );
        if let Some(preview) = &self.detail_preview {
            return page
                .child(div().relative().flex().items_start().child(back))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .items_start()
                        .gap_3()
                        .py_8()
                        .child(
                            div()
                                .text_size(px(if narrow { 30. } else { 42. }))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(preview.title.clone()),
                        )
                        .child(
                            div()
                                .text_color(rgb(if preview.error.is_some() {
                                    palette.error
                                } else {
                                    palette.muted
                                }))
                                .child(
                                    preview
                                        .error
                                        .as_deref()
                                        .unwrap_or(
                                            self.language()
                                                .text("Загружаем карточку…", "Loading title…"),
                                        )
                                        .to_owned(),
                                ),
                        )
                        .when(preview.error.is_some(), |content| {
                            content.child(self.button(
                                "detail-retry",
                                self.language().text("Повторить", "Retry"),
                                Command::RetryDetail,
                                false,
                                self.can_retry_detail(preview),
                                cx,
                            ))
                        }),
                );
        }
        let Some(media) = &self.model.media else {
            return page.child(back).child(
                div().py_8().text_color(rgb(palette.muted)).child(
                    self.language()
                        .text("Карточка ещё не загружена.", "The title hasn’t loaded yet."),
                ),
            );
        };

        let ratings = rating_values(media);
        let metadata = metadata(self.language(), media);
        let copy = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .gap_3()
            .child(kicker(
                palette,
                match media.kind {
                    MediaKind::Movie => self.language().text("ФИЛЬМ", "MOVIE"),
                    MediaKind::Series => self.language().text("СЕРИАЛ", "TV SHOW"),
                },
            ))
            .child(
                div()
                    .text_size(px(if narrow { 30. } else { 42. }))
                    .line_height(px(if narrow { 35. } else { 47. }))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(media.title.clone()),
            )
            .when_some(distinct_original_title(media), |copy, title| {
                copy.child(
                    div()
                        .text_size(px(13.))
                        .text_color(rgb(palette.muted))
                        .child(title.to_owned()),
                )
            })
            .when(!metadata.is_empty(), |copy| {
                copy.child(
                    div()
                        .text_size(px(12.))
                        .line_height(px(19.))
                        .text_color(rgb(palette.muted))
                        .child(metadata),
                )
            })
            .when(
                !ratings.is_empty() || media.id.starts_with("trakt:"),
                |copy| copy.child(self.rating_row(media, ratings, cx)),
            )
            .when_some(self.detail_current_progress(media), |copy, progress| {
                copy.when_some(progress.label(self.language()), |copy, label| {
                    copy.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .max_w(px(390.))
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(rgb(palette.muted))
                                    .child(label),
                            )
                            .when_some(progress.measured(), |progress, (position, duration)| {
                                progress.child(progress_bar(palette, position, duration))
                            }),
                    )
                })
            })
            .when_some(
                media
                    .description
                    .as_deref()
                    .filter(|text| !text.trim().is_empty()),
                |copy, description| {
                    copy.child(
                        div()
                            .mt_1()
                            .max_w(px(750.))
                            .text_size(px(13.))
                            .line_height(px(21.))
                            .text_color(rgb(palette.muted))
                            .child(description.trim().to_owned()),
                    )
                },
            )
            .child(self.detail_watch_actions(media, cx))
            .when(self.detail.options_open, |copy| {
                copy.child(self.detail_playback_options(narrow, cx))
            });

        let backdrop = self.backdrop_source(
            &media.id,
            media.backdrop_url.as_deref(),
            media.poster_url.as_deref(),
        );
        let backdrop = self.cinema_backdrop(backdrop, if narrow { 430. } else { 500. });
        let page = page
            .child(div().flex().items_start().child(back))
            .child(
                div()
                    .flex()
                    .items_start()
                    .when(narrow, |hero| hero.flex_col())
                    .gap(px(if narrow { 20. } else { 30. }))
                    .pt(px(if narrow { 24. } else { 40. }))
                    .child(self.cinema_poster(media, if narrow { 120. } else { 190. }))
                    .child(copy),
            )
            .when(media.kind == MediaKind::Series, |page| {
                page.child(self.detail_episodes(media, narrow, cx))
            })
            .when(!self.model.cast.is_empty(), |page| {
                page.child(
                    div()
                        .mt_6()
                        .child(section_heading(self.language().text("В ролях", "Cast")))
                        .child(
                            div()
                                .mt_2()
                                .text_size(px(13.))
                                .line_height(px(21.))
                                .text_color(rgb(palette.muted))
                                .child(self.model.cast.join(" · ")),
                        ),
                )
            })
            .when(!self.model.related.is_empty(), |page| {
                let title = if media.kind == MediaKind::Movie {
                    self.language().text("Похожие фильмы", "Similar movies")
                } else {
                    self.language().text("Похожие сериалы", "Similar shows")
                };
                page.child(
                    div().mt_6().child(section_heading(title)).child(
                        div()
                            .mt_3()
                            .grid()
                            .grid_cols(layout.columns as u16)
                            .gap(px(14.))
                            .children(self.model.related.iter().map(|m| {
                                self.cinema_card(
                                    m,
                                    layout.card_width(),
                                    false,
                                    UiEvent::OpenMedia(m.id.clone()),
                                    cx,
                                )
                            })),
                    ),
                )
            });
        div().relative().w_full().child(backdrop).child(page)
    }

    pub(super) fn score_choices(
        &self,
        panel: Div,
        media: &MediaCard,
        cx: &mut Context<Self>,
    ) -> Div {
        let l = self.language();
        let score = self.model.ratings.get(&media.id).copied();
        panel
            .children((1u8..=10).map(|value| {
                self.choice(
                    ("score", value as usize),
                    value.to_string(),
                    Command::Emit(UiEvent::Rate {
                        id: media.id.clone(),
                        score: value,
                    }),
                    score == Some(value),
                    true,
                    cx,
                )
                .size(px(32.))
                .px_0()
            }))
            .when(score.is_some(), |panel| {
                panel.child(
                    self.choice(
                        "unrate",
                        l.text("Снять оценку", "Remove rating"),
                        Command::Emit(UiEvent::Rate {
                            id: media.id.clone(),
                            score: 0,
                        }),
                        false,
                        true,
                        cx,
                    )
                    .h(px(32.))
                    .px_2(),
                )
            })
    }

    fn rating_row(
        &self,
        media: &MediaCard,
        ratings: Vec<DetailRating>,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette;
        let l = self.language();
        let (main, other) = split_ratings(ratings);
        let score = self.model.ratings.get(&media.id).copied();
        let label = score.map_or_else(
            || l.text("Оценить", "Rate").to_owned(),
            |n| crate::localized_format!(l, "Моя оценка · {n}/10", "My rating · {n}/10"),
        );
        let rating = |r: DetailRating| {
            div()
                .flex()
                .gap_1()
                .items_center()
                .child(
                    div()
                        .text_size(px(14.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(p.accent))
                        .child(r.value),
                )
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(rgb(p.muted))
                        .child(r.provider),
                )
        };
        let n = other.len();
        let row = div()
            .flex()
            .relative()
            .flex_wrap()
            .items_center()
            .gap_3()
            .children(main.into_iter().map(rating))
            .when(n > 0, |row| {
                row.child(
                    self.choice(
                        "other-ratings",
                        crate::localized_format!(l, "Ещё {n}", "More ({n})"),
                        Command::Popup(Some(Popup::Ratings)),
                        self.popup == Some(Popup::Ratings),
                        true,
                        cx,
                    )
                    .h(px(30.))
                    .px_2()
                    .text_size(px(12.)),
                )
            })
            .when(media.id.starts_with("trakt:"), |row| {
                row.child(
                    self.button(
                        "my-rating",
                        label,
                        Command::Popup(Some(Popup::Rate)),
                        false,
                        true,
                        cx,
                    )
                    .h(px(30.))
                    .px_2()
                    .text_size(px(12.))
                    .when(score.is_some(), |b| {
                        b.bg(rgb(p.selected)).text_color(rgb(p.text))
                    }),
                )
            });
        let panel = div()
            .p_2()
            .flex()
            .flex_wrap()
            .gap_2()
            .items_center()
            .rounded_md()
            .shadow_md()
            .bg(rgb(p.dialog));
        let panel = match self.popup {
            Some(Popup::Ratings) => panel.children(other.into_iter().map(rating)).child(
                self.choice(
                    "ratings-close",
                    l.text("Закрыть", "Close"),
                    Command::Popup(None),
                    false,
                    true,
                    cx,
                )
                .h(px(30.))
                .px_2(),
            ),
            Some(Popup::Rate) => self.score_choices(panel, media, cx),
            _ => return row,
        };
        row.child(gpui::deferred(
            div()
                .id("rating-popup")
                .absolute()
                .top_full()
                .left_0()
                .w_full()
                .max_w(px(440.))
                .pt_1()
                .on_mouse_down_out(
                    cx.listener(|view, _, _, cx| view.run_command(&Command::Popup(None), cx)),
                )
                .child(
                    self.spatial
                        .scoped(super::remote_navigation::DETAIL_ACTIONS, panel),
                ),
        ))
    }

    fn detail_current_progress(&self, media: &MediaCard) -> Option<&PlaybackProgress> {
        if media.kind == MediaKind::Series {
            let (season, number) = self.model.selected_episode?;
            self.detail
                .episode_progress
                .iter()
                .find(|row| row.season == season && row.number == number)
                .map(|row| &row.progress)
        } else {
            self.detail.progress.as_ref()
        }
    }

    fn ready_detail_download(&self, media: &MediaCard) -> Option<DownloadId> {
        let episode = match media.kind {
            MediaKind::Movie => None,
            MediaKind::Series => Some(self.model.selected_episode?),
        };
        self.ready_download(&media.id, episode)
    }

    pub(super) fn detail_watch_event(&self, media: &MediaCard, resume: bool) -> UiEvent {
        if let Some(id) = self.ready_detail_download(media) {
            return UiEvent::Download(if resume {
                DownloadAction::Play(id)
            } else {
                DownloadAction::PlayFromStart(id)
            });
        }
        UiEvent::WatchDetail {
            resume,
            preferences: self.playback_options(),
        }
    }

    pub(super) fn primary_watch(&self, media: &MediaCard) -> Option<Command> {
        let episode = self
            .model
            .selected_episode
            .filter(|_| media.kind == MediaKind::Series);
        if media.kind == MediaKind::Series
            && episode.is_none_or(|key| !self.has_aired(&media.id, key))
        {
            return None;
        }
        let progress = self.detail_current_progress(media);
        if !progress.is_some_and(PlaybackProgress::is_resumable)
            && (self.watched(&media.id, episode) || progress.is_some_and(|p| p.completed))
        {
            Some(Command::WatchDetailFromStart)
        } else {
            Some(Command::WatchDetail)
        }
    }

    fn detail_watch_actions(&self, media: &MediaCard, cx: &mut Context<Self>) -> Stateful<Div> {
        let palette = self.palette;
        let language = self.language();
        let episode = self
            .model
            .selected_episode
            .filter(|_| media.kind == MediaKind::Series);
        let watch = self.primary_watch(media);
        let needs_episode = watch.is_none();
        let progress = self.detail_current_progress(media);
        let watched = !needs_episode && self.watched(&media.id, episode);
        let resumable = progress.is_some_and(PlaybackProgress::is_resumable);
        let replay = matches!(watch, Some(Command::WatchDetailFromStart));
        let watch_event = self.detail_watch_event(media, !replay);
        let watch_enabled = !needs_episode && self.model.accepts(&watch_event);
        let label = if self.model.movie_watch_pending && self.ready_detail_download(media).is_none()
        {
            language
                .text("Подбираем источник…", "Finding a source…")
                .into()
        } else if needs_episode {
            language.text("Выберите эпизод", "Select an episode").into()
        } else {
            let verb = if replay {
                language.text("Смотреть снова", "Watch again")
            } else if resumable {
                language.text("Продолжить", "Continue")
            } else if episode.is_some()
                && self.model.watched.contains_key(&media.id)
                && episode == self.preferred_episode()
            {
                language.text("Следующий эпизод", "Watch next episode")
            } else {
                language.text("Смотреть", "Watch")
            };
            verb.to_owned()
        };
        let tooltip = episode.map_or_else(
            || label.clone(),
            |(s, e)| format!("{label} · S{s:02}E{e:02}"),
        );
        let favorite = self.model.media_favorite;
        let more = self.detail.actions_open;
        div()
            .id("detail-actions")
            .flex()
            .flex_col()
            .items_start()
            .gap_2()
            .mt_1()
            .when(more, |actions| {
                actions.on_mouse_down_out(cx.listener(|view, _, _, cx| {
                    view.detail.actions_open = false;
                    cx.notify();
                }))
            })
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        self.page_tooltip(
                            self.button(
                                "detail-watch",
                                label,
                                watch.unwrap_or(Command::WatchDetail),
                                true,
                                watch_enabled,
                                cx,
                            )
                            .h(px(46.))
                            .min_w(px(122.))
                            .gap_2()
                            .flex_row_reverse()
                            .when(watch_enabled, |button| {
                                button.active(move |style| style.bg(rgb(palette.primary)))
                            })
                            .child(icon(
                                "play-solid",
                                21.,
                                palette.primary_text,
                            )),
                            tooltip,
                        ),
                    )
                    .when(media.id.starts_with("trakt:"), |row| {
                        let listed = self.model.watchlist.iter().any(|m| m.id == media.id);
                        let list = Command::Emit(UiEvent::Mark {
                            id: media.id.clone(),
                            episodes: None,
                            value: !listed,
                        });
                        let mark = Command::Emit(UiEvent::Mark {
                            id: media.id.clone(),
                            episodes: Some(episode.into_iter().collect()),
                            value: !watched,
                        });
                        row.child(
                            self.page_tooltip(
                                self.detail_icon_action("detail-list", list, listed, true, cx)
                                    .child(icon(
                                        if listed { "bookmark-solid" } else { "bookmark" },
                                        21.,
                                        if listed { palette.accent } else { palette.text },
                                    )),
                                if listed {
                                    language
                                        .text("Убрать из списка просмотра", "Remove from watchlist")
                                } else {
                                    language.text("Добавить в список просмотра", "Add to watchlist")
                                },
                            ),
                        )
                        .child(
                            self.page_tooltip(
                                self.detail_icon_action(
                                    "detail-watched",
                                    mark,
                                    watched,
                                    !needs_episode,
                                    cx,
                                )
                                .child(icon(
                                    "check",
                                    21.,
                                    if watched {
                                        palette.accent
                                    } else {
                                        palette.text
                                    },
                                )),
                                if needs_episode {
                                    language.text("Выберите эпизод", "Select an episode")
                                } else if watched {
                                    language.text("Снять отметку о просмотре", "Mark unwatched")
                                } else {
                                    language.text("Отметить просмотренным", "Mark watched")
                                },
                            ),
                        )
                    })
                    .when(
                        super::download_source_dialog::is_downloadable_title(media),
                        |row| {
                            row.child(self.detail_download_button(
                                media,
                                episode,
                                needs_episode,
                                cx,
                            ))
                        },
                    )
                    .child(
                        self.page_tooltip(
                            self.detail_icon_action(
                                "detail-more",
                                Command::ToggleDetailActions,
                                more,
                                true,
                                cx,
                            )
                            .child(icon(
                                "ellipsis",
                                21.,
                                if more { palette.accent } else { palette.text },
                            )),
                            language.text("Дополнительные действия", "More actions"),
                        ),
                    ),
            )
            .when(more, |actions| {
                let can_choose_release =
                    !self.model.sources.is_empty() || self.source_search_notice().is_none();
                actions.child(
                    self.spatial.scoped(
                        super::remote_navigation::DETAIL_ACTIONS,
                        div()
                            .flex()
                            .flex_col()
                            .min_w(px(210.))
                            .max_w_full()
                            .p_1()
                            .rounded(px(7.))
                            .bg(rgb(palette.dialog))
                            .shadow_md()
                            .when(!media.id.starts_with("source:") || favorite, |menu| {
                                menu.child(self.detail_menu_item(
                                    "detail-favorite",
                                    if favorite {
                                        language.text("Убрать из библиотеки", "Remove from library")
                                    } else {
                                        language.text("В библиотеку", "Add to library")
                                    },
                                    if favorite {
                                        "bookmark-solid"
                                    } else {
                                        "bookmark"
                                    },
                                    Command::Emit(UiEvent::ToggleFavorite),
                                    self.model.accepts(&UiEvent::ToggleFavorite),
                                    cx,
                                ))
                            })
                            .when(resumable, |menu| {
                                menu.child(self.detail_menu_item(
                                    "detail-start-over",
                                    language.text("С начала", "Start over"),
                                    "retry",
                                    Command::WatchDetailFromStart,
                                    watch_enabled,
                                    cx,
                                ))
                            })
                            .when(can_choose_release, |menu| {
                                let event = UiEvent::ChoosePlaybackRelease;
                                let enabled =
                                    self.model.accepts(&event) && !self.model.playback_active;
                                menu.child(self.detail_menu_item(
                                    "detail-release",
                                    language.text("Выбрать раздачу", "Choose a release"),
                                    "film",
                                    Command::Emit(event),
                                    enabled,
                                    cx,
                                ))
                            })
                            .child(self.detail_menu_item(
                                "detail-options",
                                language.text("Параметры воспроизведения", "Playback options"),
                                "sliders",
                                Command::TogglePlaybackOptions,
                                true,
                                cx,
                            ))
                            .when(
                                !media.attribution.as_str(language).trim().is_empty(),
                                |menu| {
                                    menu.child(
                                        div()
                                            .p_2()
                                            .text_size(px(10.))
                                            .text_color(rgb(palette.muted))
                                            .child(media.attribution.as_str(language).to_owned()),
                                    )
                                },
                            ),
                    ),
                )
            })
    }

    fn detail_icon_action(
        &self,
        id: &'static str,
        command: Command,
        selected: bool,
        enabled: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let palette = self.palette;
        self.action(id, command, enabled, cx)
            .relative()
            .size(px(46.))
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .bg(rgb(if selected {
                palette.selected
            } else {
                palette.elevated
            }))
            .when(enabled, |button| {
                button
                    .hover(move |style| {
                        style.bg(rgb(if selected {
                            palette.selected_hover
                        } else {
                            palette.hover
                        }))
                    })
                    .active(move |style| style.bg(rgb(palette.selected)))
            })
    }

    fn detail_menu_item(
        &self,
        id: &'static str,
        label: &'static str,
        glyph: &'static str,
        command: Command,
        enabled: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let palette = self.palette;
        self.action(id, command, enabled, cx)
            .flex()
            .items_center()
            .gap_2()
            .min_h(px(34.))
            .px_2()
            .when(enabled, |item| {
                item.hover(move |style| style.bg(rgb(palette.hover)))
                    .active(move |style| style.bg(rgb(palette.selected)))
            })
            .child(icon(glyph, 16., palette.muted))
            .child(label)
    }

    fn detail_download_button(
        &self,
        media: &MediaCard,
        episode: Option<(u16, u16)>,
        needs_episode: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let language = self.language();
        let palette = self.palette;
        let item = self
            .download_title(&media.id)
            .filter(|_| !needs_episode)
            .and_then(|title| {
                let matching = || title.items.iter().filter(|item| item.episode == episode);
                matching()
                    .find(|item| !item.state.is_copy())
                    .or_else(|| matching().find(|item| item.state == DownloadState::Ready))
                    .or_else(|| matching().next())
            });
        let (glyph, color, progress) = match item {
            Some(item) if item.state == DownloadState::Downloading => (
                "download",
                palette.accent,
                measured_fraction(Some(item.verified_bytes), item.total_bytes),
            ),
            Some(item) => {
                let (glyph, color) = match item.state {
                    DownloadState::Ready => ("check", palette.accent),
                    DownloadState::Queued => ("clock", palette.muted),
                    DownloadState::Paused => ("pause", palette.muted),
                    DownloadState::WaitingForDestination | DownloadState::Missing => {
                        ("info", palette.warning)
                    }
                    DownloadState::Failed(_) => ("retry", palette.error),
                    DownloadState::Downloading => unreachable!(),
                };
                (glyph, color, None)
            }
            None => ("download", palette.text, None),
        };
        let tooltip = if let Some(item) = item {
            let status = if item.state == DownloadState::Ready {
                language.text("Доступно локально", "Available offline")
            } else {
                item.state.status(language)
            };
            progress.map_or_else(
                || status.to_owned(),
                |progress| format!("{status} · {:.0}%", progress * 100.),
            )
        } else {
            language.text("Скачать", "Download").into()
        };
        self.page_tooltip(
            self.detail_icon_action(
                "detail-download",
                Command::DownloadDialog(super::download_source_dialog::DownloadDialogCommand::Open),
                item.is_some(),
                self.can_open_download_dialog(media),
                cx,
            )
            .child(icon(glyph, 21., color))
            .when_some(progress, |button, progress| {
                button.child(
                    div()
                        .absolute()
                        .bottom(px(5.))
                        .left(px(8.))
                        .right(px(8.))
                        .h(px(2.))
                        .rounded(px(1.))
                        .bg(rgb(palette.border))
                        .child(div().h_full().w(relative(progress)).bg(rgb(palette.accent))),
                )
            }),
            tooltip,
        )
    }

    fn detail_playback_options(&self, narrow: bool, cx: &mut Context<Self>) -> Div {
        let palette = self.palette;
        let enabled =
            !self.model.playback_active && !self.model.preparing && !self.model.movie_watch_pending;
        let resolution = &self.detail.preferred_resolution;
        let language = &self.detail.preferred_language;
        let defaults = self.settings.as_ref();
        let quality_options = preference_options(
            self.language(),
            source_resolutions(&self.model.sources),
            resolution,
            defaults.and_then(|settings| settings.quality.as_deref()),
        );
        let language_options = preference_options(
            self.language(),
            source_languages(&self.model.sources),
            language,
            defaults.and_then(|settings| settings.audio.as_deref()),
        );
        tonal_panel(palette)
            .relative()
            .gap_4()
            .max_w(px(690.))
            .child(
                option_group(
                    palette,
                    self.language()
                        .text("Плеер для следующего запуска", "Player for the next launch"),
                )
                .child(
                    div().flex().flex_wrap().gap_2().children(
                        std::iter::once(None)
                            .chain(PlayerChoice::PLAYERS.map(Some))
                            .enumerate()
                            .map(|(index, player)| {
                                let label = player.map_or_else(
                                    || self.language().text("Из настроек", "Use default"),
                                    |player| player.playback_label(self.language()),
                                );
                                let available =
                                    player.is_none_or(|player| self.player_is_available(player));
                                let button = self
                                    .choice(
                                        ("detail-player", index),
                                        label,
                                        Command::SetDetailPlayer(player),
                                        player == self.detail.player_override,
                                        enabled && available,
                                        cx,
                                    )
                                    .h(px(30.))
                                    .px_3()
                                    .text_size(px(11.));
                                if available {
                                    button
                                } else {
                                    self.page_tooltip(
                                        button,
                                        self.language()
                                            .text("Плеер недоступен", "Player unavailable"),
                                    )
                                }
                            }),
                    ),
                ),
            )
            .child(
                div()
                    .flex()
                    .when(narrow, |options| options.flex_col())
                    .gap_5()
                    .child(
                        option_group(
                            palette,
                            self.language().text("Качество источника", "Source quality"),
                        )
                        .child(div().flex().flex_wrap().gap_2().children(
                            quality_options.into_iter().enumerate().map(
                                |(index, (value, label))| {
                                    self.choice(
                                        ("detail-quality", index),
                                        label,
                                        Command::SetDetailResolution(value.clone()),
                                        &value == resolution,
                                        enabled,
                                        cx,
                                    )
                                    .h(px(30.))
                                    .px_3()
                                    .text_size(px(11.))
                                },
                            ),
                        )),
                    )
                    .child(
                        option_group(
                            palette,
                            self.language()
                                .text("Предпочтительный язык аудио", "Preferred audio language"),
                        )
                        .child(div().flex().flex_wrap().gap_2().children(
                            language_options.into_iter().enumerate().map(
                                |(index, (value, label))| {
                                    self.choice(
                                        ("detail-language", index),
                                        label,
                                        Command::SetDetailLanguage(value.clone()),
                                        &value == language,
                                        enabled,
                                        cx,
                                    )
                                    .h(px(30.))
                                    .px_3()
                                    .text_size(px(11.))
                                },
                            ),
                        )),
                    ),
            )
            .child(
                option_group(palette, self.language().text("Субтитры", "Subtitles")).child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .children(
                            [
                                (
                                    "detail-subtitles-inherit",
                                    if defaults.is_some_and(|settings| settings.subtitles_off) {
                                        self.language()
                                            .text("Из настроек · выключены", "Settings · Off")
                                    } else {
                                        self.language().text(
                                            "Из настроек · в плеере",
                                            "Settings · Player default",
                                        )
                                    },
                                    None,
                                ),
                                (
                                    "detail-subtitles-player",
                                    self.language().text("В плеере", "Player default"),
                                    Some(false),
                                ),
                                (
                                    "detail-subtitles-off",
                                    self.language().text("Выключены", "Off"),
                                    Some(true),
                                ),
                            ]
                            .into_iter()
                            .map(|(id, label, value)| {
                                self.choice(
                                    id,
                                    label,
                                    Command::SetDetailSubtitlesOff(value),
                                    self.detail.subtitles_off == value,
                                    enabled,
                                    cx,
                                )
                                .h(px(30.))
                                .px_3()
                                .text_size(px(11.))
                            }),
                        )
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(rgb(palette.muted))
                                .child(self.language().text(
                                    "Выбор доступных дорожек — в плеере.",
                                    "Choose from available tracks in the player.",
                                )),
                        ),
                ),
            )
    }

    pub(super) fn current_detail_season(&self, media: &MediaCard) -> Option<u16> {
        selected_season(
            &seasons(&media.episodes),
            self.detail.selected_season,
            self.model.selected_episode,
        )
    }

    fn aired_keys(&self, media: &MediaCard, season: Option<u16>) -> Vec<(u16, u16)> {
        media
            .episodes
            .iter()
            .map(|ep| (ep.season, ep.number))
            .filter(|key| {
                key.1 > 0
                    && season.map_or(key.0 > 0, |s| s == key.0)
                    && self.has_aired(&media.id, *key)
            })
            .collect()
    }

    fn series_progress(
        &self,
        media: &MediaCard,
        season: Option<u16>,
        cx: &mut Context<Self>,
    ) -> Div {
        let l = self.language();
        let show = self.aired_keys(media, None);
        let keys = self.aired_keys(media, season);
        let count = |keys: &[(u16, u16)]| {
            keys.iter()
                .filter(|key| self.watched(&media.id, Some(**key)))
                .count()
        };
        let total = count(&show);
        let seen = count(&keys);
        let all = seen == keys.len();
        let meter = |label: &str, n: usize, len: usize| {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .min_w(px(125.))
                .max_w(px(220.))
                .flex_1()
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgb(self.palette.muted))
                        .child(format!("{label} · {n}/{len}")),
                )
                .child(progress_bar(self.palette, n as u64, len as u64))
        };
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_3()
            .when(!show.is_empty(), |row| {
                row.child(meter(l.text("Сериал", "Show"), total, show.len()))
            })
            .when(season.is_some() && !keys.is_empty(), |row| {
                let targets = keys
                    .iter()
                    .copied()
                    .filter(|key| all || !self.watched(&media.id, Some(*key)))
                    .collect();
                row.child(meter(l.text("Сезон", "Season"), seen, keys.len()))
                    .child(
                        self.button(
                            "mark-season",
                            if all {
                                l.text("Снять отметки сезона", "Unmark season")
                            } else {
                                l.text("Отметить сезон", "Mark season watched")
                            },
                            Command::Emit(UiEvent::Mark {
                                id: media.id.clone(),
                                episodes: Some(targets),
                                value: !all,
                            }),
                            false,
                            true,
                            cx,
                        )
                        .h(px(32.))
                        .text_size(px(12.)),
                    )
            })
    }

    fn detail_episodes(&self, media: &MediaCard, narrow: bool, cx: &mut Context<Self>) -> Div {
        let palette = self.palette;
        let selected_season = self.current_detail_season(media);
        let episodes = season_episodes(&media.episodes, selected_season);
        div()
            .relative()
            .flex()
            .flex_col()
            .gap_3()
            .mt_6()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(section_heading(self.language().text("Эпизоды", "Episodes")))
                    .when_some(selected_season, |header, season| {
                        header.child(self.button(
                            "detail-season-selector",
                            format!("{}  ▾", season_label(self.language(), season)),
                            Command::ToggleDetailSeasons,
                            false,
                            !self.model.playback_active,
                            cx,
                        ).h(px(32.)).text_size(px(12.)))
                    })
                    .flex_wrap()
                    .when(!media.id.starts_with("trakt:show:"),|heading|heading.child(div().text_size(px(11.)).text_color(rgb(palette.muted)).child(episode_count(self.language(),episodes.len())))),
            )
            .when(media.id.starts_with("trakt:show:"),|section|section.child(self.series_progress(media,selected_season,cx)))
            .when(self.detail.season_menu, |section| section.child(self.spatial.scoped(super::remote_navigation::DETAIL_SEASONS, self.spatial_scroll(
                div().id("detail-season-options").max_h(px(168.)).overflow_y_scroll()
                .flex().flex_wrap().gap_2().children(
                    seasons(&media.episodes).into_iter().map(|season| {
                        self.choice(
                            ("detail-season", usize::from(season)),
                            season_label(self.language(), season),
                            Command::SelectDetailSeason(season),
                            Some(season) == selected_season,
                            true,
                            cx,
                        )
                        .h(px(32.))
                        .text_size(px(12.))
                    }),
                ),
            ))))
            .when(episodes.is_empty(), |section| {
                section.child(
                    div()
                        .py_3()
                        .text_size(px(12.))
                        .line_height(px(19.))
                        .text_color(rgb(palette.muted))
                        .child(self.language().text("Список эпизодов отсутствует. Сезон и эпизод можно указать при выборе файла источника.", "No episode list is available. You can specify the season and episode when choosing a source file.")),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .children(episodes.into_iter().map(|episode| {
                        let key=(episode.season,episode.number);
                        let watched=self.watched(&media.id,Some(key));
                        div().flex().items_center().gap_2().child(div().flex_1().min_w_0().child(self.detail_episode_row(media, episode, narrow, cx)))
                        .when(media.id.starts_with("trakt:show:") && self.has_aired(&media.id,key),|row|{
                            let action=Command::Emit(UiEvent::Mark{id:media.id.clone(),episodes:Some(vec![key]),value:!watched});
                            let button=self.action(("mark-episode",(usize::from(key.0)<<16)|usize::from(key.1)),action,true,cx)
                                .size(px(34.)).flex().items_center().justify_center()
                                .hover(move|style|style.bg(rgb(palette.hover)))
                                .when(watched,|button|button.bg(rgb(palette.selected)))
                                .when(watched, |b| b.child(icon("check",17.,palette.accent)))
                                .when(!watched, |b| b.child(div().size(px(14.)).rounded_full().border_1().border_color(rgb(palette.muted))));
                            row.child(self.page_tooltip(button,if watched{self.language().text("Снять отметку","Mark unwatched")}else{self.language().text("Отметить просмотренным","Mark watched")}))
                        })
                    })),
            )
    }

    fn detail_episode_row(
        &self,
        media: &MediaCard,
        episode: &EpisodeRow,
        narrow: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let palette = self.palette;
        let selected = self.model.selected_episode == Some((episode.season, episode.number));
        let event = UiEvent::SelectEpisode {
            season: episode.season,
            number: episode.number,
        };
        let enabled = !self.model.playback_active
            && self.model.accepts(&event)
            && self.has_aired(&media.id, (episode.season, episode.number));
        let downloaded = self
            .ready_download(&media.id, Some((episode.season, episode.number)))
            .is_some();
        let progress = self
            .detail
            .episode_progress
            .iter()
            .find(|row| row.season == episode.season && row.number == episode.number)
            .map(|row| &row.progress);
        self.action(
            (
                "detail-episode",
                (usize::from(episode.season) << 16) | usize::from(episode.number),
            ),
            Command::Emit(event),
            enabled,
            cx,
        )
        .flex()
        .items_center()
        .gap_3()
        .min_h(px(48.))
        .px_3()
        .py_2()
        .when(selected, |row| row.bg(rgb(palette.selected)))
        .when(enabled, |row| {
            row.hover(move |style| {
                style.bg(rgb(if selected {
                    palette.selected_hover
                } else {
                    palette.hover
                }))
            })
        })
        .child(
            div()
                .w(px(if narrow { 28. } else { 38. }))
                .flex_shrink_0()
                .text_size(px(14.))
                .text_color(rgb(if selected {
                    palette.accent
                } else {
                    palette.muted
                }))
                .child(format!("{:02}", episode.number)),
        )
        .when(!narrow, |row| {
            row.child(
                div()
                    .w(px(58.))
                    .h(px(33.))
                    .flex_shrink_0()
                    .overflow_hidden()
                    .rounded_sm()
                    .bg(rgb(palette.panel))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(icon("tv", 14., palette.muted))
                    .when_some(
                        episode
                            .screenshot_url
                            .as_ref()
                            .filter(|_| self.catalog_enabled()),
                        |preview, url| {
                            let url = url.clone();
                            // Only lay out the image once its row is visible. GPUI
                            // starts the request during image layout.
                            preview.relative().child(
                                gpui::canvas(
                                    move |bounds, window, cx| {
                                        if !window.content_mask().bounds.intersects(&bounds) {
                                            return None;
                                        }
                                        let mut image = gpui::img(url)
                                            .w(bounds.size.width)
                                            .h(bounds.size.height)
                                            .object_fit(gpui::ObjectFit::Cover)
                                            .into_any_element();
                                        image.prepaint_as_root(
                                            bounds.origin,
                                            bounds.size.into(),
                                            window,
                                            cx,
                                        );
                                        Some(image)
                                    },
                                    |_, image, window, cx| {
                                        if let Some(mut image) = image {
                                            image.paint(window, cx);
                                        }
                                    },
                                )
                                .absolute()
                                .inset_0(),
                            )
                        },
                    ),
            )
        })
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .gap_1()
                .child(
                    div()
                        .text_size(px(13.))
                        .line_height(px(16.))
                        .font_weight(if selected {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::NORMAL
                        })
                        .child(if episode.title.trim().is_empty() {
                            crate::localized_format!(
                                self.language(),
                                "Эпизод {}",
                                "Episode {}",
                                episode.number
                            )
                        } else {
                            episode.title.clone()
                        }),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .text_size(px(10.))
                        .line_height(px(12.))
                        .text_color(rgb(palette.muted))
                        .when_some(
                            episode.runtime_minutes.filter(|minutes| *minutes > 0),
                            |meta, minutes| {
                                meta.child(crate::localized_format!(
                                    self.language(),
                                    "{minutes} мин",
                                    "{minutes} min"
                                ))
                            },
                        )
                        .when_some(
                            progress.and_then(|progress| progress.label(self.language())),
                            |meta, label| meta.child(label),
                        )
                        .when(downloaded, |meta| {
                            meta.child(
                                div()
                                    .text_color(rgb(palette.accent))
                                    .child(self.language().text("Скачано", "Downloaded")),
                            )
                        }),
                )
                .when_some(
                    progress.and_then(PlaybackProgress::measured),
                    |row, (position, duration)| {
                        row.child(
                            div()
                                .max_w(px(180.))
                                .mt_1()
                                .child(progress_bar(palette, position, duration)),
                        )
                    },
                ),
        )
        .when(selected, |row| {
            row.child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .text_size(px(10.))
                    .text_color(rgb(palette.accent))
                    .when(!narrow, |status| {
                        status.child(self.language().text("Выбран", "Selected"))
                    })
                    .child(icon("play", 14., palette.accent)),
            )
        })
        .when(progress.is_some_and(|progress| progress.completed), |row| {
            row.child(icon("check", 16., palette.accent))
        })
    }
}

fn kicker(palette: Palette, label: &'static str) -> Div {
    div()
        .text_size(px(10.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(palette.muted))
        .child(label)
}

fn option_group(palette: Palette, label: &'static str) -> Div {
    div().flex().flex_col().flex_1().min_w_0().gap_2().child(
        div()
            .text_size(px(11.))
            .text_color(rgb(palette.muted))
            .child(label),
    )
}

fn progress_bar(palette: Palette, position: u64, duration: u64) -> Div {
    let ratio = (position as f64 / duration.max(1) as f64).clamp(0., 1.) as f32;
    div()
        .h(px(3.))
        .w_full()
        .rounded_full()
        .overflow_hidden()
        .bg(rgb(palette.control_border))
        .child(div().h_full().w(relative(ratio)).bg(rgb(palette.accent)))
}

fn distinct_original_title(media: &MediaCard) -> Option<&str> {
    let original = media.original_title.as_deref()?.trim();
    let normalized = |title: &str| {
        title
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase()
    };
    (!original.is_empty() && normalized(original) != normalized(&media.title)).then_some(original)
}

fn metadata(language: Language, media: &MediaCard) -> String {
    let mut parts = Vec::new();
    if let Some(year) = media.year {
        parts.push(year.to_string());
    }
    if let Some(minutes) = media.runtime_minutes.filter(|minutes| *minutes > 0) {
        parts.push(crate::localized_format!(
            language,
            "{minutes} мин",
            "{minutes} min"
        ));
    }
    parts.extend(
        media
            .genres
            .iter()
            .map(|genre| genre.trim())
            .filter(|genre| !genre.is_empty())
            .map(str::to_owned),
    );
    if let Some(certification) = media
        .certification
        .as_deref()
        .map(str::trim)
        .filter(|label| !label.is_empty())
    {
        parts.push(certification.to_owned());
    }
    parts.join(" · ")
}

fn split_ratings(ratings: Vec<DetailRating>) -> (Vec<DetailRating>, Vec<DetailRating>) {
    let sources = ["IMDb", "Trakt", "Rotten Tomatoes"];
    let rank = |r: &DetailRating| {
        sources
            .iter()
            .position(|name| name.eq_ignore_ascii_case(&r.provider))
    };
    let (mut main, other): (Vec<_>, Vec<_>) = ratings.into_iter().partition(|r| rank(r).is_some());
    main.sort_by_key(rank);
    (main, other)
}

fn rating_values(media: &MediaCard) -> Vec<DetailRating> {
    let mut ratings = Vec::new();
    if let Some(rating) = media.rating_tenths.filter(|rating| *rating <= 100) {
        ratings.push(DetailRating {
            provider: "Trakt".into(),
            value: format!("{}.{}/10", rating / 10, rating % 10),
        });
    }
    for rating in &media.external_ratings {
        let provider = rating.provider.trim();
        let value = rating.value.trim();
        if !provider.is_empty()
            && !value.is_empty()
            && !ratings
                .iter()
                .any(|existing| existing.provider.eq_ignore_ascii_case(provider))
        {
            ratings.push(DetailRating {
                provider: provider.into(),
                value: value.into(),
            });
        }
    }
    ratings
}

fn preference_options(
    language: Language,
    choices: Vec<(String, String)>,
    selected: &Option<Option<String>>,
    default: Option<&str>,
) -> Vec<(Option<Option<String>>, String)> {
    let mut options = vec![
        (
            None,
            crate::localized_format!(
                language,
                "Из настроек · {}",
                "Settings · {}",
                default.unwrap_or(language.text("автоматически", "Auto"))
            ),
        ),
        (
            Some(None),
            language.text("Автоматически", "Automatic").into(),
        ),
    ];
    options.extend(
        choices
            .into_iter()
            .map(|(value, label)| (Some(Some(value)), label)),
    );
    if let Some(Some(selected)) = selected
        && !options
            .iter()
            .any(|(value, _)| value.as_ref().and_then(Option::as_ref) == Some(selected))
    {
        options.push((
            Some(Some(selected.clone())),
            crate::localized_format!(
                language,
                "{selected} · предпочтение",
                "{selected} · preferred"
            ),
        ));
    }
    options
}

fn source_resolutions(sources: &[SourceRow]) -> Vec<(String, String)> {
    let mut resolutions: Vec<_> = sources
        .iter()
        .filter_map(|source| source.resolution)
        .filter(|resolution| *resolution > 0)
        .collect();
    resolutions.sort_unstable();
    resolutions.dedup();
    resolutions
        .into_iter()
        .map(|resolution| {
            let value = format!("{resolution}p");
            let label = if resolution == 2160 {
                "4K".into()
            } else {
                value.clone()
            };
            (value, label)
        })
        .collect()
}

fn source_languages(sources: &[SourceRow]) -> Vec<(String, String)> {
    let mut languages: Vec<_> = sources
        .iter()
        .flat_map(|source| &source.languages)
        .map(|language| language.trim().to_lowercase())
        .filter(|language| !language.is_empty())
        .collect();
    languages.sort();
    languages.dedup();
    languages
        .into_iter()
        .map(|language| (language.clone(), language))
        .collect()
}

fn seasons(episodes: &[EpisodeRow]) -> Vec<u16> {
    let mut seasons: Vec<_> = episodes.iter().map(|episode| episode.season).collect();
    seasons.sort_unstable_by_key(|season| (*season == 0, *season));
    seasons.dedup();
    seasons
}

fn selected_season(
    seasons: &[u16],
    selected_season: Option<u16>,
    selected_episode: Option<(u16, u16)>,
) -> Option<u16> {
    selected_season
        .filter(|season| seasons.contains(season))
        .or_else(|| {
            selected_episode
                .map(|(season, _)| season)
                .filter(|season| seasons.contains(season))
        })
        .or_else(|| seasons.first().copied())
}

pub(super) fn season_episodes(episodes: &[EpisodeRow], season: Option<u16>) -> Vec<&EpisodeRow> {
    let mut rows: Vec<_> = episodes
        .iter()
        .filter(|episode| Some(episode.season) == season)
        .collect();
    rows.sort_by_key(|episode| episode.number);
    rows
}

pub(super) fn season_label(language: Language, season: u16) -> String {
    if season == 0 {
        language.text("Спецвыпуски", "Specials").into()
    } else {
        crate::localized_format!(language, "Сезон {season}", "Season {season}")
    }
}

pub(super) fn episode_count(language: Language, count: usize) -> String {
    let suffix = match language {
        Language::Russian => match (count % 100, count % 10) {
            (11..=14, _) => "эпизодов",
            (_, 1) => "эпизод",
            (_, 2..=4) => "эпизода",
            _ => "эпизодов",
        },
        Language::English if count == 1 => "episode",
        Language::English => "episodes",
    };
    format!("{count} {suffix}")
}

fn time_label(language: Language, seconds: u64) -> String {
    match seconds {
        0..60 => crate::localized_format!(language, "{seconds} сек", "{seconds} sec"),
        60..3600 => crate::localized_format!(language, "{} мин", "{} min", seconds / 60),
        _ => crate::localized_format!(
            language,
            "{} ч {} мин",
            "{} hr {} min",
            seconds / 3600,
            seconds % 3600 / 60
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn media() -> MediaCard {
        MediaCard {
            id: "test:movie".into(),
            title: "Test title".into(),
            original_title: None,
            year: None,
            description: None,
            poster_url: None,
            backdrop_url: None,
            aired_episodes: None,
            rating_tenths: None,
            runtime_minutes: None,
            genres: Vec::new(),
            certification: None,
            external_ratings: Vec::new(),
            kind: MediaKind::Movie,
            episodes: Vec::new(),
            attribution: crate::UiText::default(),
        }
    }

    #[test]
    fn card_watch_restarts_watched_movies_but_prefers_resume() {
        let mut view = KadrView::new();
        let card = media();
        assert!(matches!(
            view.primary_watch(&card),
            Some(Command::WatchDetail)
        ));
        view.model.watched.insert(card.id.clone(), [None].into());
        assert!(matches!(
            view.primary_watch(&card),
            Some(Command::WatchDetailFromStart)
        ));
        view.detail.progress = Some(PlaybackProgress {
            position: Some(42),
            ..Default::default()
        });
        assert!(matches!(
            view.primary_watch(&card),
            Some(Command::WatchDetail)
        ));
    }

    #[test]
    fn card_watch_requires_an_aired_episode() {
        let mut view = KadrView::new();
        let mut card = media();
        card.kind = MediaKind::Series;
        assert!(view.primary_watch(&card).is_none());
        view.model.selected_episode = Some((1, 1));
        view.model.airing_id = card.id.clone();
        view.model.aired = Some(Default::default());
        assert!(view.primary_watch(&card).is_none());
        view.model.aired = Some([(1, 1)].into());
        assert!(matches!(
            view.primary_watch(&card),
            Some(Command::WatchDetail)
        ));
    }

    fn episode(season: u16, number: u16) -> EpisodeRow {
        EpisodeRow {
            season,
            number,
            title: String::new(),
            runtime_minutes: None,
            screenshot_url: None,
        }
    }

    #[test]
    fn original_title_is_not_repeated_for_case_or_whitespace_differences() {
        let mut media = media();
        for title in ["Test title", " test  TITLE ", "\tTEST\ntitle"] {
            media.original_title = Some(title.into());
            assert_eq!(distinct_original_title(&media), None);
        }
        media.original_title = Some("  Original title  ".into());
        assert_eq!(distinct_original_title(&media), Some("Original title"));
        media.title = "Ёжик".into();
        media.original_title = Some(" ёЖИК ".into());
        assert_eq!(distinct_original_title(&media), None);
        media.original_title = Some(" ".into());
        assert_eq!(distinct_original_title(&media), None);
    }

    #[test]
    fn primary_ratings_keep_audience_variants_in_more() {
        let ratings = [
            "Rotten Tomatoes Audience",
            "Trakt",
            "Rotten Tomatoes",
            "IMDb",
            "TMDB",
        ]
        .map(|provider| DetailRating {
            provider: provider.into(),
            value: "8".into(),
        });
        let (primary, other) = split_ratings(ratings.to_vec());
        assert_eq!(
            primary,
            [ratings[3].clone(), ratings[1].clone(), ratings[2].clone()]
        );
        assert_eq!(other, [ratings[0].clone(), ratings[4].clone()]);
    }

    #[test]
    fn metadata_and_ratings_only_include_actual_nonempty_data() {
        let mut media = media();
        assert!(metadata(Language::Russian, &media).is_empty());
        assert!(rating_values(&media).is_empty());
        media.year = Some(2024);
        media.runtime_minutes = Some(0);
        media.genres = vec![" Drama ".into(), " ".into()];
        media.certification = Some(" TV-14 ".into());
        assert_eq!(metadata(Language::Russian, &media), "2024 · Drama · TV-14");
        media.rating_tenths = Some(85);
        media.external_ratings = vec![
            DetailRating {
                provider: "trakt".into(),
                value: "8.5".into(),
            },
            DetailRating {
                provider: "IMDb".into(),
                value: " 8.1/10 ".into(),
            },
            DetailRating {
                provider: "TMDB".into(),
                value: " ".into(),
            },
        ];
        let ratings = rating_values(&media);
        assert_eq!(ratings.len(), 2);
        assert_eq!(ratings[0].value, "8.5/10");
        assert_eq!(ratings[1].provider, "IMDb");
        assert_eq!(ratings[1].value, "8.1/10");
        media.rating_tenths = Some(101);
        media.external_ratings.clear();
        assert!(rating_values(&media).is_empty());
    }

    #[test]
    fn season_selection_is_valid_and_specials_are_not_the_implicit_default() {
        let rows = [episode(2, 1), episode(0, 1), episode(1, 2), episode(1, 1)];
        let seasons = seasons(&rows);
        assert_eq!(seasons, [1, 2, 0]);
        assert_eq!(selected_season(&seasons, None, None), Some(1));
        assert_eq!(selected_season(&seasons, None, Some((2, 1))), Some(2));
        assert_eq!(selected_season(&seasons, Some(0), Some((2, 1))), Some(0));
        assert_eq!(selected_season(&seasons, Some(8), Some((2, 1))), Some(2));
        assert_eq!(selected_season(&[], Some(1), Some((1, 1))), None);
        assert_eq!(season_label(Language::Russian, 0), "Спецвыпуски");
        assert_eq!(season_label(Language::Russian, 2), "Сезон 2");
        assert_eq!(selected_season(&[0], None, None), Some(0));
        assert_eq!(
            season_episodes(&rows, Some(1))
                .iter()
                .map(|episode| (episode.season, episode.number))
                .collect::<Vec<_>>(),
            [(1, 1), (1, 2)]
        );
        assert!(season_episodes(&rows, None).is_empty());
        assert!(season_episodes(&rows, Some(8)).is_empty());
    }

    #[test]
    fn progress_requires_real_incomplete_measurements_or_explicit_completion() {
        let mut progress = PlaybackProgress::default();
        assert_eq!(progress.label(Language::Russian), None);
        for (position, duration) in [(0, 100), (50, 0), (100, 100), (101, 100)] {
            progress.position = Some(position);
            progress.duration = Some(duration);
            assert_eq!(progress.measured(), None);
            assert_eq!(progress.label(Language::Russian), None);
        }
        progress.position = Some(75);
        progress.duration = Some(600);
        assert_eq!(progress.measured(), Some((75, 600)));
        assert_eq!(
            progress.label(Language::Russian).as_deref(),
            Some("1 мин из 10 мин")
        );
        progress.completed = true;
        assert_eq!(progress.measured(), None);
        assert_eq!(
            progress.label(Language::Russian).as_deref(),
            Some("Просмотрено")
        );
        progress.position = None;
        progress.duration = None;
        assert_eq!(
            progress.label(Language::Russian).as_deref(),
            Some("Просмотрено")
        );
    }

    #[test]
    fn preference_options_preserve_actual_custom_values_without_claiming_tracks() {
        let options = preference_options(
            Language::Russian,
            vec![("ru".into(), "ru".into()), ("en".into(), "en".into())],
            &Some(Some("ja".into())),
            Some("ru"),
        );
        assert_eq!(options[0], (None, "Из настроек · ru".into()));
        assert_eq!(options[1], (Some(None), "Автоматически".into()));
        assert_eq!(
            options.last(),
            Some(&(Some(Some("ja".into())), "ja · предпочтение".into()))
        );
        assert_eq!(
            preference_options(
                Language::Russian,
                vec![("ru".into(), "ru".into())],
                &Some(Some("ru".into())),
                None
            )
            .len(),
            3
        );
        assert!(source_languages(&[]).is_empty());
        assert!(source_resolutions(&[]).is_empty());
        assert_eq!(
            preference_options(Language::Russian, Vec::new(), &None, None).len(),
            2
        );
        assert_eq!(episode_count(Language::Russian, 1), "1 эпизод");
        assert_eq!(episode_count(Language::Russian, 12), "12 эпизодов");
        assert_eq!(episode_count(Language::Russian, 23), "23 эпизода");
    }

    #[test]
    fn choices_use_only_reported_resolution_and_languages_not_release_title_guesses() {
        let mut source = SourceRow {
            index: 0,
            recommended: false,
            possible_match: false,
            title: "1080p RU EN release".into(),
            kind: super::super::SourceKind::Magnet,
            quality: Some("1080p".into()),
            language: Some("ru".into()),
            resolution: None,
            languages: Vec::new(),
            origin: "Provider".into(),
            video_codec: None,
            audio_codec: None,
            peers: None,
            license: None,
            size: None,
            seeds: None,
            rutracker: false,
        };
        assert!(source_resolutions(&[source.clone()]).is_empty());
        assert!(source_languages(&[source.clone()]).is_empty());
        source.resolution = Some(2160);
        source.languages = vec!["JA".into(), " ja ".into(), " ".into()];
        assert_eq!(
            source_resolutions(&[source.clone(), source.clone()]),
            [("2160p".into(), "4K".into())]
        );
        assert_eq!(
            source_languages(&[source.clone(), source]),
            [("ja".into(), "ja".into())]
        );
    }
}

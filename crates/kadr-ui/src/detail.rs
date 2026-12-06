//! Movie and series details. Playback capabilities and watch history are controller-owned.

use gpui::{Context, Div, FontWeight, Stateful, div, prelude::*, px, relative, rgb};

use super::{
    Command, DownloadAction, DownloadId, EpisodeRow, KadrView, MediaCard, MediaKind, Palette,
    PlayerChoice, SourceRow, UiEvent, icon, section_heading, tonal_panel,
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

    fn label(&self) -> Option<String> {
        if self.completed {
            Some("Просмотрено".into())
        } else {
            self.measured().map(|(position, duration)| {
                format!("{} из {}", time_label(position), time_label(duration))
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
    pub options_open: bool,
    pub progress: Option<PlaybackProgress>,
    pub episode_progress: Vec<EpisodeProgress>,
    pub preferred_resolution: Option<Option<String>>,
    pub preferred_language: Option<Option<String>>,
    pub subtitles_off: Option<bool>,
}

pub(super) struct DetailPreview {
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
        let width = if width.is_finite() {
            width.clamp(1., 1400.)
        } else {
            1.
        };
        let padding = if width < 360. {
            16.
        } else if width < 960. {
            24.
        } else {
            32.
        };
        let inner = (width - padding * 2.).max(1.);
        let narrow = inner < 620.;
        let page = div()
            .relative()
            .w_full()
            .max_w(px(width))
            .mx_auto()
            .min_w_0()
            .px(px(padding))
            .pt_6()
            .pb_8()
            .text_color(rgb(palette.text));
        let back = self.button(
            "detail-back",
            format!(
                "‹ {}",
                if self.detail_from_search {
                    "Результаты поиска"
                } else {
                    self.detail_from.title()
                }
            ),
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
                                        .unwrap_or("Загружаем карточку…")
                                        .to_owned(),
                                ),
                        )
                        .when(preview.error.is_some(), |content| {
                            content.child(self.button(
                                "detail-retry",
                                "Повторить",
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
                div()
                    .py_8()
                    .text_color(rgb(palette.muted))
                    .child("Карточка ещё не загружена."),
            );
        };

        let ratings = rating_values(media);
        let metadata = metadata(media);
        let copy = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .gap_3()
            .child(kicker(
                palette,
                match media.kind {
                    MediaKind::Movie => "ФИЛЬМ",
                    MediaKind::Series => "СЕРИАЛ",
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
            .when(!ratings.is_empty(), |copy| {
                copy.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_4()
                        .children(ratings.into_iter().map(|rating| {
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(
                                    div()
                                        .text_size(px(15.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(palette.accent))
                                        .child(rating.value),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.))
                                        .text_color(rgb(palette.muted))
                                        .child(rating.provider),
                                )
                        })),
                )
            })
            .when_some(self.detail_current_progress(media), |copy, progress| {
                copy.when_some(progress.label(), |copy, label| {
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
            .when(!media.attribution.trim().is_empty(), |copy| {
                copy.child(
                    div()
                        .max_w(px(750.))
                        .text_size(px(10.))
                        .line_height(px(16.))
                        .text_color(rgb(palette.muted))
                        .child(media.attribution.trim().to_owned()),
                )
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
            .child(self.detail_watch_actions(media, cx))
            .when(self.detail.options_open, |page| {
                page.child(self.detail_playback_options(narrow, cx))
            });
        div().relative().w_full().child(backdrop).child(page)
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

    fn detail_watch_actions(&self, media: &MediaCard, cx: &mut Context<Self>) -> Div {
        let selected = self.model.selected_episode;
        let needs_episode = media.kind == MediaKind::Series && selected.is_none();
        let ready = self.ready_detail_download(media).is_some();
        let watch_event = self.detail_watch_event(media, true);
        let resumable = self
            .detail_current_progress(media)
            .is_some_and(PlaybackProgress::is_resumable);
        let label = if self.model.movie_watch_pending && !ready {
            "Подбираем источник…".into()
        } else if needs_episode {
            "Выберите эпизод".into()
        } else {
            let verb = if resumable {
                "Продолжить"
            } else {
                "Смотреть"
            };
            match selected.filter(|_| media.kind == MediaKind::Series) {
                Some((season, number)) => format!("{verb} · S{season:02}E{number:02}"),
                None => verb.into(),
            }
        };
        div().flex().flex_col().gap_2().mt_1().child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .child(
                    self.button(
                        "detail-watch",
                        label,
                        Command::WatchDetail,
                        true,
                        !needs_episode && self.model.accepts(&watch_event),
                        cx,
                    )
                    .h(px(42.)),
                )
                .when(resumable, |actions| {
                    actions.child(self.button(
                        "detail-start-over",
                        "С начала",
                        Command::WatchDetailFromStart,
                        false,
                        !needs_episode && self.model.accepts(&watch_event),
                        cx,
                    ))
                })
                .when(
                    super::download_source_dialog::is_downloadable_title(media),
                    |actions| {
                        actions.child(self.button(
                            "detail-download",
                            "Скачать",
                            Command::DownloadDialog(
                                super::download_source_dialog::DownloadDialogCommand::Open,
                            ),
                            false,
                            self.can_open_download_dialog(media),
                            cx,
                        ))
                    },
                )
                .when(media.kind == MediaKind::Movie && ready, |actions| {
                    actions.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .px_2()
                            .text_color(rgb(self.palette.accent))
                            .child(icon("check", 14., self.palette.accent))
                            .child("Скачано"),
                    )
                })
                .child(self.button(
                    "detail-favorite",
                    if self.model.media_favorite {
                        "✓ В избранном"
                    } else {
                        "+ В избранное"
                    },
                    Command::Emit(UiEvent::ToggleFavorite),
                    false,
                    self.model.accepts(&UiEvent::ToggleFavorite),
                    cx,
                ))
                .child(self.choice(
                    "detail-options",
                    "Параметры плеера",
                    Command::TogglePlaybackOptions,
                    self.detail.options_open,
                    true,
                    cx,
                )),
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
            source_resolutions(&self.model.sources),
            resolution,
            defaults.and_then(|settings| settings.quality.as_deref()),
        );
        let language_options = preference_options(
            source_languages(&self.model.sources),
            language,
            defaults.and_then(|settings| settings.audio.as_deref()),
        );
        let subtitles_supported = self.model.default_player != PlayerChoice::Browser;
        tonal_panel(palette)
            .relative()
            .gap_4()
            .mt_6()
            .child(
                div()
                    .flex()
                    .when(narrow, |options| options.flex_col())
                    .gap_5()
                    .child(option_group(palette, "Качество источника").child(
                        div().flex().flex_wrap().gap_2().children(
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
                        ),
                    ))
                    .child(option_group(palette, "Предпочтительный язык аудио").child(
                        div().flex().flex_wrap().gap_2().children(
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
                        ),
                    )),
            )
            .when(subtitles_supported, |options| {
                options.child(
                    option_group(palette, "Субтитры").child(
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
                                            "Из настроек · выключены"
                                        } else {
                                            "Из настроек · в плеере"
                                        },
                                        None,
                                    ),
                                    ("detail-subtitles-player", "В плеере", Some(false)),
                                    ("detail-subtitles-off", "Выключены", Some(true)),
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
                                    .child("Выбор доступных дорожек — в плеере."),
                            ),
                    ),
                )
            })
    }

    pub(super) fn current_detail_season(&self, media: &MediaCard) -> Option<u16> {
        selected_season(
            &seasons(&media.episodes),
            self.detail.selected_season,
            self.model.selected_episode,
        )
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
                    .child(section_heading("Эпизоды"))
                    .when_some(selected_season, |header, season| {
                        header.child(self.button(
                            "detail-season-selector",
                            format!("{}  ▾", season_label(season)),
                            Command::ToggleDetailSeasons,
                            false,
                            !self.model.playback_active,
                            cx,
                        ).h(px(32.)).text_size(px(12.)))
                    })
                    .when(selected_season.is_some(), |heading| {
                        heading.child(
                            div()
                                .text_size(px(11.))
                                .text_color(rgb(palette.muted))
                                .child(episode_count(episodes.len())),
                        )
                    }),
            )
            .when(self.detail.season_menu, |section| section.child(
                div().id("detail-season-options").max_h(px(168.)).overflow_y_scroll()
                .flex().flex_wrap().gap_2().children(
                    seasons(&media.episodes).into_iter().map(|season| {
                        self.choice(
                            ("detail-season", usize::from(season)),
                            season_label(season),
                            Command::SelectDetailSeason(season),
                            Some(season) == selected_season,
                            true,
                            cx,
                        )
                        .h(px(32.))
                        .text_size(px(12.))
                    }),
                ),
            ))
            .when(episodes.is_empty(), |section| {
                section.child(
                    div()
                        .py_3()
                        .text_size(px(12.))
                        .line_height(px(19.))
                        .text_color(rgb(palette.muted))
                        .child("Список эпизодов отсутствует. Сезон и эпизод можно указать при выборе файла источника."),
                )
            })
            .child(
                div()
                    .id("detail-episode-list")
                    .flex()
                    .flex_col()
                    .gap_1()
                    // Keep short seasons on the page and bound longer lists near the watch actions.
                    .when(episodes.len() > 6, |list| {
                        list.max_h(px(300.)).overflow_y_scroll()
                    })
                    .children(episodes.into_iter().map(|episode| {
                        self.detail_episode_row(media, episode, narrow, cx)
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
        let enabled = !self.model.playback_active && self.model.accepts(&event);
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
                            preview.relative().child(
                                gpui::img(url.clone())
                                    .absolute()
                                    .inset_0()
                                    .size_full()
                                    .object_fit(gpui::ObjectFit::Cover),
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
                            format!("Эпизод {}", episode.number)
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
                            |meta, minutes| meta.child(format!("{minutes} мин")),
                        )
                        .when_some(progress.and_then(PlaybackProgress::label), |meta, label| {
                            meta.child(label)
                        })
                        .when(downloaded, |meta| {
                            meta.child(div().text_color(rgb(palette.accent)).child("Скачано"))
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
                    .when(!narrow, |status| status.child("Выбран"))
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

fn metadata(media: &MediaCard) -> String {
    let mut parts = Vec::new();
    if let Some(year) = media.year {
        parts.push(year.to_string());
    }
    if let Some(minutes) = media.runtime_minutes.filter(|minutes| *minutes > 0) {
        parts.push(format!("{minutes} мин"));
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
    choices: Vec<(String, String)>,
    selected: &Option<Option<String>>,
    default: Option<&str>,
) -> Vec<(Option<Option<String>>, String)> {
    let mut options = vec![
        (
            None,
            format!("Из настроек · {}", default.unwrap_or("автоматически")),
        ),
        (Some(None), "Автоматически".into()),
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
            format!("{selected} · предпочтение"),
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

pub(super) fn season_label(season: u16) -> String {
    if season == 0 {
        "Спецвыпуски".into()
    } else {
        format!("Сезон {season}")
    }
}

pub(super) fn episode_count(count: usize) -> String {
    let suffix = match (count % 100, count % 10) {
        (11..=14, _) => "эпизодов",
        (_, 1) => "эпизод",
        (_, 2..=4) => "эпизода",
        _ => "эпизодов",
    };
    format!("{count} {suffix}")
}

fn time_label(seconds: u64) -> String {
    match seconds {
        0..60 => format!("{seconds} сек"),
        60..3600 => format!("{} мин", seconds / 60),
        _ => format!("{} ч {} мин", seconds / 3600, seconds % 3600 / 60),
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
            rating_tenths: None,
            runtime_minutes: None,
            genres: Vec::new(),
            certification: None,
            external_ratings: Vec::new(),
            kind: MediaKind::Movie,
            episodes: Vec::new(),
            attribution: String::new(),
        }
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
    fn metadata_and_ratings_only_include_actual_nonempty_data() {
        let mut media = media();
        assert!(metadata(&media).is_empty());
        assert!(rating_values(&media).is_empty());
        media.year = Some(2024);
        media.runtime_minutes = Some(0);
        media.genres = vec![" Drama ".into(), " ".into()];
        media.certification = Some(" TV-14 ".into());
        assert_eq!(metadata(&media), "2024 · Drama · TV-14");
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
        assert_eq!(season_label(0), "Спецвыпуски");
        assert_eq!(season_label(2), "Сезон 2");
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
        assert_eq!(progress.label(), None);
        for (position, duration) in [(0, 100), (50, 0), (100, 100), (101, 100)] {
            progress.position = Some(position);
            progress.duration = Some(duration);
            assert_eq!(progress.measured(), None);
            assert_eq!(progress.label(), None);
        }
        progress.position = Some(75);
        progress.duration = Some(600);
        assert_eq!(progress.measured(), Some((75, 600)));
        assert_eq!(progress.label().as_deref(), Some("1 мин из 10 мин"));
        progress.completed = true;
        assert_eq!(progress.measured(), None);
        assert_eq!(progress.label().as_deref(), Some("Просмотрено"));
        progress.position = None;
        progress.duration = None;
        assert_eq!(progress.label().as_deref(), Some("Просмотрено"));
    }

    #[test]
    fn preference_options_preserve_actual_custom_values_without_claiming_tracks() {
        let options = preference_options(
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
                vec![("ru".into(), "ru".into())],
                &Some(Some("ru".into())),
                None
            )
            .len(),
            3
        );
        assert!(source_languages(&[]).is_empty());
        assert!(source_resolutions(&[]).is_empty());
        assert_eq!(preference_options(Vec::new(), &None, None).len(), 2);
        assert_eq!(episode_count(1), "1 эпизод");
        assert_eq!(episode_count(12), "12 эпизодов");
        assert_eq!(episode_count(23), "23 эпизода");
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

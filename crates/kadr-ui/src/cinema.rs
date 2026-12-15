//! Native cinema pages. All titles, artwork and progress come from the controller.

use gpui::{
    Context, Div, ElementId, FontWeight, ImageSource, KeyDownEvent, ObjectFit, Stateful, Window,
    div, img, linear_color_stop, linear_gradient, prelude::*, px, rgb, rgba,
};

use super::{
    Command, DownloadState, KadrView, Language, MediaCard, MediaKind, Palette, Popup, ResumeAction,
    ResumeRow, Section, SectionState, UiEvent, body, cards::poster_title, icon, section_heading,
    tonal_panel,
};

const RECOMMENDATION_ROWS: usize = 4;

impl KadrView {
    fn personal_filters(&self, cx: &mut Context<Self>) -> Div {
        let l = self.language();
        div().mt_1().flex().flex_wrap().gap_1().children(
            [
                ("personal-all", l.text("Все", "All"), None),
                (
                    "personal-movies",
                    l.text("Фильмы", "Movies"),
                    Some(MediaKind::Movie),
                ),
                (
                    "personal-shows",
                    l.text("Сериалы", "TV Shows"),
                    Some(MediaKind::Series),
                ),
            ]
            .into_iter()
            .map(|(id, label, kind)| {
                self.choice(
                    id,
                    label,
                    Command::RecommendationKind(kind),
                    self.recommendation_kind == kind,
                    true,
                    cx,
                )
                .h(px(28.))
                .px_2()
                .text_size(px(12.))
            }),
        )
    }

    pub(super) fn check_popup(&mut self) {
        if self.recommendations_expanded && self.personal_cards().0.is_empty() {
            self.recommendations_expanded = false;
            self.recommendation_kind = None;
        }
        if let Some(Popup::Card(media, true, _)) = &self.popup
            && !self.personal_cards().0.iter().any(|m| m.id == media.id)
        {
            self.popup = None;
        }
    }

    fn card_menu(
        &self,
        tile: Stateful<Div>,
        card: ElementId,
        media: &MediaCard,
        personal: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let pointer = Box::new(media.clone());
        let menu = Command::Popup(Some(Popup::Card(pointer.clone(), personal, None)));
        let keyboard = menu.clone();
        let tile = tile
            .on_mouse_down(
                gpui::MouseButton::Right,
                cx.listener(move |view, event: &gpui::MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    view.run_command(
                        &Command::Popup(Some(Popup::Card(
                            pointer.clone(),
                            personal,
                            Some(event.position),
                        ))),
                        cx,
                    );
                }),
            )
            .on_key_down(cx.listener(move |view, event: &KeyDownEvent, _, cx| {
                let key = &event.keystroke;
                if !event.is_held
                    && (key.key == "menu" || (key.key == "f10" && key.modifiers.shift))
                {
                    cx.stop_propagation();
                    view.run_command(&keyboard, cx);
                }
            }));
        // A paired directional controller has no secondary click.
        let options = ElementId::from((ElementId::from("card-options"), media.id.clone()));
        tile.when(self.spatial.remote_focus_on(&card, &options), |tile| {
            tile.child(
                self.button(
                    options,
                    self.language().text("Меню", "Menu"),
                    menu,
                    false,
                    true,
                    cx,
                )
                .absolute()
                .top_2()
                .right_2(),
            )
        })
    }

    fn personal_cards(&self) -> (Vec<&MediaCard>, bool) {
        let mut cards: Vec<_> = self
            .model
            .recommendations
            .iter()
            .filter(|m| {
                !self.model.watched.contains_key(&m.id)
                    && !self.model.dismissed.contains(&m.id)
                    && !self.model.hidden_titles.contains(&m.id)
            })
            .collect();
        let mixed = cards.iter().any(|m| m.kind == MediaKind::Movie)
            && cards.iter().any(|m| m.kind == MediaKind::Series);
        if mixed && let Some(kind) = self.recommendation_kind {
            cards.retain(|m| m.kind == kind);
        }
        (cards, mixed)
    }

    pub(super) fn home(&self, width: f32, cx: &mut Context<Self>) -> Div {
        let palette = self.palette;
        let layout = Layout::new(width);
        let resume = &self.model.resume;
        let mut home = page(palette, layout);
        let full = self.recommendations_expanded && self.catalog_enabled();
        if full {
            home = home.child(div().flex().child(self.button(
                "back-personal",
                self.language().text("‹ Главная", "‹ Home"),
                Command::ToggleRecommendations,
                false,
                true,
                cx,
            )));
        }
        if !full
            && self.catalog_enabled()
            && self.modal_from.is_none()
            && !self.search.quick_open
            && let Some(inputs) = &self.inputs
        {
            home = home.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(self.spatial_input(
                        div().id("home-title-input").flex_1().min_w_0(),
                        &inputs.home_search,
                        true,
                        cx,
                    ))
                    .child(self.button(
                        "home-search",
                        self.language().text("Найти", "Find"),
                        Command::HomeSearch,
                        true,
                        !inputs.home_search.read(cx).value().trim().is_empty(),
                        cx,
                    ))
                    .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, _, cx| {
                        if event.keystroke.key == "enter" && !event.is_held {
                            this.run_command(&Command::HomeSearch, cx);
                            cx.stop_propagation();
                        }
                    })),
            );
        }
        let home = home.when(!full, |home| {
            let mut home = home;
            if let Some(latest) = resume.first() {
                home = home.child(self.cinema_hero(layout.inner, latest, cx));
            }
            home = home.children(self.resume_undo(cx));
            let remaining = resume.get(1..).unwrap_or_default();
            let next = if self.catalog_enabled() {
                self.remaining_episodes()
            } else {
                Vec::new()
            };
            if remaining.is_empty() && next.is_empty() {
                home
            } else {
                home.child(self.resume_rail(remaining, next, layout, cx))
            }
        });
        if !self.catalog_enabled() {
            return home
                .child(self.local_home_actions(cx))
                .children(self.home_downloads(layout, cx));
        }
        let (cards, mixed) = self.personal_cards();
        let language = self.language();
        let mut home = home;
        if !cards.is_empty() {
            let limit = if full {
                cards.len()
            } else {
                RECOMMENDATION_ROWS * layout.columns
            };
            home = home.child(
                div()
                    .id("personal")
                    .mt(px(27.))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .justify_between()
                            .items_center()
                            .gap_2()
                            .child(section_heading(
                                language.text("Рекомендации для вас", "Recommended for you"),
                            ))
                            .when(!full, |header| {
                                header.child(self.button(
                                    "personal-more",
                                    language.text("Все ›", "See all ›"),
                                    Command::ToggleRecommendations,
                                    false,
                                    true,
                                    cx,
                                ))
                            }),
                    )
                    .when(mixed, |shelf| shelf.child(self.personal_filters(cx)))
                    .child(
                        div()
                            .mt_3()
                            .grid()
                            .grid_cols(layout.columns as u16)
                            .gap(px(14.))
                            .children(cards.into_iter().take(limit).map(|media| {
                                self.catalog_tile(
                                    media,
                                    layout.card_width(),
                                    true,
                                    UiEvent::OpenMedia(media.id.clone()),
                                    true,
                                    cx,
                                )
                            })),
                    ),
            );
        }
        if full {
            return home;
        }
        home.when(!self.model.movies.is_empty(), |home| {
            home.child(self.cinema_row(
                self.language().text("Фильмы", "Movies"),
                Section::Movies,
                &self.model.movies,
                layout,
                cx,
            ))
        })
        .when(!self.model.shows.is_empty(), |home| {
            home.child(self.cinema_row(
                self.language().text("Сериалы", "TV Shows"),
                Section::Shows,
                &self.model.shows,
                layout,
                cx,
            ))
        })
        .when(
            self.model.movies.is_empty() && self.model.shows.is_empty(),
            |page| page.child(self.cinema_browse_state(cx)),
        )
    }

    fn local_home_actions(&self, cx: &mut Context<Self>) -> Div {
        let palette = self.palette;
        tonal_panel(palette)
            .when(self.model.resume.is_empty(), |panel| {
                panel
                    .child(section_heading(
                        self.language().text("Откройте видео", "Open a video"),
                    ))
                    .child(body(
                        palette,
                        self.language().text(
                            "Вставьте ссылку или выберите файл .torrent.",
                            "Paste a link or select a .torrent file.",
                        ),
                    ))
            })
            .when(!self.model.resume.is_empty(), |panel| panel.mt_6())
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(self.button(
                        "home-open-source",
                        self.language().text("Открыть источник…", "Open Source…"),
                        Command::OpenSource,
                        true,
                        true,
                        cx,
                    ))
                    .child(self.button(
                        "home-library",
                        Section::Library.title(self.language()),
                        Command::Navigate(Section::Library),
                        false,
                        true,
                        cx,
                    ))
                    .child(self.button(
                        "home-downloads",
                        Section::Transfers.title(self.language()),
                        Command::Navigate(Section::Transfers),
                        false,
                        true,
                        cx,
                    )),
            )
    }

    fn home_downloads(&self, layout: Layout, cx: &mut Context<Self>) -> Option<Div> {
        let downloads = self.model.downloads.as_ref()?;
        let mut titles = downloads
            .titles
            .iter()
            .filter(|title| {
                title
                    .items
                    .iter()
                    .any(|item| item.state == DownloadState::Ready)
            })
            .peekable();
        titles.peek()?;
        Some(
            div()
                .mt(px(27.))
                .child(section_heading(self.language().text("Скачано", "Downloaded")).mb_3())
                .child(
                    div()
                        .grid()
                        .grid_cols(layout.columns as u16)
                        .gap(px(14.))
                        .children(titles.take(layout.columns).map(|title| {
                            self.cinema_card(
                                &title.media,
                                layout.card_width(),
                                true,
                                UiEvent::OpenDownloadedMedia(title.media.id.clone()),
                                cx,
                            )
                        })),
                ),
        )
    }

    pub(super) fn cinema_backdrop(&self, source: Option<ImageSource>, height: f32) -> Div {
        let palette = self.palette;
        div()
            .absolute()
            .top_0()
            .left_0()
            .w_full()
            .h(px(height))
            .overflow_hidden()
            .bg(rgb(palette.panel))
            .when_some(source, |backdrop, source| {
                backdrop.child(
                    img(source)
                        .size_full()
                        .object_fit(ObjectFit::Cover)
                        .opacity(if palette.is_dark { 0.36 } else { 0.24 }),
                )
            })
            .child(div().absolute().inset_0().bg(linear_gradient(
                90.,
                linear_color_stop(rgba((palette.background << 8) | 0xf5), 0.),
                linear_color_stop(rgba((palette.background << 8) | 0x40), 1.),
            )))
            .child(div().absolute().inset_0().bg(linear_gradient(
                180.,
                linear_color_stop(rgba(palette.background << 8), 0.),
                linear_color_stop(rgb(palette.background), 1.),
            )))
    }

    fn cinema_hero(&self, width: f32, row: &ResumeRow, cx: &mut Context<Self>) -> Stateful<Div> {
        let palette = self.palette;
        let poster = row.poster_url.as_deref();
        let backdrop = self.backdrop_source(&row.media_id, None, poster);
        let show_placeholder = backdrop.is_none() && poster.is_none();
        let event = row.open_event();
        let enabled = self.model.can_open_resume();
        let progress_width = (width - 48.).clamp(1., 280.);
        div()
            .id("cinema-hero")
            .relative()
            .mt_4()
            .min_h(px(240.))
            .rounded_lg()
            .overflow_hidden()
            .child(self.cinema_backdrop(backdrop, 340.))
            .when(show_placeholder, |hero| {
                hero.child(
                    div()
                        .absolute()
                        .right(px(28.))
                        .top(px(44.))
                        .opacity(0.08)
                        .child(icon("film", 160., palette.text)),
                )
            })
            .child(
                div()
                    .relative()
                    .p(px(if width < 500. { 24. } else { 32. }))
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(kicker(
                        palette,
                        self.language()
                            .text("ПРОДОЛЖИТЬ ПРОСМОТР", "CONTINUE WATCHING"),
                    ))
                    .child(
                        div()
                            .max_w(px(650.))
                            .text_size(px(if width < 500. { 28. } else { 36. }))
                            .line_height(px(40.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(resume_title(row)),
                    )
                    .child(div().flex().flex_wrap().gap_2().child(self.button(
                        "cinema-hero-action",
                        resume_action(self.language(), row),
                        Command::Emit(event),
                        true,
                        enabled,
                        cx,
                    )))
                    .when_some(measured_progress(row), |hero, (position, duration)| {
                        hero.child(
                            div()
                                .w(px(progress_width))
                                .mt_2()
                                .child(
                                    div()
                                        .flex()
                                        .justify_between()
                                        .text_size(px(10.))
                                        .text_color(rgb(palette.muted))
                                        .child(crate::localized_format!(
                                            self.language(),
                                            "Просмотрено {}",
                                            "Watched {}",
                                            time_label(self.language(), position)
                                        ))
                                        .child(crate::localized_format!(
                                            self.language(),
                                            "Осталось {}",
                                            "{} remaining",
                                            time_label(self.language(), duration - position)
                                        )),
                                )
                                .child(
                                    div()
                                        .mt_2()
                                        .h(px(3.))
                                        .rounded_full()
                                        .bg(rgb(palette.control_border))
                                        .child(
                                            div()
                                                .h_full()
                                                .rounded_full()
                                                .bg(rgb(palette.accent))
                                                .w(px(progress_width * position as f32
                                                    / duration as f32)),
                                        ),
                                ),
                        )
                    })
                    .when_some(unknown_duration(row), |hero, position| {
                        hero.child(body(
                            palette,
                            crate::localized_format!(
                                self.language(),
                                "Позиция {}",
                                "At {}",
                                time_label(self.language(), position)
                            ),
                        ))
                    }),
            )
            .map(|hero| self.card_menu(hero, "cinema-hero-action".into(), &row.card(), false, cx))
    }

    pub(super) fn reveal_resume_focus(&mut self, window: &Window) {
        let focused = self.model.resume.iter().skip(1).position(|row| {
            self.resume_focus
                .get(&row.media_id)
                .is_some_and(|play| play.is_focused(window))
        });
        if focused != self.resume_focused
            && let Some(index) = focused
        {
            self.resume_scroll.scroll_to_item(index);
        }
        self.resume_focused = focused;
    }

    fn remaining_episodes(&self) -> Vec<&(MediaCard, u16, u16)> {
        let mut seen: std::collections::HashSet<_> = self
            .model
            .resume
            .iter()
            .map(|r| r.media_id.as_str())
            .collect();
        self.model
            .upcoming
            .iter()
            .filter(|(media, s, e)| {
                !self.model.hidden_titles.contains(&media.id)
                    && !self.watched(&media.id, Some((*s, *e)))
                    && seen.insert(media.id.as_str())
            })
            .collect()
    }

    fn resume_rail(
        &self,
        rows: &[ResumeRow],
        next: Vec<&(MediaCard, u16, u16)>,
        layout: Layout,
        cx: &mut Context<Self>,
    ) -> Div {
        let card_width = layout.card_width();
        let overflows = rows.len() + next.len() > layout.columns;
        let heading = self.model.resume.is_empty();
        let palette = self.palette;
        div()
            .mt(px(if heading { 27. } else { 16. }))
            .when(heading || overflows, |rail| {
                rail.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_end()
                        .gap_2()
                        .mb_3()
                        .when(heading, |header| {
                            header.child(
                                section_heading(
                                    self.language()
                                        .text("Продолжить просмотр", "Continue watching"),
                                )
                                .mr_auto(),
                            )
                        })
                        .when(overflows, |header| {
                            header.child(
                                div()
                                    .flex()
                                    .gap_2()
                                    .child(self.choice(
                                        "resume-scroll-left",
                                        self.language().text("Левее", "Scroll left"),
                                        Command::ScrollResume(-1),
                                        false,
                                        true,
                                        cx,
                                    ))
                                    .child(self.choice(
                                        "resume-scroll-right",
                                        self.language().text("Правее", "Scroll right"),
                                        Command::ScrollResume(1),
                                        false,
                                        true,
                                        cx,
                                    )),
                            )
                        }),
                )
            })
            .child(
                self.spatial.scroll(
                    div()
                        .id("resume-rail")
                        .w_full()
                        .min_w_0()
                        .flex()
                        .items_start()
                        .gap(px(14.))
                        .overflow_x_scroll()
                        .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                            let direction = match event.keystroke.key.as_str() {
                                "left" => -1,
                                "right" => 1,
                                _ => return,
                            };
                            cx.stop_propagation();
                            this.run_command(&Command::ScrollResume(direction), cx);
                        }))
                        .children(rows.iter().map(|row| self.resume_card(row, card_width, cx)))
                        .children(next.into_iter().map(|(media, s, e)| {
                            let card = self
                                .catalog_tile(
                                    media,
                                    (card_width - 2.).max(1.),
                                    false,
                                    UiEvent::OpenMedia(media.id.clone()),
                                    false,
                                    cx,
                                )
                                .w(px(card_width))
                                .flex_shrink_0();
                            let mut label = format!("S{s:02}E{e:02}");
                            if let Some(ep) = media.episodes.iter().find(|row| {
                                (row.season, row.number) == (*s, *e) && !row.title.is_empty()
                            }) {
                                label.push_str(" · ");
                                label.push_str(&ep.title);
                            }
                            card.child(
                                div()
                                    .mt_1()
                                    .text_size(px(11.))
                                    .text_color(rgb(palette.muted))
                                    .child(label),
                            )
                        })),
                    &self.resume_scroll,
                ),
            )
    }

    pub(super) fn resume_card(
        &self,
        row: &ResumeRow,
        width: f32,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let palette = self.palette;
        let poster_width = (width - 2.).max(1.);
        let event = row.open_event();
        let enabled = self.model.can_open_resume();
        let kind = row.kind();
        let focus = self.resume_focus.get(&row.media_id);
        let card_id = ElementId::from((ElementId::from("resume-card"), row.media_id.clone()));
        div()
            .id((ElementId::from("resume-tile"), row.media_id.clone()))
            .relative()
            .w(px(width))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                self.poster_action(card_id.clone(), Command::Emit(event), enabled, cx)
                    // Measure wrapped captions at their final width when sizing the rail.
                    .w(px(width))
                    .flex()
                    .flex_col()
                    .flex_shrink_0()
                    .when_some(focus.filter(|_| enabled), |card, play| {
                        card.track_focus(play)
                    })
                    .child(
                        self.poster_image(
                            &row.media_id,
                            row.poster_url.as_deref(),
                            kind,
                            poster_width,
                        )
                        .relative()
                        .when_some(
                            measured_progress(row),
                            |poster, (position, duration)| {
                                poster.child(poster_progress(
                                    palette,
                                    position as f32 / duration as f32,
                                ))
                            },
                        ),
                    )
                    // Give GPUI's ellipsis measurement the poster width during intrinsic layout.
                    .child(poster_title(row.title.clone()).w(px(poster_width)).mt_2())
                    .when_some(row.episode, |card, episode| {
                        card.child(
                            div()
                                .text_xs()
                                .text_color(rgb(palette.muted))
                                .child(episode_label(episode)),
                        )
                    })
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(palette.muted))
                            .child(resume_caption(self.language(), row)),
                    ),
            )
            .map(|tile| self.card_menu(tile, card_id, &row.card(), false, cx))
    }

    pub(super) fn resume_undo(&self, cx: &mut Context<Self>) -> Option<Div> {
        let palette = self.palette;
        let (media_id, title) = self.model.resume_undo.as_ref()?;
        Some(
            div()
                .mt_3()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(body(
                    palette,
                    crate::localized_format!(
                        self.language(),
                        "Просмотр прекращён: {title}",
                        "Dropped: {title}"
                    ),
                ))
                .child(
                    self.button(
                        "resume-undo",
                        self.language().text("Вернуть", "Undo"),
                        Command::Emit(UiEvent::SetResumeHidden {
                            media_id: media_id.clone(),
                            hidden: false,
                        }),
                        false,
                        true,
                        cx,
                    )
                    .when_some(self.resume_undo_focus.as_ref(), |button, focus| {
                        button.track_focus(focus)
                    }),
                ),
        )
    }

    fn cinema_row(
        &self,
        title: &'static str,
        section: Section,
        items: &[MediaCard],
        layout: Layout,
        cx: &mut Context<Self>,
    ) -> Div {
        let palette = self.palette;
        div()
            .mt(px(27.))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .mb_3()
                    .child(
                        div()
                            .text_size(px(16.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .child(self.button(
                        if section == Section::Shows {
                            "cinema-all-shows"
                        } else {
                            "cinema-all-movies"
                        },
                        self.language().text("Все ›", "See all ›"),
                        Command::Navigate(section),
                        false,
                        true,
                        cx,
                    )),
            )
            .when(!items.is_empty(), |row| {
                row.child(
                    div()
                        .grid()
                        .grid_cols(layout.columns as u16)
                        .gap(px(14.))
                        .children(items.iter().take(layout.columns).enumerate().map(
                            |(index, media)| {
                                // Each row has a distinct ID scope.
                                div().id((section.id(), index)).child(self.cinema_card(
                                    media,
                                    layout.card_width(),
                                    true,
                                    UiEvent::OpenMedia(media.id.clone()),
                                    cx,
                                ))
                            },
                        )),
                )
            })
            .when(items.is_empty(), |row| {
                row.child(
                    div()
                        .py_4()
                        .text_size(px(12.))
                        .text_color(rgb(palette.muted))
                        .child(self.language().text(
                            "Здесь появятся названия из каталога.",
                            "Titles from the catalog will appear here.",
                        )),
                )
            })
    }

    pub(super) fn cinema_card(
        &self,
        media: &MediaCard,
        width: f32,
        show_kind: bool,
        event: UiEvent,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        self.catalog_tile(media, width, show_kind, event, false, cx)
    }

    pub(super) fn poster_watched(&self, media: &MediaCard) -> bool {
        if media.kind == MediaKind::Movie {
            return self.watched(&media.id, None);
        }
        let Some(seen) = self.model.watched.get(&media.id) else {
            return false;
        };
        if self.model.airing_id == media.id
            && let Some(aired) = &self.model.aired
        {
            let mut regular = aired.iter().filter(|(s, e)| *s > 0 && *e > 0).peekable();
            return regular.peek().is_some() && regular.all(|key| seen.contains(&Some(*key)));
        }
        media.aired_episodes.is_some_and(|total| {
            total > 0
                && seen
                    .iter()
                    .flatten()
                    .filter(|(s, e)| *s > 0 && *e > 0)
                    .count()
                    == total as usize
        })
    }

    fn catalog_tile(
        &self,
        media: &MediaCard,
        width: f32,
        show_kind: bool,
        event: UiEvent,
        personal: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let palette = self.palette;
        let watched = self.poster_watched(media);
        let dimmed = watched || self.model.hidden_titles.contains(&media.id);
        let listed = self.model.watchlist.iter().any(|m| m.id == media.id);
        let progress = self
            .model
            .resume
            .iter()
            .find(|r| r.media_id == media.id)
            .and_then(|r| match r.action {
                ResumeAction::Continue { position, duration } => {
                    super::screens::measured_fraction(Some(position), duration)
                }
                _ => None,
            });
        let card = self
            .poster_action(
                (ElementId::from("cinema-card"), media.id.clone()),
                Command::Emit(event.clone()),
                self.accepts(&event),
                cx,
            )
            .child(
                self.cinema_poster(media, width)
                    .relative()
                    .when(dimmed, |poster| {
                        poster.child(div().absolute().inset_0().rounded_md().bg(rgba(0x00000073)))
                    })
                    .when(watched || listed, |poster| {
                        poster.child(
                            div()
                                .absolute()
                                .top_2()
                                .left_2()
                                .flex()
                                .gap_1()
                                .rounded_md()
                                .bg(rgba(0x000000cc))
                                .p_1()
                                .when(watched, |badge| badge.child(icon("check", 15., 0xffffff)))
                                .when(listed, |badge| {
                                    badge.child(icon("bookmark-solid", 15., 0xffffff))
                                }),
                        )
                    })
                    .when_some(progress, |poster, value| {
                        poster.child(poster_progress(palette, value))
                    }),
            )
            .child(poster_title(media.title.clone()).mt_2())
            .when_some(
                card_metadata(self.language(), media, show_kind),
                |card, metadata| {
                    card.child(
                        div()
                            .mt_1()
                            .text_size(px(10.))
                            .text_color(rgb(palette.muted))
                            .child(metadata),
                    )
                },
            );
        div()
            .id((ElementId::from("tile"), media.id.clone()))
            .relative()
            .child(self.page_tooltip(card, media.title.clone()))
            .when(media.id.starts_with("trakt:"), |tile| {
                self.card_menu(
                    tile,
                    (ElementId::from("cinema-card"), media.id.clone()).into(),
                    media,
                    personal,
                    cx,
                )
            })
    }

    pub(super) fn cinema_poster(&self, media: &MediaCard, width: f32) -> Div {
        self.poster_image(&media.id, media.poster_url.as_deref(), media.kind, width)
    }

    fn cinema_browse_state(&self, cx: &mut Context<Self>) -> Div {
        let palette = self.palette;
        let loading = matches!(self.model.browse_state, SectionState::Loading(_));
        tonal_panel(palette)
            .mt_6()
            .items_start()
            .child(section_heading(
                self.model.browse_state.heading(self.language()),
            ))
            .child(body(
                palette,
                self.model.browse_state.message(self.language()),
            ))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(self.button(
                        "cinema-load",
                        match self.model.browse_state {
                            SectionState::Loading(_) => {
                                self.language().text("Загрузка…", "Loading…")
                            }
                            SectionState::Error(_) => self.language().text("Повторить", "Retry"),
                            _ => self.language().text("Загрузить каталог", "Load catalog"),
                        },
                        Command::Emit(UiEvent::Browse),
                        true,
                        !loading,
                        cx,
                    ))
                    .child(self.button(
                        "cinema-search",
                        self.language().text("Поиск", "Search"),
                        Command::OpenSearch,
                        false,
                        true,
                        cx,
                    )),
            )
    }
}

#[derive(Clone, Copy)]
pub(super) struct Layout {
    width: f32,
    padding: f32,
    pub(super) inner: f32,
    pub(super) columns: usize,
}

impl Layout {
    pub(super) fn new(width: f32) -> Self {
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
        let columns = (((inner + 14.) / 124.).floor() as usize).clamp(1, 6);
        Self {
            width,
            padding,
            inner,
            columns,
        }
    }

    pub(super) fn card_width(self) -> f32 {
        ((self.inner - 14. * (self.columns - 1) as f32) / self.columns as f32).max(1.)
    }
}

pub(super) fn page(palette: Palette, layout: Layout) -> Div {
    div()
        .w(px(layout.width))
        .max_w_full()
        .mx_auto()
        .min_w_0()
        .px(px(layout.padding))
        .pt(px(29.))
        .pb(px(48.))
        .text_color(rgb(palette.text))
}

fn kicker(palette: Palette, text: impl Into<String>) -> Div {
    div()
        .text_size(px(10.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(palette.muted))
        .child(text.into())
}

fn kind_label(language: Language, kind: MediaKind) -> &'static str {
    match kind {
        MediaKind::Movie => language.text("Фильм", "Movie"),
        MediaKind::Series => language.text("Сериал", "TV show"),
    }
}

pub(super) fn metadata(language: Language, media: &MediaCard) -> String {
    match media.year {
        Some(year) => format!("{year} · {}", kind_label(language, media.kind)),
        None => kind_label(language, media.kind).into(),
    }
}

fn card_metadata(language: Language, media: &MediaCard, show_kind: bool) -> Option<String> {
    if show_kind {
        Some(metadata(language, media))
    } else {
        media.year.map(|year| year.to_string())
    }
}

fn poster_progress(palette: Palette, fraction: f32) -> Div {
    div()
        .absolute()
        .bottom_0()
        .left_0()
        .h(px(3.))
        .w(gpui::relative(fraction))
        .bg(rgb(palette.accent))
}

fn measured_progress(row: &ResumeRow) -> Option<(u64, u64)> {
    match row.action {
        ResumeAction::Continue {
            position,
            duration: Some(duration),
        } if position < duration => Some((position, duration)),
        _ => None,
    }
}

fn unknown_duration(row: &ResumeRow) -> Option<u64> {
    match row.action {
        ResumeAction::Continue {
            position,
            duration: None,
        } => Some(position),
        _ => None,
    }
}

fn resume_title(row: &ResumeRow) -> String {
    match row.episode {
        Some(episode) => format!("{} · {}", row.title, episode_label(episode)),
        None => row.title.clone(),
    }
}

fn episode_label((season, episode): (u16, u16)) -> String {
    format!("S{season:02}E{episode:02}")
}

fn resume_action(language: Language, row: &ResumeRow) -> &'static str {
    match row.action {
        ResumeAction::Continue { .. } => language.text("Продолжить", "Continue"),
        ResumeAction::NextEpisode => language.text("Следующая серия", "Next episode"),
    }
}

fn resume_caption(language: Language, row: &ResumeRow) -> String {
    match row.action {
        ResumeAction::Continue {
            position,
            duration: Some(duration),
        } => {
            crate::localized_format!(
                language,
                "Осталось {}",
                "{} remaining",
                time_label(language, duration.saturating_sub(position))
            )
        }
        ResumeAction::Continue {
            position,
            duration: None,
        } => {
            crate::localized_format!(
                language,
                "Позиция {}",
                "At {}",
                time_label(language, position)
            )
        }
        ResumeAction::NextEpisode => resume_action(language, row).into(),
    }
}

fn time_label(language: Language, seconds: u64) -> String {
    if seconds < 60 {
        crate::localized_format!(language, "{seconds} сек", "{seconds} sec")
    } else if seconds < 3600 {
        crate::localized_format!(language, "{} мин", "{} min", seconds / 60)
    } else {
        crate::localized_format!(
            language,
            "{} ч {} мин",
            "{} hr {} min",
            seconds / 3600,
            (seconds % 3600) / 60
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, action: ResumeAction) -> ResumeRow {
        ResumeRow {
            id: id.into(),
            media_id: id.into(),
            episode: None,
            title: id.into(),
            poster_url: None,
            action,
        }
    }

    fn media(title: &str, year: Option<u16>, rating_tenths: Option<u8>) -> MediaCard {
        MediaCard {
            id: title.into(),
            title: title.into(),
            original_title: None,
            year,
            rating_tenths,
            aired_episodes: None,
            external_ratings: vec![],
            runtime_minutes: None,
            genres: vec![],
            certification: None,
            description: None,
            poster_url: None,
            backdrop_url: None,
            kind: MediaKind::Movie,
            episodes: vec![],
            attribution: crate::UiText::default(),
        }
    }

    #[test]
    fn poster_completion_requires_every_regular_episode() {
        let mut view = KadrView::new();
        let mut card = media("show", None, None);
        card.kind = MediaKind::Series;
        view.model
            .watched
            .insert(card.id.clone(), [Some((0, 1)), Some((1, 1))].into());
        assert!(!view.poster_watched(&card));
        card.aired_episodes = Some(2);
        assert!(!view.poster_watched(&card));
        view.model
            .watched
            .get_mut(&card.id)
            .unwrap()
            .insert(Some((1, 2)));
        assert!(view.poster_watched(&card));
        view.model.airing_id = card.id.clone();
        view.model.aired = Some([(1, 1), (1, 3)].into());
        assert!(!view.poster_watched(&card));
        view.model.aired = Some([(0, 2), (1, 1), (1, 2)].into());
        assert!(view.poster_watched(&card));
        let movie = media("movie", None, None);
        assert!(!view.poster_watched(&movie));
        view.model.watched.insert(movie.id.clone(), [None].into());
        assert!(view.poster_watched(&movie));
    }

    #[test]
    fn resume_menu_can_open_trakt_titles_outside_the_catalog() {
        let mut view = KadrView::new();
        let action = ResumeAction::Continue {
            position: 13,
            duration: Some(60),
        };
        let mut movie = row("trakt:movie:123", action);
        movie.title = "Movie".into();
        movie.poster_url = Some("https://example.org/poster.jpg".into());
        let mut episode = row("trakt:show:56", action);
        episode.episode = Some((2, 3));
        episode.id = "trakt:show:56@2:3".into();
        view.model.resume = vec![movie, episode, row("file:1", action)];
        for (row, kind) in view
            .model
            .resume
            .iter()
            .zip([MediaKind::Movie, MediaKind::Series])
        {
            assert!(row.is_trakt_title());
            let card = row.card();
            assert_eq!(card.kind, kind);
            assert_eq!(card.id, row.media_id);
            assert_eq!(card.poster_url, row.poster_url);
            assert_eq!(view.model.media_title(&card.id), Some(row.title.as_str()));
            assert!(view.accepts(&UiEvent::OpenMedia(card.id)));
            assert!(view.accepts(&row.open_event()));
        }
        assert!(!view.model.resume[2].is_trakt_title());
        assert!(!view.accepts(&UiEvent::OpenMedia("file:1".into())));
        view.model.resume.clear();
        assert!(!view.accepts(&UiEvent::OpenMedia("trakt:movie:123".into())));
    }

    #[test]
    fn drop_only_applies_to_started_titles_and_hides_cached_next_episodes() {
        let mut view = KadrView::new();
        let show = "trakt:show:56";
        let movie = "trakt:movie:1";
        let drop_event = |id: &str| UiEvent::SetResumeHidden {
            media_id: id.to_owned(),
            hidden: true,
        };
        assert!(!view.accepts(&drop_event(movie)));
        assert!(!view.accepts(&drop_event(show)));
        view.model.resume.push(row(
            movie,
            ResumeAction::Continue {
                position: 13,
                duration: None,
            },
        ));
        view.model.upcoming.push((media(show, None, None), 1, 2));
        assert!(view.accepts(&drop_event(movie)));
        assert!(view.accepts(&drop_event(show)));
        view.model.hidden_titles.insert(show.into());
        assert!(!view.accepts(&drop_event(show)));
        assert!(view.remaining_episodes().is_empty());
        assert!(view.accepts(&UiEvent::SetResumeHidden {
            media_id: show.into(),
            hidden: false
        }));
    }

    #[test]
    fn continue_watching_excludes_the_banner_other_resumes_and_duplicate_episodes() {
        let mut view = KadrView::new();
        let action = ResumeAction::Continue {
            position: 30,
            duration: Some(60),
        };
        view.model.resume = vec![row("banner", action), row("partial", action)];
        view.model.upcoming = ["banner", "partial", "watched", "next", "next"]
            .into_iter()
            .map(|id| {
                let mut show = media(id, None, None);
                show.kind = MediaKind::Series;
                (show, 1, 2)
            })
            .collect();
        view.model
            .watched
            .insert("watched".into(), [Some((1, 2))].into());
        let next = view.remaining_episodes();
        assert_eq!(next.len(), 1);
        assert_eq!(next[0].0.id, "next");
    }

    #[test]
    fn personal_filter_hides_watched_and_keeps_remaining_category_visible() {
        let mut view = KadrView::new();
        let mut show = media("show", None, None);
        show.kind = MediaKind::Series;
        view.model.recommendations = vec![media("movie", None, None), show];
        view.popup = Some(Popup::Card(
            Box::new(view.model.recommendations[1].clone()),
            true,
            None,
        ));
        view.model.dismissed.insert("show".into());
        view.check_popup();
        assert!(view.popup.is_none());
        assert_eq!(view.personal_cards().0.len(), 1);
        view.model.dismissed.clear();
        view.recommendation_kind = Some(MediaKind::Movie);
        let (cards, mixed) = view.personal_cards();
        assert!(mixed);
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].id, "movie");
        view.model
            .watched
            .entry("movie".into())
            .or_default()
            .insert(None);
        let (cards, mixed) = view.personal_cards();
        assert!(!mixed);
        assert_eq!(cards[0].id, "show");
        view.model
            .watched
            .entry("show".into())
            .or_default()
            .insert(Some((1, 1)));
        assert!(view.personal_cards().0.is_empty());
        view.recommendations_expanded = true;
        view.check_popup();
        assert!(!view.recommendations_expanded);
        assert!(view.recommendation_kind.is_none());
    }

    #[test]
    fn resume_presents_remaining_time_position_and_next_episode() {
        let incomplete = row(
            "film",
            ResumeAction::Continue {
                position: 15,
                duration: Some(60),
            },
        );
        assert_eq!(measured_progress(&incomplete), Some((15, 60)));
        assert_eq!(
            resume_caption(Language::Russian, &incomplete),
            "Осталось 45 сек"
        );
        let unknown = row(
            "film",
            ResumeAction::Continue {
                position: 15,
                duration: None,
            },
        );
        assert_eq!(measured_progress(&unknown), None);
        assert_eq!(
            resume_caption(Language::Russian, &unknown),
            "Позиция 15 сек"
        );
        let mut next = row("series", ResumeAction::NextEpisode);
        next.episode = Some((2, 1));
        assert_eq!(resume_title(&next), "series · S02E01");
        assert_eq!(next.open_event(), UiEvent::OpenNextEpisode("series".into()));
        assert_eq!(resume_caption(Language::Russian, &next), "Следующая серия");
    }

    #[test]
    fn card_metadata_omits_redundant_kind_and_absent_year() {
        let mut item = media("Title", None, None);
        assert_eq!(
            card_metadata(Language::Russian, &item, true).as_deref(),
            Some("Фильм")
        );
        assert_eq!(card_metadata(Language::Russian, &item, false), None);
        item.year = Some(2024);
        item.kind = MediaKind::Series;
        assert_eq!(
            card_metadata(Language::Russian, &item, true).as_deref(),
            Some("2024 · Сериал")
        );
        assert_eq!(
            card_metadata(Language::Russian, &item, false).as_deref(),
            Some("2024")
        );
    }

    #[test]
    fn responsive_cards_fit_available_content_width() {
        for width in [1., 240., 360., 540., 900., 1120., 1800.] {
            let layout = Layout::new(width);
            assert!((1..=6).contains(&layout.columns));
            assert!(layout.card_width() > 0.);
            let used =
                layout.card_width() * layout.columns as f32 + 14. * (layout.columns - 1) as f32;
            assert!((used - layout.inner).abs() < 0.01);
        }
    }

    #[test]
    fn display_values_do_not_invent_metadata_or_round_to_hours() {
        assert_eq!(
            metadata(Language::Russian, &media("Title", None, None)),
            "Фильм"
        );
        assert_eq!(time_label(Language::Russian, 59), "59 сек");
        assert_eq!(time_label(Language::Russian, 3660), "1 ч 1 мин");
    }
}

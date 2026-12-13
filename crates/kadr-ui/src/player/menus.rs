use gpui::{
    AnimationExt, Context, Div, ElementId, SharedString, Stateful, Window, div, prelude::*, px,
    rgb, rgba,
};

use super::{BUTTON, BUTTON_GAP, FADE, KadrView, Menu, Player, PlayerAction, Scale, time, tracks};
use crate::{Palette, UiEvent, icons::icon};

impl Menu {
    pub(super) fn root(self) -> Self {
        match self {
            Self::Speed | Self::Scale | Self::Captions | Self::Info => Self::Settings,
            menu => menu,
        }
    }

    pub(super) fn scope(self) -> &'static str {
        match self {
            Self::Audio => "player-audio",
            Self::Subtitles => "player-subtitles",
            Self::Settings => "player-settings",
            Self::Speed => "player-speed",
            Self::Scale => "player-scale",
            Self::Info => "player-info",
            Self::Captions => "player-caption-size",
            Self::Episodes => "player-episodes",
        }
    }

    fn title(self, language: crate::Language) -> &'static str {
        match self {
            Self::Audio => language.text("Аудиодорожки", "Audio tracks"),
            Self::Subtitles => language.text("Субтитры", "Subtitles"),
            Self::Settings => language.text("Настройки", "Settings"),
            Self::Speed => language.text("Скорость", "Playback speed"),
            Self::Scale => language.text("Масштабирование", "Video scaling"),
            Self::Captions => language.text("Размер субтитров", "Subtitle size"),
            Self::Info => language.text("Техническая информация", "Technical information"),
            Self::Episodes => language.text("Эпизоды", "Episodes"),
        }
    }
}

fn scale_label(scale: Scale, language: crate::Language) -> &'static str {
    match scale {
        Scale::Fit => language.text("Вписать", "Fit"),
        Scale::Fill => language.text("Заполнить", "Fill"),
        Scale::Stretch => language.text("Растянуть", "Stretch"),
    }
}

impl KadrView {
    pub(super) fn player_menu(
        &self,
        player: &Player,
        menu: Menu,
        inset: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let viewport = window.viewport_size();
        let width = f32::from(viewport.width);
        let height = f32::from(viewport.height);
        let language = self.language();
        let state = &player.state;
        let top = menu == Menu::Episodes;
        let right = if top {
            let controls = window.window_controls();
            let chrome = if crate::window_chrome::has_client_decorations(window) {
                1 + usize::from(controls.minimize) + usize::from(controls.maximize)
            } else {
                0
            };
            inset + (1 + chrome) as f32 * (BUTTON + 8.)
        } else {
            inset
                + match menu.root() {
                    Menu::Audio => 3.,
                    Menu::Subtitles => 2.,
                    _ => 1.,
                } * (BUTTON + BUTTON_GAP)
        };
        let popover_width = (width - 2. * inset).clamp(1., 286.);
        let offset = if top {
            74.
        } else {
            12. + BUTTON
                + 32.
                + 8.
                + if self.split_player_controls(width) {
                    BUTTON
                } else {
                    0.
                }
        };
        let available = (height - offset - 16.).max(1.);
        let mut options = div()
            .id(("player-popover-body", menu as usize))
            .max_h(px((available - 62.).clamp(1., 282.)))
            .overflow_y_scroll();
        let submenu = |target: Menu, glyph, value: Option<String>, cx: &mut Context<Self>| {
            let item = div()
                .id(("submenu", target as usize))
                .h(px(42.))
                .px_2()
                .flex()
                .items_center()
                .gap_2()
                .rounded(px(6.))
                .tab_stop(true)
                .cursor_pointer()
                .hover(|style| style.bg(rgba(0xffffff12)))
                .focus(|style| style.bg(rgba(0xffffff22)))
                .active(|style| style.bg(rgba(0xffffff28)))
                .child(icon(glyph, 18., 0xd4d4d4))
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .truncate()
                        .child(target.title(language)),
                )
                .when_some(value, |row, value| {
                    row.child(
                        div()
                            .text_size(px(12.))
                            .text_color(rgb(0xbababa))
                            .child(value),
                    )
                })
                .child(icon("chevron", 15., 0xbababa));
            self.player_control(
                item,
                true,
                move |view, window, cx| {
                    if let Some(player) = &mut view.player {
                        player.menu = Some(target);
                    }
                    if let Some(player) = &view.player {
                        window.focus(&player.menu_focus);
                    }
                    cx.notify();
                },
                cx,
            )
        };
        let select = |id: ElementId,
                      label: String,
                      detail: Option<String>,
                      selected,
                      enabled,
                      action: PlayerAction,
                      cx: &mut Context<Self>| {
            menu_item(id, label, detail, selected, enabled).when(enabled, |item| {
                self.player_control(
                    item,
                    true,
                    move |view, window, cx| {
                        if let Some(player) = &mut view.player
                            && !matches!(
                                action,
                                PlayerAction::Speed(_) | PlayerAction::CaptionScale(_)
                            )
                        {
                            player.menu = None;
                            if let Some(focus) = player
                                .menu_trigger
                                .take()
                                .or_else(|| view.player_focus.clone())
                            {
                                window.focus(&focus);
                            }
                        }
                        view.perform_player_action(action.clone(), cx);
                    },
                    cx,
                )
            })
        };
        match menu {
            Menu::Episodes => {
                if let Some(media) = self.series_for(player) {
                    for episode in &media.episodes {
                        let (season, number) = (episode.season, episode.number);
                        let selected = player.media.episode == Some((season, number));
                        let label = if episode.title.is_empty() {
                            format!("S{season:02}E{number:02}")
                        } else {
                            format!("S{season:02}E{number:02} · {}", episode.title)
                        };
                        let event = UiEvent::SelectEpisode { season, number };
                        let enabled = !selected && self.model.accepts(&event);
                        options = options.child(
                            menu_item(
                                ("episode", usize::from(season) * 65536 + usize::from(number)),
                                label,
                                None,
                                selected,
                                enabled,
                            )
                            .when(enabled, |item| {
                                self.player_control(
                                    item,
                                    true,
                                    move |view, window, cx| {
                                        view.collapse_player(window, cx);
                                        cx.emit(event.clone());
                                    },
                                    cx,
                                )
                            }),
                        );
                    }
                }
            }
            Menu::Audio | Menu::Subtitles => {
                let subtitles = menu == Menu::Subtitles;
                if subtitles {
                    options = options.child(select(
                        "captions-off".into(),
                        language.text("Выключены", "Off").into(),
                        None,
                        !state
                            .tracks
                            .iter()
                            .any(|track| track.subtitle && track.selected),
                        true,
                        PlayerAction::Subtitle(None),
                        cx,
                    ));
                }
                let tracks: Vec<_> = state
                    .tracks
                    .iter()
                    .filter(|track| track.subtitle == subtitles)
                    .map(|track| (track, tracks::labels(track, language)))
                    .collect();
                let mut counts = std::collections::HashMap::new();
                for (_, label) in &tracks {
                    *counts.entry(label).or_insert(0_u16) += 1;
                }
                for (track, label) in &tracks {
                    let action = if subtitles {
                        PlayerAction::Subtitle(Some(track.id))
                    } else {
                        PlayerAction::Audio(track.id)
                    };
                    let (mut name, detail) = label.clone();
                    if counts[label] > 1 {
                        name.push_str(&format!(" · #{}", track.id));
                    }
                    options = options.child(select(
                        ("track", track.id as usize).into(),
                        name,
                        detail,
                        track.selected,
                        true,
                        action,
                        cx,
                    ));
                }
                if subtitles {
                    for (id, name) in &player.subtitles {
                        let pending = state.subtitle_pending == Some(*id);
                        let label = if pending {
                            format!("{} · {name}", language.text("Загрузка", "Loading"))
                        } else {
                            name.clone()
                        };
                        options = options.child(select(
                            ("external-subtitle", *id).into(),
                            label,
                            None,
                            false,
                            !pending,
                            PlayerAction::TorrentSubtitle(*id),
                            cx,
                        ));
                    }
                }
            }
            Menu::Settings => {
                if let Some(speed) = state.speed.filter(|_| !player.completed) {
                    options =
                        options.child(submenu(Menu::Speed, "clock", Some(format!("{speed}×")), cx));
                }
                options = options.child(submenu(
                    Menu::Scale,
                    "maximize",
                    Some(scale_label(player.scale, language).into()),
                    cx,
                ));
                if let Some(size) = state.caption_scale.filter(|_| {
                    !player.completed && state.tracks.iter().any(|track| track.subtitle)
                }) {
                    options = options.child(submenu(
                        Menu::Captions,
                        "captions",
                        Some(format!("{:.0}%", size * 100.)),
                        cx,
                    ));
                }
                options = options.child(submenu(Menu::Info, "info", None, cx));
            }
            _ => match menu {
                Menu::Speed | Menu::Captions => {
                    let values: &[u16] = if menu == Menu::Speed {
                        &[50, 75, 100, 125, 150, 200]
                    } else {
                        &[75, 100, 125, 150]
                    };
                    let current = if menu == Menu::Speed {
                        state.speed
                    } else {
                        state.caption_scale
                    };
                    for &value in values {
                        let label = if menu == Menu::Speed {
                            format!("{}×", f64::from(value) / 100.)
                        } else {
                            format!("{value}%")
                        };
                        let action = if menu == Menu::Speed {
                            PlayerAction::Speed(value)
                        } else {
                            PlayerAction::CaptionScale(value)
                        };
                        options = options.child(select(
                            ("setting-value", usize::from(value)).into(),
                            label,
                            None,
                            current.is_some_and(|current| {
                                (current * 100. - f64::from(value)).abs() < 0.5
                            }),
                            true,
                            action,
                            cx,
                        ));
                    }
                }
                Menu::Scale => {
                    for scale in [Scale::Fit, Scale::Fill, Scale::Stretch] {
                        let label = scale_label(scale, language);
                        options = options.child(self.player_control(
                            menu_item(
                                ("scale", scale as usize),
                                label,
                                None,
                                scale == player.scale,
                                true,
                            ),
                            true,
                            move |view, _, cx| {
                                if let Some(player) = &mut view.player {
                                    player.scale = scale;
                                    view.player_scale = scale;
                                    cx.emit(UiEvent::SetPlayerScale(scale as u8));
                                    cx.notify();
                                }
                            },
                            cx,
                        ));
                    }
                }
                Menu::Info => {
                    options = options.child(div().px_2().py_1().child(format!(
                        "{} · {}",
                        language.text("Источник", "Source"),
                        player.media.source
                    )));
                    if let Some(frames) = state.dropped_frames {
                        options = options.child(div().px_2().py_1().child(format!(
                            "{} · {frames}",
                            language.text("Пропущенные кадры", "Dropped frames")
                        )));
                    }
                    if let Some(seconds) = state.buffer_seconds {
                        options = options.child(div().px_2().py_1().child(format!(
                            "{} · {}",
                            language.text("Буфер", "Buffer"),
                            time(seconds)
                        )));
                    }
                    for line in &state.diagnostics {
                        options = options.child(div().px_2().py_1().child(line.clone()));
                    }
                    if let Some(transfer) = &self.model.transfer {
                        for line in crate::dialogs::session_metrics(language, transfer) {
                            options = options.child(div().px_2().py_1().child(line));
                        }
                    }
                }
                _ => {}
            },
        }
        div()
            .id("video-menu")
            .track_focus(&player.menu_focus)
            .tab_group()
            .tab_stop(false)
            .absolute()
            .when(top, |popover| popover.top(px(offset)))
            .when(!top, |popover| popover.bottom(px(offset)))
            .right(px(right.min((width - popover_width - inset).max(inset))))
            .w(px(popover_width))
            .p(px(9.))
            .rounded(px(9.))
            .bg(rgb(0x202021))
            .shadow_md()
            .occlude()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .h(px(40.))
                    .px_1()
                    .when(menu.root() != menu, |header| {
                        header.child(
                            self.player_control(
                                div()
                                    .id("player-popover-back")
                                    .size(px(34.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(6.))
                                    .cursor_pointer()
                                    .tab_stop(true)
                                    .hover(|style| style.bg(rgba(0xffffff12)))
                                    .focus(|style| style.bg(rgba(0xffffff22)))
                                    .child(icon("back", 20., 0xf5f5f5)),
                                true,
                                |view, window, cx| {
                                    if let Some(player) = &mut view.player {
                                        player.menu = Some(Menu::Settings);
                                    }
                                    if let Some(focus) = &view.player_focus {
                                        window.focus(focus);
                                    }
                                    cx.notify();
                                },
                                cx,
                            ),
                        )
                    })
                    .child(
                        div()
                            .px_1()
                            .truncate()
                            .text_size(px(15.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(menu.title(language)),
                    ),
            )
            .child(self.spatial_scroll(options).with_animation(
                ("player-menu-transition", menu as usize),
                gpui::Animation::new(FADE),
                |body, progress| body.opacity(0.55 + progress * 0.45),
            ))
    }
}

fn menu_item(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    detail: Option<String>,
    selected: bool,
    enabled: bool,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .gap_2()
        .px_2()
        .py_1()
        .min_h(px(42.))
        .rounded(px(6.))
        .when(selected, |row| row.bg(rgba(0xffffff0e)))
        .child(div().size(px(16.)).flex_shrink_0().when(selected, |item| {
            item.child(icon("check", 16., Palette::DARK.accent))
        }))
        .child(
            div()
                .min_w_0()
                .flex_1()
                .flex()
                .flex_col()
                .child(div().truncate().child(label.into()))
                .when_some(detail, |row, detail| {
                    row.child(
                        div()
                            .truncate()
                            .text_size(px(11.))
                            .text_color(rgb(0xbababa))
                            .child(detail),
                    )
                }),
        )
        .when(enabled, |item| {
            item.tab_stop(true)
                .cursor_pointer()
                .hover(|style| style.bg(rgba(0xffffff18)))
                .focus(|style| style.bg(rgba(0xffffff24)))
                .active(|style| style.bg(rgba(0xffffff30)))
        })
        .when(!enabled, |item| item.text_color(rgb(0x919191)))
}

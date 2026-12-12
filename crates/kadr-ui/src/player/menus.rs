use gpui::{Context, Div, ElementId, SharedString, Stateful, div, prelude::*, px, rgb, rgba};

use super::{KadrView, Menu, Player, PlayerAction, Scale, time};
use crate::{Palette, UiEvent, icons::icon};

impl KadrView {
    pub(super) fn player_menu(
        &self,
        player: &Player,
        menu: Menu,
        width: f32,
        inset: f32,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let language = self.language();
        let state = &player.state;
        let right = inset
            + match menu {
                Menu::Audio => 3.,
                Menu::Subtitles => 2.,
                Menu::Episodes => 0.,
                _ => 1.,
            } * 38.;
        let mut options = div()
            .id("video-menu")
            .absolute()
            .when(menu == Menu::Episodes, |menu| menu.top(px(56.)))
            .when(menu != Menu::Episodes, |menu| {
                menu.bottom(px(if width < 480. { 70. } else { 55. }))
            })
            .right(px(right.min((width - 245.).max(inset))))
            .w(px((width - 2. * inset).clamp(1., 260.)))
            .max_h(px(240.))
            .overflow_y_scroll()
            .rounded(px(6.))
            .p_1()
            .bg(rgb(0x202020))
            .occlude();
        let submenu = |target, label| {
            menu_item(("submenu", target as usize), label, false, true).on_click(cx.listener(
                move |view, _, _, cx| {
                    if let Some(player) = &mut view.player {
                        player.menu = Some(target);
                        cx.notify();
                    }
                },
            ))
        };
        let select = |id: ElementId, label: String, selected, enabled, action: PlayerAction| {
            menu_item(id, label, selected, enabled).when(enabled, |item| {
                item.on_click(cx.listener(move |view, _, window, cx| {
                    if let Some(player) = &mut view.player {
                        player.menu = None;
                    }
                    if let Some(focus) = &view.player_focus {
                        window.focus(focus);
                    }
                    view.perform_player_action(action.clone(), cx);
                }))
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
                                selected,
                                enabled,
                            )
                            .when(enabled, |item| {
                                item.on_click(cx.listener(move |view, _, window, cx| {
                                    view.collapse_player(window, cx);
                                    cx.emit(event.clone());
                                }))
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
                        !state
                            .tracks
                            .iter()
                            .any(|track| track.subtitle && track.selected),
                        true,
                        PlayerAction::Subtitle(None),
                    ));
                }
                for track in state
                    .tracks
                    .iter()
                    .filter(|track| track.subtitle == subtitles)
                {
                    let action = if subtitles {
                        PlayerAction::Subtitle(Some(track.id))
                    } else {
                        PlayerAction::Audio(track.id)
                    };
                    options = options.child(select(
                        ("track", track.id as usize).into(),
                        track.name.clone(),
                        track.selected,
                        true,
                        action,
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
                            false,
                            !pending,
                            PlayerAction::TorrentSubtitle(*id),
                        ));
                    }
                }
            }
            Menu::Settings => {
                if state.speed.is_some() && !player.completed {
                    options = options.child(submenu(
                        Menu::Speed,
                        language.text("Скорость воспроизведения", "Playback speed"),
                    ));
                }
                options = options.child(submenu(
                    Menu::Scale,
                    language.text("Масштабирование", "Video scaling"),
                ));
                if state.caption_scale.is_some()
                    && !player.completed
                    && state.tracks.iter().any(|track| track.subtitle)
                {
                    options = options.child(submenu(
                        Menu::Captions,
                        language.text("Размер субтитров", "Subtitle size"),
                    ));
                }
                options = options.child(submenu(
                    Menu::Info,
                    language.text("Техническая информация", "Technical information"),
                ));
            }
            _ => {
                options = options.child(submenu(
                    Menu::Settings,
                    language.text("‹ Настройки", "‹ Settings"),
                ));
                match menu {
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
                                current.is_some_and(|current| {
                                    (current * 100. - f64::from(value)).abs() < 0.5
                                }),
                                true,
                                action,
                            ));
                        }
                    }
                    Menu::Scale => {
                        for (scale, label) in [
                            (Scale::Fit, language.text("Вписать", "Fit")),
                            (Scale::Fill, language.text("Заполнить", "Fill")),
                            (Scale::Stretch, language.text("Растянуть", "Stretch")),
                        ] {
                            options = options.child(
                                menu_item(
                                    ("scale", scale as usize),
                                    label,
                                    scale == player.scale,
                                    true,
                                )
                                .on_click(cx.listener(
                                    move |view, _, _, cx| {
                                        if let Some(player) = &mut view.player {
                                            player.scale = scale;
                                            view.player_scale = scale;
                                            cx.emit(UiEvent::SetPlayerScale(scale as u8));
                                            cx.notify();
                                        }
                                    },
                                )),
                            );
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
                }
            }
        }
        options
    }
}

fn menu_item(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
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
        .min_h(px(32.))
        .rounded(px(4.))
        .child(div().size(px(16.)).flex_shrink_0().when(selected, |item| {
            item.child(icon("check", 16., Palette::DARK.accent))
        }))
        .child(div().min_w_0().child(label.into()))
        .when(enabled, |item| {
            item.tab_stop(true)
                .cursor_pointer()
                .hover(|style| style.bg(rgba(0xffffff18)))
                .focus(|style| style.bg(rgba(0xffffff24)))
        })
        .when(!enabled, |item| item.text_color(rgb(0x919191)))
}

use gpui::{Context, Div, MouseButton, Stateful, Window, div, prelude::*, px, rgb, rgba};

use super::{
    KadrView, Menu, Player, PlayerAction, PlayerTooltip, pause_label, player_button, time,
};
use crate::{Quit, UiEvent, window_chrome};

impl KadrView {
    pub(super) fn top_controls(
        &self,
        player: &Player,
        inset: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let language = self.language();
        let client_chrome = window_chrome::has_client_decorations(window);
        let window_controls = window.window_controls();
        div()
            .id("player-top")
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .px(px(inset))
            .py(px(12.))
            .flex()
            .items_center()
            .gap_2()
            .occlude()
            .on_hover(cx.listener(Self::hover_controls))
            .child(
                player_button(
                    "player-back",
                    "back",
                    language.text("Вернуться и завершить просмотр", "Back and end playback"),
                    true,
                )
                .on_click(cx.listener(|view, _, window, cx| {
                    if view.player.as_ref().is_some_and(|p| p.completed) {
                        view.collapse_player(window, cx);
                        view.dismiss_player(cx);
                    } else {
                        cx.emit(UiEvent::Stop);
                    }
                })),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .when(client_chrome, |title| {
                        title.on_mouse_down(MouseButton::Left, move |event, window, _| {
                            if window_controls.maximize && event.click_count == 2 {
                                window.zoom_window();
                            } else {
                                window.start_window_move();
                            }
                        })
                    })
                    .child(
                        div()
                            .truncate()
                            .text_size(px(17.))
                            .child(player.media.title.clone()),
                    )
                    .when_some(player.media.episode, |title, (season, number)| {
                        let mut episode = format!("S{season:02}E{number:02}");
                        if let Some(name) = &player.episode_title {
                            episode.push_str(" · ");
                            episode.push_str(name);
                        }
                        title.child(
                            div()
                                .truncate()
                                .text_size(px(12.))
                                .text_color(rgb(0xd0d0d0))
                                .child(episode),
                        )
                    }),
            )
            .when(
                player.media.episode.is_some()
                    && self
                        .series_for(player)
                        .is_some_and(|media| !media.episodes.is_empty()),
                |top| {
                    top.child(self.menu_button(
                        "player-episodes",
                        "tv",
                        language.text("Эпизоды", "Episodes"),
                        Menu::Episodes,
                        true,
                        cx,
                    ))
                },
            )
            .child(
                player_button(
                    "player-mini",
                    "mini-player",
                    language.text("Мини-плеер", "Mini-player"),
                    !player.completed,
                )
                .when(!player.completed, |button| {
                    button.on_click(
                        cx.listener(|view, _, window, cx| view.collapse_player(window, cx)),
                    )
                }),
            )
            .when(client_chrome && window_controls.minimize, |top| {
                top.child(
                    player_button(
                        "player-window-minimize",
                        "minimize",
                        language.text("Свернуть окно", "Minimize window"),
                        true,
                    )
                    .on_click(|_, window, _| window.minimize_window()),
                )
            })
            .when(client_chrome && window_controls.maximize, |top| {
                top.child(
                    player_button(
                        "player-window-maximize",
                        if window.is_maximized() {
                            "restore"
                        } else {
                            "maximize"
                        },
                        if window.is_maximized() {
                            language.text("Восстановить окно", "Restore window")
                        } else {
                            language.text("Развернуть окно", "Maximize window")
                        },
                        true,
                    )
                    .on_click(|_, window, _| window.zoom_window()),
                )
            })
            .when(client_chrome, |top| {
                top.child(
                    player_button(
                        "player-window-close",
                        "close",
                        language.text("Закрыть окно", "Close window"),
                        true,
                    )
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(Quit), cx)),
                )
            })
    }

    pub(super) fn bottom_controls(
        &self,
        player: &Player,
        active: bool,
        width: f32,
        inset: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let state = &player.state;
        let language = self.language();
        let pause = if state.paused { "play" } else { "pause" };
        let mut row = div()
            .flex()
            .items_center()
            .child(self.action_button(
                "player-rewind",
                "rewind",
                language.text("Назад на 10 секунд", "Back 10 seconds"),
                active && state.seekable,
                PlayerAction::SeekRelative(-10),
                cx,
            ))
            .child(self.action_button(
                "player-pause",
                pause,
                pause_label(language, state.paused),
                active,
                PlayerAction::TogglePause,
                cx,
            ))
            .child(self.action_button(
                "player-forward",
                "forward",
                language.text("Вперёд на 10 секунд", "Forward 10 seconds"),
                active && state.seekable,
                PlayerAction::SeekRelative(10),
                cx,
            ));
        if let Some(next) = &self.model.next_episode {
            let id = next.id.clone();
            let enabled = self.model.can_play_next_episode(&id);
            row =
                row.child(
                    player_button(
                        "player-next",
                        "next",
                        language.text("Следующая серия", "Next episode"),
                        enabled,
                    )
                    .when(enabled, |button| {
                        button.on_click(cx.listener(move |_, _, _, cx| {
                            cx.emit(UiEvent::PlayNextEpisode(id.clone()))
                        }))
                    }),
                );
        }
        let volume = state.volume;
        let volume_left = inset
            + if self.model.next_episode.is_some() {
                5.
            } else {
                4.
            } * 38.;
        const VOLUME_WIDTH: f32 = 66.;
        row = row.child(
            self.action_button(
                "player-mute",
                if state.muted || volume == 0. {
                    "muted"
                } else {
                    "volume"
                },
                if state.muted {
                    language.text("Включить звук", "Unmute")
                } else {
                    language.text("Выключить звук", "Mute")
                },
                active,
                PlayerAction::ToggleMute,
                cx,
            )
            .when(active, |button| {
                button.on_scroll_wheel(cx.listener(Self::scroll_volume))
            }),
        );
        if width >= 600. {
            row = row.child(
                div()
                    .id("player-volume-level")
                    .w(px(VOLUME_WIDTH))
                    .h(px(38.))
                    .flex()
                    .items_center()
                    .mr_2()
                    .child(
                        div()
                            .w_full()
                            .h(px(3.))
                            .rounded_full()
                            .bg(rgba(0xffffff46))
                            .child(
                                div()
                                    .w(px(VOLUME_WIDTH
                                        * if state.muted {
                                            0.
                                        } else {
                                            (volume / 100.).clamp(0., 1.) as f32
                                        }))
                                    .h_full()
                                    .rounded_full()
                                    .bg(rgb(0xf5f5f5)),
                            ),
                    )
                    .when(active, |slider| {
                        slider
                            .cursor_pointer()
                            .on_scroll_wheel(cx.listener(Self::scroll_volume))
                            .tooltip(move |_, cx| {
                                cx.new(|_| PlayerTooltip(format!("{volume:.0}%").into()))
                                    .into()
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |view, event: &gpui::MouseDownEvent, _, cx| {
                                    let volume = ((f32::from(event.position.x) - volume_left)
                                        / VOLUME_WIDTH
                                        * 100.)
                                        .clamp(0., 100.);
                                    view.perform_player_action(
                                        PlayerAction::Volume(volume.round() as u8),
                                        cx,
                                    );
                                }),
                            )
                    }),
            );
        }
        let clock = format!(
            "{} / {}",
            time(player.scrub.or(state.position).unwrap_or_default()),
            state.duration.map(time).unwrap_or_else(|| "–:––".into())
        );
        if width >= 480. {
            row = row.child(div().ml_2().text_color(rgb(0xe4e4e4)).child(clock.clone()));
        }
        row = row
            .child(div().flex_1())
            .child(self.menu_button(
                "player-audio",
                "audio",
                language.text("Аудиодорожки", "Audio tracks"),
                Menu::Audio,
                active && state.tracks.iter().any(|track| !track.subtitle),
                cx,
            ))
            .child(self.menu_button(
                "player-captions",
                "captions",
                language.text("Субтитры", "Subtitles"),
                Menu::Subtitles,
                active
                    && (!player.subtitles.is_empty()
                        || state.tracks.iter().any(|track| track.subtitle)),
                cx,
            ))
            .child(self.menu_button(
                "player-settings",
                "settings",
                language.text("Настройки", "Settings"),
                Menu::Settings,
                true,
                cx,
            ))
            .child(
                player_button(
                    "player-fullscreen",
                    if window.is_fullscreen() {
                        "fullscreen-exit"
                    } else {
                        "fullscreen"
                    },
                    if window.is_fullscreen() {
                        language.text("Выйти из полноэкранного режима", "Exit fullscreen")
                    } else {
                        language.text("Полный экран", "Fullscreen")
                    },
                    true,
                )
                .on_click(cx.listener(|view, _, window, cx| view.fullscreen_player(window, cx))),
            );
        div()
            .id("player-bottom")
            .absolute()
            .bottom(px(12.))
            .left(px(inset))
            .right(px(inset))
            .occlude()
            .on_hover(cx.listener(Self::hover_controls))
            .child(self.timeline(player, inset, (width - 2. * inset).max(1.), cx))
            .when(width < 480., |bottom| {
                bottom.child(div().text_size(px(11.)).child(clock))
            })
            .child(row)
            .when(state.subtitle_error, |bottom| {
                bottom.child(language.text("Субтитры недоступны", "Subtitles unavailable"))
            })
    }

    fn scroll_volume(
        &mut self,
        event: &gpui::ScrollWheelEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let y = f32::from(event.delta.pixel_delta(px(16.)).y);
        if y != 0.
            && let Some(player) = &self.player
        {
            let volume = (player.state.volume + 5. * f64::from(y.signum())).clamp(0., 100.);
            self.perform_player_action(PlayerAction::Volume(volume as u8), cx);
            cx.stop_propagation();
        }
    }

    pub(super) fn action_button(
        &self,
        id: &'static str,
        glyph: &str,
        label: &'static str,
        enabled: bool,
        action: PlayerAction,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        player_button(id, glyph, label, enabled).when(enabled, |button| {
            button.on_click(
                cx.listener(move |view, _, _, cx| view.perform_player_action(action.clone(), cx)),
            )
        })
    }

    pub(super) fn menu_button(
        &self,
        id: &'static str,
        glyph: &str,
        label: &'static str,
        menu: Menu,
        enabled: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        player_button(id, glyph, label, enabled).when(enabled, |button| {
            button.on_click(cx.listener(move |view, _, _, cx| {
                if let Some(player) = &mut view.player {
                    player.menu = (player.menu != Some(menu)).then_some(menu);
                    cx.notify();
                }
            }))
        })
    }
}

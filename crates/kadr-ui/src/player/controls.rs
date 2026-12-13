use gpui::{Context, Div, MouseButton, Stateful, Window, div, prelude::*, px, rgb, rgba};

use super::{
    BUTTON, BUTTON_GAP, KadrView, Menu, Player, PlayerAction, pause_label, time, timecode,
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
            .on_hover(cx.listener(|view, hovered, _, cx| view.set_overlay_hover(1, *hovered, cx)))
            .child(self.player_control(
                self.player_button(
                    "player-back",
                    "back",
                    language.text("Вернуться и завершить просмотр", "Back and end playback"),
                    true,
                ),
                true,
                Self::end_player_from_controls,
                cx,
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h(px(BUTTON))
                    .flex()
                    .flex_col()
                    .justify_center()
                    .when(client_chrome, |title| {
                        title
                            .occlude()
                            .on_mouse_down(MouseButton::Left, move |event, window, _| {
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
                            .text_size(px(18.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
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
                self.player_button(
                    "player-mini",
                    "mini-player",
                    language.text("Мини-плеер", "Mini-player"),
                    !player.completed,
                )
                .when(!player.completed, |button| {
                    self.player_control(button, true, Self::collapse_player, cx)
                }),
            )
            .when(client_chrome && window_controls.minimize, |top| {
                top.child(self.player_control(
                    self.player_button(
                        "player-window-minimize",
                        "minimize",
                        language.text("Свернуть окно", "Minimize window"),
                        true,
                    ),
                    false,
                    |_, window, _| window.minimize_window(),
                    cx,
                ))
            })
            .when(client_chrome && window_controls.maximize, |top| {
                top.child(self.player_control(
                    self.player_button(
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
                    ),
                    false,
                    |_, window, _| window.zoom_window(),
                    cx,
                ))
            })
            .when(client_chrome, |top| {
                top.child(self.player_control(
                    self.player_button(
                        "player-window-close",
                        "close",
                        language.text("Закрыть окно", "Close window"),
                        true,
                    ),
                    false,
                    |_, window, cx| window.dispatch_action(Box::new(Quit), cx),
                    cx,
                ))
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
        let pause = if state.paused {
            "play-solid"
        } else {
            "pause-solid"
        };
        let mut row = div()
            .flex()
            .items_center()
            .gap(px(BUTTON_GAP))
            .child(
                self.action_button(
                    "player-rewind",
                    "rewind",
                    language.text("Назад на 10 секунд", "Back 10 seconds"),
                    active && state.seekable,
                    PlayerAction::SeekRelative(-10),
                    cx,
                )
                .when(active && state.seekable, |button| button.tab_index(0)),
            )
            .child(
                self.action_button(
                    "player-pause",
                    pause,
                    pause_label(language, state.paused),
                    active,
                    PlayerAction::TogglePause,
                    cx,
                )
                .when(active, |button| button.tab_index(0)),
            )
            .child(
                self.action_button(
                    "player-forward",
                    "forward",
                    language.text("Вперёд на 10 секунд", "Forward 10 seconds"),
                    active && state.seekable,
                    PlayerAction::SeekRelative(10),
                    cx,
                )
                .when(active && state.seekable, |button| button.tab_index(0)),
            );
        if let Some(next) = &self.model.next_episode {
            let id = next.id.clone();
            let enabled = self.model.can_play_next_episode(&id);
            row = row.child(
                self.player_button(
                    "player-next",
                    "next",
                    language.text("Следующая серия", "Next episode"),
                    enabled,
                )
                .when(enabled, |button| {
                    self.player_control(
                        button,
                        true,
                        move |_, _, cx| cx.emit(UiEvent::PlayNextEpisode(id.clone())),
                        cx,
                    )
                }),
            );
        }
        let volume = state.volume;
        let split = self.split_player_controls(width);
        let inline_clock = width >= 560.;
        let can_expand = width >= 635.
            || split
                && width - 2. * inset
                    >= if self.model.next_episode.is_some() {
                        308.
                    } else {
                        263.
                    };
        let volume_x = inset
            + (if self.model.next_episode.is_some() {
                4.
            } else {
                3.
            }) * (BUTTON + BUTTON_GAP);
        let volume_left = volume_x + BUTTON + 7.;
        const VOLUME_WIDTH: f32 = 72.;
        let pointer = window.mouse_position();
        let bottom =
            f32::from(window.viewport_size().height) - 12. - if split { BUTTON } else { 0. };
        let mut reveal = player.volume_reveal.get();
        let visible_width = (VOLUME_WIDTH + 14.) * reveal.value();
        let volume_hovered = window.is_window_hovered()
            && (px(volume_x)..=px(volume_x + BUTTON + visible_width)).contains(&pointer.x)
            && (px(bottom - BUTTON)..=px(bottom)).contains(&pointer.y);
        let slider_visible = active
            && player.menu.is_none()
            && (volume_hovered || player.volume_focus.contains_focused(window, cx));
        let expanded_width =
            (VOLUME_WIDTH + 14.) * reveal.update(can_expand && slider_visible, window);
        player.volume_reveal.set(reveal);
        let mute = self
            .action_button(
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
                button
                    .on_hover(cx.listener(|_, _, _, cx| cx.notify()))
                    .on_scroll_wheel(cx.listener(Self::scroll_volume))
            });
        row = row.child(
            div()
                .id("player-volume")
                .relative()
                .flex()
                .items_center()
                .on_hover(cx.listener(|_, _, _, cx| cx.notify()))
                .child(mute)
                .when(expanded_width > 0., |group| {
                    group.child(
                        div()
                            .relative()
                            .w(px(expanded_width))
                            .h(px(BUTTON))
                            .overflow_hidden()
                            .child(
                                div()
                                    .id("player-volume-level")
                                    .absolute()
                                    .left_0()
                                    .top_0()
                                    .w(px(VOLUME_WIDTH + 14.))
                                    .h(px(BUTTON))
                                    .px(px(7.))
                                    .flex()
                                    .items_center()
                                    .occlude()
                                    .cursor_pointer()
                                    .on_hover(cx.listener(|_, _, _, cx| cx.notify()))
                                    .on_scroll_wheel(cx.listener(Self::scroll_volume))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(
                                            move |view, event: &gpui::MouseDownEvent, _, cx| {
                                                let volume = ((f32::from(event.position.x)
                                                    - volume_left)
                                                    / VOLUME_WIDTH
                                                    * 100.)
                                                    .clamp(0., 100.);
                                                view.perform_player_action(
                                                    PlayerAction::Volume(volume.round() as u8),
                                                    cx,
                                                );
                                            },
                                        ),
                                    )
                                    .child(
                                        div()
                                            .w_full()
                                            .h(px(4.))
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
                                    ),
                            ),
                    )
                }),
        );
        let clock = format!(
            "{} / {}",
            time(player.scrub.or(state.position).unwrap_or_default()),
            state.duration.map(time).unwrap_or_else(|| "–:––".into())
        );
        if inline_clock {
            row = row.child(
                timecode(window)
                    .ml_2()
                    .text_color(rgb(0xeeeeee))
                    .child(clock.clone()),
            );
        }
        let utility = div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_end()
            .gap(px(BUTTON_GAP))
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
                "player-settings",
                language.text("Настройки", "Settings"),
                Menu::Settings,
                true,
                cx,
            ))
            .child(self.player_control(
                self.player_button(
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
                ),
                true,
                Self::fullscreen_player,
                cx,
            ));
        div()
            .id("player-bottom")
            .absolute()
            .bottom(px(12.))
            .left(px(inset))
            .right(px(inset))
            .flex()
            .flex_col()
            .gap(px(4.))
            .on_hover(cx.listener(|view, hovered, _, cx| view.set_overlay_hover(2, *hovered, cx)))
            .when(!inline_clock, |bottom| {
                bottom.child(timecode(window).child(clock))
            })
            .child(self.timeline(player, inset, (width - 2. * inset).max(1.), window, cx))
            .child(
                div()
                    .flex()
                    .when(split, |controls| controls.flex_col())
                    .child(row.when(!split, |row| row.flex_1()))
                    .child(utility),
            )
            .when(state.subtitle_error, |bottom| {
                bottom.child(
                    div()
                        .absolute()
                        .bottom_full()
                        .child(language.text("Субтитры недоступны", "Subtitles unavailable")),
                )
            })
    }

    pub(super) fn split_player_controls(&self, width: f32) -> bool {
        let buttons = if self.model.next_episode.is_some() {
            9.
        } else {
            8.
        };
        width < 24. + buttons * BUTTON + (buttons - 1.) * BUTTON_GAP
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
        self.player_button(id, glyph, label, enabled)
            .when(enabled, |button| {
                self.player_control(
                    button,
                    true,
                    move |view, _, cx| view.perform_player_action(action.clone(), cx),
                    cx,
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
        let current = self.player.as_ref().and_then(|player| player.menu);
        self.player_button(id, glyph, label, enabled)
            .when(
                current.is_some_and(|current| current.root() == menu),
                |button| button.bg(rgba(0xffffff24)),
            )
            .when(enabled, |button| {
                self.player_control(
                    button,
                    true,
                    move |view, window, cx| {
                        if let Some(player) = &mut view.player {
                            if player.menu.is_some_and(|current| current.root() == menu) {
                                player.menu = None;
                                if let Some(trigger) = player.menu_trigger.take() {
                                    window.focus(&trigger);
                                }
                            } else {
                                if player.menu.is_none() {
                                    player.menu_trigger = window.focused(cx);
                                }
                                player.menu = Some(menu);
                                window.focus(&player.menu_focus);
                            }
                            player.timeline_hover = None;
                            cx.notify();
                        }
                    },
                    cx,
                )
            })
    }
}

use std::{cell::Cell, time::Instant};

use gpui::{
    App, Context, Div, DragMoveEvent, Entity, Pixels, Point, Render, Stateful, Window, div, point,
    prelude::*, px, rgb,
};

use super::{IDLE, KadrView, MINI_INSET, MINI_WIDTH, PlayerAction, UiEvent, gradient, pause_label};

struct MiniDrag {
    id: u64,
    anchor: Option<(f32, f32)>,
    offset: Cell<Point<Pixels>>,
}

impl MiniDrag {
    fn new(id: u64, anchor: Option<(f32, f32)>) -> Self {
        Self {
            id,
            anchor,
            offset: Cell::new(Point::default()),
        }
    }

    fn start(
        &self,
        offset: Point<Pixels>,
        _: &mut Window,
        cx: &mut App,
    ) -> Entity<MiniDragPreview> {
        self.offset.set(offset);
        cx.new(|_| MiniDragPreview)
    }
}

struct MiniDragPreview;

impl Render for MiniDragPreview {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

fn fit_mini_width(requested: f32, viewport: f32) -> f32 {
    let available = (viewport - 2. * MINI_INSET).max(1.);
    let max = available.min((viewport - 360.).clamp(MINI_WIDTH, 600.));
    requested.clamp(240_f32.min(max), max)
}

fn clamp_inset(position: Pixels, space: f32) -> f32 {
    f32::from(position).clamp(
        MINI_INSET.min(space.max(0.)),
        (space - MINI_INSET).max(MINI_INSET.min(space.max(0.))),
    )
}

impl KadrView {
    pub(crate) fn mini_clearance(&self, width: f32) -> f32 {
        self.player.as_ref().map_or(0., |player| {
            fit_mini_width(player.mini_width, width) + MINI_INSET + 8.
        })
    }

    pub(crate) fn render_mini_player(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        if self.modal_active() || self.player.as_ref().is_none_or(|player| player.expanded) {
            return None;
        }
        self.refresh_video(window);
        let player = self.player.as_mut()?;
        if player.caption_position != 100 {
            player.caption_position = 100;
            cx.emit(UiEvent::Player {
                id: player.id,
                action: PlayerAction::CaptionPosition(100),
            });
        }
        let player = self.player.as_ref()?;
        let language = self.language();
        let width = f32::from(window.viewport_size().width);
        let mini_width = fit_mini_width(player.mini_width, width);
        let dimensions = self
            .player_image
            .as_ref()
            .filter(|(id, _)| *id == player.id)
            .map(|(_, frame)| frame.size(0));
        let aspect = dimensions.map_or(16. / 9., |size| {
            size.width.0 as f32 / size.height.0.max(1) as f32
        });
        let available_height = crate::window_chrome::content_height(window);
        let mini_height = (mini_width / aspect).min((available_height * 0.46).max(64.));
        let window_top = f32::from(window.viewport_size().height) - available_height;
        let position = player.mini_position.unwrap_or_else(|| {
            point(
                px(width - MINI_INSET - mini_width),
                px(available_height - MINI_INSET - mini_height),
            )
        });
        let left = clamp_inset(position.x, width - mini_width);
        let top = clamp_inset(position.y, available_height - mini_height);
        let show_controls = player.state.paused
            || player.completed
            || player.state.buffering
            || player.scrub.is_some()
            || player.overlay_hover & 8 != 0
            || self.keyboard_focus && player.mini_focus.contains_focused(window, cx)
            || player.last_input.elapsed() < IDLE;
        Some(
            div()
                .id("mini-player")
                .track_focus(&player.mini_focus)
                .tab_stop(false)
                .absolute()
                .left(px(left))
                .top(px(top))
                .w(px(mini_width))
                .h(px(mini_height))
                .shadow_md()
                .overflow_hidden()
                .rounded(px(8.))
                .text_color(rgb(0xf5f5f5))
                .child(
                    div()
                        .id("mini-surface")
                        .absolute()
                        .inset_0()
                        .occlude()
                        .on_mouse_move(cx.listener(|view, _, _, cx| {
                            if let Some(player) = &mut view.player {
                                let hidden = player.last_input.elapsed() >= IDLE;
                                player.last_input = Instant::now();
                                if hidden {
                                    cx.notify();
                                }
                            }
                        }))
                        .cursor(gpui::CursorStyle::OpenHand)
                        .on_drag(MiniDrag::new(player.id, None), MiniDrag::start)
                        .on_drag_move(cx.listener(
                            move |view, event: &DragMoveEvent<MiniDrag>, _, cx| {
                                let drag = event.drag(cx);
                                if drag.anchor.is_some() {
                                    return;
                                }
                                let position = event.event.position - drag.offset.get();
                                if let Some(player) =
                                    view.player.as_mut().filter(|player| player.id == drag.id)
                                {
                                    player.mini_position =
                                        Some(point(position.x, position.y - px(window_top)));
                                    player.last_input = Instant::now();
                                    cx.notify();
                                }
                            },
                        ))
                        .child(self.video_surface(player)),
                )
                .when(show_controls, |mini| {
                    mini.child(gradient(false)).child(
                        div()
                            .id("mini-controls")
                            .absolute()
                            .bottom_0()
                            .left_0()
                            .right_0()
                            .px_2()
                            .on_hover(cx.listener(|view, hovered, _, cx| {
                                view.set_overlay_hover(8, *hovered, cx)
                            }))
                            .child(self.timeline(
                                player,
                                left + 8.,
                                (mini_width - 16.).max(1.),
                                window,
                                cx,
                            ))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .child(self.action_button(
                                        "mini-pause",
                                        if player.state.paused { "play" } else { "pause" },
                                        pause_label(language, player.state.paused),
                                        !player.completed,
                                        PlayerAction::TogglePause,
                                        cx,
                                    ))
                                    .child(div().flex_1())
                                    .child(
                                        self.player_button(
                                            "mini-expand",
                                            "fullscreen",
                                            language.text("Развернуть", "Expand"),
                                            true,
                                        )
                                        .on_click(
                                            cx.listener(|view, _, _, cx| view.expand_player(cx)),
                                        ),
                                    )
                                    .child(
                                        self.player_button(
                                            "mini-close",
                                            "close",
                                            language.text("Завершить просмотр", "End playback"),
                                            true,
                                        )
                                        .on_click(
                                            cx.listener(|view, _, _, cx| {
                                                if view
                                                    .player
                                                    .as_ref()
                                                    .is_some_and(|player| player.completed)
                                                {
                                                    view.dismiss_player(cx);
                                                } else {
                                                    cx.emit(UiEvent::Stop);
                                                }
                                            }),
                                        ),
                                    ),
                            ),
                    )
                })
                .child(
                    div()
                        .id("mini-resize")
                        .absolute()
                        .top_0()
                        .left_0()
                        .size(px(16.))
                        .occlude()
                        .cursor(gpui::CursorStyle::ResizeUpLeftDownRight)
                        .on_drag(
                            MiniDrag::new(player.id, Some((left + mini_width, top + mini_height))),
                            MiniDrag::start,
                        )
                        .on_drag_move(cx.listener(
                            move |view, event: &DragMoveEvent<MiniDrag>, _, cx| {
                                let drag = event.drag(cx);
                                let Some((right, bottom)) = drag.anchor else {
                                    return;
                                };
                                let mouse = event.event.position - drag.offset.get();
                                if let Some(player) =
                                    view.player.as_mut().filter(|player| player.id == drag.id)
                                {
                                    let resized = fit_mini_width(right - f32::from(mouse.x), width);
                                    player.mini_width = resized;
                                    player.mini_position = Some(point(
                                        px(right - resized),
                                        px(bottom
                                            - (resized / aspect)
                                                .min((available_height * 0.46).max(64.))),
                                    ));
                                    player.last_input = Instant::now();
                                    cx.notify();
                                }
                            },
                        )),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn floating_video_is_bounded_by_the_available_viewport() {
        assert_eq!(fit_mini_width(MINI_WIDTH, 900.), 384.);
        assert_eq!(fit_mini_width(MINI_WIDTH, 320.), 280.);
        assert_eq!(fit_mini_width(620., 1024.), 600.);
        assert_eq!(clamp_inset(px(-30.), 100.), 20.);
        assert_eq!(clamp_inset(px(170.), 100.), 80.);
        assert_eq!(clamp_inset(px(100.), 11.), 11.);
    }
}

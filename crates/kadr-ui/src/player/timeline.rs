use gpui::{Context, Div, MouseButton, Stateful, Window, div, prelude::*, px, rgb, rgba};

use super::{KadrView, Player, PlayerAction, time};
use crate::Palette;

impl KadrView {
    pub(super) fn timeline(
        &self,
        player: &Player,
        left: f32,
        width: f32,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let state = &player.state;
        let duration = state
            .duration
            .filter(|value| *value > 0.)
            .unwrap_or_default();
        let enabled =
            duration > 0. && state.seekable && !player.completed && !self.model.session_stopping;
        let fraction = |seconds: f64| {
            if duration > 0. {
                (seconds / duration).clamp(0., 1.) as f32
            } else {
                0.
            }
        };
        let at = move |x| f64::from(((f32::from(x) - left) / width).clamp(0., 1.)) * duration;
        let selected = player.scrub.or(player.timeline_hover);
        let played = fraction(player.scrub.or(state.position).unwrap_or_default());
        let accent = Palette::DARK.accent;
        let finish = move |view: &mut Self,
                           event: &gpui::MouseUpEvent,
                           _: &mut Window,
                           cx: &mut Context<Self>| {
            if let Some(player) = &mut view.player
                && player.scrub.take().is_some()
            {
                view.perform_player_action(
                    PlayerAction::Seek((at(event.position.x) * 1000.) as u64),
                    cx,
                );
            }
        };
        let mut bar = div()
            .relative()
            .w_full()
            .h(px(if selected.is_some() && enabled {
                6.
            } else {
                3.
            }))
            .rounded(px(2.))
            .bg(rgba(0xffffff46));
        for &(start, end) in &state.buffered {
            bar = bar.child(
                div()
                    .absolute()
                    .h_full()
                    .left(px(width * fraction(start)))
                    .w(px(width * (fraction(end) - fraction(start)).max(0.)))
                    .bg(rgba(0xffffff58)),
            );
        }
        bar = bar.child(
            div()
                .absolute()
                .h_full()
                .w(px(width * played))
                .bg(rgb(accent)),
        );
        for (start, _) in &state.chapters {
            if *start > 0. && *start < duration {
                bar = bar.child(
                    div()
                        .absolute()
                        .h_full()
                        .left(px(width * fraction(*start)))
                        .w(px(2.))
                        .bg(rgba(0x000000b0)),
                );
            }
        }
        div()
            .id("player-timeline")
            .relative()
            .h(px(20.))
            .flex()
            .items_center()
            .child(bar)
            .when(enabled, |timeline| {
                timeline
                    .cursor_pointer()
                    .on_mouse_move(
                        cx.listener(move |view, event: &gpui::MouseMoveEvent, _, cx| {
                            if let Some(player) = &mut view.player {
                                let time = at(event.position.x);
                                player.timeline_hover = Some(time);
                                if player.scrub.is_some() {
                                    player.scrub = Some(time);
                                }
                                cx.notify();
                            }
                        }),
                    )
                    .on_hover(cx.listener(|view, hovered: &bool, _, cx| {
                        if !hovered && let Some(player) = &mut view.player {
                            player.timeline_hover = None;
                            cx.notify();
                        }
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, event: &gpui::MouseDownEvent, _, cx| {
                            if let Some(player) = &mut view.player {
                                player.click = None;
                                player.scrub = Some(at(event.position.x));
                                cx.notify();
                            }
                        }),
                    )
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(move |view, event, window, cx| finish(view, event, window, cx)),
                    )
                    .on_mouse_up_out(
                        MouseButton::Left,
                        cx.listener(move |view, event, window, cx| finish(view, event, window, cx)),
                    )
                    .when_some(selected, |timeline, seconds| {
                        let chapter = state
                            .chapters
                            .iter()
                            .rev()
                            .find(|(start, _)| *start <= seconds);
                        let label = match chapter.filter(|(_, title)| !title.is_empty()) {
                            Some((_, title)) => format!("{} · {title}", time(seconds)),
                            None => time(seconds),
                        };
                        timeline
                            .child(
                                div()
                                    .absolute()
                                    .size(px(12.))
                                    .rounded_full()
                                    .top(px(4.))
                                    .left(
                                        px((width * played - 6.).clamp(0., (width - 12.).max(0.))),
                                    )
                                    .bg(rgb(accent)),
                            )
                            .child(
                                div()
                                    .absolute()
                                    .bottom(px(24.))
                                    .left(px((width * fraction(seconds) - 48.)
                                        .clamp(0., (width - 160.).max(0.))))
                                    .max_w(px(width.min(160.)))
                                    .truncate()
                                    .px_2()
                                    .py_1()
                                    .rounded(px(4.))
                                    .bg(rgba(0x171717f2))
                                    .text_size(px(12.))
                                    .child(label),
                            )
                    })
            })
    }
}

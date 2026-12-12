use gpui::{Context, Div, MouseButton, Stateful, Window, div, prelude::*, px, rgb, rgba};

use super::{KadrView, Player, PlayerAction, time, timecode};
use crate::Palette;

impl KadrView {
    pub(super) fn timeline(
        &self,
        player: &Player,
        left: f32,
        width: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let state = &player.state;
        let duration = state
            .duration
            .filter(|value| *value > 0.)
            .unwrap_or_default();
        let enabled = duration > 0.
            && player.menu.is_none()
            && state.seekable
            && !player.completed
            && !self.model.session_stopping;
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
        let mut boundaries = vec![0.];
        boundaries.extend(
            state
                .chapters
                .iter()
                .filter_map(|(start, _)| (*start > 0. && *start < duration).then_some(*start)),
        );
        boundaries.sort_by(f64::total_cmp);
        boundaries.dedup();
        boundaries.push(duration);
        let mut bar = div()
            .relative()
            .w_full()
            .h(px(if selected.is_some() && enabled {
                6.
            } else {
                4.
            }));
        for (index, times) in boundaries.windows(2).enumerate() {
            let [start, end] = [times[0], times[1]];
            let left = width * fraction(start);
            let right = if duration > 0. {
                width * fraction(end)
            } else {
                width
            };
            let span = right - left;
            let gap = (span * 0.2).min(1.25);
            let segment_left = if index > 0 { left + gap } else { left };
            let segment_right = if index + 2 < boundaries.len() {
                right - gap
            } else {
                right
            };
            let hovered =
                selected.is_some_and(|time| time >= start && (time < end || end == duration));
            let mut segment = div()
                .absolute()
                .h_full()
                .left(px(segment_left))
                .w(px((segment_right - segment_left).max(0.)))
                .rounded_full()
                .overflow_hidden()
                .bg(rgba(0xffffff46));
            for &(buffer_start, buffer_end) in &state.buffered {
                let from = (width * fraction(buffer_start)).max(segment_left);
                let to = (width * fraction(buffer_end)).min(segment_right);
                if to > from {
                    segment = segment.child(
                        div()
                            .absolute()
                            .h_full()
                            .left(px(from - segment_left))
                            .w(px(to - from))
                            .bg(rgba(0xffffff58)),
                    );
                }
            }
            segment = segment.child(
                div()
                    .absolute()
                    .h_full()
                    .w(px(
                        (width * played).clamp(segment_left, segment_right) - segment_left
                    ))
                    .bg(rgb(accent)),
            );
            bar = bar.child(segment.when(hovered, |segment| {
                segment.child(div().absolute().inset_0().bg(rgba(0xffffff24)))
            }));
        }
        div()
            .id("player-timeline")
            .relative()
            .h(px(28.))
            .flex()
            .items_center()
            .child(bar)
            .when(enabled, |timeline| {
                timeline
                    .occlude()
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
                            .filter(|(start, _)| *start <= seconds)
                            .max_by(|a, b| a.0.total_cmp(&b.0));
                        let label = match chapter.filter(|(_, title)| !title.is_empty()) {
                            Some((_, title)) => format!("{} · {title}", time(seconds)),
                            None => time(seconds),
                        };
                        timeline
                            .child(
                                div()
                                    .absolute()
                                    .size(px(14.))
                                    .rounded_full()
                                    .top(px(7.))
                                    .left(
                                        px((width * played - 7.).clamp(0., (width - 14.).max(0.))),
                                    )
                                    .bg(rgb(accent)),
                            )
                            .child(
                                timecode(window)
                                    .absolute()
                                    .bottom(px(32.))
                                    .left(px((width * fraction(seconds) - 48.)
                                        .clamp(0., (width - 160.).max(0.))))
                                    .max_w(px(width.min(160.)))
                                    .truncate()
                                    .px_2()
                                    .py_1()
                                    .rounded(px(4.))
                                    .bg(rgba(0x171717f2))
                                    .child(label),
                            )
                    })
            })
    }
}

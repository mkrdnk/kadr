use gpui::{
    App, ClickEvent, CursorStyle, Decorations, Div, IntoElement, MouseButton, ResizeEdge, Stateful,
    Window, div, prelude::*, px, rgb,
};

use crate::{Palette, icons::icon};

const TITLE_BAR_HEIGHT: f32 = 36.;

fn client_decorations(window: &Window) -> Option<gpui::Tiling> {
    match window.window_decorations() {
        Decorations::Client { tiling } if !window.is_fullscreen() => Some(tiling),
        _ => None,
    }
}

pub(crate) fn content_height(window: &Window) -> f32 {
    let height = f32::from(window.viewport_size().height);
    if client_decorations(window).is_some() {
        height - TITLE_BAR_HEIGHT
    } else {
        height
    }
}

pub(crate) fn frame(
    window: &Window,
    palette: Palette,
    title: &'static str,
    content: impl IntoElement,
    close: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    if !has_client_decorations(window) {
        return div().size_full().child(content);
    }

    resize_frame(
        window,
        div()
            .size_full()
            .relative()
            .pt(px(TITLE_BAR_HEIGHT))
            .child(content)
            .child(
                title_bar(window, palette, title, close)
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0(),
            ),
    )
}

pub(super) fn has_client_decorations(window: &Window) -> bool {
    client_decorations(window).is_some()
}

pub(super) fn resize_frame(window: &Window, frame: Div) -> Div {
    let Some(tiling) = client_decorations(window).filter(|_| !window.is_maximized()) else {
        return frame;
    };
    use ResizeEdge::*;

    frame
        .when(!tiling.top, |frame| frame.child(resize_handle(Top)))
        .when(!tiling.right, |frame| frame.child(resize_handle(Right)))
        .when(!tiling.bottom, |frame| frame.child(resize_handle(Bottom)))
        .when(!tiling.left, |frame| frame.child(resize_handle(Left)))
        .when(!tiling.top && !tiling.left, |frame| {
            frame.child(resize_handle(TopLeft))
        })
        .when(!tiling.top && !tiling.right, |frame| {
            frame.child(resize_handle(TopRight))
        })
        .when(!tiling.bottom && !tiling.left, |frame| {
            frame.child(resize_handle(BottomLeft))
        })
        .when(!tiling.bottom && !tiling.right, |frame| {
            frame.child(resize_handle(BottomRight))
        })
}

fn title_bar(
    window: &Window,
    palette: Palette,
    title: &'static str,
    close: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    let controls = window.window_controls();
    div()
        .h(px(TITLE_BAR_HEIGHT))
        .flex()
        .items_center()
        .gap_1()
        .pr(px(6.))
        .bg(rgb(palette.sidebar))
        .border_b_1()
        .border_color(rgb(palette.border))
        .child(
            div()
                .h_full()
                .flex_1()
                .flex()
                .items_center()
                .pl(px(12.))
                .text_size(px(13.))
                .text_color(rgb(if window.is_window_active() {
                    palette.text
                } else {
                    palette.muted
                }))
                .child(title)
                .on_mouse_down(MouseButton::Left, move |event, window, _| {
                    if controls.maximize && event.click_count == 2 {
                        window.zoom_window();
                    } else {
                        window.start_window_move();
                    }
                })
                .when(controls.window_menu, |drag_area| {
                    drag_area.on_mouse_down(MouseButton::Right, |event, window, _| {
                        window.show_window_menu(event.position);
                    })
                }),
        )
        .when(controls.minimize, |bar| {
            bar.child(
                button(palette, "window-minimize", "minimize", false).on_click(|_, window, _| {
                    window.minimize_window();
                }),
            )
        })
        .when(controls.maximize, |bar| {
            let glyph = if window.is_maximized() {
                "restore"
            } else {
                "maximize"
            };
            bar.child(
                button(palette, "window-maximize", glyph, false).on_click(|_, window, _| {
                    window.zoom_window();
                }),
            )
        })
        .child(button(palette, "window-close", "close", true).on_click(close))
}

fn button(palette: Palette, id: &'static str, glyph: &str, close: bool) -> Stateful<Div> {
    let (hover, active) = if close {
        (palette.close_hover, palette.close_active)
    } else {
        (palette.hover, palette.border)
    };
    div()
        .id(id)
        .w(px(32.))
        .h(px(26.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(4.))
        .cursor_pointer()
        .hover(move |style| style.bg(rgb(hover)))
        .active(move |style| style.bg(rgb(active)))
        .child(icon(glyph, 16., palette.text))
}

fn resize_handle(edge: ResizeEdge) -> Div {
    use CursorStyle::*;
    use ResizeEdge::*;

    let thickness = px(5.);
    let handle = div().absolute().occlude();
    let (handle, cursor) = match edge {
        Top => (
            handle.top_0().left(thickness).right(thickness).h(thickness),
            ResizeUpDown,
        ),
        Bottom => (
            handle
                .bottom_0()
                .left(thickness)
                .right(thickness)
                .h(thickness),
            ResizeUpDown,
        ),
        Left => (
            handle
                .left_0()
                .top(thickness)
                .bottom(thickness)
                .w(thickness),
            ResizeLeftRight,
        ),
        Right => (
            handle
                .right_0()
                .top(thickness)
                .bottom(thickness)
                .w(thickness),
            ResizeLeftRight,
        ),
        TopLeft => (
            handle.top_0().left_0().size(thickness),
            ResizeUpLeftDownRight,
        ),
        TopRight => (
            handle.top_0().right_0().size(thickness),
            ResizeUpRightDownLeft,
        ),
        BottomLeft => (
            handle.bottom_0().left_0().size(thickness),
            ResizeUpRightDownLeft,
        ),
        BottomRight => (
            handle.bottom_0().right_0().size(thickness),
            ResizeUpLeftDownRight,
        ),
    };
    handle
        .cursor(cursor)
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            cx.stop_propagation();
            window.start_window_resize(edge);
        })
}

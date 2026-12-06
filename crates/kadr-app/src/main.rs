mod desktop;
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[allow(
    dead_code,
    reason = "The desktop controller will use this in the integration task"
)]
mod desktop_downloads;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod offline_artwork;
mod posters;

use std::{
    cell::{Cell, RefCell},
    process::ExitCode,
    rc::Rc,
    sync::Arc,
};

use gpui::{
    App, AppContext, Application, Bounds, KeyBinding, Menu, MenuItem, TitlebarOptions,
    WindowBounds, WindowDecorations, WindowOptions, actions, px, size,
};
use kadr_ui::{KadrView, MAIN_WINDOW_TITLE, Quit, UiStatus};

actions!(kadr, [OpenSettings]);

fn desktop_window_options(cx: &App, title: &'static str) -> WindowOptions {
    WindowOptions {
        titlebar: Some(TitlebarOptions {
            title: Some(title.into()),
            ..Default::default()
        }),
        app_id: Some("dev.kadr.Kadr".into()),
        // Wayland compositors such as Mutter leave window decorations to the client.
        window_decorations: (cx.compositor_name() == "Wayland")
            .then_some(WindowDecorations::Client),
        ..Default::default()
    }
}

fn request_quit(desktop: &RefCell<Option<Rc<RefCell<desktop::Desktop>>>>, cx: &App) {
    if let Some(desktop) = desktop.borrow().clone() {
        desktop::request_quit(desktop, cx);
        return;
    }
    // Run outside platform callbacks: startup can lose an early quit, and X11 holds a borrow.
    cx.spawn(async |cx| cx.update(|cx| cx.quit()))
        .detach_and_log_err(cx);
}

#[cfg(target_os = "macos")]
fn sync_initial_backing_scale(window: &gpui::Window, cx: &App, smoke_ui: bool) {
    use objc2::rc::Retained;
    use objc2_app_kit::NSView;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return;
    };
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
        return;
    };
    // SAFETY: GPUI supplies its live NSView through this borrowed AppKit
    // handle. Retain the view for the next turn of the main event loop.
    let Some(view) = (unsafe { Retained::<NSView>::retain(handle.ns_view.cast().as_ptr()) }) else {
        return;
    };
    // AppKit can attach the view to a window before that window has a screen.
    // GPUI uses a fallback scale until screen assignment is complete.
    if view.window().and_then(|window| window.screen()).is_none() {
        window.on_next_frame(move |window, cx| sync_initial_backing_scale(window, cx, smoke_ui));
        return;
    }
    // The native resize callback re-enters GPUI, so invoke it outside the
    // window update. Redraw at the new scale before reporting a smoke frame.
    window
        .spawn(cx, async move |cx| {
            view.viewDidChangeBackingProperties();
            cx.update(|window, _| {
                window.refresh();
                if smoke_ui {
                    window.on_next_frame(|window, _| {
                        window.on_next_frame(|_, _| eprintln!("kadr-ui-smoke: frame"));
                    });
                }
            })
        })
        .detach_and_log_err(cx);
}

fn main() -> ExitCode {
    // An unattended platform smoke still creates the real window/renderer.
    // It never opens a source or sends a catalogue query.
    let smoke_ui = std::env::args_os().any(|argument| argument == "--smoke-ui");
    let exit_code = Rc::new(Cell::new(ExitCode::SUCCESS));
    let startup_exit_code = Rc::clone(&exit_code);
    let desktop = Rc::new(RefCell::new(None::<Rc<RefCell<desktop::Desktop>>>));
    let running_desktop = desktop.clone();

    let poster_policy = posters::PosterPolicy::default();
    let application = Application::new().with_assets(kadr_ui::IconAssets);
    let posters = posters::Posters::new(poster_policy.clone())
        .ok()
        .map(Arc::new);
    let application = match &posters {
        Some(client) => application.with_http_client(client.clone()),
        None => application,
    };
    application.run(move |cx: &mut App| {
        if let Some(client) = posters {
            cx.set_global(posters::SharedPosters(client));
        }
        let quit_desktop = running_desktop.clone();
        cx.on_action(move |_: &Quit, cx| request_quit(&quit_desktop, cx));
        let settings_desktop = running_desktop.clone();
        cx.on_action(move |_: &OpenSettings, cx| {
            if let Some(desktop) = settings_desktop.borrow().as_ref() {
                desktop::open_settings(desktop, cx);
            }
        });
        cx.bind_keys([
            KeyBinding::new("ctrl-q", Quit, None),
            KeyBinding::new("cmd-q", Quit, None),
            KeyBinding::new("ctrl-,", OpenSettings, None),
            KeyBinding::new("cmd-,", OpenSettings, None),
        ]);
        cx.set_menus(vec![Menu {
            name: "kadr".into(),
            items: vec![
                MenuItem::action("Настройки…", OpenSettings),
                MenuItem::action("Выйти из kadr", Quit),
            ],
        }]);
        let quit_desktop = running_desktop.clone();
        cx.on_window_closed(move |cx| {
            if cx.windows().is_empty() {
                request_quit(&quit_desktop, cx);
            }
        })
        .detach();

        let bounds = Bounds::centered(None, size(px(1180.0), px(760.0)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(760.0), px(560.0))),
            ..desktop_window_options(cx, MAIN_WINDOW_TITLE)
        };

        if let Err(error) = cx.open_window(options, |window, cx| {
            window.set_window_title(MAIN_WINDOW_TITLE);
            let quit_desktop = running_desktop.clone();
            window.on_window_should_close(cx, move |_, cx| {
                request_quit(&quit_desktop, cx);
                false
            });
            #[cfg(target_os = "macos")]
            window
                .on_next_frame(move |window, cx| sync_initial_backing_scale(window, cx, smoke_ui));
            let view = cx.new(|_| KadrView::new());
            match desktop::attach(
                &view,
                window.window_handle(),
                poster_policy.clone(),
                smoke_ui,
                cx,
            ) {
                Ok(desktop) => *running_desktop.borrow_mut() = Some(desktop),
                Err(_) => view.update(cx, |view, cx| {
                    view.set_status(
                        UiStatus::error("Не удалось запустить фоновый поток приложения."),
                        cx,
                    );
                }),
            }
            if smoke_ui {
                #[cfg(not(target_os = "macos"))]
                window.on_next_frame(|_, _| eprintln!("kadr-ui-smoke: frame"));
                let timer = cx
                    .background_executor()
                    .timer(std::time::Duration::from_secs(5));
                let quit_desktop = running_desktop.clone();
                cx.spawn(async move |cx| {
                    timer.await;
                    let _ = cx.update(|cx| request_quit(&quit_desktop, cx));
                })
                .detach();
            }
            view
        }) {
            eprintln!("Не удалось открыть окно kadr: {error:#}");
            startup_exit_code.set(ExitCode::FAILURE);
            request_quit(&running_desktop, cx);
            return;
        }

        cx.activate(true);
    });

    // GPUI allows only 100ms for quit observers; reap players and flush SQLite
    // after the event loop, without blocking render or abandoning owned children.
    if let Some(desktop) = desktop.borrow_mut().take()
        && !desktop.borrow_mut().join()
    {
        eprintln!("Фоновый поток kadr завершился с ошибкой.");
        exit_code.set(ExitCode::FAILURE);
    }
    exit_code.get()
}

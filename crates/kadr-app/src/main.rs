#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod desktop;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod desktop_downloads;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod offline_artwork;
mod posters;
mod updates;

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
use kadr_engine::{WindowSize, usage_policy};
use kadr_ui::{
    KadrView, Language, MAIN_WINDOW_TITLE, Quit, UiStatus, localized_format,
    usage_policy::{AgreeToUsagePolicy, UsagePolicyView, usage_policy_title},
};

actions!(kadr, [OpenSettings]);

struct AppLanguage(Language);

impl gpui::Global for AppLanguage {}

fn interface_language(cx: &App) -> Language {
    cx.try_global::<AppLanguage>()
        .map_or_else(Language::default, |language| language.0)
}

fn set_interface_language(language: Language, cx: &mut App) {
    if cx
        .try_global::<AppLanguage>()
        .is_some_and(|current| current.0 == language)
    {
        return;
    }
    cx.set_global(AppLanguage(language));
    cx.set_menus(vec![Menu {
        name: "kadr".into(),
        items: vec![
            MenuItem::action(language.text("Настройки…", "Settings…"), OpenSettings),
            MenuItem::action(language.text("Выйти из kadr", "Quit kadr"), Quit),
        ],
    }]);
}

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

type RunningDesktop = Rc<RefCell<Option<Rc<RefCell<desktop::Desktop>>>>>;

fn request_quit(desktop: &RunningDesktop, cx: &App) {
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
    let policy_accepted = usage_policy::has_accepted().unwrap_or(false);
    let language = kadr_engine::startup_interface_language().unwrap_or_default();
    let main_window_size = kadr_engine::startup_main_window_size();
    let exit_code = Rc::new(Cell::new(ExitCode::SUCCESS));
    let startup_exit_code = Rc::clone(&exit_code);
    let desktop = RunningDesktop::default();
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
        set_interface_language(language, cx);
        let quit_desktop = running_desktop.clone();
        cx.on_window_closed(move |cx| {
            if cx.windows().is_empty() {
                request_quit(&quit_desktop, cx);
            }
        })
        .detach();

        let startup = Startup {
            desktop: running_desktop,
            exit_code: startup_exit_code,
            poster_policy,
            main_window_size,
            smoke_ui,
        };
        if policy_accepted {
            startup.open_main(cx);
        } else {
            startup.open_policy(cx);
        }
    });

    // GPUI allows only 100ms for quit observers; reap players and flush SQLite
    // after the event loop, without blocking render or abandoning owned children.
    if let Some(desktop) = desktop.borrow_mut().take()
        && !desktop.borrow_mut().join()
    {
        eprintln!(
            "{}",
            language.text(
                "Фоновый поток kadr завершился с ошибкой.",
                "The kadr background worker failed."
            )
        );
        exit_code.set(ExitCode::FAILURE);
    }
    exit_code.get()
}

#[derive(Clone)]
struct Startup {
    desktop: RunningDesktop,
    exit_code: Rc<Cell<ExitCode>>,
    poster_policy: posters::PosterPolicy,
    main_window_size: Option<WindowSize>,
    smoke_ui: bool,
}

impl Startup {
    fn open_policy(self, cx: &mut App) {
        let language = interface_language(cx);
        let title = usage_policy_title(language);
        let bounds = Bounds::centered(None, size(px(550.), px(480.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(bounds.size),
            is_resizable: false,
            ..desktop_window_options(cx, title)
        };
        if let Err(error) = cx.open_window(options, |window, cx| {
            window.set_window_title(title);
            let desktop = self.desktop.clone();
            window.on_window_should_close(cx, move |_, cx| {
                request_quit(&desktop, cx);
                false
            });
            if self.smoke_ui {
                window.on_next_frame(|_, _| eprintln!("kadr-ui-smoke: policy-frame"));
            }
            let handle = window.window_handle();
            let view = cx.new(|cx| UsagePolicyView::new(language, window, cx));
            let startup = self.clone();
            cx.subscribe(&view, move |view, _: &AgreeToUsagePolicy, cx| {
                let view = view.downgrade();
                let startup = startup.clone();
                let write = cx
                    .background_executor()
                    .spawn(async { usage_policy::accept() });
                cx.spawn(async move |cx| {
                    let result = write.await;
                    let _ = cx.update(|cx| {
                        if result.is_err() {
                            if startup.smoke_ui {
                                eprintln!("kadr-ui-smoke: policy-write-error");
                            }
                            let _ = view.update(cx, UsagePolicyView::show_write_error);
                        } else if handle.update(cx, |_, _, _| ()).is_ok() {
                            // Open the main window first so the last-window quit
                            // observer does not fire during the transition.
                            startup.open_main(cx);
                            let _ = handle.update(cx, |_, window, _| window.remove_window());
                        }
                    });
                })
                .detach();
            })
            .detach();
            view
        }) {
            self.startup_error(error, cx);
        } else {
            cx.activate(true);
        }
    }

    fn open_main(&self, cx: &mut App) {
        let language = interface_language(cx);
        let smoke_ui = self.smoke_ui;
        let running_desktop = &self.desktop;
        let min_size = size(px(760.0), px(560.0));
        let initial_size = self.main_window_size.map_or_else(
            || size(px(1180.0), px(760.0)),
            |saved| {
                let mut saved = size(
                    px(saved.width).max(min_size.width),
                    px(saved.height).max(min_size.height),
                );
                if let Some(display) = cx.primary_display() {
                    let display_size = display.bounds().size;
                    saved.width = saved.width.min(display_size.width.max(min_size.width));
                    saved.height = saved.height.min(display_size.height.max(min_size.height));
                }
                saved
            },
        );
        let bounds = Bounds::centered(None, initial_size, cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(min_size),
            ..desktop_window_options(cx, MAIN_WINDOW_TITLE)
        };

        match cx.open_window(options, |window, cx| {
            window.set_window_title(MAIN_WINDOW_TITLE);
            let quit_desktop = running_desktop.clone();
            window.on_window_should_close(cx, move |_, cx| {
                request_quit(&quit_desktop, cx);
                false
            });
            #[cfg(target_os = "macos")]
            window
                .on_next_frame(move |window, cx| sync_initial_backing_scale(window, cx, smoke_ui));
            let view = cx.new(|_| KadrView::with_language(language));
            match desktop::attach(&view, window, self.poster_policy.clone(), smoke_ui, cx) {
                Ok(desktop) => *running_desktop.borrow_mut() = Some(desktop),
                Err(_) => view.update(cx, |view, cx| {
                    view.set_status(
                        UiStatus::error(kadr_ui::UiText::localized(
                            "Не удалось запустить фоновый поток приложения.",
                            "Couldn’t start the background worker.",
                        )),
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
            Ok(window) => {
                cx.activate(true);
                if !smoke_ui {
                    let _ = window.update(cx, |_, _, cx| updates::check(cx.weak_entity(), cx));
                }
            }
            Err(error) => self.startup_error(error, cx),
        }
    }

    fn startup_error(&self, error: impl std::fmt::Display, cx: &App) {
        eprintln!(
            "{}",
            localized_format!(
                interface_language(cx),
                "Не удалось открыть окно kadr: {error:#}",
                "Couldn’t open the kadr window: {error:#}"
            )
        );
        self.exit_code.set(ExitCode::FAILURE);
        request_quit(&self.desktop, cx);
    }
}

//! Sidebar presentation. The parent owns collapse state and source dialogs.

use std::time::Duration;

use gpui::{
    Animation, AnimationExt, Context, Div, Render, SharedString, Stateful, Window, bounce, div,
    linear, prelude::*, px, relative, rgb,
};

use super::{Command, KadrView, Palette, Section, UiEvent, icon};
use crate::{
    downloads::ActiveDownloadProgress,
    icons::sidebar_brand,
    screens::{progress_track, progress_track_background},
};

impl KadrView {
    // A keyboard shortcut can cover a hovered control without a mouse move.
    // Remove its tooltip builder so GPUI also drops the cached tooltip.
    pub(super) fn page_tooltip(
        &self,
        button: Stateful<Div>,
        label: impl Into<SharedString>,
    ) -> Stateful<Div> {
        if self.modal_active() {
            button
        } else {
            with_tooltip(button, label)
        }
    }

    pub(super) fn navigation(
        &self,
        width: f32,
        collapsed: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let palette = self.palette;
        let page = self.page();
        let catalog_enabled = self.catalog_enabled();
        let searching = page == Section::Search || self.search.quick_open;
        let search_color = if searching {
            palette.accent
        } else {
            palette.muted
        };
        div()
            // GPUI caches tooltip views under their element IDs.
            .id(self.language().text("sidebar-ru", "sidebar-en"))
            .flex()
            .flex_col()
            .flex_shrink_0()
            .overflow_y_scroll()
            .w(px(sidebar_width(width, collapsed)))
            .px(px(if collapsed { 8. } else { 12. }))
            .pt(px(16.))
            .pb(px(12.))
            .bg(rgb(palette.sidebar))
            .child(self.navigation_header(collapsed, sidebar_is_automatic(width), cx))
            .when(catalog_enabled, |sidebar| {
                sidebar.child(
                    self.page_tooltip(
                        self.action("open-search", Command::OpenSearch, true, cx)
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .flex_shrink_0()
                            .h(px(36.))
                            .px(px(if collapsed { 0. } else { 8. }))
                            .mb(px(14.))
                            .bg(rgb(if searching {
                                palette.selected
                            } else {
                                palette.elevated
                            }))
                            .text_color(rgb(search_color))
                            .text_size(px(12.))
                            .when(collapsed, |item| item.justify_center())
                            .child(icon("search", 17., search_color))
                            .when(!collapsed, |item| {
                                item.child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .child(self.language().text("Поиск", "Search")),
                                )
                                .child(
                                    div()
                                        .text_size(px(10.))
                                        .text_color(rgb(palette.muted))
                                        .child(shortcut("K")),
                                )
                            })
                            .hover(move |item| {
                                item.bg(rgb(if searching {
                                    palette.selected_hover
                                } else {
                                    palette.hover
                                }))
                            }),
                        crate::localized_format!(
                            self.language(),
                            "Поиск · {}",
                            "Search · {}",
                            shortcut("K")
                        ),
                    ),
                )
            })
            .children(
                [Section::Home, Section::Movies, Section::Shows]
                    .into_iter()
                    .filter(|&section| section == Section::Home || catalog_enabled)
                    .map(|section| self.navigation_item(section, page == section, collapsed, cx)),
            )
            .child(
                div()
                    .mt(px(if collapsed { 14. } else { 22. }))
                    .mb(px(7.))
                    .when(!collapsed, |label| {
                        label
                            .px_2()
                            .text_size(px(10.))
                            .text_color(rgb(palette.muted))
                            .child(self.language().text("БИБЛИОТЕКА", "LIBRARY"))
                    }),
            )
            .children(
                [Section::Library, Section::Watchlist, Section::History]
                    .into_iter()
                    .filter(|&section| section != Section::Watchlist || self.model.trakt_connected)
                    .map(|section| self.navigation_item(section, page == section, collapsed, cx)),
            )
            .child(self.navigation_item(
                Section::Transfers,
                page == Section::Transfers,
                collapsed,
                cx,
            ))
            .when_some(
                self.model
                    .downloads
                    .as_ref()
                    .and_then(crate::DownloadsView::active_progress),
                |sidebar, progress| {
                    sidebar.child(
                        div()
                            .px(px(if collapsed { 5. } else { 8. }))
                            .pt(px(3.))
                            .child(download_progress(palette, progress)),
                    )
                },
            )
            .child(div().flex_1().min_h(px(20.)))
            .child(
                self.page_tooltip(
                    self.action("open-source", Command::OpenSource, true, cx)
                        .flex()
                        .items_center()
                        .gap(px(9.))
                        .flex_shrink_0()
                        .h(px(36.))
                        .my(px(1.))
                        .px(px(if collapsed { 0. } else { 8. }))
                        .text_size(px(12.))
                        .text_color(rgb(palette.muted))
                        .when(collapsed, |item| item.justify_center())
                        .child(icon("link", 17., palette.muted))
                        .when(!collapsed, |item| {
                            item.child(
                                div().flex_1().min_w_0().truncate().child(
                                    self.language().text("Открыть источник…", "Open Source…"),
                                ),
                            )
                        })
                        .hover(move |item| {
                            item.bg(rgb(palette.hover)).text_color(rgb(palette.text))
                        }),
                    crate::localized_format!(
                        self.language(),
                        "Открыть источник… · {}",
                        "Open Source… · {}",
                        shortcut("O")
                    ),
                ),
            )
            .child(self.page_tooltip(
                self.navigation_button(
                    self.action(
                        "nav-settings",
                        Command::Emit(UiEvent::OpenSettings(None)),
                        true,
                        cx,
                    ),
                    self.language().text("Настройки", "Settings"),
                    "settings",
                    false,
                    collapsed,
                ),
                crate::localized_format!(
                    self.language(),
                    "Настройки · {}",
                    "Settings · {}",
                    shortcut(",")
                ),
            ))
    }

    fn navigation_header(&self, collapsed: bool, automatic: bool, cx: &mut Context<Self>) -> Div {
        let palette = self.palette;
        let stack_controls = collapsed && !automatic;
        div()
            .flex()
            .items_center()
            .justify_between()
            .when(automatic, |header| header.justify_center())
            .when(stack_controls, |header| header.flex_col())
            .flex_shrink_0()
            .h(px(if stack_controls { 54. } else { 38. }))
            .mb(px(if stack_controls { 0. } else { 16. }))
            .child(
                self.page_tooltip(
                    self.action("brand", Command::Navigate(Section::Home), true, cx)
                        .flex()
                        .items_center()
                        .justify_center()
                        .flex_shrink_0()
                        .h(px(if stack_controls { 24. } else { 34. }))
                        .when(collapsed, |button| button.w(px(44.)).overflow_hidden())
                        .when(!collapsed, |button| button.px(px(3.)))
                        .child(sidebar_brand(collapsed, palette)),
                    Section::Home.title(self.language()),
                ),
            )
            .when(!automatic, |header| {
                header.child(
                    self.page_tooltip(
                        self.action("toggle-sidebar", Command::ToggleSidebar, true, cx)
                            .flex()
                            .items_center()
                            .justify_center()
                            .w(px(34.))
                            .h(px(if stack_controls { 28. } else { 34. }))
                            .flex_shrink_0()
                            .hover(move |style| style.bg(rgb(palette.hover)))
                            .child(icon("panel-left", 18., palette.muted)),
                        if collapsed {
                            self.language()
                                .text("Развернуть боковую панель", "Expand sidebar")
                        } else {
                            self.language()
                                .text("Свернуть боковую панель", "Collapse sidebar")
                        },
                    ),
                )
            })
    }

    fn navigation_item(
        &self,
        section: Section,
        selected: bool,
        collapsed: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        self.page_tooltip(
            self.navigation_button(
                self.action(section.id(), Command::Navigate(section), true, cx),
                section.title(self.language()),
                navigation_icon(section),
                selected,
                collapsed,
            ),
            section.title(self.language()),
        )
    }

    fn navigation_button(
        &self,
        button: Stateful<Div>,
        label: &'static str,
        symbol: &'static str,
        selected: bool,
        collapsed: bool,
    ) -> Stateful<Div> {
        let palette = self.palette;
        let fg = if selected {
            palette.accent
        } else {
            palette.muted
        };
        button
            .flex()
            .items_center()
            .gap(px(9.))
            .flex_shrink_0()
            .h(px(36.))
            .my(px(1.))
            .px(px(if collapsed { 0. } else { 8. }))
            .text_size(px(12.))
            .text_color(rgb(fg))
            .when(collapsed, |item| item.justify_center())
            .when(selected, |item| item.bg(rgb(palette.selected)))
            .hover(move |item| {
                item.bg(rgb(if selected {
                    palette.selected_hover
                } else {
                    palette.hover
                }))
                .text_color(rgb(if selected {
                    palette.accent
                } else {
                    palette.text
                }))
            })
            .child(icon(symbol, 17., fg))
            .when(!collapsed, |item| {
                item.child(div().flex_1().min_w_0().truncate().child(label))
            })
    }
}

fn download_progress(palette: Palette, progress: ActiveDownloadProgress) -> Div {
    match progress {
        ActiveDownloadProgress::Determinate(fraction) => progress_track(palette, fraction),
        ActiveDownloadProgress::Indeterminate => {
            progress_track_background(palette).relative().child(
                div()
                    .absolute()
                    .h_full()
                    .w(relative(0.25))
                    .bg(rgb(palette.accent))
                    .with_animation(
                        "sidebar-download-activity",
                        Animation::new(Duration::from_secs(2))
                            .with_easing(bounce(linear))
                            .repeat(),
                        |bar, phase| bar.left(relative(phase * 0.75)),
                    ),
            )
        }
    }
}

pub(super) fn sidebar_is_automatic(width: f32) -> bool {
    width < 600.
}

pub(super) fn sidebar_width(width: f32, collapsed: bool) -> f32 {
    if collapsed {
        60.
    } else if width <= 900. {
        174.
    } else if width <= 1120. {
        190.
    } else {
        220.
    }
}

fn navigation_icon(section: Section) -> &'static str {
    match section {
        Section::Home => "home",
        Section::Movies => "film",
        Section::Shows => "tv",
        Section::Search => "search",
        Section::Library => "bookmark",
        Section::Watchlist => "watchlist",
        Section::History => "clock",
        Section::Transfers => "download",
        Section::Sources => "link",
    }
}

pub(super) fn shortcut(key: &str) -> String {
    format!(
        "{} {key}",
        if cfg!(target_os = "macos") {
            "⌘"
        } else {
            "Ctrl"
        }
    )
}

pub(super) fn with_tooltip(button: Stateful<Div>, label: impl Into<SharedString>) -> Stateful<Div> {
    let label = label.into();
    button.tooltip(move |_, cx| cx.new(|_| NavigationTooltip(label.clone())).into())
}

struct NavigationTooltip(SharedString);

impl Render for NavigationTooltip {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::for_window(window, cx);
        div()
            .px_3()
            .py_2()
            .rounded(px(5.))
            .border_1()
            .border_color(rgb(palette.border))
            .bg(rgb(palette.elevated))
            .max_w(px(320.))
            .shadow_md()
            .text_size(px(12.))
            .text_color(rgb(palette.text))
            .child(self.0.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::AssetSource;

    #[test]
    fn sidebar_collapses_automatically_below_600() {
        assert!(sidebar_is_automatic(599.));
        assert!(!sidebar_is_automatic(600.));
    }

    #[test]
    fn collapsed_width_is_independent_of_window_width() {
        for width in [480., 760., 900., 1120., 1600.] {
            assert_eq!(sidebar_width(width, true), 60.);
        }
    }

    #[test]
    fn expanded_sidebar_stays_available_at_compact_window_sizes() {
        for (width, expected) in [
            (760., 174.),
            (900., 174.),
            (901., 190.),
            (1120., 190.),
            (1121., 220.),
        ] {
            assert_eq!(sidebar_width(width, false), expected);
        }
    }

    #[test]
    fn every_navigation_glyph_is_embedded() {
        let assets = super::super::icons::IconAssets;
        for section in Section::ALL {
            let path = format!("kadr/{}.svg", navigation_icon(section));
            assert!(assets.load(&path).unwrap().is_some(), "{path}");
        }
        assert!(assets.load("kadr/panel-left.svg").unwrap().is_some());
    }
}

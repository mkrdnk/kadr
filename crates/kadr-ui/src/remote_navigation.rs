//! Window-aware navigation for paired controllers. The desktop adapter maps
//! transport commands and snapshots to these types on the GPUI thread.

use std::rc::Rc;

use gpui::{App, Element, Entity, Focusable, KeyBinding, SharedString};

use super::{
    input::TextInput,
    spatial::{self, Direction},
    *,
};

/// Navigation and form input handled by `KadrView`. Player transport commands
/// have their own route to the desktop playback controller.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteNavigationCommand {
    Navigate(Direction),
    Select,
    Back,
    Home,
    Search,
    InputText {
        input_id: Option<String>,
        text: String,
    },
    SubmitText {
        input_id: Option<String>,
    },
}

/// The navigation portion of the remote view state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteNavigationSnapshot {
    pub screen: &'static str,
    pub screen_label: String,
    pub active_title: Option<String>,
    pub actions: Vec<&'static str>,
    pub text_input: Option<RemoteTextInput>,
}

/// An allowlisted display field. `InputText` replaces its entire value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteTextInput {
    pub id: &'static str,
    pub label: String,
    pub text: String,
}

#[derive(Clone, Copy)]
pub(super) enum RemoteField {
    QuickSearch,
    PageSearch,
    HomeSearch,
    Season,
    Episode,
}

impl RemoteField {
    fn id(self) -> &'static str {
        match self {
            Self::QuickSearch => "quick_search",
            Self::PageSearch => "search",
            Self::HomeSearch => "home_search",
            Self::Season => "season",
            Self::Episode => "episode",
        }
    }

    fn accepts_id(self, id: Option<&str>) -> bool {
        match id {
            Some(id) => id == self.id(),
            None => matches!(self, Self::QuickSearch | Self::PageSearch),
        }
    }

    fn label(self, language: Language) -> &'static str {
        match self {
            Self::Season => language.text("Сезон (0 — спецвыпуски)", "Season (0 for specials)"),
            Self::Episode => language.text("Номер эпизода", "Episode number"),
            _ => language.text("Поиск по названию", "Search by title"),
        }
    }

    fn numeric(self) -> bool {
        matches!(self, Self::Season | Self::Episode)
    }

    fn submit(self) -> Command {
        match self {
            Self::QuickSearch | Self::PageSearch => Command::Search,
            Self::HomeSearch => Command::HomeSearch,
            Self::Season | Self::Episode => Command::AssignEpisode,
        }
    }
}

pub(super) type ViewActivation = Rc<dyn Fn(&mut KadrView, &mut Window, &mut Context<KadrView>)>;

pub(crate) const CATALOG_FILTER: &str = "catalog-filter";
pub(crate) const DETAIL_ACTIONS: &str = "detail-actions";
pub(crate) const DETAIL_SEASONS: &str = "detail-seasons";
pub(crate) const PLAYBACK_DROPDOWN: &str = "playback-dropdown";

pub(super) fn bind_spatial_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("alt-up", spatial::MoveUp, Some("KadrSpatial")),
        KeyBinding::new("alt-down", spatial::MoveDown, Some("KadrSpatial")),
        KeyBinding::new("alt-left", spatial::MoveLeft, Some("KadrSpatial")),
        KeyBinding::new("alt-right", spatial::MoveRight, Some("KadrSpatial")),
        KeyBinding::new("alt-enter", spatial::Select, Some("KadrSpatial")),
    ]);
}

impl KadrView {
    /// Call inside `WindowHandle::update`, with the window that renders this view.
    /// Returns whether the command was handled. Poll or observe the view for
    /// resulting state changes, including asynchronous search and playback.
    pub fn dispatch_remote_navigation(
        &mut self,
        command: RemoteNavigationCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.spatial.set_scope(self.spatial_scope());
        let handled = match command {
            RemoteNavigationCommand::Navigate(direction) => {
                self.move_spatial(direction, true, window, cx)
            }
            RemoteNavigationCommand::Select => self.select_spatial(true, window, cx),
            RemoteNavigationCommand::Back => self.navigation_back(window, cx),
            RemoteNavigationCommand::Home if self.remote_can_home() => {
                self.return_player_to_shell(window, cx);
                self.run_command(&Command::Navigate(Section::Home), cx);
                true
            }
            RemoteNavigationCommand::Search if self.remote_can_search() => {
                self.search_shortcut(cx);
                true
            }
            RemoteNavigationCommand::InputText { input_id, text } => {
                self.replace_remote_text(input_id.as_deref(), text, window, cx)
            }
            RemoteNavigationCommand::SubmitText { input_id } => {
                if let Some((field, _)) = self.remote_input(window, cx)
                    && field.accepts_id(input_id.as_deref())
                {
                    self.run_command(&field.submit(), cx);
                    true
                } else {
                    false
                }
            }
            _ => false,
        };
        self.spatial.set_scope(self.spatial_scope());
        handled
    }

    /// Snapshot built entirely from the view's active surface and allowlisted
    /// input. Screen IDs and action names are stable across languages.
    pub fn remote_navigation_snapshot(
        &self,
        window: &Window,
        cx: &App,
    ) -> RemoteNavigationSnapshot {
        let language = self.language();
        let detail = self.detail_open || self.detail_preview.is_some();
        let (screen, screen_label) = if self.player_expanded() {
            ("player", language.text("Плеер", "Player"))
        } else if self.playback_picker.is_some() {
            (
                "playback_choice",
                language.text("Выбор плеера", "Choose player"),
            )
        } else if self.download_dialog.is_some() {
            (
                "download_sources",
                language.text("Источники загрузки", "Download sources"),
            )
        } else if self.download_removal.is_some() {
            (
                "download_removal",
                language.text("Удаление загрузки", "Remove download"),
            )
        } else if self.search.quick_open {
            ("quick_search", language.text("Поиск", "Search"))
        } else if self.modal_from.is_some() {
            ("sources", Section::Sources.title(language))
        } else if detail {
            ("details", language.text("Подробности", "Details"))
        } else {
            let page = self.page();
            (
                page.id().strip_prefix("nav-").unwrap_or(page.id()),
                page.title(language),
            )
        };
        let text_input = self.remote_input(window, cx).map(|(field, input)| {
            let mut text = input.read(cx).value();
            if field.numeric() {
                text = text.trim();
                if !text.bytes().all(|byte| byte.is_ascii_digit()) {
                    text = "";
                }
            }
            RemoteTextInput {
                id: field.id(),
                label: field.label(language).into(),
                text: text.into(),
            }
        });
        use crate::player::remote::display_metadata;
        let active_title = self
            .expanded_player_title()
            .and_then(display_metadata)
            .map(str::to_owned)
            .or_else(|| {
                if detail && !self.player_expanded() {
                    self.detail_preview
                        .as_ref()
                        .filter(|preview| !preview.id.starts_with("source:"))
                        .and_then(|preview| display_metadata(&preview.title).map(str::to_owned))
                        .or_else(|| {
                            self.model
                                .media
                                .as_ref()
                                .filter(|media| !media.id.starts_with("source:"))
                                .and_then(|media| display_metadata(&media.title).map(str::to_owned))
                        })
                } else {
                    None
                }
            });
        let mut actions = vec!["navigate", "select"];
        if self.remote_can_back() {
            actions.push("back");
        }
        if self.remote_can_home() {
            actions.push("home");
        }
        if self.remote_can_search() {
            actions.push("search");
        }
        if text_input.is_some() {
            actions.extend(["input_text", "submit_text"]);
        }
        RemoteNavigationSnapshot {
            screen,
            screen_label: screen_label.into(),
            active_title,
            actions,
            text_input,
        }
    }

    fn remote_input(&self, window: &Window, cx: &App) -> Option<(RemoteField, &Entity<TextInput>)> {
        if self.player_expanded() || self.model.preparing {
            return None;
        }
        let inputs = self.inputs.as_ref()?;
        let focused_and_visible = |input: &Entity<TextInput>| {
            let handle = input.read(cx).focus_handle(cx);
            handle.is_focused(window) && self.spatial.is_visible(&handle)
        };
        if self.modal_active() {
            if self.overlay_spatial_scope() == "quick-search" && self.catalog_enabled() {
                return Some((RemoteField::QuickSearch, &inputs.quick_search));
            }
            if self.overlay_spatial_scope() == "sources-dialog"
                && !self.player_dropdown_open()
                && self.model.selected_file.is_some()
                && !self.model.files.is_empty()
            {
                return [
                    (RemoteField::Season, &inputs.season),
                    (RemoteField::Episode, &inputs.episode),
                ]
                .into_iter()
                .find(|(_, input)| focused_and_visible(input));
            }
        } else if self.catalog_enabled() && !self.detail_open && self.detail_preview.is_none() {
            if self.page() == Section::Search {
                return Some((RemoteField::PageSearch, &inputs.page_search));
            }
            if self.page() == Section::Home && focused_and_visible(&inputs.home_search) {
                return Some((RemoteField::HomeSearch, &inputs.home_search));
            }
        }
        None
    }

    fn replace_remote_text(
        &mut self,
        input_id: Option<&str>,
        text: String,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((field, input)) = self.remote_input(window, cx) else {
            return false;
        };
        if !field.accepts_id(input_id)
            || text.len() > 2048
            || text.chars().any(|character| {
                character.is_control() || matches!(character, '\u{2028}' | '\u{2029}')
            })
            || field.numeric()
                && (text.len() > 5 || !text.bytes().all(|byte| byte.is_ascii_digit()))
        {
            return false;
        }
        if input.read(cx).value() != text {
            input
                .clone()
                .update(cx, |input, cx| input.set_value(text.clone(), cx));
            self.update_remote_search_query(field, text, cx);
        }
        true
    }

    fn remote_can_home(&self) -> bool {
        !self.modal_active() && !self.model.preparing && self.player_menu_scope().is_none()
    }

    fn remote_can_search(&self) -> bool {
        self.remote_can_home() && !self.player_expanded() && self.catalog_enabled()
    }

    fn remote_can_back(&self) -> bool {
        self.player_expanded()
            || self.player_menu_scope().is_some()
            || self.popup.is_some()
            || self.modal_active()
            || self.model.preparing
            || self.detail_open
            || self.detail_preview.is_some()
            || self.recommendations_expanded
            || self.page() != Section::Home
    }

    pub(super) fn navigation_back(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.player_expanded() {
            return self.back_from_player(window, cx);
        }
        if self.dismiss_player_dropdown(cx) {
            return true;
        }
        if self.modal_active() {
            self.run_command(&Command::CloseOverlay, cx);
        } else if self.popup.is_some() {
            self.run_command(&Command::Popup(None), cx);
        } else if self.detail.actions_open {
            self.run_command(&Command::ToggleDetailActions, cx);
        } else if self.detail_open && self.detail.season_menu {
            self.run_command(&Command::ToggleDetailSeasons, cx);
        } else if let Some(kind) = self.catalog_filter_open() {
            self.run_command(
                &Command::Catalog(kind, catalog_page::CatalogAction::CloseFilters),
                cx,
            );
        } else if self.model.preparing {
            self.run_command(&Command::Emit(UiEvent::Stop), cx);
        } else if self.detail_open || self.detail_preview.is_some() {
            self.run_command(&Command::BackToResults, cx);
        } else if self.recommendations_expanded {
            self.run_command(&Command::ToggleRecommendations, cx);
        } else if self.page() != Section::Home {
            self.run_command(&Command::Navigate(Section::Home), cx);
        } else {
            return false;
        }
        true
    }

    pub(super) fn spatial_base(&self) -> &'static str {
        if self.player_expanded() {
            "player"
        } else if self.detail_open || self.detail_preview.is_some() {
            "details"
        } else {
            self.page().id()
        }
    }

    pub(super) fn overlay_spatial_scope(&self) -> &'static str {
        if self.card_dialog_open() {
            "card-options"
        } else if self.playback_picker.is_some() {
            "playback-choice"
        } else if self.download_dialog.is_some() {
            "download-sources"
        } else if self.download_removal.is_some() {
            "download-removal"
        } else if self.search.quick_open {
            "quick-search"
        } else {
            "sources-dialog"
        }
    }

    pub(super) fn spatial_scope(&self) -> SharedString {
        if let Some(menu) = self.player_menu_scope() {
            return menu;
        }
        let scope = if self.player_expanded() {
            self.spatial_base()
        } else if self.modal_active() {
            if self.player_dropdown_open() {
                PLAYBACK_DROPDOWN
            } else {
                self.overlay_spatial_scope()
            }
        } else if self.detail.actions_open || self.popup.is_some() {
            DETAIL_ACTIONS
        } else if self.detail_open && self.detail.season_menu {
            DETAIL_SEASONS
        } else if self.catalog_filter_open().is_some() {
            CATALOG_FILTER
        } else {
            self.spatial_base()
        };
        scope.into()
    }

    fn move_spatial(
        &mut self,
        direction: Direction,
        remote: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let pending_controls = self.player.is_some() && !self.spatial.is_active();
        if pending_controls {
            self.spatial.activate(window);
        }
        let moved = self.spatial.navigate_from(direction, remote, window, cx);
        if moved || pending_controls {
            cx.notify();
        }
        moved || pending_controls
    }

    fn select_spatial(
        &mut self,
        remote: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let (handled, activation) = self.spatial.select_payload(remote, window);
        if let Some(activate) =
            activation.and_then(|activation| activation.downcast::<ViewActivation>().ok())
        {
            activate(self, window, cx);
        }
        handled
    }

    pub(super) fn spatial_actions(
        &self,
        root: Stateful<Div>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        root.key_context("KadrSpatial")
            .on_action(cx.listener(|view, _: &spatial::MoveUp, window, cx| {
                view.move_spatial(Direction::Up, false, window, cx);
            }))
            .on_action(cx.listener(|view, _: &spatial::MoveDown, window, cx| {
                view.move_spatial(Direction::Down, false, window, cx);
            }))
            .on_action(cx.listener(|view, _: &spatial::MoveLeft, window, cx| {
                view.move_spatial(Direction::Left, false, window, cx);
            }))
            .on_action(cx.listener(|view, _: &spatial::MoveRight, window, cx| {
                view.move_spatial(Direction::Right, false, window, cx);
            }))
            .on_action(cx.listener(|view, _: &spatial::Select, window, cx| {
                view.select_spatial(false, window, cx);
            }))
    }

    pub(super) fn spatial_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if event.keystroke.modifiers.modified() || self.shell_text_focused(window, cx) {
            return false;
        }
        let direction = match event.keystroke.key.as_str() {
            "up" => Direction::Up,
            "down" => Direction::Down,
            "left" => Direction::Left,
            "right" => Direction::Right,
            _ => return false,
        };
        self.move_spatial(direction, false, window, cx)
    }

    pub(super) fn spatial_scroll(&self, child: Stateful<Div>) -> impl IntoElement + Styled + use<> {
        let key = Element::id(&child).expect("scroll region has an element id");
        let handle = self
            .spatial_scrolls
            .borrow_mut()
            .entry(key)
            .or_default()
            .clone();
        self.spatial.scroll(child, &handle)
    }

    pub(super) fn spatial_input(
        &self,
        container: Stateful<Div>,
        entity: &Entity<TextInput>,
        remote: bool,
        cx: &App,
    ) -> Stateful<Div> {
        let key = Element::id(&container).expect("input wrapper has an element id");
        let focus = entity.read(cx).focus_handle(cx);
        let target = focus.clone();
        self.spatial.observe_focus(
            container.child(entity.clone()),
            key,
            &focus,
            remote,
            move |window, _| window.focus(&target),
        )
    }

    /// Player controls keep their normal GPUI click behavior and share the
    /// activation callback with spatial Select.
    pub(super) fn player_control(
        &self,
        button: Stateful<Div>,
        remote: bool,
        activate: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let id = Element::id(&button).expect("player control has an element id");
        let activate: ViewActivation = Rc::new(activate);
        let click = activate.clone();
        let button =
            button.on_click(cx.listener(move |view, _, window, cx| click(view, window, cx)));
        let supplied = self.player_control_focus(&id);
        self.spatial_activation(button, id, supplied, remote, activate, cx)
    }

    pub(super) fn spatial_activation(
        &self,
        button: Stateful<Div>,
        id: ElementId,
        focus: Option<&FocusHandle>,
        remote: bool,
        activate: ViewActivation,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let view = cx.weak_entity();
        let callback = activate.clone();
        let deferred = move |window: &mut Window, cx: &mut App| {
            let _ = view.update(cx, |view, cx| callback(view, window, cx));
        };
        let payload = Rc::new(activate);
        if let Some(focus) = focus {
            self.spatial
                .target_with_focus_payload(button, id, focus, remote, deferred, payload)
        } else {
            self.spatial
                .target_payload(button, id, remote, deferred, payload, cx)
        }
    }
}

impl Command {
    pub(super) fn remote_allowed(&self) -> bool {
        use source_dialog::SourceDialogCommand::{ImportClipboard, ImportTorrent};
        !matches!(
            self,
            Self::OpenRelease
                | Self::ConfirmRemoveDownload
                | Self::DownloadDialog(download_source_dialog::DownloadDialogCommand::Request(
                    _,
                    download_source_dialog::RequestCommand::ToggleReplacement(_)
                ))
                | Self::SourceDialog(ImportClipboard | ImportTorrent)
                | Self::Emit(UiEvent::PasteSource | UiEvent::OpenTorrent | UiEvent::Save)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_activation_excludes_os_and_destructive_commands() {
        use source_dialog::SourceDialogCommand::{ImportClipboard, ImportTorrent};
        for command in [
            Command::OpenRelease,
            Command::SourceDialog(ImportClipboard),
            Command::SourceDialog(ImportTorrent),
            Command::Emit(UiEvent::PasteSource),
            Command::Emit(UiEvent::OpenTorrent),
            Command::Emit(UiEvent::Save),
            Command::ConfirmRemoveDownload,
        ] {
            assert!(!command.remote_allowed());
        }
        for command in [
            Command::Navigate(Section::History),
            Command::WatchDetail,
            Command::Search,
            Command::Emit(UiEvent::OpenMedia("trakt:movie:1".into())),
        ] {
            assert!(command.remote_allowed());
        }
    }

    #[test]
    fn text_replacements_require_the_current_form_identity() {
        assert!(RemoteField::QuickSearch.accepts_id(None));
        assert!(RemoteField::PageSearch.accepts_id(Some("search")));
        assert!(!RemoteField::PageSearch.accepts_id(Some("quick_search")));
        assert!(!RemoteField::HomeSearch.accepts_id(None));
        assert!(RemoteField::Season.accepts_id(Some("season")));
        assert!(!RemoteField::Season.accepts_id(None));
        assert!(!RemoteField::Season.accepts_id(Some("episode")));
        assert!(matches!(
            RemoteField::Episode.submit(),
            Command::AssignEpisode
        ));
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires a native X11 or Wayland display"]
    fn remote_search_uses_the_rendered_input_and_existing_submit_command() {
        use gpui::{AnyWindowHandle, AppContext, Application, WindowOptions};

        Application::new().with_assets(IconAssets).run(|cx| {
            let window = cx
                .open_window(WindowOptions::default(), |_, cx| {
                    cx.new(|cx| {
                        let mut view = KadrView::new();
                        view.set_settings(true, SettingsValues::default(), cx);
                        view
                    })
                })
                .unwrap();
            let handle: AnyWindowHandle = window.into();
            let redraw = |cx: &mut App| {
                handle
                    .update(cx, |_, window, cx| {
                        window.refresh();
                        window.draw(cx).clear();
                    })
                    .unwrap()
            };
            redraw(cx);
            window
                .update(cx, |view, window, cx| {
                    assert_eq!(view.remote_navigation_snapshot(window, cx).screen, "home");
                    assert!(!view.dispatch_remote_navigation(
                        RemoteNavigationCommand::InputText {
                            input_id: None,
                            text: "hidden".into()
                        },
                        window,
                        cx
                    ));
                    assert!(view.dispatch_remote_navigation(
                        RemoteNavigationCommand::Search,
                        window,
                        cx
                    ));
                    assert_eq!(
                        view.remote_navigation_snapshot(window, cx).screen,
                        "quick_search"
                    );
                    assert!(!view.dispatch_remote_navigation(
                        RemoteNavigationCommand::Home,
                        window,
                        cx
                    ));
                })
                .unwrap();
            redraw(cx);
            window
                .update(cx, |view, window, cx| {
                    assert!(view.dispatch_remote_navigation(
                        RemoteNavigationCommand::InputText {
                            input_id: Some("quick_search".into()),
                            text: "Москва".into()
                        },
                        window,
                        cx
                    ));
                    assert_eq!(
                        view.remote_navigation_snapshot(window, cx)
                            .text_input
                            .unwrap()
                            .text,
                        "Москва"
                    );
                    assert!(view.dispatch_remote_navigation(
                        RemoteNavigationCommand::SubmitText {
                            input_id: Some("quick_search".into())
                        },
                        window,
                        cx
                    ));
                    assert_eq!(view.remote_navigation_snapshot(window, cx).screen, "search");
                    assert_eq!(
                        view.remote_navigation_snapshot(window, cx)
                            .text_input
                            .unwrap()
                            .text,
                        "Москва"
                    );
                    assert!(view.dispatch_remote_navigation(
                        RemoteNavigationCommand::Back,
                        window,
                        cx
                    ));
                    assert_eq!(view.remote_navigation_snapshot(window, cx).screen, "home");
                    assert!(
                        view.remote_navigation_snapshot(window, cx)
                            .text_input
                            .is_none()
                    );
                })
                .unwrap();
            // Shell shortcuts must not replace an import dialog. Escape returns
            // to its opener first and only then navigates back to Home.
            window
                .update(cx, |view, _, cx| {
                    view.show_section(Section::History, cx);
                    view.run_command(&Command::OpenSource, cx);
                })
                .unwrap();
            redraw(cx);
            let press = |key: &str, cx: &mut App| {
                handle
                    .update(cx, |_, window, cx| {
                        window.dispatch_keystroke(gpui::Keystroke::parse(key).unwrap(), cx);
                    })
                    .unwrap();
                redraw(cx);
            };
            press("ctrl-k", cx);
            window
                .update(cx, |view, _, _| {
                    assert!(!view.search.quick_open);
                    assert_eq!(view.modal_from, Some(Section::History));
                })
                .unwrap();
            press("escape", cx);
            window
                .update(cx, |view, _, _| {
                    assert!(!view.modal_active());
                    assert_eq!(view.page(), Section::History);
                })
                .unwrap();
            press("escape", cx);
            window
                .update(cx, |view, _, _| assert_eq!(view.page(), Section::Home))
                .unwrap();
            window
                .update(cx, |view, _, cx| {
                    view.show_source_overlay(cx);
                    view.set_torrent_files(
                        vec![TorrentFileRow {
                            index: 0,
                            name: "Fixture".into(),
                            size: 1024,
                            season: None,
                            episode: None,
                            ambiguous: true,
                        }],
                        cx,
                    );
                    view.model.selected_file = Some(0);
                })
                .unwrap();
            redraw(cx);
            window
                .update(cx, |view, window, cx| {
                    assert!(
                        view.remote_navigation_snapshot(window, cx)
                            .text_input
                            .is_none()
                    );
                    let season = view.inputs.as_ref().unwrap().season.clone();
                    cx.focus_view(&season, window);
                    assert_eq!(
                        view.remote_navigation_snapshot(window, cx)
                            .text_input
                            .unwrap()
                            .id,
                        "season"
                    );
                    assert!(!view.dispatch_remote_navigation(
                        RemoteNavigationCommand::InputText {
                            input_id: Some("quick_search".into()),
                            text: "4".into()
                        },
                        window,
                        cx
                    ));
                    assert!(view.dispatch_remote_navigation(
                        RemoteNavigationCommand::InputText {
                            input_id: Some("season".into()),
                            text: "4".into()
                        },
                        window,
                        cx
                    ));
                    assert_eq!(season.read(cx).value(), "4");
                    let episode = view.inputs.as_ref().unwrap().episode.clone();
                    cx.focus_view(&episode, window);
                    assert!(view.dispatch_remote_navigation(
                        RemoteNavigationCommand::InputText {
                            input_id: Some("episode".into()),
                            text: "2".into()
                        },
                        window,
                        cx
                    ));
                    assert!(view.dispatch_remote_navigation(
                        RemoteNavigationCommand::SubmitText {
                            input_id: Some("episode".into())
                        },
                        window,
                        cx
                    ));
                    assert_eq!(episode.read(cx).value(), "2");
                })
                .unwrap();
            cx.spawn(async |cx| cx.update(|cx| cx.quit()).unwrap())
                .detach();
        });
    }
}

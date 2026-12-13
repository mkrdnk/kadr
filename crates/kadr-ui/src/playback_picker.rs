//! Shared player controls for the release picker and single-source playback.

use gpui::{FontWeight, deferred};

use super::*;

#[derive(Default)]
pub(super) struct PlayerPicker {
    selected: Option<PlayerChoice>,
    expanded: bool,
    pub(super) remember: bool,
}

impl PlayerPicker {
    pub(super) fn new(selected: Option<PlayerChoice>) -> Self {
        Self {
            selected,
            ..Self::default()
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum PickerCommand {
    Toggle,
    Select(PlayerChoice),
    Remember,
    Confirm,
    Cancel,
}

impl KadrView {
    pub fn set_external_players(&mut self, mpv: bool, vlc: bool, cx: &mut Context<Self>) {
        if self.external_players != [mpv, vlc] {
            self.external_players = [mpv, vlc];
            cx.notify();
        }
    }

    pub fn player_is_available(&self, player: PlayerChoice) -> bool {
        player != PlayerChoice::Auto && player.available(self.external_players)
    }

    pub fn preferred_launch_player(&self) -> Option<PlayerChoice> {
        if self.detail_open
            && let Some(player) = self.detail.player_override
        {
            return Some(player);
        }
        (self.model.default_player != PlayerChoice::Auto).then_some(self.model.default_player)
    }

    pub fn show_playback_picker(&mut self, selected: Option<PlayerChoice>, cx: &mut Context<Self>) {
        self.playback_picker = Some(PlayerPicker::new(selected));
        cx.notify();
    }

    pub fn finish_playback_picker(&mut self, cx: &mut Context<Self>) {
        if self.playback_picker.take().is_some() {
            cx.notify();
        }
    }

    pub(super) fn dismiss_playback_picker(&mut self, cx: &mut Context<Self>) -> bool {
        if self.playback_picker.is_some() {
            self.finish_playback_picker(cx);
            cx.emit(UiEvent::CancelPlaybackChoice);
            return true;
        }
        false
    }

    pub(super) fn player_dropdown_open(&self) -> bool {
        self.playback_picker
            .as_ref()
            .unwrap_or(&self.source_dialog.player)
            .expanded
    }

    pub(super) fn dismiss_player_dropdown(&mut self, cx: &mut Context<Self>) -> bool {
        let picker = self
            .playback_picker
            .as_mut()
            .unwrap_or(&mut self.source_dialog.player);
        let was_expanded = std::mem::take(&mut picker.expanded);
        if was_expanded {
            cx.notify();
        }
        was_expanded
    }

    pub fn consume_launch_player_override(&mut self, cx: &mut Context<Self>) {
        if self.detail_open && self.detail.player_override.take().is_some() {
            cx.notify();
        }
    }

    fn selected_launch_player(&self, picker: &PlayerPicker) -> PlayerChoice {
        picker
            .selected
            .or_else(|| self.preferred_launch_player())
            .unwrap_or(PlayerChoice::Kadr)
    }

    pub(super) fn run_picker_command(&mut self, command: PickerCommand, cx: &mut Context<Self>) {
        let compact = self.playback_picker.is_some();
        if !compact && !self.source_picker_visible() {
            return;
        }
        if matches!(command, PickerCommand::Cancel) {
            self.run_command(&Command::CloseOverlay, cx);
            return;
        }
        let picker = self
            .playback_picker
            .as_ref()
            .unwrap_or(&self.source_dialog.player);
        if matches!(command, PickerCommand::Confirm) {
            let source = if compact {
                Some(PlaybackSource::Pending)
            } else {
                self.picker_playback_source()
            };
            let player = self.selected_launch_player(picker);
            if let Some(source) = source.filter(|_| self.player_is_available(player)) {
                cx.emit(UiEvent::ConfirmPlayback {
                    source,
                    player,
                    remember: picker.remember,
                });
            }
            return;
        }
        if let PickerCommand::Select(player) = command
            && !self.player_is_available(player)
        {
            return;
        }
        let picker = self
            .playback_picker
            .as_mut()
            .unwrap_or(&mut self.source_dialog.player);
        match command {
            PickerCommand::Toggle => picker.expanded = !picker.expanded,
            PickerCommand::Select(player) => {
                picker.selected = Some(player);
                picker.expanded = false;
            }
            PickerCommand::Remember => picker.remember = !picker.remember,
            PickerCommand::Confirm | PickerCommand::Cancel => unreachable!(),
        }
        cx.notify();
    }

    pub(super) fn playback_picker_dialog(
        &self,
        picker: &PlayerPicker,
        width: f32,
        height: f32,
        cx: &mut Context<Self>,
    ) -> Div {
        modal::surface(
            self.palette,
            width,
            height,
            (554., 380.),
            div()
                .px_5()
                .py_4()
                .text_size(px(19.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(self.language().text("Выберите плеер", "Choose a player")),
            div().id("playback-picker-body"),
            self.playback_picker_footer(picker, Some(PlaybackSource::Pending), cx),
        )
    }

    pub(super) fn playback_picker_footer(
        &self,
        picker: &PlayerPicker,
        source: Option<PlaybackSource>,
        cx: &mut Context<Self>,
    ) -> Div {
        let language = self.language();
        let palette = self.palette;
        let selected = self.selected_launch_player(picker);
        let available = self.player_is_available(selected);
        let row = div()
            .w_full()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(self.playback_player_dropdown(picker, selected, cx))
            .child(
                self.action(
                    "playback-remember",
                    Command::PlaybackPicker(PickerCommand::Remember),
                    true,
                    cx,
                )
                .flex()
                .items_center()
                .gap_2()
                .h(px(38.))
                .px_2()
                .hover(move |style| style.bg(rgb(palette.hover)))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(16.))
                        .rounded(px(3.))
                        .border_1()
                        .border_color(rgb(if picker.remember {
                            palette.accent
                        } else {
                            palette.muted
                        }))
                        .when(picker.remember, |check| {
                            check.child(icon("check", 13., palette.accent))
                        }),
                )
                .child(language.text("Запомнить", "Remember")),
            )
            .child(
                div()
                    .ml_auto()
                    .flex()
                    .flex_shrink_0()
                    .gap_2()
                    .child(self.button(
                        "cancel-playback",
                        language.text("Отмена", "Cancel"),
                        Command::PlaybackPicker(PickerCommand::Cancel),
                        false,
                        true,
                        cx,
                    ))
                    .child(self.button(
                        "confirm-playback",
                        language.text("Смотреть", "Watch"),
                        Command::PlaybackPicker(PickerCommand::Confirm),
                        true,
                        source.is_some() && available,
                        cx,
                    )),
            );
        self.source_footer()
            .flex_col()
            .items_start()
            .when(!available, |footer| {
                footer.child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgb(palette.warning))
                        .child(selected.unavailable_label(language)),
                )
            })
            .child(row)
    }

    fn playback_player_dropdown(
        &self,
        picker: &PlayerPicker,
        selected: PlayerChoice,
        cx: &mut Context<Self>,
    ) -> Div {
        let language = self.language();
        let palette = self.palette;
        let trigger_height = px(38.);
        // The release table scrolls above its footer. The standalone picker
        // has room below its footer, away from its title and warning.
        let opens_up = self.playback_picker.is_none();
        div()
            .relative()
            .w(px(208.))
            .max_w_full()
            .child(
                self.action(
                    "playback-player-dropdown",
                    Command::PlaybackPicker(PickerCommand::Toggle),
                    true,
                    cx,
                )
                .flex()
                .w_full()
                .items_center()
                .h(trigger_height)
                .px_3()
                .gap_2()
                .bg(rgb(palette.elevated))
                .hover(move |style| style.bg(rgb(palette.hover)))
                .child(
                    div()
                        .text_color(rgb(palette.muted))
                        .child(language.text("Плеер", "Player")),
                )
                .child(
                    div()
                        .flex_1()
                        .truncate()
                        .child(selected.playback_label(language)),
                )
                .child(if picker.expanded { "⌃" } else { "⌄" }),
            )
            .when(picker.expanded, |dropdown| {
                let menu = div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .p_1()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(rgb(palette.border))
                    .bg(rgb(palette.dialog))
                    .shadow_md()
                    .occlude()
                    .children(PlayerChoice::PLAYERS.into_iter().enumerate().map(
                        |(index, player)| {
                            let available = self.player_is_available(player);
                            let option = self
                                .choice(
                                    ("launch-player", index),
                                    player.playback_label(language),
                                    Command::PlaybackPicker(PickerCommand::Select(player)),
                                    selected == player,
                                    available,
                                    cx,
                                )
                                .justify_start()
                                .gap_2()
                                .h(px(32.))
                                .px_2();
                            if available {
                                option
                            } else {
                                navigation::with_tooltip(
                                    option.child(language.text("Недоступен", "Unavailable")),
                                    player.unavailable_label(language),
                                )
                            }
                        },
                    ));
                dropdown.child(deferred(
                    div()
                        .id("playback-player-popover")
                        .absolute()
                        .left_0()
                        .w_full()
                        .flex()
                        .gap(px(6.))
                        .when(opens_up, |popover| popover.bottom_0().flex_col_reverse())
                        .when(!opens_up, |popover| popover.top_0().flex_col())
                        .on_mouse_down_out(cx.listener(|view, _, _, cx| {
                            view.dismiss_player_dropdown(cx);
                        }))
                        // Keep the trigger within the outside-click boundary.
                        .child(div().h(trigger_height))
                        .child(
                            self.spatial
                                .scoped(remote_navigation::PLAYBACK_DROPDOWN, menu),
                        ),
                ))
            })
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn unavailable_saved_player_requires_new_selection_and_cancel_emits_no_launch() {
        gpui::Application::headless().run(|cx| {
            let view = cx.new(|_| KadrView::new());
            let actions = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
            let _subscription = cx.subscribe(&view, {
                let actions = actions.clone();
                move |_, event, _| actions.borrow_mut().push(event.clone())
            });
            view.update(cx, |view, cx| {
                view.set_default_player(PlayerChoice::Vlc, cx);
                view.set_external_players(true, false, cx);
                view.show_playback_picker(view.preferred_launch_player(), cx);
                view.run_picker_command(PickerCommand::Confirm, cx);
                view.run_picker_command(PickerCommand::Remember, cx);
                view.run_picker_command(PickerCommand::Toggle, cx);
                assert!(view.dismiss_player_dropdown(cx));
                assert!(view.playback_picker.as_ref().unwrap().remember);
                view.run_picker_command(PickerCommand::Cancel, cx);

                view.show_playback_picker(view.preferred_launch_player(), cx);
                view.run_picker_command(PickerCommand::Select(PlayerChoice::Mpv), cx);
                view.run_picker_command(PickerCommand::Select(PlayerChoice::Vlc), cx);
                view.run_picker_command(PickerCommand::Confirm, cx);
                assert_eq!(view.preferred_launch_player(), Some(PlayerChoice::Vlc));
            });
            assert_eq!(
                actions.borrow().as_slice(),
                [
                    UiEvent::CancelPlaybackChoice,
                    UiEvent::ConfirmPlayback {
                        source: PlaybackSource::Pending,
                        player: PlayerChoice::Mpv,
                        remember: false,
                    },
                ]
            );
            cx.spawn(async |cx| cx.update(|cx| cx.quit()).unwrap())
                .detach();
        });
    }
}

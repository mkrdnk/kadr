use gpui::{App, Context, Entity, Focusable, Window};

use crate::{RemoteTextInput, input::TextInput, spatial::Direction};

use super::{
    Command, EditField, Setting, SettingsField, SettingsIntent, SettingsSection, SettingsWindow,
};

pub(super) const SETTINGS_SCOPE: &str = "settings";
pub(super) const CONFIRMATION_SCOPE: &str = "settings-confirmation";

impl SettingsWindow {
    pub fn remote_navigate(
        &mut self,
        direction: Direction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.spatial.navigate_from(direction, true, window, cx)
    }

    pub fn remote_select(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let (handled, payload) = self.spatial.select_payload(true, window);
        if let Some(command) = payload.and_then(|payload| payload.downcast::<Command>().ok())
            && command.remote_allowed()
        {
            self.dispatch((*command).clone(), window, cx);
        }
        handled
    }

    pub fn remote_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.confirmation.is_some() {
            self.dispatch(Command::Cancel, window, cx);
        } else if !self.close_remote_interfaces(window, cx) {
            cx.emit(SettingsIntent::Close);
        }
    }

    pub fn remote_text_input(&self, window: &Window, cx: &App) -> Option<RemoteTextInput> {
        let (edit, input) = self.focused_remote_editor(window, cx)?;
        let value = input.read(cx).value();
        Some(RemoteTextInput {
            id: edit.remote_text_id()?,
            label: Setting::Field(edit.field()).title(self.language()).into(),
            text: if edit.accepts_remote_text(value) {
                value.into()
            } else {
                String::new()
            },
        })
    }

    pub fn remote_input_text(
        &mut self,
        input_id: Option<&str>,
        text: String,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((edit, input)) = self.focused_remote_editor(window, cx) else {
            return false;
        };
        if input_id != edit.remote_text_id() || !edit.accepts_remote_text(&text) {
            return false;
        }
        input.update(cx, |input, cx| input.set_value(text, cx));
        true
    }

    pub fn remote_submit_text(
        &mut self,
        input_id: Option<&str>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((edit, input)) = self.focused_remote_editor(window, cx) else {
            return false;
        };
        if input_id != edit.remote_text_id() || !edit.accepts_remote_text(input.read(cx).value()) {
            return false;
        }
        self.save(edit, cx);
        true
    }

    fn focused_remote_editor(
        &self,
        window: &Window,
        cx: &App,
    ) -> Option<(EditField, Entity<TextInput>)> {
        if self.confirmation.is_some() || !window.is_window_active() {
            return None;
        }
        self.controls
            .as_ref()?
            .editors
            .iter()
            .find_map(|(&edit, editor)| {
                edit.remote_text_id()?;
                let field = edit.field();
                if (self.query.trim().is_empty() && field.section() != self.section)
                    || !self.field_available(field)
                    || !self.editor_visible(edit)
                    || !self
                        .visible_rows
                        .iter()
                        .any(|&(_, row)| row == Setting::Field(field))
                {
                    return None;
                }
                editor
                    .input
                    .read(cx)
                    .focus_handle(cx)
                    .is_focused(window)
                    .then(|| (edit, editor.input.clone()))
            })
    }

    pub(super) fn keyboard_navigate(
        &mut self,
        direction: Direction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.confirmation.is_none() {
            let controls = self.controls();
            if controls.search.read(cx).focus_handle(cx).is_focused(window)
                || controls
                    .editors
                    .values()
                    .any(|editor| editor.input.read(cx).focus_handle(cx).is_focused(window))
            {
                return false;
            }
        }
        self.spatial.navigate(direction, window, cx)
    }
}

impl Command {
    pub(super) fn remote_allowed(&self) -> bool {
        match self {
            Self::ConnectTrakt => false,
            Self::Section(section) => *section != SettingsSection::Remote,
            Self::Cancel => true,
            Self::Custom(edit) | Self::Save(edit) => *edit != EditField::Proxy,
            Self::Change(change) => matches!(
                change.field(),
                SettingsField::Theme
                    | SettingsField::Language
                    | SettingsField::Player
                    | SettingsField::Quality
                    | SettingsField::Audio
                    | SettingsField::Subtitles
                    | SettingsField::PrefetchNextEpisode
                    | SettingsField::Download
                    | SettingsField::Upload
                    | SettingsField::MaxPeers
                    | SettingsField::CacheLimit
            ),
            Self::Action(_)
            | Self::Remote(_)
            | Self::ToggleRemoteInterfaces
            | Self::Confirm
            | Self::ClearOldCache => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings_window::{SettingsAction, SettingsChange, SettingsRemoteIntent};

    #[test]
    fn remote_selection_allows_ordinary_preferences_and_keeps_desktop_actions_local() {
        assert!(Command::Section(SettingsSection::Playback).remote_allowed());
        assert!(Command::Change(SettingsChange::Quality(Some("720p".into()))).remote_allowed());
        assert!(Command::Save(EditField::MaxPeers).remote_allowed());
        assert!(Command::Cancel.remote_allowed());
        for command in [
            Command::Section(SettingsSection::Remote),
            Command::Action(SettingsAction::ChooseDownloadsFolder),
            Command::Action(SettingsAction::OpenConfig),
            Command::Action(SettingsAction::CopyRemoteAddress),
            Command::Change(SettingsChange::RemoteEnabled(true)),
            Command::Change(SettingsChange::Proxy(None)),
            Command::Save(EditField::Proxy),
            Command::Remote(SettingsRemoteIntent::DisconnectAll),
            Command::Confirm,
        ] {
            assert!(!command.remote_allowed());
        }
    }

    #[test]
    fn remote_text_allowlist_accepts_only_the_editor_format() {
        assert!(EditField::Audio.accepts_remote_text("pt-BR"));
        assert!(EditField::Audio.accepts_remote_text(""));
        assert!(!EditField::Audio.accepts_remote_text("https://with-credentials.example"));
        assert!(EditField::Download.accepts_remote_text("0,015625"));
        assert!(EditField::CacheLimit.accepts_remote_text("1.5"));
        assert!(!EditField::Upload.accepts_remote_text("1\n2"));
        assert!(!EditField::MaxPeers.accepts_remote_text("1.5"));
        assert!(!EditField::MaxPeers.accepts_remote_text("12345"));
        assert!(!EditField::Proxy.accepts_remote_text(""));
        assert_eq!(EditField::Proxy.remote_text_id(), None);
    }
}

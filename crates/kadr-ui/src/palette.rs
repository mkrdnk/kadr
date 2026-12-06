use gpui::{App, Global, Window, WindowAppearance};

use crate::settings_window::ThemePreference;

struct AppTheme(ThemePreference);

impl Global for AppTheme {}

/// Set the acknowledged appearance preference for all current and future windows.
pub fn set_theme(preference: ThemePreference, cx: &mut App) {
    if preference != theme_preference(cx) {
        cx.set_global(AppTheme(preference));
        cx.refresh_windows();
    }
}

fn theme_preference(cx: &App) -> ThemePreference {
    cx.try_global::<AppTheme>()
        .map_or(ThemePreference::System, |theme| theme.0)
}

#[derive(Clone, Copy)]
pub(crate) struct Palette {
    pub(crate) is_dark: bool,
    pub(crate) background: u32,
    pub(crate) sidebar: u32,
    pub(crate) panel: u32,
    pub(crate) dialog: u32,
    pub(crate) elevated: u32,
    pub(crate) hover: u32,
    pub(crate) selected: u32,
    pub(crate) selected_hover: u32,
    pub(crate) border: u32,
    pub(crate) control_border: u32,
    pub(crate) input: u32,
    pub(crate) selection: u32,
    pub(crate) text: u32,
    pub(crate) muted: u32,
    pub(crate) accent: u32,
    pub(crate) focus: u32,
    pub(crate) primary: u32,
    pub(crate) primary_hover: u32,
    pub(crate) primary_text: u32,
    pub(crate) warning: u32,
    pub(crate) warning_panel: u32,
    pub(crate) error: u32,
    pub(crate) close_hover: u32,
    pub(crate) close_active: u32,
}

impl Palette {
    pub(crate) const DARK: Self = Self {
        is_dark: true,
        background: 0x141416,
        sidebar: 0x19191c,
        panel: 0x202023,
        dialog: 0x252528,
        elevated: 0x28282c,
        hover: 0x303034,
        selected: 0x283241,
        selected_hover: 0x323f51,
        border: 0x343438,
        control_border: 0x77746f,
        input: 0x141416,
        selection: 0x344962,
        text: 0xeae2cf,
        muted: 0xb7af9f,
        accent: 0xa4b8d3,
        focus: 0xa4b8d3,
        primary: 0xa4b8d3,
        primary_hover: 0xb9cae0,
        primary_text: 0x141416,
        warning: 0xf0cb87,
        warning_panel: 0x30271c,
        error: 0xf2a6a6,
        close_hover: 0x9b373f,
        close_active: 0x7d2930,
    };

    pub(crate) const LIGHT: Self = Self {
        is_dark: false,
        background: 0xf5f5f2,
        sidebar: 0xeeeeeb,
        panel: 0xededea,
        dialog: 0xfcfcfa,
        elevated: 0xe6e7e5,
        hover: 0xe1e3e3,
        selected: 0xe0e7f0,
        selected_hover: 0xd5dfeb,
        border: 0xdadbd8,
        control_border: 0x7d838a,
        input: 0xfcfcfa,
        selection: 0xd4e1f1,
        text: 0x1d2128,
        muted: 0x515862,
        accent: 0x405d7d,
        focus: 0x405d7d,
        primary: 0x405d7d,
        primary_hover: 0x324d6a,
        primary_text: 0xf9fafc,
        warning: 0x754515,
        warning_panel: 0xedd8b3,
        error: 0x942d37,
        close_hover: 0xe9bab5,
        close_active: 0xdca19c,
    };

    pub(crate) fn for_window(window: &Window, cx: &App) -> Self {
        Self::resolve(theme_preference(cx), window.appearance())
    }

    fn resolve(preference: ThemePreference, appearance: WindowAppearance) -> Self {
        match preference {
            ThemePreference::System => match appearance {
                WindowAppearance::Light | WindowAppearance::VibrantLight => Self::LIGHT,
                WindowAppearance::Dark | WindowAppearance::VibrantDark => Self::DARK,
            },
            ThemePreference::Light => Self::LIGHT,
            ThemePreference::Dark => Self::DARK,
        }
    }
}

impl Default for Palette {
    fn default() -> Self {
        Self::DARK
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_uses_each_window_appearance_and_explicit_choices_override_it() {
        for (appearance, dark) in [
            (WindowAppearance::Light, false),
            (WindowAppearance::VibrantLight, false),
            (WindowAppearance::Dark, true),
            (WindowAppearance::VibrantDark, true),
        ] {
            assert_eq!(
                Palette::resolve(ThemePreference::System, appearance).is_dark,
                dark
            );
            assert!(!Palette::resolve(ThemePreference::Light, appearance).is_dark);
            assert!(Palette::resolve(ThemePreference::Dark, appearance).is_dark);
        }
    }
}

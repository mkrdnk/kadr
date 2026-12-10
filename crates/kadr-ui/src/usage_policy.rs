use gpui::{Context, EventEmitter, FocusHandle, KeyDownEvent, Window, div, prelude::*, px, rgb};

use crate::{Language, Palette, Quit, window_chrome};

pub const fn usage_policy_title(language: Language) -> &'static str {
    language.text("Политика использования", "Usage Policy")
}

pub struct AgreeToUsagePolicy;

pub struct UsagePolicyView {
    language: Language,
    focus: FocusHandle,
    saving: bool,
    failed: bool,
}

impl EventEmitter<AgreeToUsagePolicy> for UsagePolicyView {}

impl UsagePolicyView {
    pub fn new(language: Language, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus);
        Self {
            language,
            focus,
            saving: false,
            failed: false,
        }
    }

    pub fn show_write_error(&mut self, cx: &mut Context<Self>) {
        self.saving = false;
        self.failed = true;
        cx.notify();
    }

    fn agree(&mut self, cx: &mut Context<Self>) {
        if !self.saving {
            self.saving = true;
            self.failed = false;
            cx.emit(AgreeToUsagePolicy);
            cx.notify();
        }
    }
}

impl Render for UsagePolicyView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let language = self.language;
        let palette = Palette::for_window(window, cx);
        let content = div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(18.))
            .p(px(26.))
            .bg(rgb(palette.background))
            .text_color(rgb(palette.text))
            .text_size(px(16.))
            .child(language.text(
                "Kadr предназначен только для просмотра контента, на который у вас есть права",
                "Kadr is for watching content you have permission to view.",
            ))
            .when(self.failed, |content| {
                content.child(
                    div()
                        .text_size(px(13.))
                        .text_color(rgb(palette.error))
                        .child(language.text(
                            "Не удалось сохранить согласие. Попробуйте ещё раз.",
                            "Couldn’t save your agreement. Try again.",
                        )),
                )
            })
            .child(
                div()
                    .id("accept-usage-policy")
                    .track_focus(&self.focus)
                    .absolute()
                    .bottom(px(26.))
                    .right(px(26.))
                    .px(px(20.))
                    .py(px(8.))
                    .rounded(px(5.))
                    .bg(rgb(palette.primary))
                    .text_color(rgb(palette.primary_text))
                    .text_size(px(14.))
                    .when(self.saving, |button| button.opacity(0.45))
                    .when(!self.saving, |button| {
                        button
                            .cursor_pointer()
                            .hover(move |style| style.bg(rgb(palette.primary_hover)))
                    })
                    .on_key_down(cx.listener(|view, event: &KeyDownEvent, _, cx| {
                        if event.keystroke.key == "enter" && !event.is_held {
                            view.agree(cx);
                            cx.stop_propagation();
                        }
                    }))
                    .on_click(cx.listener(|view, _, _, cx| view.agree(cx)))
                    .child(language.text("Согласен", "I Agree")),
            );
        window_chrome::frame(
            window,
            palette,
            usage_policy_title(language),
            content,
            |_, window, cx| {
                window.dispatch_action(Box::new(Quit), cx);
            },
        )
    }
}

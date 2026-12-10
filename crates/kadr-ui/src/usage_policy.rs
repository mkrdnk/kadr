use gpui::{
    Context, Div, EventEmitter, FocusHandle, KeyDownEvent, ScrollHandle, Stateful, Window, div,
    prelude::*, px, rgb,
};

use crate::{Language, Palette, Quit, window_chrome};

pub const fn usage_policy_title(language: Language) -> &'static str {
    language.text("Политика использования", "Usage Policy")
}

pub struct AgreeToUsagePolicy;

pub struct UsagePolicyView {
    language: Language,
    focus: FocusHandle,
    scroll: ScrollHandle,
    saving: bool,
    failed: bool,
}

impl EventEmitter<AgreeToUsagePolicy> for UsagePolicyView {}

impl UsagePolicyView {
    pub fn new(language: Language, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle().tab_index(0).tab_stop(false);
        window.focus(&focus);
        Self {
            language,
            focus,
            scroll: ScrollHandle::new(),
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

    fn navigate(&self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        if key == "tab" {
            if event.keystroke.modifiers.shift {
                window.focus_prev();
            } else {
                window.focus_next();
            }
        } else {
            let mut offset = self.scroll.offset();
            let bottom = -self.scroll.max_offset().height;
            offset.y = match key {
                "up" => offset.y + px(22.),
                "down" => offset.y - px(22.),
                "pageup" => offset.y + self.scroll.bounds().size.height,
                "pagedown" => offset.y - self.scroll.bounds().size.height,
                "home" => px(0.),
                "end" => bottom,
                _ => return,
            }
            .clamp(bottom, px(0.));
            self.scroll.set_offset(offset);
            cx.notify();
        }
        cx.stop_propagation();
    }
}

impl Render for UsagePolicyView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let language = self.language;
        let palette = Palette::for_window(window, cx);
        let policy = div()
            .id("usage-policy-text")
            .track_scroll(&self.scroll)
            .overflow_y_scroll()
            .flex_auto()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(12.))
            .text_size(px(15.))
            .line_height(px(22.))
            .child(policy_paragraph(
                language,
                "Используйте Kadr только для просмотра, скачивания, сохранения копий и передачи контента, если соответствующее действие разрешено правообладателем или применимым законодательством. Соблюдайте условия лицензии. Материалы в общественном достоянии можно использовать в пределах, допускаемых применимым законодательством.",
                "Use Kadr to watch, download, save copies of, or share content only when the specific action is permitted by the rights holder or by applicable law. Follow the terms of any applicable license. You may use public-domain material to the extent permitted by applicable law.",
            ))
            .child(policy_paragraph(
                language,
                "Перед использованием источника убедитесь, что у вас есть законное основание для нужного действия. Проверяйте условия для добавленных вручную ссылок и файлов, а также для результатов поиска. Доступность файла, ссылки или раздачи сама по себе не подтверждает наличие прав.",
                "Before using a source, make sure you have a lawful basis for what you intend to do. Check the terms for links and files you add yourself as well as for search results. The availability of a file, link, or torrent does not by itself establish permission.",
            ))
            .child(policy_paragraph(
                language,
                "При включённой отдаче BitTorrent может передавать части файла другим участникам уже во время просмотра или скачивания. Включайте отдачу только при наличии права на такую передачу.",
                "When BitTorrent uploads are enabled, parts of a file can be sent to peers while you watch or download it. Enable uploads only if you are legally permitted to share the file this way.",
            ));

        let actions = div()
            .flex_shrink_0()
            .flex()
            .justify_between()
            .gap(px(12.))
            .child(
                policy_button("decline-usage-policy", palette, self.saving, false)
                    .when(!self.saving, |button| {
                        button.on_click(cx.listener(|view, _, window, cx| {
                            if !view.saving {
                                window.dispatch_action(Box::new(Quit), cx);
                            }
                        }))
                    })
                    .child(language.text("Не согласен и выйти", "Decline and quit")),
            )
            .child(
                policy_button("accept-usage-policy", palette, self.saving, true)
                    .when(!self.saving, |button| {
                        button.on_click(cx.listener(|view, _, _, cx| view.agree(cx)))
                    })
                    .child(language.text("Согласен", "I agree")),
            );

        let content = div()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|view, event, window, cx| view.navigate(event, window, cx)))
            .size_full()
            .flex()
            .flex_col()
            .gap(px(16.))
            .p(px(26.))
            .bg(rgb(palette.background))
            .text_color(rgb(palette.text))
            .child(policy)
            .when(self.failed, |content| {
                content.child(
                    div()
                        .flex_shrink_0()
                        .text_size(px(13.))
                        .text_color(rgb(palette.error))
                        .child(language.text(
                            "Не удалось сохранить согласие. Попробуйте ещё раз.",
                            "Couldn’t save your agreement. Try again.",
                        )),
                )
            })
            .child(actions);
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

fn policy_paragraph(language: Language, ru: &'static str, en: &'static str) -> Div {
    div().flex_shrink_0().child(language.text(ru, en))
}

fn policy_button(id: &'static str, palette: Palette, saving: bool, primary: bool) -> Stateful<Div> {
    let (background, foreground, hover) = if primary {
        (palette.primary, palette.primary_text, palette.primary_hover)
    } else {
        (palette.panel, palette.text, palette.hover)
    };
    div()
        .id(id)
        .tab_index(if primary { 2 } else { 1 })
        .tab_stop(!saving)
        .min_w(px(96.))
        .px(px(20.))
        .py(px(8.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(5.))
        .border_1()
        .border_color(rgb(palette.control_border))
        .bg(rgb(background))
        .text_color(rgb(foreground))
        .text_size(px(14.))
        .when(saving, |button| button.opacity(0.45))
        .when(!saving, |button| {
            button
                .cursor_pointer()
                .hover(move |style| style.bg(rgb(hover)))
                .focus(move |style| style.border_color(rgb(palette.focus)).bg(rgb(hover)))
        })
}

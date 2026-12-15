use std::time::Duration;

use gpui::{App, Entity, Focusable, FontWeight, Task};

use super::{
    cinema::{Layout, page},
    input::TextInput,
    *,
};

const DEBOUNCE: Duration = Duration::from_millis(300);
const SUGGESTION_LIMIT: usize = 5;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Surface {
    Quick,
    Page,
}

#[derive(Default)]
enum Status {
    #[default]
    Idle,
    Loading,
    Ready,
    Error(String),
}

#[derive(Default)]
struct Query {
    text: String,
    request: Option<u64>,
    timer: Option<Task<()>>,
    status: Status,
    results: Vec<MediaCard>,
}

#[derive(Default)]
pub(super) struct Search {
    pub(super) quick_open: bool,
    pub(super) focus: bool,
    next_request: u64,
    quick: Query,
    page: Query,
    selected: Option<usize>,
    suggestions_scroll: ScrollHandle,
    page_scroll: ScrollHandle,
    subscriptions: Vec<Subscription>,
}

impl Search {
    fn query(&mut self, surface: Surface) -> &mut Query {
        match surface {
            Surface::Quick => &mut self.quick,
            Surface::Page => &mut self.page,
        }
    }

    pub(super) fn media(&self, id: &str) -> Option<&MediaCard> {
        let query = if self.quick_open {
            &self.quick
        } else {
            &self.page
        };
        query.results.iter().find(|media| media.id == id)
    }
}

impl KadrView {
    pub(super) fn init_inputs(&mut self, cx: &mut Context<Self>) {
        input::init(cx);
        let inputs = screens::Inputs::new(self.language(), cx);
        self.search.subscriptions = [
            (Surface::Quick, &inputs.quick_search),
            (Surface::Page, &inputs.page_search),
        ]
        .into_iter()
        .map(|(surface, input)| {
            cx.observe(input, move |view, input, cx| {
                let active = match surface {
                    Surface::Quick => view.search.quick_open,
                    Surface::Page => view.page() == Section::Search,
                };
                if active && view.catalog_enabled() {
                    view.search_text_changed(surface, input.read(cx).value().to_owned(), cx);
                }
            })
        })
        .collect();
        self.inputs = Some(inputs);
    }

    fn search_input(&self, surface: Surface) -> Option<&Entity<TextInput>> {
        self.inputs.as_ref().map(|inputs| match surface {
            Surface::Quick => &inputs.quick_search,
            Surface::Page => &inputs.page_search,
        })
    }

    pub(super) fn update_remote_search_query(
        &mut self,
        field: super::remote_navigation::RemoteField,
        text: String,
        cx: &mut Context<Self>,
    ) {
        use super::remote_navigation::RemoteField::{PageSearch, QuickSearch};
        // Apply this before a following SubmitText can arrive in the same effect cycle.
        match field {
            QuickSearch => self.search_text_changed(Surface::Quick, text, cx),
            PageSearch => self.search_text_changed(Surface::Page, text, cx),
            _ => cx.notify(),
        }
    }

    pub(super) fn observe_form_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(inputs) = &self.inputs else {
            return;
        };
        for input in [&inputs.home_search, &inputs.season, &inputs.episode] {
            self.search
                .subscriptions
                .push(cx.observe(input, |_, _, cx| cx.notify()));
            let handle = input.read(cx).focus_handle(cx);
            self.search
                .subscriptions
                .push(cx.on_focus(&handle, window, |_, _, cx| cx.notify()));
            self.search
                .subscriptions
                .push(cx.on_blur(&handle, window, |_, _, cx| cx.notify()));
        }
    }

    pub(super) fn shell_text_focused(&self, window: &Window, cx: &App) -> bool {
        self.inputs.as_ref().is_some_and(|inputs| {
            [
                &inputs.home_search,
                &inputs.quick_search,
                &inputs.page_search,
                &inputs.season,
                &inputs.episode,
            ]
            .into_iter()
            .chain(self.source_dialog.title.as_ref())
            .any(|entity| entity.read(cx).focus_handle(cx).is_focused(window))
        })
    }

    pub(super) fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search.focus = false;
        if self.search.quick_open {
            if let Some(input) = self.search_input(Surface::Quick) {
                cx.focus_view(input, window);
            }
        } else if self.search_page_visible()
            && !self.modal_active()
            && let Some(input) = self.search_input(Surface::Page)
        {
            cx.focus_view(input, window);
        }
    }

    pub(super) fn open_search(&mut self, cx: &mut Context<Self>) {
        if !self.catalog_enabled() {
            return;
        }
        self.dismiss_download_dialog(cx);
        self.download_removal = None;
        if self.modal_from.is_some() {
            self.dismiss_overlay(cx);
        }
        if self.search_page_visible() && !self.search.quick_open {
            self.cancel_search(Surface::Page, cx);
        }
        self.search.quick_open = true;
        self.search.focus = true;
        cx.notify();
    }

    fn search_page_visible(&self) -> bool {
        self.page() == Section::Search && !self.detail_open && self.detail_preview.is_none()
    }

    pub(super) fn observe_search_shortcut(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Subscription {
        let window_id = window.window_handle().window_id();
        let view = cx.weak_entity();
        // The window receives shortcuts even when navigation has removed the focused control.
        cx.intercept_keystrokes(move |event, window, cx| {
            if window.window_handle().window_id() != window_id
                || event.keystroke.key != "k"
                || !event.keystroke.modifiers.secondary()
            {
                return;
            }
            let _ = view.update(cx, |view, cx| {
                if view.catalog_enabled()
                    && !view.player_expanded()
                    && (!view.modal_active() || view.search.quick_open)
                {
                    set_keyboard_focus(&mut view.keyboard_focus, true, cx);
                    view.search_shortcut(cx);
                    if !view.search.quick_open {
                        view.focus_search(window, cx);
                    }
                    cx.stop_propagation();
                }
            });
        })
    }

    pub(super) fn search_shortcut(&mut self, cx: &mut Context<Self>) {
        if self.search_page_visible() && !self.modal_active() {
            self.search.focus = true;
            cx.notify();
        } else {
            self.open_search(cx);
        }
    }

    pub(super) fn dismiss_quick_search(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.close_quick_search(cx) {
            return false;
        }
        if self.search_page_visible() && matches!(self.search.page.status, Status::Idle) {
            self.start_search(Surface::Page, cx);
        }
        true
    }

    pub(super) fn close_quick_search(&mut self, cx: &mut Context<Self>) -> bool {
        if !std::mem::take(&mut self.search.quick_open) {
            return false;
        }
        self.cancel_search(Surface::Quick, cx);
        self.search.quick = Query::default();
        self.reset_quick_search(cx);
        true
    }

    fn reset_quick_search(&mut self, cx: &mut Context<Self>) {
        self.search.focus = false;
        self.search.selected = None;
        self.search.suggestions_scroll = ScrollHandle::new();
        if let Some(input) = self.search_input(Surface::Quick) {
            input.update(cx, |input, cx| input.set_value(String::new(), cx));
        }
        cx.notify();
    }

    pub(super) fn promote_quick_search(&mut self, cx: &mut Context<Self>) {
        self.cancel_search(Surface::Page, cx);
        self.search.page = std::mem::take(&mut self.search.quick);
        self.search.page_scroll = ScrollHandle::new();
        self.search.quick_open = false;
        self.sync_page_search_input(cx);
        self.reset_quick_search(cx);
    }

    fn sync_page_search_input(&self, cx: &mut Context<Self>) {
        if let Some(input) = self.search_input(Surface::Page) {
            input.update(cx, |input, cx| {
                input.set_value(self.search.page.text.clone(), cx)
            });
        }
    }

    pub(super) fn search_settings_changed(&mut self, cx: &mut Context<Self>) {
        let language = self.language();
        self.cancel_search(Surface::Quick, cx);
        self.cancel_search(Surface::Page, cx);
        if self.catalog_enabled() {
            for query in [&mut self.search.quick, &mut self.search.page] {
                query.results.clear();
                if !query.text.trim().is_empty() {
                    query.status = Status::Error(
                        language
                            .text(
                                "Маршрут каталога изменён. Повторите запрос.",
                                "The catalog connection changed. Try again.",
                            )
                            .into(),
                    );
                }
            }
            self.search.selected = None;
        } else {
            self.close_quick_search(cx);
            self.search.page = Query::default();
            self.search.page_scroll = ScrollHandle::new();
            self.search.focus = false;
            self.sync_page_search_input(cx);
        }
    }

    pub(super) fn leave_search_page(&mut self, cx: &mut Context<Self>) {
        self.cancel_search(Surface::Page, cx);
        self.search.focus = false;
    }

    fn cancel_search(&mut self, surface: Surface, cx: &mut Context<Self>) {
        let query = self.search.query(surface);
        query.timer = None;
        if let Some(request) = query.request.take() {
            cx.emit(UiEvent::CancelSearch { request });
        }
        if matches!(query.status, Status::Loading) {
            query.status = Status::Idle;
        }
    }

    fn replace_search_text(
        &mut self,
        surface: Surface,
        text: String,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.search.query(surface).text == text {
            return false;
        }
        self.cancel_search(surface, cx);
        *self.search.query(surface) = Query {
            text,
            ..Query::default()
        };
        match surface {
            Surface::Quick => {
                self.search.selected = None;
                self.search.suggestions_scroll = ScrollHandle::new();
            }
            Surface::Page => self.search.page_scroll = ScrollHandle::new(),
        }
        cx.notify();
        true
    }

    fn search_text_changed(&mut self, surface: Surface, text: String, cx: &mut Context<Self>) {
        if self.replace_search_text(surface, text, cx)
            && !self.search.query(surface).text.trim().is_empty()
        {
            let timer = cx.background_executor().timer(DEBOUNCE);
            self.search.query(surface).timer = Some(cx.spawn(async move |view, cx| {
                timer.await;
                let _ = view.update(cx, |view, cx| view.start_search(surface, cx));
            }));
        }
    }

    fn start_search(&mut self, surface: Surface, cx: &mut Context<Self>) {
        if !self.catalog_enabled() {
            return;
        }
        let query = self.search.query(surface);
        query.timer = None;
        if query.text.trim().is_empty() || matches!(query.status, Status::Loading | Status::Ready) {
            return;
        }
        let text = query.text.trim().to_owned();
        self.search.next_request += 1;
        let request = self.search.next_request;
        let query = self.search.query(surface);
        query.request = Some(request);
        query.status = Status::Loading;
        cx.emit(UiEvent::Search {
            request,
            query: text,
        });
        cx.notify();
    }

    pub fn set_search_results(
        &mut self,
        request: u64,
        result: Result<Vec<MediaCard>, String>,
        cx: &mut Context<Self>,
    ) {
        let query = if self.search.quick.request == Some(request) {
            self.search.selected = match (
                self.search
                    .selected
                    .and_then(|index| self.search.quick.results.get(index)),
                &result,
            ) {
                (Some(selected), Ok(rows)) => rows
                    .iter()
                    .take(SUGGESTION_LIMIT)
                    .position(|row| row.id == selected.id),
                _ => None,
            };
            if let Some(index) = self.search.selected {
                self.search.suggestions_scroll.scroll_to_item(index);
            }
            &mut self.search.quick
        } else if self.search.page.request == Some(request) {
            &mut self.search.page
        } else {
            return;
        };
        match result {
            Ok(rows) => {
                query.results = rows;
                query.status = Status::Ready;
            }
            Err(message) => {
                query.request = None;
                query.status = Status::Error(message);
            }
        }
        cx.notify();
    }

    pub(super) fn submit_home_search(&mut self, cx: &mut Context<Self>) {
        if !self.catalog_enabled() {
            return;
        }
        let Some(text) = self
            .inputs
            .as_ref()
            .map(|inputs| inputs.home_search.read(cx).value().to_owned())
        else {
            return;
        };
        if !text.trim().is_empty() {
            if self.replace_search_text(Surface::Page, text, cx) {
                self.sync_page_search_input(cx);
            }
            self.show_section(Section::Search, cx);
        }
    }

    pub(super) fn show_search_page(&mut self, cx: &mut Context<Self>) {
        self.search.focus = true;
        self.start_search(Surface::Page, cx);
        cx.notify();
    }

    pub(super) fn submit_search(&mut self, cx: &mut Context<Self>) {
        if self.search.quick_open {
            if !self.search.quick.text.trim().is_empty() {
                self.promote_quick_search(cx);
                self.show_section(Section::Search, cx);
            }
        } else {
            self.start_search(Surface::Page, cx);
        }
    }

    pub(super) fn retry_search(&mut self, cx: &mut Context<Self>) {
        let surface = if self.search.quick_open {
            Surface::Quick
        } else {
            Surface::Page
        };
        self.start_search(surface, cx);
    }

    pub(super) fn submit_quick_search(&mut self, cx: &mut Context<Self>) {
        if let Some(index) = self.search.selected
            && let Some(media) = self.search.quick.results.get(index)
        {
            self.run_command(&Command::Emit(UiEvent::OpenMedia(media.id.clone())), cx);
        } else {
            self.submit_search(cx);
        }
    }

    pub(super) fn move_search_cursor(&mut self, down: bool, cx: &mut Context<Self>) {
        let count = self.search.quick.results.len().min(SUGGESTION_LIMIT);
        if count == 0 {
            return;
        }
        let index = match self.search.selected {
            Some(index) if down => (index + 1).min(count - 1),
            Some(0) => {
                self.search.selected = None;
                cx.notify();
                return;
            }
            Some(index) => index - 1,
            None if down => 0,
            None => count - 1,
        };
        self.search.selected = Some(index);
        self.search.suggestions_scroll.scroll_to_item(index);
        cx.notify();
    }

    pub(super) fn search_page(&self, width: f32, cx: &mut Context<Self>) -> Div {
        let palette = self.palette;
        let layout = Layout::new(width);
        let query = &self.search.page;
        let header = page(palette, layout)
            .pb_4()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_3()
                    .mb_3()
                    .child(page_title(
                        self.language().text("Результаты поиска", "Search results"),
                    ))
                    .when(
                        matches!(query.status, Status::Ready) && !query.results.is_empty(),
                        |row| {
                            row.child(
                                body(palette, query.results.len().to_string())
                                    .px_2()
                                    .py_1()
                                    .rounded_md()
                                    .bg(rgb(palette.elevated)),
                            )
                        },
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(self.spatial_input(
                        div().id("page-title-input").flex_1().min_w_0(),
                        self.search_input(Surface::Page).unwrap(),
                        true,
                        cx,
                    ))
                    .on_key_down(cx.listener(|view, event: &KeyDownEvent, _, cx| {
                        if event.keystroke.key == "enter" && !event.is_held {
                            view.submit_search(cx);
                            cx.stop_propagation();
                        }
                    })),
            );
        let results = page(palette, layout)
            .pt_0()
            .children(self.search_feedback(query, cx))
            .when(!query.results.is_empty(), |content| {
                content.child(
                    div()
                        .grid()
                        .grid_cols(layout.columns as u16)
                        .gap_x(px(14.))
                        .gap_y(px(24.))
                        .children(query.results.iter().map(|media| {
                            self.cinema_card(
                                media,
                                layout.card_width(),
                                true,
                                UiEvent::OpenMedia(media.id.clone()),
                                cx,
                            )
                        })),
                )
            });
        div().size_full().flex().flex_col().child(header).child(
            self.spatial.scroll(
                div()
                    .id("title-search-results")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(results),
                &self.search.page_scroll,
            ),
        )
    }

    fn search_feedback(&self, query: &Query, cx: &mut Context<Self>) -> Option<Div> {
        let palette = self.palette;
        let message = match &query.status {
            Status::Idle if query.text.trim().is_empty() => self.language().text(
                "Введите название фильма или сериала.",
                "Enter the name of a movie or TV show.",
            ),
            Status::Idle | Status::Loading => self.language().text("Поиск…", "Searching…"),
            Status::Ready if query.results.is_empty() => {
                self.language().text("Ничего не найдено", "No results")
            }
            Status::Ready => return None,
            Status::Error(message) => {
                return Some(
                    tonal_panel(palette)
                        .items_start()
                        .child(body(palette, message.clone()))
                        .child(self.button(
                            "title-search-retry",
                            self.language().text("Повторить", "Retry"),
                            Command::RetrySearch,
                            false,
                            true,
                            cx,
                        )),
                );
            }
        };
        Some(body(palette, message))
    }

    pub(super) fn search_dialog(&self, width: f32, height: f32, cx: &mut Context<Self>) -> Div {
        let palette = self.palette;
        let query = &self.search.quick;
        let header = div()
            .flex()
            .items_center()
            .gap(px(11.))
            .h(px(56.))
            .px(px(16.))
            .child(icon("search", 20., palette.muted))
            .child(self.spatial_input(
                div().id("quick-title-input").flex_1().min_w_0(),
                self.search_input(Surface::Quick).unwrap(),
                true,
                cx,
            ))
            .child(self.button(
                "quick-search-submit",
                self.language().text("Найти", "Find"),
                Command::Search,
                true,
                !query.text.trim().is_empty(),
                cx,
            ));
        let content = div()
            .id("search-suggestions")
            .overflow_y_scroll()
            .px(px(7.))
            .pb(px(8.))
            .children(
                self.search_feedback(query, cx)
                    .map(|feedback| div().p_2().child(feedback)),
            )
            .children(query.results.iter().take(SUGGESTION_LIMIT).enumerate().map(
                |(index, media)| {
                    let selected = self.search.selected == Some(index);
                    let event = UiEvent::OpenMedia(media.id.clone());
                    let enabled = self.accepts(&event);
                    self.action(
                        (ElementId::from("search-result"), media.id.clone()),
                        Command::Emit(event),
                        enabled,
                        cx,
                    )
                    .flex()
                    .items_center()
                    .gap(px(11.))
                    .h(px(58.))
                    .px(px(9.))
                    .when(enabled, |row| {
                        row.hover(move |style| {
                            style.bg(rgb(if selected {
                                palette.selected_hover
                            } else {
                                palette.hover
                            }))
                        })
                    })
                    .when(selected, |row| row.bg(rgb(palette.selected)))
                    .child(self.cinema_poster(media, 31.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .truncate()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(media.title.clone()),
                            )
                            .child(body(
                                palette,
                                super::cinema::metadata(self.language(), media),
                            )),
                    )
                },
            ));
        let footer = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(16.))
            .min_h(px(35.))
            .px(px(14.))
            .py(px(7.))
            .bg(rgb(palette.panel))
            .child(hint(
                palette,
                "↑ ↓",
                self.language().text("Выбрать", "Select"),
            ))
            .child(hint(
                palette,
                "↵",
                if self.search.selected.is_some() {
                    self.language().text("Открыть", "Open")
                } else {
                    self.language().text("Все результаты", "All results")
                },
            ))
            .child(hint(
                palette,
                "Esc",
                self.language().text("Закрыть", "Close"),
            ));
        modal::surface(
            palette,
            width,
            height,
            (640., 480.),
            header,
            self.spatial
                .scroll(content, &self.search.suggestions_scroll),
            footer,
        )
    }
}

fn keycap(palette: Palette, label: &'static str) -> Div {
    div()
        .rounded(px(3.))
        .bg(rgb(palette.elevated))
        .border_1()
        .border_color(rgb(palette.border))
        .px(px(5.))
        .py(px(2.))
        .text_size(px(10.))
        .text_color(rgb(palette.muted))
        .child(label)
}

fn hint(palette: Palette, key: &'static str, label: &'static str) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(4.))
        .text_size(px(10.))
        .text_color(rgb(palette.muted))
        .child(keycap(palette, key))
        .child(label)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::{cell::RefCell, rc::Rc};

    use super::*;

    fn cards() -> Vec<MediaCard> {
        (0..12)
            .map(|index| {
                let (kind, slug) = if index % 2 == 0 {
                    (MediaKind::Movie, "movie")
                } else {
                    (MediaKind::Series, "show")
                };
                MediaCard {
                    id: format!("trakt:{slug}:{index}"),
                    title: format!("Test title {index}"),
                    kind,
                    ..MediaCard::default()
                }
            })
            .collect()
    }

    fn setup(cx: &mut gpui::App) -> Entity<KadrView> {
        cx.new(|cx| {
            let mut view = KadrView::new();
            view.init_inputs(cx);
            view.set_settings(true, SettingsValues::default(), cx);
            view
        })
    }

    fn enter_text(view: &Entity<KadrView>, surface: Surface, text: &str, cx: &mut gpui::App) {
        let input = view.read(cx).search_input(surface).unwrap().clone();
        input.update(cx, |input, cx| input.set_value(text.into(), cx));
    }

    #[test]
    fn enter_and_find_promote_the_quick_query_before_during_and_after_loading() {
        gpui::Application::headless().run(|cx| {
            let view = setup(cx);
            for step in 0..5 {
                view.update(cx, |view, cx| view.run_command(&Command::OpenSearch, cx));
                enter_text(&view, Surface::Quick, "  Test query  ", cx);
                view.update(cx, |view, cx| {
                    assert!(view.search.quick.timer.is_some());
                    assert_eq!(view.page(), Section::Home);
                    if step > 0 {
                        view.start_search(Surface::Quick, cx);
                    }
                    let request = view.search.quick.request;
                    if step > 1 {
                        view.set_search_results(request.unwrap(), Ok(cards()), cx);
                        assert_eq!(view.search.selected, None);
                    }
                    if step == 3 {
                        view.move_search_cursor(true, cx);
                        view.run_command(&Command::Search, cx);
                    } else {
                        if step == 4 {
                            view.move_search_cursor(true, cx);
                            view.move_search_cursor(false, cx);
                            assert_eq!(view.search.selected, None);
                        }
                        view.submit_quick_search(cx);
                    }
                    let page = &view.search.page;
                    assert_eq!(page.text, "  Test query  ");
                    assert!(page.timer.is_none());
                    assert_eq!(page.request, Some(view.search.next_request));
                    if let Some(request) = request {
                        assert_eq!(page.request, Some(request));
                    } else {
                        assert_eq!(page.request, Some(1));
                    }
                    assert_eq!(view.page(), Section::Search);
                    assert!(!view.search.quick_open);
                    assert!(!view.has_detail_preview());
                    let request = page.request.unwrap();
                    view.set_search_results(request, Ok(cards()), cx);
                    assert_eq!(view.search.page.results, cards());
                    view.search.focus = false;
                    view.run_command(&Command::OpenSearch, cx);
                    assert!(view.search.focus);
                    assert!(!view.search.quick_open);
                    view.show_section(Section::Home, cx);
                });
            }

            let home = view.read(cx).inputs.as_ref().unwrap().home_search.clone();
            home.update(cx, |input, cx| input.set_value("Home query".into(), cx));
            view.update(cx, |view, cx| {
                view.run_command(&Command::HomeSearch, cx);
                assert_eq!(view.page(), Section::Search);
                assert_eq!(view.search.page.text, "Home query");
                assert!(matches!(view.search.page.status, Status::Loading));
            });
            cx.spawn(async |cx| cx.update(|cx| cx.quit()).unwrap())
                .detach();
        });
    }

    #[test]
    fn opening_a_suggestion_preserves_the_page_through_detail_retry_and_back() {
        gpui::Application::headless().run(|cx| {
            let view = setup(cx);
            for keyboard in [true, false] {
                view.update(cx, |view, cx| view.run_command(&Command::OpenSearch, cx));
                enter_text(&view, Surface::Quick, "Original", cx);
                view.update(cx, |view, cx| {
                    view.start_search(Surface::Quick, cx);
                    let request = view.search.quick.request.unwrap();
                    let results = cards();
                    let card = results[4].clone();
                    view.set_search_results(request, Ok(results.clone()), cx);
                    if keyboard {
                        assert_eq!(view.search.selected, None);
                        view.move_search_cursor(true, cx);
                        assert_eq!(view.search.selected, Some(0));
                        for _ in 0..6 {
                            view.move_search_cursor(true, cx);
                        }
                        assert_eq!(view.search.selected, Some(4));
                        let mut refreshed = results.clone();
                        refreshed.swap(1, 4);
                        view.set_search_results(request, Ok(refreshed), cx);
                        assert_eq!(view.search.selected, Some(1));
                        view.set_search_results(request, Ok(results.clone()), cx);
                        assert_eq!(view.search.selected, Some(4));
                        view.submit_quick_search(cx);
                    } else {
                        view.run_command(&Command::Emit(UiEvent::OpenMedia(card.id.clone())), cx);
                    }
                    assert_eq!(view.page(), Section::Search);
                    let first = view.navigation_revision();
                    assert_eq!(view.loading_detail(first), Some(card.id.as_str()));
                    assert_eq!(view.detail_preview.as_ref().unwrap().title, card.title);

                    view.set_detail_error("Network unavailable", cx);
                    view.run_command(&Command::RetryDetail, cx);
                    let retry = view.navigation_revision();
                    assert!(view.loading_detail(first).is_none());
                    assert_eq!(view.loading_detail(retry), Some(card.id.as_str()));

                    // A new quick search over a loading card leaves its navigation
                    // and the results underneath it intact.
                    view.search
                        .page_scroll
                        .set_offset(gpui::point(px(0.), px(-240.)));
                    view.search_shortcut(cx);
                    view.search_text_changed(Surface::Quick, "Other".into(), cx);
                    view.start_search(Surface::Quick, cx);
                    view.run_command(&Command::CloseOverlay, cx);
                    assert_eq!(view.loading_detail(retry), Some(card.id.as_str()));
                    view.finish_detail(card, cx);
                    assert!(view.detail_visible());
                    view.run_command(&Command::BackToResults, cx);

                    assert_eq!(view.page(), Section::Search);
                    assert!(!view.search.quick_open);
                    assert!(!view.detail_visible());
                    assert_eq!(view.search.page.text, "Original");
                    assert_eq!(view.search.page.results, results);
                    assert_eq!(view.search.page_scroll.offset().y, px(-240.));
                    view.show_section(Section::Home, cx);
                });
            }
            cx.spawn(async |cx| cx.update(|cx| cx.quit()).unwrap())
                .detach();
        });
    }

    #[test]
    fn fast_edits_clear_stale_results_and_retry_or_disable_the_current_request() {
        gpui::Application::headless().run(|cx| {
            let view = setup(cx);
            let events = Rc::new(RefCell::new(Vec::new()));
            let subscription = cx.subscribe(&view, {
                let events = events.clone();
                move |_, event, _| events.borrow_mut().push(event.clone())
            });
            view.update(cx, |view, cx| view.run_command(&Command::OpenSearch, cx));
            enter_text(&view, Surface::Quick, "Q", cx);
            enter_text(&view, Surface::Quick, "Query", cx);
            assert!(events.borrow().is_empty());

            cx.spawn(async move |cx| {
                let _subscription = subscription;
                cx.background_executor()
                    .timer(DEBOUNCE + Duration::from_millis(50))
                    .await;
                cx.update(|cx| {
                    assert_eq!(
                        events.borrow().as_slice(),
                        [UiEvent::Search {
                            request: 1,
                            query: "Query".into()
                        }]
                    );
                    view.update(cx, |view, cx| {
                        view.set_search_results(1, Ok(cards()), cx);
                        view.move_search_cursor(true, cx);
                        assert_eq!(view.search.selected, Some(0));
                    });
                    enter_text(&view, Surface::Quick, "", cx);
                })
                .unwrap();
                cx.update(|cx| {
                    view.update(cx, |view, cx| {
                        assert_eq!(view.search.selected, None);
                        assert!(view.search.quick.results.is_empty());
                        assert!(view.search.quick.timer.is_none());
                        view.submit_quick_search(cx);
                        view.set_search_results(1, Ok(cards()), cx);
                        assert!(view.search.quick.results.is_empty());
                        assert_eq!(view.page(), Section::Home);
                    })
                })
                .unwrap();
                assert_eq!(
                    events.borrow().last(),
                    Some(&UiEvent::CancelSearch { request: 1 })
                );

                cx.update(|cx| enter_text(&view, Surface::Quick, "Retry", cx))
                    .unwrap();
                cx.update(|cx| {
                    view.update(cx, |view, cx| {
                        view.start_search(Surface::Quick, cx);
                        view.set_search_results(2, Err("Network unavailable".into()), cx);
                        assert!(matches!(&view.search.quick.status, Status::Error(_)));
                        view.run_command(&Command::RetrySearch, cx);
                        assert!(view.search.quick_open);
                        assert_eq!(view.search.quick.request, Some(3));
                        view.set_search_results(2, Ok(cards()), cx);
                        assert!(view.search.quick.results.is_empty());
                        view.submit_quick_search(cx);
                        assert_eq!(view.search.page.request, Some(3));
                        view.set_search_results(3, Ok(Vec::new()), cx);
                        assert!(matches!(&view.search.page.status, Status::Ready));
                        assert!(view.search.page.results.is_empty());
                    })
                })
                .unwrap();

                cx.update(|cx| enter_text(&view, Surface::Page, "Disable", cx))
                    .unwrap();
                cx.update(|cx| {
                    view.update(cx, |view, cx| {
                        view.run_command(&Command::Search, cx);
                        assert_eq!(view.search.page.request, Some(4));
                        view.set_settings(
                            true,
                            SettingsValues {
                                catalog_enabled: false,
                                ..SettingsValues::default()
                            },
                            cx,
                        );
                        view.set_search_results(4, Ok(cards()), cx);
                        assert_eq!(view.page(), Section::Home);
                        assert!(!view.search.quick_open);
                        assert!(view.search.page.results.is_empty());
                    })
                })
                .unwrap();
                assert_eq!(
                    events.borrow().last(),
                    Some(&UiEvent::CancelSearch { request: 4 })
                );
                cx.update(|cx| cx.quit()).unwrap();
            })
            .detach();
        });
    }

    #[test]
    fn results_use_the_catalog_grid_at_narrow_and_wide_widths() {
        for (width, columns) in [(240., 1), (1120., 6)] {
            let layout = Layout::new(width);
            assert_eq!(layout.columns, columns);
            assert!(layout.card_width() > 0.);
            let results = cards();
            let rows = results.chunks(layout.columns).collect::<Vec<_>>();
            assert_eq!(rows.len(), results.len().div_ceil(columns));
            assert_eq!(rows.concat(), results);
        }
    }
}

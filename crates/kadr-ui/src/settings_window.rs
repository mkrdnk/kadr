//! A standalone settings view. Subscribe to its intents before presenting it.
//! The controller provides snapshots, reports apply results and handles actions.

mod downloads;
mod fields;
mod layout;
mod model;
mod navigation;
mod remote;

pub use model::*;

use std::collections::{HashMap, HashSet};

use gpui::{
    AppContext, Context, Entity, EventEmitter, FocusHandle, Focusable, KeyDownEvent, ScrollHandle,
    Subscription, Window, point, px,
};

use crate::{
    Language, Palette, RateLimit,
    input::TextInput,
    spatial::{Direction, SpatialFocus},
};
use downloads::DownloadClearPreviewState;
use fields::{Draft, EditField, Setting};

pub const fn settings_window_title(language: Language) -> &'static str {
    language.text("Настройки — kadr", "Settings — kadr")
}

fn search_placeholder(language: Language) -> &'static str {
    language.text("Поиск настроек", "Search settings")
}

#[derive(Clone)]
enum Command {
    ConnectTrakt,
    Change(SettingsChange),
    Action(SettingsAction),
    Remote(SettingsRemoteIntent),
    Custom(EditField),
    Save(EditField),
    ToggleRemoteInterfaces,
    Section(SettingsSection),
    Cancel,
    Confirm,
    ClearOldCache,
}

enum Confirmation {
    Action(SettingsAction),
    Torrents(bool),
    CacheFolder {
        effective: String,
        selected: String,
    },
    ClearDownloads {
        request: SettingsDownloadClearRequest,
        preview: SettingsDownloadClearPreview,
    },
}

struct Editor {
    input: Entity<TextInput>,
    draft: Draft,
    _blur_listener: Subscription,
    _remote_listeners: Option<(Subscription, Subscription)>,
}

struct Controls {
    search: Entity<TextInput>,
    root: FocusHandle,
    cancel: FocusHandle,
    confirm: FocusHandle,
    clear_old_cache: FocusHandle,
    remote_interface_selector: FocusHandle,
    navigation: HashMap<SettingsSection, FocusHandle>,
    rows: HashMap<Setting, FocusHandle>,
    editors: HashMap<EditField, Editor>,
    _search_listener: Subscription,
    _appearance_listener: Subscription,
}

/// Reusable native-window content. File, engine, clipboard and system actions
/// are requested through [SettingsIntent].
pub struct SettingsWindow {
    model: SettingsModel,
    palette: Palette,
    keyboard_focus: bool,
    section: SettingsSection,
    spatial: SpatialFocus,
    controls: Option<Controls>,
    query: String,
    scroll: ScrollHandle,
    navigation_scroll: ScrollHandle,
    confirmation_scroll: ScrollHandle,
    visible_rows: Vec<(usize, Setting)>,
    field_status: HashMap<SettingsField, SettingsStatus>,
    next_session: HashSet<SettingsField>,
    action_status: HashMap<SettingsAction, SettingsStatus>,
    download_clear_preview: DownloadClearPreviewState,
    next_download_clear_request: u64,
    custom: HashSet<EditField>,
    confirmation: Option<Confirmation>,
    choose_trakt_import: bool,
    remote_interfaces_open: bool,
    return_focus: Option<FocusHandle>,
    focus_editor: Option<EditField>,
}

impl EventEmitter<SettingsIntent> for SettingsWindow {}

impl SettingsWindow {
    pub fn language(&self) -> Language {
        self.model.values.language
    }

    pub fn new(model: SettingsModel) -> Self {
        Self {
            model,
            palette: Palette::default(),
            keyboard_focus: false,
            section: SettingsSection::default(),
            spatial: SpatialFocus::default(),
            controls: None,
            query: String::new(),
            scroll: ScrollHandle::new(),
            navigation_scroll: ScrollHandle::new(),
            confirmation_scroll: ScrollHandle::new(),
            visible_rows: Vec::new(),
            field_status: HashMap::new(),
            next_session: HashSet::new(),
            action_status: HashMap::new(),
            download_clear_preview: DownloadClearPreviewState::default(),
            next_download_clear_request: 0,
            custom: HashSet::new(),
            confirmation: None,
            choose_trakt_import: false,
            remote_interfaces_open: false,
            return_focus: None,
            focus_editor: None,
        }
    }

    pub fn with_section(mut self, section: SettingsSection) -> Self {
        self.section = section;
        self
    }

    pub fn section(&self) -> SettingsSection {
        self.section
    }

    /// Also used for deep links. Navigation clears an active search.
    pub fn select_section(&mut self, section: SettingsSection, cx: &mut Context<Self>) {
        self.remote_interfaces_open = false;
        if self.section != section {
            self.section = section;
            cx.emit(SettingsIntent::SectionSelected(section));
        }
        if !self.query.is_empty() {
            self.query.clear();
            if let Some(controls) = &self.controls {
                controls
                    .search
                    .update(cx, |input, cx| input.set_value(String::new(), cx));
            }
        }
        self.reset_scroll();
        cx.notify();
    }

    /// Publish the acknowledged snapshot before reporting a successful result.
    /// An unrelated snapshot preserves any input the user is still editing.
    pub fn update_model(&mut self, model: SettingsModel, cx: &mut Context<Self>) {
        if self.model.remote.status != model.remote.status {
            self.action_status
                .remove(&SettingsAction::CopyRemoteAddress);
        }
        self.custom.retain(|edit| match edit {
            EditField::Download => self.model.values.download == model.values.download,
            EditField::Upload => self.model.values.upload == model.values.upload,
            EditField::CacheLimit => self.model.values.cache_limit == model.values.cache_limit,
            _ => false,
        });
        if let Some(controls) = &mut self.controls {
            let language = model.values.language;
            let language_changed = self.model.values.language != language;
            if language_changed {
                controls.search.update(cx, |input, cx| {
                    input.set_placeholder(search_placeholder(language), cx)
                });
            }
            for (&field, editor) in &mut controls.editors {
                if language_changed {
                    editor.input.update(cx, |input, cx| {
                        input.set_placeholder(field.placeholder(language), cx)
                    });
                }
                let incoming = field.value(&model);
                if editor
                    .draft
                    .synchronize(editor.input.read(cx).value(), incoming)
                {
                    editor.input.update(cx, |input, cx| {
                        input.set_value(editor.draft.baseline.clone(), cx)
                    });
                }
            }
        }
        self.model = model;
        cx.notify();
    }

    pub fn set_deferred_fields(&mut self, fields: &[SettingsField], cx: &mut Context<Self>) {
        self.next_session = fields.iter().copied().collect();
        cx.notify();
    }

    fn field_status(&self, field: SettingsField) -> Option<&SettingsStatus> {
        match self.field_status.get(&field) {
            status @ Some(SettingsStatus::Applying | SettingsStatus::Error(_)) => status,
            _ if self.next_session.contains(&field) => Some(&SettingsStatus::NextSession),
            Some(SettingsStatus::NextSession) => Some(&SettingsStatus::Applied),
            status => status,
        }
    }

    pub fn set_field_status(
        &mut self,
        field: SettingsField,
        status: SettingsStatus,
        cx: &mut Context<Self>,
    ) {
        if let Some(controls) = &mut self.controls
            && let Some(edit) = EditField::ALL
                .into_iter()
                .find(|edit| edit.field() == field)
        {
            let editor = controls.editors.get_mut(&edit).expect("editor initialized");
            if status != SettingsStatus::Applying {
                editor.draft.submitted = None;
            }
        }
        self.field_status.insert(field, status);
        cx.notify();
    }

    pub fn set_action_status(
        &mut self,
        action: SettingsAction,
        status: SettingsStatus,
        cx: &mut Context<Self>,
    ) {
        if matches!(
            status,
            SettingsStatus::Applied | SettingsStatus::NextSession
        ) {
            match action {
                SettingsAction::Reset(section) => self.reset_drafts(Some(section), cx),
                SettingsAction::RecoverConfig => self.reset_drafts(None, cx),
                _ => {}
            }
        }
        self.action_status.insert(action, status);
        cx.notify();
    }

    fn reset_drafts(&mut self, section: Option<SettingsSection>, cx: &mut Context<Self>) {
        let included =
            |field: SettingsField| section.is_none_or(|section| field.section() == section);
        self.custom.retain(|edit| !included(edit.field()));
        self.field_status.retain(|&field, _| !included(field));
        if let Some(controls) = &mut self.controls {
            for (&field, editor) in &mut controls.editors {
                if included(field.field()) {
                    editor.draft.submitted = None;
                    editor.input.update(cx, |input, cx| {
                        input.set_value(editor.draft.baseline.clone(), cx)
                    });
                }
            }
        }
    }

    fn controls(&self) -> &Controls {
        self.controls.as_ref().expect("settings initialized")
    }

    fn initialize(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.controls.is_some() {
            return;
        }
        // The text input uses the same IME and keyboard bindings as the shell.
        // Register once for standalone use even when the shell was never shown.
        if cx.try_global::<InputBindings>().is_none() {
            crate::input::init(cx);
            cx.set_global(InputBindings);
        }
        let search = cx.new(|cx| TextInput::search(search_placeholder(self.language()), cx));
        let search_listener = cx.observe(&search, |view, input, cx| {
            let value = input.read(cx).value();
            if view.query != value {
                view.query = value.into();
                view.remote_interfaces_open = false;
                view.reset_scroll();
                cx.notify();
            }
        });
        let navigation = SettingsSection::ALL
            .into_iter()
            .map(|section| (section, cx.focus_handle().tab_index(0).tab_stop(true)))
            .collect();
        let rows = SettingsSection::ALL
            .into_iter()
            .flat_map(fields::settings)
            .map(|&setting| (setting, cx.focus_handle().tab_stop(false)))
            .collect();
        let editors = EditField::ALL
            .into_iter()
            .map(|field| {
                let baseline = field.value(&self.model);
                let input = cx.new(|cx| {
                    TextInput::new(baseline.clone(), field.placeholder(self.language()), cx)
                });
                let focus = input.read(cx).focus_handle(cx);
                let blur_listener = cx.on_blur(&focus, window, move |view, _, cx| {
                    let editor = &view.controls().editors[&field];
                    if editor.input.read(cx).value() != editor.draft.baseline {
                        view.save(field, cx);
                    }
                    if field.remote_text_id().is_some() {
                        cx.notify();
                    }
                });
                let remote_listeners = field.remote_text_id().map(|_| {
                    (
                        cx.on_focus(&focus, window, |_, _, cx| cx.notify()),
                        cx.observe(&input, |_, _, cx| cx.notify()),
                    )
                });
                let draft = Draft {
                    baseline,
                    submitted: None,
                };
                (
                    field,
                    Editor {
                        input,
                        draft,
                        _blur_listener: blur_listener,
                        _remote_listeners: remote_listeners,
                    },
                )
            })
            .collect();
        cx.focus_view(&search, window);
        self.controls = Some(Controls {
            search,
            root: cx.focus_handle(),
            cancel: cx.focus_handle().tab_stop(true),
            confirm: cx.focus_handle().tab_stop(true),
            clear_old_cache: cx.focus_handle().tab_stop(true),
            remote_interface_selector: cx.focus_handle().tab_index(0).tab_stop(true),
            navigation,
            rows,
            editors,
            _search_listener: search_listener,
            _appearance_listener: cx
                .observe_window_appearance(window, |_, window, _| window.refresh()),
        });
    }

    fn reset_scroll(&self) {
        self.scroll.set_offset(point(px(0.), px(0.)));
    }

    fn field_available(&self, field: SettingsField) -> bool {
        self.model.config_error.is_none()
            && self.field_status.get(&field) != Some(&SettingsStatus::Applying)
            && self
                .action_status
                .get(&SettingsAction::Reset(field.section()))
                != Some(&SettingsStatus::Applying)
    }

    fn action_available(&self, action: SettingsAction) -> bool {
        if self.action_status.get(&action) == Some(&SettingsStatus::Applying) {
            return false;
        }
        match action {
            SettingsAction::Reset(section) => {
                self.model.config_error.is_none()
                    && !self.field_status.iter().any(|(field, status)| {
                        field.section() == section && *status == SettingsStatus::Applying
                    })
                    && (section != SettingsSection::Cache
                        || [
                            SettingsAction::ChooseCacheFolder,
                            SettingsAction::ChooseDownloadsFolder,
                        ]
                        .into_iter()
                        .all(|action| {
                            self.action_status.get(&action) != Some(&SettingsStatus::Applying)
                        }))
            }
            SettingsAction::RecoverConfig => self.model.config_error.is_some(),
            SettingsAction::TraktLogin(_) | SettingsAction::ClearHistory => {
                !self.model.playback_active
            }
            SettingsAction::ChooseCacheFolder => self.field_available(SettingsField::CacheFolder),
            SettingsAction::OpenCacheFolder => self.model.cache_folder.is_some(),
            SettingsAction::ChooseDownloadsFolder => {
                self.model.config_error.is_none()
                    && self
                        .action_status
                        .get(&SettingsAction::Reset(SettingsSection::Cache))
                        != Some(&SettingsStatus::Applying)
            }
            SettingsAction::ClearDownloads => {
                self.model.downloads_clear_available
                    && !matches!(
                        self.download_clear_preview,
                        DownloadClearPreviewState::Pending(_)
                    )
            }
            SettingsAction::OpenConfig | SettingsAction::CopyConfigPath => {
                self.model.config_path.is_some()
            }
            SettingsAction::CopyRemoteAddress => {
                self.model.values.remote_enabled
                    && matches!(
                        self.model.remote.status,
                        SettingsRemoteStatus::Listening { .. }
                    )
            }
            _ => true,
        }
    }

    fn emit_change(&mut self, change: SettingsChange, cx: &mut Context<Self>) {
        self.set_field_status(change.field(), SettingsStatus::Applying, cx);
        cx.emit(SettingsIntent::Change(change));
    }

    fn emit_action(&mut self, action: SettingsAction, cx: &mut Context<Self>) {
        self.set_action_status(action, SettingsStatus::Applying, cx);
        cx.emit(SettingsIntent::Action(action));
    }

    pub fn confirm_cache_folder(
        &mut self,
        effective: String,
        selected: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.confirmation.is_some() {
            return false;
        }
        self.open_confirmation(
            Confirmation::CacheFolder {
                effective,
                selected,
            },
            window,
            cx,
        );
        true
    }

    fn open_confirmation(
        &mut self,
        confirmation: Confirmation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.return_focus = window.focused(cx);
        self.confirmation_scroll.set_offset(point(px(0.), px(0.)));
        let controls = self.controls();
        let default_focus = match confirmation {
            Confirmation::CacheFolder { .. } => &controls.confirm,
            _ => &controls.cancel,
        };
        window.focus(default_focus);
        self.confirmation = Some(confirmation);
        self.spatial.set_scope(navigation::CONFIRMATION_SCOPE);
        cx.notify();
    }

    fn close_confirmation(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Confirmation> {
        self.spatial.set_scope(navigation::SETTINGS_SCOPE);
        self.spatial.clear(window);
        if let Some(focus) = self.return_focus.take() {
            window.focus(&focus);
        }
        cx.notify();
        self.confirmation.take()
    }

    fn change(&mut self, change: SettingsChange, window: &mut Window, cx: &mut Context<Self>) {
        if !self.field_available(change.field()) {
            return;
        }
        if matches!(change, SettingsChange::RemoteInterface(_)) {
            self.close_remote_interfaces(window, cx);
        }
        let custom = match &change {
            SettingsChange::Download(RateLimit::Paused | RateLimit::Unlimited) => {
                Some(EditField::Download)
            }
            SettingsChange::Upload(RateLimit::Paused | RateLimit::Unlimited) => {
                Some(EditField::Upload)
            }
            SettingsChange::CacheLimit(SettingsCacheLimit::Auto) => Some(EditField::CacheLimit),
            _ => None,
        };
        if let Some(edit) = custom {
            self.custom.remove(&edit);
            cx.notify();
        }
        if change.matches(&self.model.values) {
            return;
        }
        match change {
            SettingsChange::TorrentsEnabled(enable) if enable || self.model.playback_active => {
                self.open_confirmation(Confirmation::Torrents(enable), window, cx);
            }
            _ => self.emit_change(change, cx),
        }
    }

    fn save(&mut self, field: EditField, cx: &mut Context<Self>) {
        if !self.field_available(field.field()) {
            return;
        }
        let value = self.controls().editors[&field]
            .input
            .read(cx)
            .value()
            .to_owned();
        match field.parse(&value, self.language()) {
            Ok(change) if change.matches(&self.model.values) => {
                let canonical = field.value(&self.model);
                self.controls().editors[&field]
                    .input
                    .update(cx, |input, cx| input.set_value(canonical, cx));
                self.set_field_status(field.field(), SettingsStatus::Idle, cx);
            }
            Ok(change) => {
                self.controls
                    .as_mut()
                    .expect("settings initialized")
                    .editors
                    .get_mut(&field)
                    .expect("editor initialized")
                    .draft
                    .submitted = Some(value);
                self.emit_change(change, cx);
            }
            Err(message) => {
                self.set_field_status(field.field(), SettingsStatus::Error(message.into()), cx)
            }
        }
    }

    fn editor_visible(&self, edit: EditField) -> bool {
        self.custom.contains(&edit)
            || match edit {
                EditField::Download => matches!(self.model.values.download, RateLimit::Bps(_)),
                EditField::Upload => matches!(self.model.values.upload, RateLimit::Bps(_)),
                EditField::CacheLimit => {
                    matches!(self.model.values.cache_limit, SettingsCacheLimit::Fixed(_))
                }
                _ => true,
            }
    }

    fn dispatch(&mut self, command: Command, window: &mut Window, cx: &mut Context<Self>) {
        if self.confirmation.is_some()
            && !matches!(
                command,
                Command::Cancel | Command::Confirm | Command::ClearOldCache
            )
        {
            return;
        }
        match command {
            Command::ConnectTrakt => {
                self.choose_trakt_import = !self.choose_trakt_import;
                cx.notify();
            }
            Command::Change(change) => self.change(change, window, cx),
            Command::Action(SettingsAction::ClearDownloads) => {
                if let Some(intent) = self.request_download_clear_preview() {
                    cx.emit(intent);
                    cx.notify();
                }
            }
            Command::Action(action) if self.action_available(action) => match action {
                SettingsAction::ClearCache
                | SettingsAction::ClearHistory
                | SettingsAction::Reset(_)
                | SettingsAction::RecoverConfig => {
                    self.open_confirmation(Confirmation::Action(action), window, cx);
                }
                SettingsAction::TraktLogin(_) => {
                    self.choose_trakt_import = false;
                    self.emit_action(action, cx);
                }
                _ => self.emit_action(action, cx),
            },
            Command::Action(_) => {}
            Command::Remote(intent) => {
                if self.remote_intent_available(intent) {
                    cx.emit(SettingsIntent::Remote(intent));
                }
            }
            Command::Custom(edit) if self.field_available(edit.field()) => {
                self.custom.insert(edit);
                self.focus_editor = Some(edit);
                cx.notify();
            }
            Command::Custom(_) => {}
            Command::Save(edit) => self.save(edit, cx),
            Command::ToggleRemoteInterfaces => {
                self.remote_interfaces_open = !self.remote_interfaces_open;
                cx.notify();
            }
            Command::Section(section) => self.select_section(section, cx),
            Command::Cancel => match self.close_confirmation(window, cx) {
                Some(Confirmation::CacheFolder { .. }) => {
                    cx.emit(SettingsIntent::CacheFolderChoice(
                        SettingsCacheFolderChoice::Cancel,
                    ));
                }
                Some(Confirmation::ClearDownloads { request, .. }) => {
                    cx.emit(self.finish_download_clear_confirmation(request, false));
                }
                _ => {}
            },
            Command::Confirm => match self.close_confirmation(window, cx) {
                Some(Confirmation::Action(action)) if self.action_available(action) => {
                    self.emit_action(action, cx);
                }
                Some(Confirmation::Torrents(enable))
                    if self.field_available(SettingsField::TorrentsEnabled) =>
                {
                    self.emit_change(SettingsChange::TorrentsEnabled(enable), cx);
                }
                Some(Confirmation::CacheFolder { .. }) => {
                    cx.emit(SettingsIntent::CacheFolderChoice(
                        SettingsCacheFolderChoice::Keep,
                    ));
                }
                Some(Confirmation::ClearDownloads { request, .. }) => {
                    cx.emit(self.finish_download_clear_confirmation(request, true));
                }
                _ => {}
            },
            Command::ClearOldCache => {
                if matches!(self.confirmation, Some(Confirmation::CacheFolder { .. })) {
                    self.close_confirmation(window, cx);
                    cx.emit(SettingsIntent::CacheFolderChoice(
                        SettingsCacheFolderChoice::Clear,
                    ));
                }
            }
        }
    }

    fn focused_row(&self, window: &Window, cx: &Context<Self>) -> Option<usize> {
        self.visible_rows.iter().find_map(|&(index, row)| {
            self.controls().rows[&row]
                .contains_focused(window, cx)
                .then_some(index)
        })
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "escape" if event.is_held => {}
            "escape" if self.confirmation.is_some() => {
                self.dispatch(Command::Cancel, window, cx);
            }
            "escape" if self.close_remote_interfaces(window, cx) => {}
            "escape" if !self.query.is_empty() => {
                self.spatial.clear(window);
                self.select_section(self.section, cx);
                cx.focus_view(&self.controls().search, window);
            }
            "escape" => cx.emit(SettingsIntent::Close),
            "tab" if self.confirmation.is_some() => {
                self.spatial.clear(window);
                let controls = self.controls();
                let buttons: &[_] = match self.confirmation {
                    Some(Confirmation::CacheFolder { .. }) => &[
                        &controls.confirm,
                        &controls.clear_old_cache,
                        &controls.cancel,
                    ],
                    Some(Confirmation::ClearDownloads { .. })
                        if !self.action_available(SettingsAction::ClearDownloads) =>
                    {
                        &[&controls.cancel]
                    }
                    _ => &[&controls.cancel, &controls.confirm],
                };
                let index = buttons
                    .iter()
                    .position(|button| button.is_focused(window))
                    .unwrap_or(buttons.len() - 1);
                let step = if event.keystroke.modifiers.shift {
                    buttons.len() - 1
                } else {
                    1
                };
                window.focus(buttons[(index + step) % buttons.len()]);
            }
            "tab" => {
                self.spatial.clear(window);
                let previous = self.focused_row(window, cx);
                if event.keystroke.modifiers.shift {
                    window.focus_prev();
                } else {
                    window.focus_next();
                }
                if let Some(index) = self.focused_row(window, cx)
                    && previous != Some(index)
                {
                    self.scroll.scroll_to_item(index);
                    cx.notify();
                }
            }
            "f" if self.confirmation.is_none() && event.keystroke.modifiers.secondary() => {
                cx.focus_view(&self.controls().search, window);
            }
            "down"
                if self.confirmation.is_none()
                    && self
                        .controls()
                        .search
                        .read(cx)
                        .focus_handle(cx)
                        .is_focused(window) =>
            {
                self.focus_first_result(window, cx);
            }
            "up" | "left" | "down" | "right" if !event.keystroke.modifiers.modified() => {
                let direction = match event.keystroke.key.as_str() {
                    "up" => Direction::Up,
                    "left" => Direction::Left,
                    "down" => Direction::Down,
                    _ => Direction::Right,
                };
                let navigation = &self.controls().navigation;
                if self.confirmation.is_none()
                    && let Some(index) = SettingsSection::ALL
                        .iter()
                        .position(|section| navigation[section].is_focused(window))
                {
                    let count = SettingsSection::ALL.len();
                    let offset = if matches!(direction, Direction::Up | Direction::Left) {
                        count - 1
                    } else {
                        1
                    };
                    let next = SettingsSection::ALL[(index + offset) % count];
                    self.spatial.clear(window);
                    window.focus(&navigation[&next]);
                    self.select_section(next, cx);
                } else if !self.keyboard_navigate(direction, window, cx) {
                    return;
                }
            }
            "enter" if !event.is_held && self.confirmation.is_none() => {
                let controls = self.controls();
                if controls.search.read(cx).focus_handle(cx).is_focused(window) {
                    self.focus_first_result(window, cx);
                } else if let Some((&edit, _)) = controls
                    .editors
                    .iter()
                    .find(|(_, editor)| editor.input.read(cx).focus_handle(cx).is_focused(window))
                {
                    self.save(edit, cx);
                } else {
                    return;
                }
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    fn close_remote_interfaces(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !std::mem::take(&mut self.remote_interfaces_open) {
            return false;
        }
        window.focus(&self.controls().remote_interface_selector);
        cx.notify();
        true
    }

    fn focus_first_result(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.query.trim().is_empty() {
            window.focus(&self.controls().navigation[&self.section]);
        } else if let Some(&(index, row)) = self.visible_rows.first() {
            window.focus(&self.controls().rows[&row]);
            self.scroll.scroll_to_item(index);
            cx.notify();
        }
    }
}

struct InputBindings;
impl gpui::Global for InputBindings {}

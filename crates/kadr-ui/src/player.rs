use std::{
    cell::Cell,
    sync::Arc,
    time::{Duration, Instant},
};

use gpui::{
    AnimationExt, Context, Div, FocusHandle, KeyDownEvent, MouseButton, ObjectFit, Render,
    RenderImage, SharedString, Stateful, Window, div, img, linear_color_stop, linear_gradient,
    prelude::*, px, rgb, rgba,
};

use super::{KadrView, UiEvent, icons::icon};

mod controls;
mod menus;
mod mini;
pub(super) mod remote;
mod timeline;
mod tracks;

const BUTTON: f32 = 42.;
const BUTTON_GAP: f32 = 3.;
const MINI_WIDTH: f32 = 384.;
const MINI_INSET: f32 = 20.;
const FADE: Duration = Duration::from_millis(150);

const IDLE: Duration = Duration::from_secs(3);
const FEEDBACK: Duration = Duration::from_millis(650);
const CLICK_DELAY: Duration = Duration::from_millis(500);

const BUSY_DELAY: Duration = Duration::from_millis(250);
const BUFFER_DETAIL_DELAY: Duration = Duration::from_secs(5);

#[derive(Clone, Copy)]
struct Transition {
    from: f32,
    to: f32,
    start: Instant,
}

impl Transition {
    fn new(visible: bool) -> Self {
        let value = f32::from(visible);
        Self {
            from: value,
            to: value,
            start: Instant::now(),
        }
    }

    fn value(self) -> f32 {
        let progress = (self.start.elapsed().as_secs_f32() / FADE.as_secs_f32()).min(1.);
        self.from + (self.to - self.from) * progress * (2. - progress)
    }

    fn update(&mut self, visible: bool, window: &Window) -> f32 {
        let target = f32::from(visible);
        if self.to != target {
            *self = Self {
                from: self.value(),
                to: target,
                start: Instant::now(),
            };
        }
        let value = self.value();
        if value != target {
            window.request_animation_frame();
        }
        value
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Menu {
    Audio,
    Subtitles,
    Settings,
    Speed,
    Scale,
    Info,
    Captions,
    Episodes,
}

#[repr(u8)]
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Scale {
    #[default]
    Fit,
    Fill,
    Stretch,
}

impl Scale {
    fn fit(self) -> ObjectFit {
        match self {
            Self::Fit => ObjectFit::Contain,
            Self::Fill => ObjectFit::Cover,
            Self::Stretch => ObjectFit::Fill,
        }
    }
}

pub struct PlayerMedia {
    pub id: String,
    pub title: String,
    pub episode: Option<(u16, u16)>,
    pub source: String,
}

pub struct PlayerFrame {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlayerAction {
    TogglePause,
    Seek(u64),
    SeekRelative(i32),
    Volume(u8),
    ToggleMute,
    Audio(i64),
    Subtitle(Option<i64>),
    TorrentSubtitle(usize),
    Speed(u16),
    CaptionScale(u16),
    CaptionPosition(u8),
}

#[derive(Clone)]
pub struct PlayerTrack {
    pub id: i64,
    pub subtitle: bool,
    pub selected: bool,
    pub title: Option<String>,
    pub language: Option<String>,
    pub codec: Option<String>,
    pub channels: Option<i64>,
    pub forced: bool,
    pub hearing_impaired: bool,
}

#[derive(Default)]
pub struct PlayerState {
    pub position: Option<f64>,
    pub duration: Option<f64>,
    pub seekable: bool,
    pub paused: bool,
    pub muted: bool,
    pub buffering: bool,
    pub volume: f64,
    pub tracks: Vec<PlayerTrack>,
    pub subtitle_pending: Option<usize>,
    pub subtitle_error: bool,
    pub loaded: bool,
    pub seeking: bool,
    pub failed: bool,
    pub buffered: Vec<(f64, f64)>,
    pub chapters: Vec<(f64, String)>,
    pub speed: Option<f64>,
    pub caption_scale: Option<f64>,
    pub diagnostics: Vec<String>,
    pub dropped_frames: Option<i64>,
    pub buffer_seconds: Option<f64>,
}

pub(super) struct Player {
    pub(super) id: u64,
    media: PlayerMedia,
    episode_title: Option<String>,
    autoplay: Option<gpui::Task<()>>,
    autoplay_deadline: Option<Instant>,
    autoplay_cancelled: bool,
    fade: Transition,
    pub(super) expanded: bool,
    pub(super) completed: bool,
    pub(super) state: PlayerState,
    take_frame: Box<dyn Fn() -> Option<PlayerFrame>>,
    set_visible: Box<dyn Fn(bool)>,
    subtitles: Vec<(usize, String)>,
    menu: Option<Menu>,
    last_input: Instant,
    busy_since: Option<Instant>,
    volume_reveal: Cell<Transition>,
    overlay_hover: u8,
    volume_focus: gpui::FocusHandle,
    mini_focus: gpui::FocusHandle,
    mini_width: f32,
    mini_position: Option<gpui::Point<gpui::Pixels>>,
    menu_focus: gpui::FocusHandle,
    menu_trigger: Option<gpui::FocusHandle>,
    center_fade: Transition,
    scrub: Option<f64>,
    timeline_hover: Option<f64>,
    click: Option<gpui::Task<()>>,
    space_down: bool,
    feedback: Option<(Instant, String)>,
    last_subtitle: Option<i64>,
    caption_position: u8,
    scale: Scale,
    entered_fullscreen: bool,
    restore_focus: bool,
}

impl KadrView {
    pub fn open_player(
        &mut self,
        id: u64,
        mut media: PlayerMedia,
        subtitles: Vec<(usize, String)>,
        take_frame: impl Fn() -> Option<PlayerFrame> + 'static,
        set_visible: impl Fn(bool) + 'static,
        cx: &mut Context<Self>,
    ) {
        let episode_title = media.episode.and_then(|(season, number)| {
            self.model
                .media
                .as_ref()
                .filter(|item| item.id == media.id)?
                .episodes
                .iter()
                .find(|episode| episode.season == season && episode.number == number)
                .map(|episode| episode.title.clone())
                .filter(|title| !title.is_empty())
        });
        if let Some(item) = self.model.media.as_ref().filter(|item| item.id == media.id) {
            media.title.clone_from(&item.title);
        }
        let entered_fullscreen = self
            .player
            .as_ref()
            .is_some_and(|player| player.entered_fullscreen);
        let scale = self.player_scale;
        self.model.embedded = true;
        self.player_return_to_shell = false;
        self.player = Some(Player {
            id,
            media,
            episode_title,
            autoplay: None,
            autoplay_deadline: None,
            autoplay_cancelled: false,
            fade: Transition::new(true),
            subtitles,
            take_frame: Box::new(take_frame),
            set_visible: Box::new(set_visible),
            expanded: true,
            completed: false,
            restore_focus: true,
            menu: None,
            last_input: Instant::now(),
            busy_since: Some(Instant::now()),
            volume_reveal: Cell::new(Transition::new(false)),
            overlay_hover: 0,
            volume_focus: cx.focus_handle(),
            mini_focus: cx.focus_handle(),
            mini_width: MINI_WIDTH,
            mini_position: None,
            menu_focus: cx.focus_handle(),
            menu_trigger: None,
            center_fade: Transition::new(false),
            scrub: None,
            timeline_hover: None,
            click: None,
            space_down: false,
            feedback: None,
            last_subtitle: None,
            caption_position: 100,
            scale,
            entered_fullscreen,
            state: PlayerState {
                buffering: true,
                volume: 100.0,
                ..PlayerState::default()
            },
        });
        cx.notify();
    }

    pub fn update_player(&mut self, id: u64, state: PlayerState, cx: &mut Context<Self>) {
        if let Some(player) = self.player.as_mut().filter(|player| player.id == id) {
            if state.seeking || state.buffering || !state.loaded {
                player.busy_since.get_or_insert_with(Instant::now);
            } else {
                player.busy_since = None;
            }
            if player.state.paused && !state.paused {
                player.last_input = Instant::now();
            }
            if let Some(track) = state
                .tracks
                .iter()
                .find(|track| track.subtitle && track.selected)
            {
                player.last_subtitle = Some(track.id);
            }
            player.state = state;
            cx.notify();
        }
    }

    pub fn set_player_scale(&mut self, scale: u8, cx: &mut Context<Self>) {
        self.player_scale = match scale {
            1 => Scale::Fill,
            2 => Scale::Stretch,
            _ => Scale::Fit,
        };
        if let Some(player) = &mut self.player {
            player.scale = self.player_scale;
        }
        cx.notify();
    }

    pub fn failed_player(&self) -> bool {
        self.player
            .as_ref()
            .is_some_and(|player| player.state.failed)
    }

    pub fn end_player(&mut self, id: u64, completed: bool, cx: &mut Context<Self>) {
        if let Some(player) = self.player.as_mut().filter(|player| player.id == id) {
            if completed || player.state.failed {
                player.completed = true;
                player.menu = None;
                (player.set_visible)(false);
            } else {
                self.dismiss_player(cx);
            }
            cx.notify();
        }
    }

    pub fn dismiss_player(&mut self, cx: &mut Context<Self>) {
        if let Some(player) = self.player.take() {
            (player.set_visible)(false);
            self.player_return_to_shell = player.expanded;
            self.player_exit_fullscreen = player.entered_fullscreen;
        }
        self.model.embedded = false;
        cx.notify();
    }

    pub fn set_auto_player_unavailable(&mut self, unavailable: bool, cx: &mut Context<Self>) {
        self.auto_player_unavailable = unavailable;
        cx.notify();
    }

    pub fn browsing_during_playback(&self) -> bool {
        self.model.embedded && !self.model.preparing && !self.model.session_stopping
    }

    pub(super) fn expand_player(&mut self, cx: &mut Context<Self>) {
        if let Some(player) = &mut self.player {
            player.expanded = true;
            player.restore_focus = true;
            (player.set_visible)(!player.completed);
            self.session_details = false;
            cx.notify();
        }
    }

    fn collapse_player(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(player) = &mut self.player {
            player.expanded = false;
            player.space_down = false;
            player.menu = None;
            player.click = None;
            player.autoplay = None;
            player.autoplay_deadline = None;
            player.autoplay_cancelled = true;
            player.scrub = None;
            player.timeline_hover = None;
            player.overlay_hover = 0;
            if player.entered_fullscreen && window.is_fullscreen() {
                window.toggle_fullscreen();
            }
            player.entered_fullscreen = false;
            if let Some(focus) = &self.focus {
                window.focus(focus);
            }
            cx.notify();
        }
    }

    fn fullscreen_player(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(player) = &mut self.player {
            player.entered_fullscreen = !window.is_fullscreen();
            player.last_input = Instant::now();
            window.toggle_fullscreen();
            cx.notify();
        }
    }

    fn perform_player_action(&mut self, action: PlayerAction, cx: &mut Context<Self>) {
        let language = self.language();
        let Some(player) = self
            .player
            .as_mut()
            .filter(|player| !player.completed && !player.state.failed)
        else {
            return;
        };
        player.last_input = Instant::now();
        let feedback = match &action {
            PlayerAction::TogglePause if player.expanded => Some(if player.state.paused {
                language.text("Воспроизведение", "Playing").into()
            } else {
                language.text("Пауза", "Paused").into()
            }),
            PlayerAction::SeekRelative(_) | PlayerAction::Seek(_) => {
                player.feedback = None;
                None
            }
            PlayerAction::Volume(volume) => Some(format!("{volume}%")),
            PlayerAction::ToggleMute => Some(if player.state.muted {
                format!("{:.0}%", player.state.volume)
            } else {
                language.text("Без звука", "Muted").into()
            }),
            _ => None,
        };
        if let Some(label) = feedback {
            player.feedback = Some((Instant::now(), label));
        }
        let id = player.id;
        cx.emit(UiEvent::Player { id, action });
        cx.notify();
    }

    pub(super) fn return_player_to_shell(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.player_expanded() {
            self.collapse_player(window, cx);
        }
    }

    pub(super) fn player_expanded(&self) -> bool {
        self.player.as_ref().is_some_and(|player| player.expanded)
    }

    pub(super) fn expanded_player_title(&self) -> Option<&str> {
        self.player
            .as_ref()
            .filter(|player| {
                player.expanded
                    && !player.media.id.is_empty()
                    && !player.media.id.starts_with("source:")
            })
            .map(|player| player.media.title.as_str())
    }

    pub(super) fn player_menu_scope(&self) -> Option<SharedString> {
        self.player
            .as_ref()
            .filter(|player| player.expanded)?
            .menu
            .map(|menu| menu.scope().into())
    }

    pub(super) fn player_control_focus(&self, id: &gpui::ElementId) -> Option<&FocusHandle> {
        let gpui::ElementId::Name(name) = id else {
            return None;
        };
        (name.as_ref() == "player-mute").then_some(&self.player.as_ref()?.volume_focus)
    }

    pub(super) fn back_from_player(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(player) = &mut self.player else {
            return false;
        };
        if let Some(menu) = player.menu {
            if menu.root() != menu {
                player.menu = Some(menu.root());
                window.focus(&player.menu_focus);
            } else {
                player.menu = None;
                if let Some(trigger) = player
                    .menu_trigger
                    .take()
                    .or_else(|| self.player_focus.clone())
                {
                    window.focus(&trigger);
                }
            }
            cx.notify();
        } else if player.scrub.take().is_some() {
            cx.notify();
        } else if window.is_fullscreen() {
            self.fullscreen_player(window, cx);
        } else {
            self.end_player_from_controls(window, cx);
        }
        true
    }

    fn end_player_from_controls(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.player.as_ref().is_some_and(|player| player.completed) {
            self.collapse_player(window, cx);
            self.dismiss_player(cx);
        } else {
            cx.emit(UiEvent::Stop);
        }
    }

    fn player_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(player) = self.player.as_mut() else {
            return;
        };
        player.last_input = Instant::now();
        self.keyboard_focus = true;
        cx.notify();
        let key = event.keystroke.key.as_str();
        if key == "tab" {
            self.spatial.clear(window);
            if event.keystroke.modifiers.shift {
                window.focus_prev();
            } else {
                window.focus_next();
            }
            cx.stop_propagation();
            return;
        }
        if event.keystroke.modifiers.modified() {
            return;
        }
        if key == "space" {
            cx.stop_propagation();
            // X11 may report repeated key-downs without setting is_held.
            if !event.is_held && !player.space_down {
                player.space_down = true;
                // A pending single click would toggle playback again after CLICK_DELAY.
                player.click = None;
                self.perform_player_action(PlayerAction::TogglePause, cx);
            }
            return;
        }
        if let Some(menu) = player.menu {
            match key {
                "up" => window.focus_prev(),
                "down" => window.focus_next(),
                "left" if menu.root() != menu => {
                    player.menu = Some(menu.root());
                    window.focus(&player.menu_focus);
                }
                "left" | "right" => {}
                _ => {}
            }
            if matches!(key, "up" | "down" | "left" | "right") {
                cx.stop_propagation();
                return;
            }
        }
        let state = &player.state;
        let action = match key {
            "k" if !event.is_held => PlayerAction::TogglePause,
            "left" if state.seekable => PlayerAction::SeekRelative(-5),
            "right" if state.seekable => PlayerAction::SeekRelative(5),
            "j" if state.seekable => PlayerAction::SeekRelative(-10),
            "l" if state.seekable => PlayerAction::SeekRelative(10),
            "up" => PlayerAction::Volume((state.volume + 5.).clamp(0., 100.) as u8),
            "down" => PlayerAction::Volume((state.volume - 5.).clamp(0., 100.) as u8),
            "m" if !event.is_held => PlayerAction::ToggleMute,
            "c" if !event.is_held => {
                let selected = state
                    .tracks
                    .iter()
                    .any(|track| track.subtitle && track.selected);
                let preferred = player.last_subtitle.or_else(|| {
                    state
                        .tracks
                        .iter()
                        .find(|track| track.subtitle)
                        .map(|track| track.id)
                });
                if !selected && preferred.is_none() {
                    return;
                }
                PlayerAction::Subtitle(if selected { None } else { preferred })
            }
            "f" if !event.is_held => {
                self.fullscreen_player(window, cx);
                cx.stop_propagation();
                return;
            }
            "escape" if !event.is_held => {
                // Escape unwinds controls like Back, but never stops playback.
                if player.menu.is_some() || player.scrub.is_some() || window.is_fullscreen() {
                    self.back_from_player(window, cx);
                }
                cx.stop_propagation();
                return;
            }
            _ if state.seekable && key.len() == 1 && key.as_bytes()[0].is_ascii_digit() => {
                let Some(duration) = state.duration else {
                    return;
                };
                PlayerAction::Seek((duration * 100. * f64::from(key.as_bytes()[0] - b'0')) as u64)
            }
            _ => return,
        };
        self.perform_player_action(action, cx);
        cx.stop_propagation();
    }

    fn video_click(&mut self, count: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(player) = &mut self.player else {
            return;
        };
        if let Some(focus) = &self.player_focus {
            window.focus(focus);
        }
        if player.menu.take().is_some() {
            player.menu_trigger = None;
            cx.notify();
            return;
        }
        player.click = None;
        if count == 2 {
            self.fullscreen_player(window, cx);
        } else if count == 1 && !player.completed {
            let id = player.id;
            let timer = cx.background_executor().timer(CLICK_DELAY);
            player.click = Some(cx.spawn(async move |view, cx| {
                timer.await;
                let _ = view.update(cx, |view, cx| {
                    if view
                        .player
                        .as_ref()
                        .is_some_and(|p| p.id == id && p.expanded)
                    {
                        view.perform_player_action(PlayerAction::TogglePause, cx);
                    }
                });
            }));
        }
    }

    fn refresh_video(&mut self, window: &mut Window) {
        let Some(player) = &self.player else { return };
        if let Some(frame) = (player.take_frame)()
            && let Some(buffer) = image::RgbaImage::from_raw(frame.width, frame.height, frame.bgra)
        {
            let image = Arc::new(RenderImage::new(vec![image::Frame::new(buffer)]));
            if let Some((_, previous)) = self.player_image.replace((player.id, image)) {
                window.on_next_frame(move |window, _| {
                    let _ = window.drop_image(previous);
                });
            }
        }
        if !player.completed
            && (!player.state.paused
                || player.state.seeking
                || player.state.buffering
                || player.last_input.elapsed() < FEEDBACK)
        {
            window.request_animation_frame();
        }
    }

    fn video_surface(&self, player: &Player) -> Div {
        div()
            .absolute()
            .inset_0()
            .overflow_hidden()
            .bg(rgb(0x000000))
            .when_some(
                self.player_image
                    .as_ref()
                    .filter(|(id, _)| *id == player.id),
                |video, (_, image)| {
                    video.child(
                        img(image.clone())
                            .size_full()
                            .when(!player.expanded, |video| video.rounded(px(8.)))
                            .object_fit(player.scale.fit()),
                    )
                },
            )
    }

    pub(super) fn render_player(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        self.refresh_video(window);
        self.update_autoplay(cx);
        let language = self.language();
        let focus = self
            .player_focus
            .get_or_insert_with(|| cx.focus_handle())
            .clone();
        let viewport = window.viewport_size();
        let width = f32::from(viewport.width);
        let inset = if width < 520. { 10. } else { 22. };
        let pointer = window.mouse_position();
        let footer_height = 12.
            + BUTTON
            + 32.
            + if width < 560. { 22. } else { 0. }
            + if self.split_player_controls(width) {
                BUTTON
            } else {
                0.
            };
        let over_controls = window.is_window_hovered()
            && (px(inset)..=viewport.width - px(inset)).contains(&pointer.x)
            && (pointer.y <= px(66.) || pointer.y >= viewport.height - px(footer_height));
        let player = self.player.as_mut().expect("expanded player");
        if std::mem::take(&mut player.restore_focus) {
            window.focus(&focus);
        }
        if !window.is_window_active() {
            player.space_down = false;
            player.scrub = None;
        }
        let video_height = self.player_image.as_ref().and_then(|(id, image)| {
            if *id != player.id {
                return None;
            }
            let size = image.size(0);
            let aspect = size.width.0 as f32 / size.height.0 as f32;
            let height = f32::from(viewport.height);
            let fitted = f32::from(viewport.width) / aspect;
            Some(match player.scale {
                Scale::Fit => height.min(fitted),
                Scale::Fill => height.max(fitted),
                Scale::Stretch => height,
            })
        });
        let state = &player.state;
        let active = !player.completed && !state.failed && !self.model.session_stopping;
        let controls = self.spatial.is_active()
            || !active
            || state.paused
            || state.buffering
            || state.seeking
            || player.menu.is_some()
            || player.scrub.is_some()
            || player.overlay_hover & 3 != 0
            || over_controls
            || (self.keyboard_focus
                && !focus.is_focused(window)
                && focus.contains_focused(window, cx))
            || player.last_input.elapsed() < IDLE;
        let opacity = player.fade.update(controls, window);
        if let Some(video_height) = video_height
            && video_height > 0.
            && player
                .state
                .tracks
                .iter()
                .any(|track| track.subtitle && track.selected)
        {
            let height = f32::from(viewport.height);
            let menu_near_center =
                viewport.width < px(760.) && player.menu.is_some_and(|menu| menu != Menu::Episodes);
            let clearance = if menu_near_center {
                (height * 0.48).min(310.)
            } else if controls {
                footer_height
            } else {
                0.
            };
            let position = (100.
                - 100. * (clearance - (height - video_height) / 2.).max(0.) / video_height)
                .clamp(0., 100.) as u8;
            if position != player.caption_position {
                let id = player.id;
                player.caption_position = position;
                cx.emit(UiEvent::Player {
                    id,
                    action: PlayerAction::CaptionPosition(position),
                });
            }
        }
        let busy_elapsed = player.busy_since.map(|since| since.elapsed());
        let show_busy = active && busy_elapsed.is_some_and(|elapsed| elapsed >= BUSY_DELAY);
        let center_visible = active && player.state.paused && player.state.loaded && !show_busy;
        let center_opacity = player.center_fade.update(center_visible, window);
        let player = self.player.as_ref().unwrap();
        let state = &player.state;
        let mut screen = div()
            .id("kadr-video")
            .track_focus(&focus)
            .tab_group()
            .tab_stop(false)
            .relative()
            .size_full()
            .overflow_hidden()
            .text_color(rgb(0xf5f5f5))
            .text_size(px(13.))
            .on_key_down(cx.listener(Self::player_key))
            // GPUI synthesizes a click on key-up, independently of key-down.
            // Reserve Space for playback even when a toolbar button has focus.
            .capture_key_up(cx.listener(|view, event: &gpui::KeyUpEvent, _, cx| {
                if event.keystroke.key == "space" {
                    if let Some(player) = &mut view.player {
                        player.space_down = false;
                    }
                    if !event.keystroke.modifiers.modified() {
                        cx.stop_propagation();
                    }
                }
            }))
            .capture_any_mouse_down(cx.listener(|view, _, window, cx| {
                view.spatial.clear(window);
                super::set_keyboard_focus(&mut view.keyboard_focus, false, cx);
            }))
            .child(self.video_surface(player))
            .child(
                div()
                    .id("video-click")
                    .absolute()
                    .inset_0()
                    .when(!controls, |video| video.cursor(gpui::CursorStyle::None))
                    .on_mouse_move(cx.listener(|view, _, _, cx| {
                        if let Some(player) = &mut view.player {
                            let elapsed = player.last_input.elapsed();
                            player.last_input = Instant::now();
                            if elapsed >= IDLE {
                                cx.notify();
                            }
                        }
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|view, event: &gpui::MouseDownEvent, _, _| {
                            if event.click_count >= 2
                                && let Some(player) = &mut view.player
                            {
                                player.click = None;
                            }
                        }),
                    )
                    .on_click(cx.listener(|view, event: &gpui::ClickEvent, window, cx| {
                        view.video_click(event.click_count(), window, cx);
                    })),
            );

        let status = if self.model.preparing {
            Some(language.text("Подготовка видео…", "Preparing video…"))
        } else if state.failed {
            Some(language.text(
                "Не удалось воспроизвести видео",
                "Could not play this video",
            ))
        } else if player.completed {
            Some(language.text("Просмотр завершён", "Playback finished"))
        } else {
            None
        };
        if let Some(elapsed) = busy_elapsed.filter(|_| show_busy && status.is_none()) {
            screen = screen.child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .relative()
                            .flex()
                            .justify_center()
                            .child(buffer_spinner())
                            .when(elapsed >= BUFFER_DETAIL_DELAY, |indicator| {
                                indicator.child(
                                    div()
                                        .absolute()
                                        .top(px(32.))
                                        .w(px(250.))
                                        .text_center()
                                        .text_color(rgb(0xf5f5f5))
                                        .child(language.text(
                                            "Ожидаем данные от источника…",
                                            "Waiting for data from the source…",
                                        )),
                                )
                            }),
                    ),
            );
        }
        let feedback = player
            .feedback
            .as_ref()
            .filter(|(at, _)| busy_elapsed.is_none() && at.elapsed() < FEEDBACK);
        if status.is_some() || feedback.is_some() {
            let countdown = player.autoplay_deadline.map(|deadline| {
                deadline
                    .saturating_duration_since(Instant::now())
                    .as_secs_f32()
                    .ceil() as u64
            });
            let retry = state.failed && !self.model.playback_active && !self.model.preparing;
            let id = player.id;
            screen = screen.child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(if let Some(label) = status {
                        div()
                            .px_3()
                            .py_2()
                            .rounded(px(5.))
                            .bg(rgba(0x101010d9))
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(label)
                            .when(retry, |status| {
                                status.child(
                                    self.player_control(
                                        self.player_button(
                                            "player-retry",
                                            "retry",
                                            language.text("Повторить", "Retry"),
                                            true,
                                        )
                                        .occlude(),
                                        true,
                                        move |_, _, cx| cx.emit(UiEvent::RetryPlayer(id)),
                                        cx,
                                    ),
                                )
                            })
                            .when_some(countdown, |status, seconds| {
                                status
                                    .child(format!(
                                        "{} {seconds} {}",
                                        language.text("Следующая серия через", "Next episode in"),
                                        language.text("с", "s")
                                    ))
                                    .child(
                                        self.player_control(
                                            self.player_button(
                                                "autoplay-cancel",
                                                "close",
                                                language.text(
                                                    "Отменить автопереход",
                                                    "Cancel autoplay",
                                                ),
                                                true,
                                            )
                                            .occlude(),
                                            true,
                                            |view, _, cx| {
                                                if let Some(player) = &mut view.player {
                                                    player.autoplay = None;
                                                    player.autoplay_deadline = None;
                                                    player.autoplay_cancelled = true;
                                                    cx.notify();
                                                }
                                            },
                                            cx,
                                        ),
                                    )
                            })
                    } else if let Some((_, label)) = feedback {
                        div()
                            .relative()
                            .when(center_opacity > 0., |label| label.bottom(px(60.)))
                            .px_3()
                            .py_2()
                            .rounded(px(5.))
                            .bg(rgba(0x101010d9))
                            .child(label.clone())
                    } else {
                        div()
                    }),
            );
        }
        if center_opacity > 0. && status.is_none() && !show_busy {
            screen = screen.child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .id("center-play")
                            .size(px(72.))
                            .rounded_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(icon("play-solid", 32., 0xffffff))
                            .bg(rgba(0x000000a6))
                            .opacity(center_opacity)
                            .when(center_visible, |button| {
                                self.player_control(
                                    button
                                        .occlude()
                                        .cursor_pointer()
                                        .tab_stop(true)
                                        .hover(|style| style.bg(rgba(0x000000ca)))
                                        .focus(|style| {
                                            style.border_1().border_color(rgba(0xffffff85))
                                        })
                                        .active(|style| style.bg(rgba(0x000000e0))),
                                    true,
                                    |view, _, cx| {
                                        view.perform_player_action(PlayerAction::TogglePause, cx)
                                    },
                                    cx,
                                )
                            }),
                    ),
            );
        }
        if !controls && opacity == 0. {
            return self.spatial_actions(screen, cx);
        }
        let top = self.top_controls(player, inset, window, cx);
        let bottom = self.bottom_controls(player, active, width, inset, window, cx);
        self.spatial_actions(
            screen.child(
                div()
                    .absolute()
                    .inset_0()
                    .opacity(opacity)
                    .child(gradient(true))
                    .child(gradient(false))
                    .child(top)
                    .child(bottom)
                    .when_some(player.menu, |screen, menu| {
                        screen.child(self.spatial.scoped(
                            menu.scope(),
                            self.player_menu(player, menu, inset, window, cx),
                        ))
                    }),
            ),
            cx,
        )
    }

    fn series_for(&self, player: &Player) -> Option<&super::MediaCard> {
        self.model
            .media
            .as_ref()
            .filter(|media| media.id == player.media.id)
    }

    fn update_autoplay(&mut self, cx: &mut Context<Self>) {
        let Some(next) = &self.model.next_episode else {
            return;
        };
        if !self.model.can_play_next_episode(&next.id) {
            return;
        }
        let Some(player) = self.player.as_mut().filter(|p| {
            p.completed && !p.state.failed && !p.autoplay_cancelled && p.autoplay.is_none()
        }) else {
            return;
        };
        let next_id = next.id.clone();
        let player_id = player.id;
        player.autoplay_deadline = Some(Instant::now() + Duration::from_secs(5));
        let executor = cx.background_executor().clone();
        player.autoplay = Some(cx.spawn(async move |view, cx| {
            for _ in 0..4 {
                executor.timer(Duration::from_secs(1)).await;
                let _ = view.update(cx, |_, cx| cx.notify());
            }
            executor.timer(Duration::from_secs(1)).await;
            let _ = view.update(cx, |view, cx| {
                if let Some(player) = &mut view.player
                    && player.id == player_id
                {
                    player.autoplay_deadline = None;
                    player.autoplay_cancelled = true;
                    if view.model.can_play_next_episode(&next_id) {
                        cx.emit(UiEvent::PlayNextEpisode(next_id));
                    }
                    cx.notify();
                }
            });
        }));
    }

    fn player_button(
        &self,
        id: &'static str,
        glyph: &str,
        label: &'static str,
        enabled: bool,
    ) -> Stateful<Div> {
        player_button_surface(id, glyph, enabled, BUTTON, 24.).when(
            self.player
                .as_ref()
                .is_none_or(|player| player.menu.is_none()),
            |button| button.tooltip(move |_, cx| cx.new(|_| PlayerTooltip(label.into())).into()),
        )
    }

    fn set_overlay_hover(&mut self, bit: u8, hovered: bool, cx: &mut Context<Self>) {
        if let Some(player) = &mut self.player {
            if hovered {
                player.overlay_hover |= bit;
            } else {
                player.overlay_hover &= !bit;
            }
            player.last_input = Instant::now();
            cx.notify();
        }
    }
}

fn buffer_spinner() -> impl IntoElement {
    div().size(px(24.)).with_animation(
        "player-buffer-spinner",
        gpui::Animation::new(Duration::from_millis(850)).repeat(),
        |indicator, progress| {
            indicator.child(
                gpui::canvas(
                    |_, _, _| {},
                    move |bounds, (), window, _| {
                        let center = bounds.center();
                        let radius = px(9.);
                        let at = |turns: f32| {
                            let angle = turns * std::f32::consts::TAU;
                            center + gpui::point(radius * angle.cos(), radius * angle.sin())
                        };
                        let mut arc = gpui::PathBuilder::stroke(px(2.));
                        arc.move_to(at(progress));
                        arc.arc_to(
                            gpui::point(radius, radius),
                            px(0.),
                            true,
                            true,
                            at(progress + 0.72),
                        );
                        if let Ok(path) = arc.build() {
                            window.paint_path(path, rgb(0xf5f5f5));
                        }
                    },
                )
                .size_full(),
            )
        },
    )
}

fn gradient(top: bool) -> Div {
    div()
        .absolute()
        .left_0()
        .right_0()
        .h(px(if top { 112. } else { 132. }))
        .when(top, |layer| layer.top_0())
        .when(!top, |layer| layer.bottom_0())
        .bg(linear_gradient(
            if top { 0. } else { 180. },
            linear_color_stop(rgba(0x00000000), 0.),
            linear_color_stop(rgba(0x000000c9), 1.),
        ))
}

fn player_button_surface(
    id: &'static str,
    glyph: &str,
    enabled: bool,
    size: f32,
    glyph_size: f32,
) -> Stateful<Div> {
    div()
        .id(id)
        .size(px(size))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(6.))
        .occlude()
        .child(icon(
            glyph,
            glyph_size,
            if enabled { 0xf5f5f5 } else { 0x777777 },
        ))
        .when(enabled, |button| {
            button
                .tab_stop(true)
                .cursor_pointer()
                .hover(|style| style.bg(rgba(0xffffff20)))
                .focus(|style| style.bg(rgba(0xffffff30)))
                .active(|style| style.bg(rgba(0xffffff38)))
        })
}

struct PlayerTooltip(SharedString);

impl Render for PlayerTooltip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded(px(4.))
            .bg(rgb(0x202020))
            .text_color(rgb(0xf5f5f5))
            .text_size(px(12.))
            .child(self.0.clone())
    }
}

pub(super) fn pause_label(language: crate::Language, paused: bool) -> &'static str {
    if paused {
        language.text("Продолжить", "Resume")
    } else {
        language.text("Пауза", "Pause")
    }
}

fn timecode(window: &Window) -> Div {
    let mut font = window.text_style().font();
    font.features = gpui::FontFeatures(std::sync::Arc::new(vec![("tnum".into(), 1)]));
    div().font(font).text_size(px(14.))
}

fn time(seconds: f64) -> String {
    let seconds = seconds as u64;
    let hours = seconds / 3600;
    let minutes = seconds / 60 % 60;
    let seconds = seconds % 60;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

#[cfg(all(test, target_os = "linux"))]
#[test]
#[ignore = "requires a native X11 or Wayland display"]
fn space_pauses_with_a_focused_or_hidden_volume_button() {
    use gpui::{AnyWindowHandle, AppContext, Application, Keystroke, WindowOptions};
    use std::{cell::RefCell, rc::Rc};

    Application::new().with_assets(crate::IconAssets).run(|cx| {
        let window = cx
            .open_window(WindowOptions::default(), |_, cx| {
                cx.new(|cx| {
                    let mut view = KadrView::new();
                    view.open_player(
                        1,
                        PlayerMedia {
                            id: "fixture".into(),
                            title: "Test".into(),
                            episode: None,
                            source: String::new(),
                        },
                        vec![],
                        || None,
                        |_| {},
                        cx,
                    );
                    view.update_player(
                        1,
                        PlayerState {
                            loaded: true,
                            ..Default::default()
                        },
                        cx,
                    );
                    view
                })
            })
            .unwrap();
        let handle: AnyWindowHandle = window.into();
        let view = window.update(cx, |_, _, cx| cx.entity()).unwrap();
        let actions = Rc::new(RefCell::new(Vec::new()));
        let _subscription = cx.subscribe(&view, {
            let actions = actions.clone();
            move |_, event, _| {
                if let UiEvent::Player { action, .. } = event {
                    actions.borrow_mut().push(action.clone());
                }
            }
        });
        let redraw = |cx: &mut gpui::App| {
            handle
                .update(cx, |_, window, cx| {
                    window.refresh();
                    window.draw(cx).clear();
                })
                .unwrap();
        };
        let space = |cx: &mut gpui::App| {
            handle
                .update(cx, |_, window, cx| {
                    assert!(window.dispatch_keystroke(Keystroke::parse("space").unwrap(), cx));
                })
                .unwrap();
        };
        redraw(cx);
        window
            .update(cx, |view, window, _| {
                window.focus(&view.player.as_ref().unwrap().volume_focus);
            })
            .unwrap();
        redraw(cx);
        space(cx);
        assert_eq!(*actions.borrow(), [PlayerAction::TogglePause]);

        window
            .update(cx, |view, _, _| {
                view.keyboard_focus = false;
                let player = view.player.as_mut().unwrap();
                // dispatch_keystroke simulates only key-down.
                player.space_down = false;
                player.last_input = Instant::now() - IDLE;
                player.fade = Transition::new(false);
            })
            .unwrap();
        redraw(cx);
        redraw(cx);
        space(cx);
        assert_eq!(
            *actions.borrow(),
            [PlayerAction::TogglePause, PlayerAction::TogglePause]
        );
        cx.spawn(async |cx| cx.update(|cx| cx.quit()).unwrap())
            .detach();
    });
}

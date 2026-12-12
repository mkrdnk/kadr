use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use gpui::{
    AnimationExt, Context, Div, KeyDownEvent, MouseButton, ObjectFit, Render, RenderImage,
    SharedString, Stateful, Window, div, img, linear_color_stop, linear_gradient, prelude::*, px,
    rgb, rgba,
};

use super::{KadrView, UiEvent, icons::icon};

mod controls;
mod menus;
mod timeline;

pub(super) const MINI_WIDTH: f32 = 304.;

const IDLE: Duration = Duration::from_secs(3);
const FEEDBACK: Duration = Duration::from_millis(650);
const CLICK_DELAY: Duration = Duration::from_millis(500);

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
    pub name: String,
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
    fade: (bool, Instant),
    pub(super) expanded: bool,
    pub(super) completed: bool,
    pub(super) state: PlayerState,
    take_frame: Box<dyn Fn() -> Option<PlayerFrame>>,
    set_visible: Box<dyn Fn(bool)>,
    subtitles: Vec<(usize, String)>,
    menu: Option<Menu>,
    last_input: Instant,
    buffer_since: Instant,
    hovered: bool,
    scrub: Option<f64>,
    timeline_hover: Option<f64>,
    click: Option<gpui::Task<()>>,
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
            fade: (true, Instant::now() - Duration::from_millis(180)),
            subtitles,
            take_frame: Box::new(take_frame),
            set_visible: Box::new(set_visible),
            expanded: true,
            completed: false,
            restore_focus: true,
            menu: None,
            last_input: Instant::now(),
            buffer_since: Instant::now(),
            hovered: false,
            scrub: None,
            timeline_hover: None,
            click: None,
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
            if !player.state.buffering {
                player.buffer_since = Instant::now();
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
            player.menu = None;
            player.click = None;
            player.autoplay = None;
            player.autoplay_deadline = None;
            player.autoplay_cancelled = true;
            player.scrub = None;
            player.timeline_hover = None;
            player.hovered = false;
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
            PlayerAction::SeekRelative(delta) => {
                Some(format!("{delta:+} {}", language.text("с", "s")))
            }
            PlayerAction::Seek(ms) => Some(time(*ms as f64 / 1000.)),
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

    fn player_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(player) = self.player.as_mut() else {
            return;
        };
        player.last_input = Instant::now();
        self.keyboard_focus = true;
        cx.notify();
        let key = event.keystroke.key.as_str();
        if key == "tab" {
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
        if key == "space"
            && self
                .player_focus
                .as_ref()
                .is_some_and(|focus| !focus.is_focused(window))
        {
            return;
        }
        let state = &player.state;
        let action = match key {
            "space" | "k" if !event.is_held => PlayerAction::TogglePause,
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
                if player.scrub.take().is_none()
                    && player.menu.take().is_none()
                    && window.is_fullscreen()
                {
                    self.fullscreen_player(window, cx);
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
        let player = self.player.as_mut().expect("expanded player");
        if std::mem::take(&mut player.restore_focus) {
            window.focus(&focus);
        }
        if !window.is_window_active() {
            player.scrub = None;
        }
        let viewport = window.viewport_size();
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
        let controls = !active
            || state.paused
            || state.buffering
            || state.seeking
            || player.menu.is_some()
            || player.scrub.is_some()
            || player.hovered
            || (self.keyboard_focus
                && !focus.is_focused(window)
                && focus.contains_focused(window, cx))
            || player.last_input.elapsed() < IDLE;
        if player.fade.0 != controls {
            player.fade = (controls, Instant::now());
        }
        let transition = (player.fade.1.elapsed().as_secs_f32() / 0.18).min(1.);
        let opacity = if controls {
            transition
        } else {
            1. - transition
        };
        if player.completed && transition < 1. {
            window.request_animation_frame();
        }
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
                74.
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
        let player = self.player.as_ref().unwrap();
        let state = &player.state;
        let width = f32::from(viewport.width);
        let inset = if width < 520. { 10. } else { 22. };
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
            .capture_any_mouse_down(cx.listener(|view, _, _, cx| {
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
        } else if state.seeking {
            Some(language.text("Перемотка…", "Seeking…"))
        } else if !state.loaded {
            Some(language.text("Загрузка видео…", "Loading video…"))
        } else if state.buffering && player.buffer_since.elapsed() >= Duration::from_secs(5) {
            Some(language.text(
                "Ожидание данных от источника…",
                "Waiting for data from the source…",
            ))
        } else if state.buffering {
            Some(language.text("Буферизация…", "Buffering…"))
        } else {
            None
        };
        let feedback = player
            .feedback
            .as_ref()
            .filter(|(at, _)| at.elapsed() < FEEDBACK);
        if status.is_some() || state.paused && active || feedback.is_some() {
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
                            .when(
                                active && (state.buffering || state.seeking || !state.loaded),
                                |status| {
                                    status.child(
                                        div()
                                            .size(px(12.))
                                            .rounded_full()
                                            .border_2()
                                            .border_color(rgba(0xffffff85))
                                            .with_animation(
                                                "player-buffering",
                                                gpui::Animation::new(Duration::from_millis(850))
                                                    .with_easing(gpui::bounce(gpui::linear))
                                                    .repeat(),
                                                |indicator, progress| {
                                                    indicator.opacity(0.35 + progress * 0.65)
                                                },
                                            ),
                                    )
                                },
                            )
                            .child(label)
                            .when(retry, |status| {
                                status.child(
                                    player_button(
                                        "player-retry",
                                        "retry",
                                        language.text("Повторить", "Retry"),
                                        true,
                                    )
                                    .occlude()
                                    .on_click(cx.listener(
                                        move |_, _, _, cx| cx.emit(UiEvent::RetryPlayer(id)),
                                    )),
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
                                        player_button(
                                            "autoplay-cancel",
                                            "close",
                                            language
                                                .text("Отменить автопереход", "Cancel autoplay"),
                                            true,
                                        )
                                        .occlude()
                                        .on_click(
                                            cx.listener(|view, _, _, cx| {
                                                if let Some(player) = &mut view.player {
                                                    player.autoplay = None;
                                                    player.autoplay_deadline = None;
                                                    player.autoplay_cancelled = true;
                                                    cx.notify();
                                                }
                                            }),
                                        ),
                                    )
                            })
                    } else if let Some((_, label)) = feedback {
                        div()
                            .px_3()
                            .py_2()
                            .rounded(px(5.))
                            .bg(rgba(0x101010d9))
                            .child(label.clone())
                    } else {
                        div().child(
                            self.action_button(
                                "center-play",
                                "play",
                                pause_label(language, true),
                                true,
                                PlayerAction::TogglePause,
                                cx,
                            )
                            .occlude()
                            .bg(rgba(0x141414cc)),
                        )
                    }),
            );
        }
        if !controls && opacity == 0. {
            return screen;
        }
        let top = self.top_controls(player, inset, window, cx);
        let bottom = self.bottom_controls(player, active, width, inset, window, cx);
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
                    screen.child(self.player_menu(player, menu, width, inset, cx))
                }),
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

    fn hover_controls(&mut self, hovered: &bool, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(player) = &mut self.player {
            player.hovered = *hovered;
            player.last_input = Instant::now();
            cx.notify();
        }
    }

    pub(super) fn render_mini_player(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if self.modal_active() || self.player.as_ref().is_none_or(|player| player.expanded) {
            return None;
        }
        self.refresh_video(window);
        let player = self.player.as_mut()?;
        if player.caption_position != 100 {
            player.caption_position = 100;
            cx.emit(UiEvent::Player {
                id: player.id,
                action: PlayerAction::CaptionPosition(100),
            });
        }
        let player = self.player.as_ref()?;
        let language = self.language();
        let width = f32::from(window.viewport_size().width);
        let mini_width = (width - 32.).clamp(1., MINI_WIDTH);
        let left = width - 16. - mini_width;
        Some(
            div()
                .absolute()
                .right(px(16.))
                .bottom(px(16.))
                .w(px(mini_width))
                .h(px(mini_width * 9. / 16.))
                .overflow_hidden()
                .rounded(px(6.))
                .text_color(rgb(0xf5f5f5))
                .child(
                    div()
                        .id("mini-surface")
                        .absolute()
                        .inset_0()
                        .occlude()
                        .child(self.video_surface(player)),
                )
                .child(gradient(false))
                .child(
                    div()
                        .id("mini-controls")
                        .absolute()
                        .bottom_0()
                        .left_0()
                        .right_0()
                        .px_2()
                        .occlude()
                        .child(self.timeline(player, left + 8., (mini_width - 16.).max(1.), cx))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .child(self.action_button(
                                    "mini-pause",
                                    if player.state.paused { "play" } else { "pause" },
                                    pause_label(language, player.state.paused),
                                    !player.completed,
                                    PlayerAction::TogglePause,
                                    cx,
                                ))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(12.))
                                        .child(player.media.title.clone()),
                                )
                                .child(
                                    player_button(
                                        "mini-expand",
                                        "fullscreen",
                                        language.text("Развернуть", "Expand"),
                                        true,
                                    )
                                    .on_click(cx.listener(|view, _, _, cx| view.expand_player(cx))),
                                )
                                .child(
                                    player_button(
                                        "mini-close",
                                        "close",
                                        language.text("Завершить просмотр", "End playback"),
                                        true,
                                    )
                                    .on_click(cx.listener(
                                        |view, _, _, cx| {
                                            if view
                                                .player
                                                .as_ref()
                                                .is_some_and(|player| player.completed)
                                            {
                                                view.dismiss_player(cx);
                                            } else {
                                                cx.emit(UiEvent::Stop);
                                            }
                                        },
                                    )),
                                ),
                        ),
                ),
        )
    }
}

fn gradient(top: bool) -> Div {
    div()
        .absolute()
        .left_0()
        .right_0()
        .h(px(if top { 84. } else { 108. }))
        .when(top, |layer| layer.top_0())
        .when(!top, |layer| layer.bottom_0())
        .bg(linear_gradient(
            if top { 0. } else { 180. },
            linear_color_stop(rgba(0x00000000), 0.),
            linear_color_stop(rgba(0x000000d9), 1.),
        ))
}

fn player_button(
    id: &'static str,
    glyph: &str,
    label: &'static str,
    enabled: bool,
) -> Stateful<Div> {
    div()
        .id(id)
        .size(px(38.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(5.))
        .child(icon(glyph, 22., if enabled { 0xf5f5f5 } else { 0x777777 }))
        .tooltip(move |_, cx| cx.new(|_| PlayerTooltip(label.into())).into())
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

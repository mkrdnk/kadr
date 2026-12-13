//! The LAN listener owns network sessions. Only this bridge applies their commands to GPUI.

use std::{
    cell::RefCell,
    io,
    net::SocketAddr,
    rc::{Rc, Weak},
    time::Duration,
};

use gpui::{App, AsyncApp, Context, Subscription, Task, Window, WindowHandle};
use kadr_app::remote::{
    self, Action, Command, Direction, NetworkInterface, Playback, QueuedCommand, RemoteServer,
    RemoteStatus, Snapshot, TextInput, Track, WebAssets,
};
use kadr_ui::{
    KadrView, RemoteNavigationCommand, RemotePlaybackAction, RemotePlaybackCommand,
    RemotePlaybackEpisode, RemotePlaybackSnapshot, RemotePlaybackTrack, RemoteTextInput,
    settings_window::{
        SettingsRemoteDevice, SettingsRemoteIntent, SettingsRemoteInterface, SettingsRemoteModel,
        SettingsRemotePairing, SettingsRemoteQr, SettingsRemoteStatus, SettingsWindow,
        settings_window_title,
    },
};
use tokio::{
    runtime::{Handle, Runtime},
    sync::{mpsc, watch},
};

use super::Desktop;
use crate::posters::SharedPosters;

const ASSETS: WebAssets = WebAssets {
    index_html: include_bytes!("../remote-web/index.html"),
    remote_css: include_bytes!("../remote-web/remote.css"),
    remote_js: include_bytes!("../remote-web/remote.js"),
    manifest: include_bytes!("../remote-web/manifest.webmanifest"),
    icon_svg: include_bytes!("../remote-web/icon.svg"),
    apple_touch_icon: include_bytes!("../remote-web/apple-touch-icon.png"),
};
const STATE_INTERVAL: Duration = Duration::from_millis(200);
const RETRY_INTERVAL: Duration = Duration::from_secs(3);

#[derive(Default)]
pub(super) struct RemoteController {
    run: Option<Run>,
    interfaces: Vec<SettingsRemoteInterface>,
    inactive_status: SettingsRemoteStatus,
}

struct Run {
    preference: Option<String>,
    changes: watch::Sender<()>,
    retry: watch::Sender<()>,
    server: Option<RemoteServer>,
    fallback_runtime: Option<Runtime>,
    settings_observers: Option<[Subscription; 2]>,
    _main_observers: [Subscription; 2],
    _task: Task<()>,
}

impl Drop for Run {
    fn drop(&mut self) {
        self.server.take();
        if let Some(runtime) = self.fallback_runtime.take() {
            runtime.shutdown_background();
        }
    }
}

impl Run {
    fn runtime(&mut self, cx: &App) -> io::Result<Handle> {
        if let Some(posters) = cx.try_global::<SharedPosters>() {
            return Ok(posters.0.runtime_handle());
        }
        if self.fallback_runtime.is_none() {
            self.fallback_runtime = Some(
                tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(1)
                    .enable_all()
                    .build()?,
            );
        }
        Ok(self.fallback_runtime.as_ref().unwrap().handle().clone())
    }
}

impl RemoteController {
    pub fn stop(&mut self) {
        self.run = None;
        self.inactive_status = SettingsRemoteStatus::Stopped;
    }

    pub fn observe_settings(&mut self, window: Option<WindowHandle<SettingsWindow>>, cx: &mut App) {
        if let Some(run) = &mut self.run {
            run.settings_observers = window.and_then(|window| {
                window
                    .update(cx, |_, window, cx| {
                        let changed = run.changes.clone();
                        let activated = changed.clone();
                        [
                            cx.observe_self(move |_, _| {
                                changed.send_replace(());
                            }),
                            cx.observe_window_activation(window, move |_, _, _| {
                                activated.send_replace(());
                            }),
                        ]
                    })
                    .ok()
            });
            run.changes.send_replace(());
        }
    }

    fn model(&self) -> SettingsRemoteModel {
        let server = self.run.as_ref().and_then(|run| run.server.as_ref());
        let mut model = SettingsRemoteModel {
            status: self.inactive_status.clone(),
            interfaces: self.interfaces.clone(),
            ..Default::default()
        };
        if let Some(server) = server {
            model.status = SettingsRemoteStatus::Listening {
                address: server.base_url().into(),
            };
            model.pairing = server.pairing().map(|pairing| SettingsRemotePairing {
                pin: pairing.pin,
                qr: SettingsRemoteQr {
                    size: pairing.qr.size,
                    modules: pairing.qr.modules,
                },
            });
            model.devices = server
                .devices()
                .into_iter()
                .map(|device| SettingsRemoteDevice {
                    id: device.id,
                    name: device.name,
                    connected: device.connected,
                })
                .collect();
        }
        model
    }
}

pub(super) fn sync_preferences(state: &Rc<RefCell<Desktop>>, cx: &mut App) {
    let mut desktop = state.borrow_mut();
    let preference = desktop.preferences.snapshot.as_ref().and_then(|snapshot| {
        snapshot
            .effective
            .remote_enabled
            .then(|| snapshot.effective.remote_interface.clone())
    });
    let Some(preference) = preference.filter(|_| !desktop.closed && !desktop.quitting) else {
        if desktop.remote.run.is_some() {
            desktop.remote.stop();
            update_settings(&mut desktop, cx);
        }
        return;
    };
    if desktop
        .remote
        .run
        .as_ref()
        .is_some_and(|run| run.preference == preference)
    {
        return;
    }
    desktop.remote.stop();
    let main = WindowHandle::<KadrView>::new(desktop.main_window.window_id());
    let (changes, change_rx) = watch::channel(());
    let Ok(main_observers) = main.update(cx, |_, window, cx| {
        let changed = changes.clone();
        let resized = changed.clone();
        [
            cx.observe_self(move |_, _| {
                changed.send_replace(());
            }),
            cx.observe_window_bounds(window, move |_, _, _| {
                resized.send_replace(());
            }),
        ]
    }) else {
        return;
    };
    let (retry, retry_rx) = watch::channel(());
    let weak = Rc::downgrade(state);
    let key = preference.clone();
    let task = cx.spawn(async move |cx| supervise(weak, main, key, change_rx, retry_rx, cx).await);
    desktop.remote.run = Some(Run {
        preference,
        changes,
        retry,
        server: None,
        fallback_runtime: None,
        settings_observers: None,
        _main_observers: main_observers,
        _task: task,
    });
    let settings = desktop.preferences.window_handle();
    desktop.remote.observe_settings(settings, cx);
    desktop.remote.inactive_status = SettingsRemoteStatus::Starting;
    update_settings(&mut desktop, cx);
}

/// Populate the interface selector when settings opens, including before opt-in.
pub(super) fn refresh_interfaces(state: &Rc<RefCell<Desktop>>, cx: &mut App) {
    let mut desktop = state.borrow_mut();
    desktop.remote.interfaces = interface_options(&remote::interfaces().unwrap_or_default());
    update_settings(&mut desktop, cx);
}

pub(super) fn settings_intent(
    state: &Rc<RefCell<Desktop>>,
    intent: SettingsRemoteIntent,
    cx: &mut App,
) {
    let mut desktop = state.borrow_mut();
    let Some(run) = desktop.remote.run.as_ref() else {
        return;
    };
    if desktop.closed || desktop.quitting {
        return;
    }
    match (intent, &run.server) {
        (SettingsRemoteIntent::Retry, None) => {
            run.retry.send_replace(());
            desktop.remote.inactive_status = SettingsRemoteStatus::Starting;
        }
        (SettingsRemoteIntent::RegeneratePairing, Some(server)) => {
            let _ = server.renew_pairing();
        }
        (SettingsRemoteIntent::DisconnectDevice(id), Some(server)) => {
            server.revoke(id);
        }
        (SettingsRemoteIntent::DisconnectAll, Some(server)) => server.revoke_all(),
        _ => return,
    }
    update_settings(&mut desktop, cx);
}

fn update_settings(desktop: &mut Desktop, cx: &mut App) {
    let model = desktop.remote.model();
    let busy = desktop
        .main
        .upgrade()
        .is_some_and(|view| desktop.playback_busy(view.read(cx)));
    desktop.preferences.update_remote(model, busy, cx);
}

type DesktopRef = Weak<RefCell<Desktop>>;

enum Start {
    Closed,
    Retry,
    Listening(Connection),
}

struct Connection {
    commands: mpsc::Receiver<QueuedCommand>,
    details: watch::Receiver<()>,
    status: watch::Receiver<RemoteStatus>,
}

async fn supervise(
    state: DesktopRef,
    main: WindowHandle<KadrView>,
    preference: Option<String>,
    mut changes: watch::Receiver<()>,
    mut retry: watch::Receiver<()>,
    cx: &AsyncApp,
) {
    loop {
        let scan = cx
            .background_executor()
            .spawn(async move { remote::interfaces() })
            .await;
        let Ok(start) =
            cx.update(|cx| start_listener(&state, main, preference.as_deref(), scan, cx))
        else {
            return;
        };
        match start {
            Start::Closed => return,
            Start::Retry => {}
            Start::Listening(connection) => {
                let Some(status) = receive(&state, main, connection, &mut changes, cx).await else {
                    return;
                };
                if cx
                    .update(|cx| listener_stopped(&state, status, cx))
                    .is_err()
                {
                    return;
                }
                if status == RemoteStatus::InterfaceChanged {
                    continue;
                }
            }
        }
        tokio::select! {
            _ = cx.background_executor().timer(RETRY_INTERVAL) => {},
            result = retry.changed() => if result.is_err() { return },
        }
    }
}

fn start_listener(
    weak: &DesktopRef,
    main: WindowHandle<KadrView>,
    preference: Option<&str>,
    scan: io::Result<Vec<NetworkInterface>>,
    cx: &mut App,
) -> Start {
    let Some(state) = weak.upgrade() else {
        return Start::Closed;
    };
    let settings = state.borrow().preferences.window_handle();
    let Some(snapshot) = read_snapshot(main, settings, cx) else {
        return Start::Closed;
    };
    let mut desktop = state.borrow_mut();
    if desktop.closed || desktop.quitting || desktop.remote.run.is_none() {
        return Start::Closed;
    }
    desktop.remote.interfaces = scan
        .as_deref()
        .map_or_else(|_| Vec::new(), interface_options);
    let result = scan
        .map_err(|_| SettingsRemoteStatus::BindFailed)
        .and_then(|interfaces| {
            bind_address(&interfaces, preference).and_then(|address| {
                let run = desktop.remote.run.as_mut().unwrap();
                run.runtime(cx)
                    .and_then(|runtime| RemoteServer::start(&runtime, address, ASSETS, snapshot))
                    .map_err(|_| SettingsRemoteStatus::BindFailed)
                    .map(|(server, commands)| {
                        let connection = Connection {
                            commands,
                            details: server.subscribe_details(),
                            status: server.subscribe_status(),
                        };
                        run.server = Some(server);
                        connection
                    })
            })
        });
    let start = match result {
        Ok(connection) => Start::Listening(connection),
        Err(status) => {
            desktop.remote.inactive_status = status;
            Start::Retry
        }
    };
    update_settings(&mut desktop, cx);
    start
}

fn listener_stopped(state: &DesktopRef, status: RemoteStatus, cx: &mut App) {
    let Some(state) = state.upgrade() else { return };
    let mut desktop = state.borrow_mut();
    if let Some(run) = &mut desktop.remote.run {
        run.server = None;
        desktop.remote.inactive_status = if status == RemoteStatus::InterfaceChanged {
            SettingsRemoteStatus::Starting
        } else {
            SettingsRemoteStatus::BindFailed
        };
        update_settings(&mut desktop, cx);
    }
}

async fn receive(
    state: &DesktopRef,
    main: WindowHandle<KadrView>,
    mut connection: Connection,
    changes: &mut watch::Receiver<()>,
    cx: &AsyncApp,
) -> Option<RemoteStatus> {
    let mut publish_at = None;
    loop {
        // Bound publication frequency without a ticker when the view is idle.
        tokio::select! {
            biased;
            status = connection.status.changed() => {
                return Some(if status.is_ok() {
                    *connection.status.borrow_and_update()
                } else {
                    RemoteStatus::ListenerFailed
                });
            }
            _ = async { publish_at.as_mut().unwrap().await }, if publish_at.is_some() => {
                changes.borrow_and_update();
                publish_at = None;
                cx.update(|cx| publish_snapshot(state, main, cx)).ok()?;
            }
            changed = changes.changed(), if publish_at.is_none() => {
                changed.ok()?;
                publish_at = Some(cx.background_executor().timer(STATE_INTERVAL));
            }
            changed = connection.details.changed() => {
                if changed.is_err() {
                    return Some(RemoteStatus::ListenerFailed);
                }
                cx.update(|cx| {
                    if let Some(state) = state.upgrade() {
                        update_settings(&mut state.borrow_mut(), cx);
                    }
                }).ok()?;
            }
            command = connection.commands.recv() => {
                let Some(command) = command else { return Some(RemoteStatus::ListenerFailed) };
                cx.update(|cx| {
                    let Some(state) = state.upgrade() else { return };
                    let settings = {
                        let desktop = state.borrow();
                        if desktop.closed || desktop.quitting {
                            return;
                        }
                        desktop.preferences.window_handle()
                    };
                    command.dispatch(|command| dispatch(main, settings, command, cx));
                }).ok()?;
            }
        }
    }
}

fn publish_snapshot(state: &DesktopRef, main: WindowHandle<KadrView>, cx: &mut App) {
    let Some(state) = state.upgrade() else { return };
    let settings = state.borrow().preferences.window_handle();
    let Some(snapshot) = read_snapshot(main, settings, cx) else {
        return;
    };
    if let Some(server) = state
        .borrow()
        .remote
        .run
        .as_ref()
        .and_then(|run| run.server.as_ref())
    {
        server.publish(snapshot);
    }
}

fn bind_address(
    interfaces: &[NetworkInterface],
    preference: Option<&str>,
) -> Result<SocketAddr, SettingsRemoteStatus> {
    let interface = match preference {
        Some(key) => interfaces
            .iter()
            .find(|interface| interface.key == key)
            .ok_or(SettingsRemoteStatus::InterfaceUnavailable),
        None => remote::recommended_interface(interfaces).ok_or(SettingsRemoteStatus::NoInterface),
    }?;
    Ok(SocketAddr::new(interface.preferred_address, 0))
}

fn interface_options(interfaces: &[NetworkInterface]) -> Vec<SettingsRemoteInterface> {
    interfaces
        .iter()
        .map(|interface| SettingsRemoteInterface {
            key: interface.key.clone(),
            name: interface.name.clone(),
            address: interface.preferred_address.to_string(),
        })
        .collect()
}

fn read_snapshot(
    main: WindowHandle<KadrView>,
    settings: Option<WindowHandle<SettingsWindow>>,
    cx: &mut App,
) -> Option<Snapshot> {
    let (navigation, player) = main
        .update(cx, |view, window, cx| {
            (
                view.remote_navigation_snapshot(window, cx),
                view.remote_playback_snapshot(window),
            )
        })
        .ok()?;
    let mut snapshot = settings
        .and_then(|settings| {
            settings
                .update(cx, |view, window, cx| {
                    window.is_window_active().then(|| {
                        let text_input = view.remote_text_input(window, cx).map(transport_text);
                        let mut actions = vec![Action::Navigate, Action::Select, Action::Back];
                        if text_input.is_some() {
                            actions.extend([Action::InputText, Action::SubmitText]);
                        }
                        Snapshot {
                            screen: "settings".into(),
                            screen_label: settings_window_title(view.language()).into(),
                            actions,
                            text_input,
                            ..Default::default()
                        }
                    })
                })
                .ok()
                .flatten()
        })
        .unwrap_or_else(|| Snapshot {
            screen: navigation.screen.into(),
            screen_label: navigation.screen_label,
            active_title: navigation.active_title.map(|title| bounded_label(&title)),
            actions: navigation
                .actions
                .into_iter()
                .filter_map(navigation_action)
                .collect(),
            text_input: navigation.text_input.map(transport_text),
            playback: None,
        });
    if let Some(player) = player {
        let playing = transport_playback(player, &mut snapshot.actions);
        if snapshot.screen == "player" {
            snapshot.active_title = Some(playing.title.clone());
        }
        snapshot.playback = Some(playing);
    } else if snapshot.screen == "player" {
        snapshot.active_title = None;
    }
    Some(snapshot)
}

fn dispatch(
    main: WindowHandle<KadrView>,
    settings: Option<WindowHandle<SettingsWindow>>,
    command: Command,
    cx: &mut App,
) -> bool {
    match ui_command(command) {
        UiCommand::Playback(command) => main
            .update(cx, |view, window, cx| {
                view.dispatch_remote_playback(command, window, cx).is_ok()
            })
            .unwrap_or(false),
        UiCommand::Navigation(command) => {
            if let Some(settings) = settings
                && let Ok(Some(applied)) = settings.update(cx, |view, window, cx| {
                    window
                        .is_window_active()
                        .then(|| dispatch_settings(view, command.clone(), window, cx))
                })
            {
                return applied;
            }
            main.update(cx, |view, window, cx| {
                view.dispatch_remote_navigation(command, window, cx)
            })
            .unwrap_or(false)
        }
    }
}

fn dispatch_settings(
    view: &mut SettingsWindow,
    command: RemoteNavigationCommand,
    window: &mut Window,
    cx: &mut Context<SettingsWindow>,
) -> bool {
    use RemoteNavigationCommand as Nav;
    match command {
        Nav::Navigate(direction) => view.remote_navigate(direction, window, cx),
        Nav::Select => view.remote_select(window, cx),
        Nav::Back => {
            view.remote_back(window, cx);
            true
        }
        Nav::InputText { input_id, text } => {
            view.remote_input_text(input_id.as_deref(), text, window, cx)
        }
        Nav::SubmitText { input_id } => view.remote_submit_text(input_id.as_deref(), window, cx),
        Nav::Home | Nav::Search => false,
    }
}

#[derive(Debug, PartialEq, Eq)]
enum UiCommand {
    Navigation(RemoteNavigationCommand),
    Playback(RemotePlaybackCommand),
}

fn ui_command(command: Command) -> UiCommand {
    use RemoteNavigationCommand as Nav;
    use RemotePlaybackCommand as Player;
    use UiCommand::{Navigation, Playback};
    match command {
        Command::Navigate { direction } => Navigation(Nav::Navigate(match direction {
            Direction::Up => kadr_ui::Direction::Up,
            Direction::Down => kadr_ui::Direction::Down,
            Direction::Left => kadr_ui::Direction::Left,
            Direction::Right => kadr_ui::Direction::Right,
        })),
        Command::Select => Navigation(Nav::Select),
        Command::Back => Navigation(Nav::Back),
        Command::Home => Navigation(Nav::Home),
        Command::Search => Navigation(Nav::Search),
        Command::InputText { input_id, text } => Navigation(Nav::InputText { input_id, text }),
        Command::SubmitText { input_id } => Navigation(Nav::SubmitText { input_id }),
        Command::TogglePlayback => Playback(Player::TogglePlayback),
        Command::SeekRelative { seconds } => Playback(Player::SeekRelative(seconds)),
        Command::SeekTo { seconds } => Playback(Player::SeekTo(seconds)),
        Command::SetVolume { volume } => Playback(Player::SetVolume(volume)),
        Command::ToggleMute => Playback(Player::ToggleMute),
        Command::ToggleFullscreen => Playback(Player::ToggleFullscreen),
        Command::SelectAudioTrack { id } => Playback(Player::SelectAudioTrack(id)),
        Command::SelectSubtitleTrack { id } => Playback(Player::SelectSubtitleTrack(id)),
        Command::ToggleSubtitles => Playback(Player::ToggleSubtitles),
    }
}

fn navigation_action(action: &str) -> Option<Action> {
    Some(match action {
        "navigate" => Action::Navigate,
        "select" => Action::Select,
        "back" => Action::Back,
        "home" => Action::Home,
        "search" => Action::Search,
        "input_text" => Action::InputText,
        "submit_text" => Action::SubmitText,
        _ => return None,
    })
}

fn playback_action(action: RemotePlaybackAction) -> Action {
    use RemotePlaybackAction as Player;
    match action {
        Player::TogglePlayback => Action::TogglePlayback,
        Player::SeekRelative => Action::SeekRelative,
        Player::SeekTo => Action::SeekTo,
        Player::SetVolume => Action::SetVolume,
        Player::ToggleMute => Action::ToggleMute,
        Player::ToggleFullscreen => Action::ToggleFullscreen,
        Player::SelectAudioTrack => Action::SelectAudioTrack,
        Player::SelectSubtitleTrack => Action::SelectSubtitleTrack,
        Player::ToggleSubtitles => Action::ToggleSubtitles,
    }
}

fn transport_text(input: RemoteTextInput) -> TextInput {
    // Avoid publishing a partial value that the remote could send back as an edit.
    let text = if input.text.len() <= 2048 {
        input.text
    } else {
        String::new()
    };
    TextInput {
        id: input.id.into(),
        label: input.label,
        text,
    }
}

fn transport_playback(player: RemotePlaybackSnapshot, actions: &mut Vec<Action>) -> Playback {
    actions.extend(player.actions.into_iter().map(playback_action));
    Playback {
        title: bounded_label(&player.title),
        episode: player.episode.map(
            |RemotePlaybackEpisode {
                 season,
                 episode,
                 name,
             }| {
                let code = format!("S{season:02}E{episode:02}");
                match name {
                    Some(name) => format!("{code} · {}", bounded_label(&name)),
                    None => code,
                }
            },
        ),
        position: player.position,
        duration: player.duration,
        seekable: player.seekable,
        paused: player.paused,
        muted: player.muted,
        buffering: player.buffering,
        volume: player.volume,
        fullscreen: player.fullscreen,
        audio_tracks: transport_tracks(player.audio_tracks),
        subtitle_tracks: transport_tracks(player.subtitle_tracks),
    }
}

fn transport_tracks(mut tracks: Vec<RemotePlaybackTrack>) -> Vec<Track> {
    // Keep an oversized media track list within the transport's snapshot budget.
    const MAX_TRACKS: usize = 64;
    if tracks.len() > MAX_TRACKS {
        if !tracks[..MAX_TRACKS].iter().any(|track| track.selected)
            && let Some(index) = tracks.iter().position(|track| track.selected)
        {
            tracks.swap(MAX_TRACKS - 1, index);
        }
        tracks.truncate(MAX_TRACKS);
    }
    tracks
        .into_iter()
        .map(|track| Track {
            id: track.id,
            label: bounded_label(&track.label),
            selected: track.selected,
        })
        .collect()
}

fn bounded_label(text: &str) -> String {
    text.chars().take(160).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_keep_playback_arguments_and_the_target_text_field() {
        use RemoteNavigationCommand as Nav;
        use RemotePlaybackCommand as Player;
        use UiCommand::{Navigation, Playback};

        let input_id = Some("quick_search".into());
        assert_eq!(
            ui_command(Command::InputText {
                input_id: input_id.clone(),
                text: "Москва".into(),
            }),
            Navigation(Nav::InputText {
                input_id: input_id.clone(),
                text: "Москва".into(),
            })
        );
        assert_eq!(
            ui_command(Command::SubmitText {
                input_id: input_id.clone()
            }),
            Navigation(Nav::SubmitText { input_id })
        );
        assert_eq!(
            ui_command(Command::SeekRelative { seconds: -30 }),
            Playback(Player::SeekRelative(-30))
        );
        assert_eq!(
            ui_command(Command::SelectAudioTrack {
                id: "9223372036854775807".into()
            }),
            Playback(Player::SelectAudioTrack("9223372036854775807".into()))
        );
        assert_eq!(
            ui_command(Command::SelectSubtitleTrack { id: None }),
            Playback(Player::SelectSubtitleTrack(None))
        );
    }

    #[test]
    fn an_unavailable_explicit_interface_never_binds_another_address() {
        let address = "192.168.10.12".parse().unwrap();
        let available = [NetworkInterface {
            key: "lan".into(),
            name: "LAN".into(),
            addresses: vec![address],
            preferred_address: address,
        }];
        assert!(matches!(
            bind_address(&available, Some("missing")),
            Err(SettingsRemoteStatus::InterfaceUnavailable)
        ));
        assert!(matches!(
            bind_address(&[], None),
            Err(SettingsRemoteStatus::NoInterface)
        ));
        assert!(
            matches!(bind_address(&available, Some("lan")), Ok(bound) if bound == SocketAddr::new(address, 0))
        );
    }

    #[test]
    fn bounding_the_wire_track_list_keeps_its_selected_track() {
        let tracks = (0..100)
            .map(|id| RemotePlaybackTrack {
                id: id.to_string(),
                label: "界".repeat(500),
                selected: id == 99,
            })
            .collect();
        let visible = transport_tracks(tracks);
        assert_eq!(visible.len(), 64);
        assert_eq!(
            visible.iter().find(|track| track.selected).unwrap().id,
            "99"
        );
        assert_eq!(visible[0].label.chars().count(), 160);
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires a native X11 or Wayland display"]
    fn search_dispatch_builds_the_wire_snapshot_from_the_actual_window() {
        use gpui::{AnyWindowHandle, AppContext, Application, WindowOptions};
        use kadr_ui::{IconAssets, Language, settings_window::SettingsValues};

        Application::new().with_assets(IconAssets).run(|cx| {
            let main = cx
                .open_window(WindowOptions::default(), |_, cx| {
                    cx.new(|cx| {
                        let mut view = KadrView::with_language(Language::English);
                        view.set_settings(true, SettingsValues::default(), cx);
                        view
                    })
                })
                .unwrap();
            let window: AnyWindowHandle = main.into();
            window
                .update(cx, |_, window, cx| {
                    window.refresh();
                    window.draw(cx).clear();
                })
                .unwrap();

            let home = read_snapshot(main, None, cx).unwrap();
            assert_eq!(home.screen, "home");
            assert!(home.actions.contains(&Action::Search));
            assert!(!home.actions.contains(&Action::TogglePlayback));
            assert!(!dispatch(main, None, Command::TogglePlayback, cx));
            assert!(dispatch(main, None, Command::Search, cx));
            let search = read_snapshot(main, None, cx).unwrap();
            assert_eq!(search.screen, "quick_search");
            let id = search.text_input.unwrap().id;
            assert!(!dispatch(
                main,
                None,
                Command::InputText {
                    input_id: Some("proxy".into()),
                    text: "unrelated".into(),
                },
                cx
            ));
            assert!(dispatch(
                main,
                None,
                Command::InputText {
                    input_id: Some(id.clone()),
                    text: "Москва".into(),
                },
                cx
            ));
            assert_eq!(
                read_snapshot(main, None, cx)
                    .unwrap()
                    .text_input
                    .unwrap()
                    .text,
                "Москва"
            );
            assert!(dispatch(
                main,
                None,
                Command::SubmitText { input_id: Some(id) },
                cx
            ));
            assert_eq!(read_snapshot(main, None, cx).unwrap().screen, "search");
            assert!(dispatch(main, None, Command::Back, cx));
            assert_eq!(read_snapshot(main, None, cx).unwrap().screen, "home");
            cx.spawn(async |cx| cx.update(|cx| cx.quit()).unwrap())
                .detach();
        });
    }
}

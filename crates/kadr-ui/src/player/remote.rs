use std::collections::HashMap;

use gpui::{Context, Window};

use super::{KadrView, Player, PlayerAction, PlayerTrack, tracks};
use crate::Language;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemotePlaybackAction {
    TogglePlayback,
    SeekRelative,
    SeekTo,
    SetVolume,
    ToggleMute,
    ToggleFullscreen,
    SelectAudioTrack,
    SelectSubtitleTrack,
    ToggleSubtitles,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemotePlaybackCommand {
    TogglePlayback,
    SeekRelative(i64),
    SeekTo(u64),
    SetVolume(u8),
    ToggleMute,
    ToggleFullscreen,
    SelectAudioTrack(String),
    SelectSubtitleTrack(Option<String>),
    ToggleSubtitles,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemotePlaybackError {
    Unavailable,
    InvalidArgument,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemotePlaybackEpisode {
    pub season: u16,
    pub episode: u16,
    pub name: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemotePlaybackTrack {
    pub id: String,
    pub label: String,
    pub selected: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RemotePlaybackSnapshot {
    pub title: String,
    pub episode: Option<RemotePlaybackEpisode>,
    /// Current position in seconds, when reported by the player.
    pub position: Option<f64>,
    /// Media length in seconds, when known.
    pub duration: Option<f64>,
    pub seekable: bool,
    /// The retained player is loading, suspended, or finished.
    pub idle: bool,
    pub paused: bool,
    pub muted: bool,
    pub buffering: bool,
    pub volume: u8,
    pub fullscreen: bool,
    pub audio_tracks: Vec<RemotePlaybackTrack>,
    pub subtitle_tracks: Vec<RemotePlaybackTrack>,
    pub actions: Vec<RemotePlaybackAction>,
}

impl RemotePlaybackAction {
    const ALL: [Self; 9] = [
        Self::TogglePlayback,
        Self::SeekRelative,
        Self::SeekTo,
        Self::SetVolume,
        Self::ToggleMute,
        Self::ToggleFullscreen,
        Self::SelectAudioTrack,
        Self::SelectSubtitleTrack,
        Self::ToggleSubtitles,
    ];
}

impl RemotePlaybackCommand {
    fn action(&self) -> RemotePlaybackAction {
        use RemotePlaybackAction as Action;
        match self {
            Self::TogglePlayback => Action::TogglePlayback,
            Self::SeekRelative(_) => Action::SeekRelative,
            Self::SeekTo(_) => Action::SeekTo,
            Self::SetVolume(_) => Action::SetVolume,
            Self::ToggleMute => Action::ToggleMute,
            Self::ToggleFullscreen => Action::ToggleFullscreen,
            Self::SelectAudioTrack(_) => Action::SelectAudioTrack,
            Self::SelectSubtitleTrack(_) => Action::SelectSubtitleTrack,
            Self::ToggleSubtitles => Action::ToggleSubtitles,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Dispatch {
    Player(PlayerAction),
    Fullscreen,
}

const TORRENT_TRACK_PREFIX: &str = "torrent:";

impl KadrView {
    /// Read the current embedded playback state in the owning window. A retained,
    /// inactive player can provide display information with an empty action list.
    pub fn remote_playback_snapshot(&self, window: &Window) -> Option<RemotePlaybackSnapshot> {
        self.remote_playback_snapshot_at(window.is_fullscreen())
    }

    /// Validate against the live player and use the same path as desktop controls.
    pub fn dispatch_remote_playback(
        &mut self,
        command: RemotePlaybackCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), RemotePlaybackError> {
        match self.resolve_remote_playback(command)? {
            Dispatch::Player(action) => self.perform_player_action(action, cx),
            Dispatch::Fullscreen => {
                let was_expanded = self.player.as_ref().is_some_and(|player| player.expanded);
                if !was_expanded {
                    self.expand_player(cx);
                }
                if was_expanded || !window.is_fullscreen() {
                    self.fullscreen_player(window, cx);
                }
            }
        }
        Ok(())
    }

    fn remote_playback_snapshot_at(
        &self,
        window_fullscreen: bool,
    ) -> Option<RemotePlaybackSnapshot> {
        let player = self.player.as_ref().filter(|_| self.model.embedded)?;
        let active = self.active_remote_player().is_some();
        let language = self.language();
        let state = &player.state;
        let actions = RemotePlaybackAction::ALL
            .into_iter()
            .filter(|action| active && player.supports_remote_action(*action))
            .collect();
        let (audio_tracks, subtitle_tracks) = if active {
            (
                player.remote_tracks(false, language),
                player.remote_tracks(true, language),
            )
        } else {
            (Vec::new(), Vec::new())
        };
        Some(RemotePlaybackSnapshot {
            title: display_metadata(&player.media.title)
                .unwrap_or_else(|| language.text("Видео", "Video"))
                .to_owned(),
            episode: player
                .media
                .episode
                .map(|(season, episode)| RemotePlaybackEpisode {
                    season,
                    episode,
                    name: player
                        .episode_title
                        .as_deref()
                        .and_then(display_metadata)
                        .map(str::to_owned),
                }),
            position: timeline_seconds(state.position),
            duration: remote_duration(player),
            seekable: active && state.seekable,
            idle: !active,
            paused: state.paused,
            muted: state.muted,
            buffering: !player.completed && !state.failed && state.buffering,
            volume: state.volume.round().clamp(0., 100.) as u8,
            fullscreen: player.expanded && window_fullscreen,
            audio_tracks,
            subtitle_tracks,
            actions,
        })
    }

    fn active_remote_player(&self) -> Option<&Player> {
        self.player.as_ref().filter(|player| {
            self.browsing_during_playback()
                && self.model.playback_active
                && player.state.loaded
                && !player.completed
                && !player.state.failed
        })
    }

    fn resolve_remote_playback(
        &self,
        command: RemotePlaybackCommand,
    ) -> Result<Dispatch, RemotePlaybackError> {
        use RemotePlaybackCommand as Command;
        use RemotePlaybackError::{InvalidArgument, Unavailable};
        let player = self
            .active_remote_player()
            .filter(|player| player.supports_remote_action(command.action()))
            .ok_or(Unavailable)?;
        let action = match command {
            Command::TogglePlayback => PlayerAction::TogglePause,
            Command::SeekRelative(seconds) => {
                PlayerAction::SeekRelative(i32::try_from(seconds).map_err(|_| InvalidArgument)?)
            }
            Command::SeekTo(seconds) => PlayerAction::Seek(
                seconds
                    .checked_mul(1000)
                    .filter(|_| {
                        remote_duration(player).is_some_and(|duration| seconds <= duration as u64)
                    })
                    .ok_or(InvalidArgument)?,
            ),
            Command::SetVolume(volume) if volume <= 100 => PlayerAction::Volume(volume),
            Command::SetVolume(_) => return Err(InvalidArgument),
            Command::ToggleMute => PlayerAction::ToggleMute,
            Command::ToggleFullscreen => return Ok(Dispatch::Fullscreen),
            Command::SelectAudioTrack(id) => PlayerAction::Audio(
                player
                    .remote_native_track(&id, false)
                    .ok_or(InvalidArgument)?,
            ),
            Command::SelectSubtitleTrack(None) => PlayerAction::Subtitle(None),
            Command::SelectSubtitleTrack(Some(id)) => {
                if let Some(attachment) = id.strip_prefix(TORRENT_TRACK_PREFIX) {
                    let file = player
                        .subtitles
                        .iter()
                        .find_map(|(file, _)| (file.to_string() == attachment).then_some(*file))
                        .ok_or(InvalidArgument)?;
                    if player.state.subtitle_pending == Some(file) {
                        return Err(Unavailable);
                    }
                    PlayerAction::TorrentSubtitle(file)
                } else {
                    PlayerAction::Subtitle(Some(
                        player
                            .remote_native_track(&id, true)
                            .ok_or(InvalidArgument)?,
                    ))
                }
            }
            Command::ToggleSubtitles => player.remote_toggle_subtitles().ok_or(Unavailable)?,
        };
        Ok(Dispatch::Player(action))
    }
}

impl Player {
    fn supports_remote_action(&self, action: RemotePlaybackAction) -> bool {
        use RemotePlaybackAction as Action;
        match action {
            Action::SeekRelative => self.state.seekable,
            Action::SeekTo => self.state.seekable && remote_duration(self).is_some(),
            Action::SelectAudioTrack => self.state.tracks.iter().any(|track| !track.subtitle),
            Action::SelectSubtitleTrack => {
                !self.subtitles.is_empty() || self.state.tracks.iter().any(|track| track.subtitle)
            }
            Action::ToggleSubtitles => self.remote_toggle_subtitles().is_some(),
            Action::TogglePlayback
            | Action::SetVolume
            | Action::ToggleMute
            | Action::ToggleFullscreen => true,
        }
    }

    fn remote_native_track(&self, id: &str, subtitle: bool) -> Option<i64> {
        self.state.tracks.iter().find_map(|track| {
            (track.subtitle == subtitle && track.id.to_string() == id).then_some(track.id)
        })
    }

    fn remote_toggle_subtitles(&self) -> Option<PlayerAction> {
        let mut subtitles = self.state.tracks.iter().filter(|track| track.subtitle);
        if self.state.subtitle_pending.is_some() || subtitles.clone().any(|track| track.selected) {
            return Some(PlayerAction::Subtitle(None));
        }
        self.last_subtitle
            .filter(|id| subtitles.clone().any(|track| track.id == *id))
            .or_else(|| subtitles.next().map(|track| track.id))
            .map(|id| PlayerAction::Subtitle(Some(id)))
            .or_else(|| {
                self.subtitles
                    .first()
                    .map(|(id, _)| PlayerAction::TorrentSubtitle(*id))
            })
    }

    fn remote_tracks(&self, subtitle: bool, language: Language) -> Vec<RemotePlaybackTrack> {
        let mut choices: Vec<_> = self
            .state
            .tracks
            .iter()
            .filter(|track| track.subtitle == subtitle)
            .map(|track| {
                let (mut label, detail) = self.remote_track_labels(track, language);
                if let Some(detail) = detail {
                    label.push_str(" · ");
                    label.push_str(&detail);
                }
                RemotePlaybackTrack {
                    id: track.id.to_string(),
                    label,
                    selected: track.selected,
                }
            })
            .collect();
        if subtitle {
            choices.extend(self.subtitles.iter().map(|(id, name)| {
                let mut label = attachment_filename(name)
                    .map(str::to_owned)
                    .unwrap_or_else(|| {
                        crate::localized_format!(language, "Субтитры {}", "Subtitles {}", id)
                    });
                if self.state.subtitle_pending == Some(*id) {
                    label = format!("{} · {label}", language.text("Загрузка", "Loading"));
                }
                RemotePlaybackTrack {
                    id: format!("{TORRENT_TRACK_PREFIX}{id}"),
                    label,
                    // A loaded attachment is selected via its live mpv track ID.
                    selected: false,
                }
            }));
        }
        let mut counts = HashMap::new();
        for choice in &choices {
            *counts.entry(choice.label.clone()).or_insert(0_usize) += 1;
        }
        for choice in &mut choices {
            if counts[&choice.label] > 1 {
                choice.label.push_str(&format!(" · #{}", choice.id));
            }
        }
        choices
    }

    fn remote_track_labels(
        &self,
        track: &PlayerTrack,
        language: Language,
    ) -> (String, Option<String>) {
        let Some(title) = track
            .title
            .as_deref()
            .filter(|title| display_metadata(title).is_none())
        else {
            return tracks::labels(track, language);
        };
        let mut safe = track.clone();
        safe.title = self
            .subtitles
            .iter()
            .find(|(_, name)| name == title)
            .and_then(|(_, name)| attachment_filename(name))
            .map(str::to_owned);
        tracks::labels(&safe, language)
    }
}

fn timeline_seconds(seconds: Option<f64>) -> Option<f64> {
    seconds.filter(|seconds| seconds.is_finite() && *seconds >= 0.)
}

fn remote_duration(player: &Player) -> Option<f64> {
    timeline_seconds(player.state.duration).filter(|duration| *duration > 0.)
}

pub(crate) fn display_metadata(text: &str) -> Option<&str> {
    let text = text.trim();
    (!text.is_empty() && !text.contains(['/', '\\']) && !has_locator_syntax(text)).then_some(text)
}

// Native torrent labels use relative paths. Their basename is enough to identify
// the choice without publishing the directory names.
fn attachment_filename(name: &str) -> Option<&str> {
    if name.starts_with(['/', '\\']) || has_locator_syntax(name) {
        return None;
    }
    display_metadata(name.rsplit(['/', '\\']).next()?)
}

fn has_locator_syntax(text: &str) -> bool {
    text.contains('=')
        || text.chars().any(char::is_control)
        || text.split_whitespace().any(|part| {
            let part = part.trim_start_matches(['(', '[', '<', '"', '\'']);
            part.split_once('?')
                .is_some_and(|(_, query)| !query.is_empty())
                || part.split_once(':').is_some_and(|(scheme, rest)| {
                    !rest.is_empty()
                        && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
                        && scheme
                            .bytes()
                            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'-' | b'.'))
                })
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "linux")]
    use crate::{PlayerMedia, PlayerState};
    #[cfg(target_os = "linux")]
    use gpui::AppContext as _;

    #[cfg(target_os = "linux")]
    fn track(id: i64, subtitle: bool, selected: bool, title: &str) -> PlayerTrack {
        PlayerTrack {
            id,
            subtitle,
            selected,
            title: Some(title.into()),
            language: Some("eng".into()),
            codec: None,
            channels: None,
            forced: false,
            hearing_impaired: false,
        }
    }

    #[cfg(target_os = "linux")]
    fn state() -> PlayerState {
        PlayerState {
            position: Some(11.25),
            duration: Some(90.5),
            seekable: true,
            loaded: true,
            volume: 64.7,
            tracks: vec![
                track(8, false, true, "Original"),
                track(13, false, false, "Commentary"),
                track(4, true, true, "private/folder/captions.srt"),
            ],
            ..Default::default()
        }
    }

    #[cfg(target_os = "linux")]
    fn assert_idle(view: &KadrView) {
        let snapshot = view.remote_playback_snapshot_at(false).unwrap();
        assert!(snapshot.idle);
        assert!(snapshot.actions.is_empty());
        assert!(!snapshot.seekable);
        assert_eq!(
            view.resolve_remote_playback(RemotePlaybackCommand::TogglePlayback),
            Err(RemotePlaybackError::Unavailable)
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn projects_live_state_and_resolves_commands_in_the_player_lifecycle() {
        use RemotePlaybackAction as Action;
        use RemotePlaybackCommand as Command;
        use RemotePlaybackError::{InvalidArgument, Unavailable};

        gpui::Application::headless().run(|cx| {
            let view = cx.new(|_| KadrView::with_language(Language::English));
            view.update(cx, |view, cx| {
                view.set_playback_active(true, cx);
                assert!(view.remote_playback_snapshot_at(false).is_none());
                assert_eq!(
                    view.resolve_remote_playback(Command::TogglePlayback),
                    Err(Unavailable)
                );

                view.open_player(
                    7,
                    PlayerMedia {
                        id: "private-media-id".into(),
                        title: "Series: The Return".into(),
                        episode: Some((2, 3)),
                        source: "https://source.example/video?token=source-secret".into(),
                    },
                    vec![(4, "private/folder/captions.srt".into())],
                    || None,
                    |_| {},
                    cx,
                );
                view.player.as_mut().unwrap().episode_title = Some("The Crossing".into());
                assert_idle(view);
                assert!(view.remote_playback_snapshot_at(false).unwrap().buffering);

                view.update_player(7, state(), cx);
                let snapshot = view.remote_playback_snapshot_at(false).unwrap();
                assert_eq!(snapshot.title, "Series: The Return");
                assert_eq!(
                    snapshot.episode,
                    Some(RemotePlaybackEpisode {
                        season: 2,
                        episode: 3,
                        name: Some("The Crossing".into()),
                    })
                );
                assert_eq!(snapshot.actions, Action::ALL);
                assert_eq!(snapshot.position, Some(11.25));
                assert_eq!(snapshot.duration, Some(90.5));
                assert_eq!(snapshot.volume, 65);
                assert!(!snapshot.idle && snapshot.seekable);
                assert!(!snapshot.fullscreen);
                assert!(view.remote_playback_snapshot_at(true).unwrap().fullscreen);
                view.player.as_mut().unwrap().expanded = false;
                let mini = view.remote_playback_snapshot_at(true).unwrap();
                assert!(!mini.fullscreen);
                assert_eq!(mini.actions, snapshot.actions);
                assert_eq!(mini.position, snapshot.position);
                assert_eq!(
                    snapshot.audio_tracks,
                    [
                        RemotePlaybackTrack {
                            id: "8".into(),
                            label: "English · Original".into(),
                            selected: true,
                        },
                        RemotePlaybackTrack {
                            id: "13".into(),
                            label: "English · Commentary".into(),
                            selected: false,
                        },
                    ]
                );
                assert_eq!(
                    snapshot.subtitle_tracks,
                    [
                        RemotePlaybackTrack {
                            id: "4".into(),
                            label: "English · captions.srt".into(),
                            selected: true,
                        },
                        RemotePlaybackTrack {
                            id: "torrent:4".into(),
                            label: "captions.srt".into(),
                            selected: false,
                        },
                    ]
                );
                let published = format!("{snapshot:?}");
                for private in ["source.example", "source-secret", "private"] {
                    assert!(!published.contains(private));
                }

                for (command, action) in [
                    (Command::TogglePlayback, PlayerAction::TogglePause),
                    (Command::SeekRelative(-10), PlayerAction::SeekRelative(-10)),
                    (Command::SeekTo(90), PlayerAction::Seek(90_000)),
                    (Command::SetVolume(0), PlayerAction::Volume(0)),
                    (Command::SetVolume(100), PlayerAction::Volume(100)),
                    (Command::ToggleMute, PlayerAction::ToggleMute),
                    (
                        Command::SelectAudioTrack("13".into()),
                        PlayerAction::Audio(13),
                    ),
                    (
                        Command::SelectSubtitleTrack(Some("4".into())),
                        PlayerAction::Subtitle(Some(4)),
                    ),
                    (
                        Command::SelectSubtitleTrack(Some("torrent:4".into())),
                        PlayerAction::TorrentSubtitle(4),
                    ),
                    (
                        Command::SelectSubtitleTrack(None),
                        PlayerAction::Subtitle(None),
                    ),
                    (Command::ToggleSubtitles, PlayerAction::Subtitle(None)),
                ] {
                    assert_eq!(
                        view.resolve_remote_playback(command),
                        Ok(Dispatch::Player(action))
                    );
                }
                assert_eq!(
                    view.resolve_remote_playback(Command::ToggleFullscreen),
                    Ok(Dispatch::Fullscreen)
                );
                for command in [
                    Command::SeekRelative(i64::MAX),
                    Command::SeekRelative(i64::MIN),
                    Command::SeekTo(91),
                    Command::SeekTo(u64::MAX),
                    Command::SetVolume(101),
                    Command::SelectAudioTrack("".into()),
                    Command::SelectAudioTrack("4".into()),
                    Command::SelectAudioTrack("+8".into()),
                    Command::SelectAudioTrack("08".into()),
                    Command::SelectSubtitleTrack(Some("13".into())),
                    Command::SelectSubtitleTrack(Some("off".into())),
                    Command::SelectSubtitleTrack(Some("torrent:04".into())),
                    Command::SelectSubtitleTrack(Some("torrent:5".into())),
                ] {
                    assert_eq!(view.resolve_remote_playback(command), Err(InvalidArgument));
                }

                let mut next = state();
                next.position = Some(22.5);
                next.volume = 101.;
                next.paused = true;
                next.muted = true;
                next.buffering = true;
                next.tracks[0].selected = false;
                next.tracks[1].selected = true;
                next.tracks[2].selected = false;
                next.tracks.insert(2, track(3, true, false, "Forced"));
                view.update_player(7, next, cx);
                view.update_player(6, state(), cx);
                let updated = view.remote_playback_snapshot_at(false).unwrap();
                assert_eq!(updated.position, Some(22.5));
                assert_eq!(updated.volume, 100);
                assert!(updated.paused && updated.muted && updated.buffering);
                assert!(updated.audio_tracks[1].selected);
                assert!(!updated.subtitle_tracks.iter().any(|track| track.selected));
                assert_eq!(
                    view.resolve_remote_playback(Command::ToggleSubtitles),
                    Ok(Dispatch::Player(PlayerAction::Subtitle(Some(4))))
                );

                let mut pending = state();
                pending.duration = Some(f64::INFINITY);
                pending.position = Some(f64::NAN);
                pending.subtitle_pending = Some(4);
                pending.tracks.clear();
                view.update_player(7, pending, cx);
                let updated = view.remote_playback_snapshot_at(false).unwrap();
                assert_eq!(updated.position, None);
                assert_eq!(updated.duration, None);
                assert!(updated.actions.contains(&Action::SeekRelative));
                assert!(!updated.actions.contains(&Action::SeekTo));
                assert!(!updated.actions.contains(&Action::SelectAudioTrack));
                assert_eq!(updated.subtitle_tracks[0].label, "Loading · captions.srt");
                assert_eq!(
                    view.resolve_remote_playback(Command::SelectSubtitleTrack(Some(
                        "torrent:4".into()
                    ))),
                    Err(Unavailable)
                );
                assert_eq!(
                    view.resolve_remote_playback(Command::ToggleSubtitles),
                    Ok(Dispatch::Player(PlayerAction::Subtitle(None)))
                );

                let player = view.player.as_mut().unwrap();
                player.media.title = "magnet:?xt=private-title".into();
                player.episode_title = Some("file:///private/episode".into());
                player.state.subtitle_pending = None;
                let updated = view.remote_playback_snapshot_at(false).unwrap();
                assert_eq!(updated.title, "Video");
                assert_eq!(updated.episode.unwrap().name, None);
                assert_eq!(
                    view.resolve_remote_playback(Command::ToggleSubtitles),
                    Ok(Dispatch::Player(PlayerAction::TorrentSubtitle(4)))
                );

                let player = view.player.as_mut().unwrap();
                player.state.seekable = false;
                player.subtitles.clear();
                let updated = view.remote_playback_snapshot_at(false).unwrap();
                assert_eq!(
                    updated.actions,
                    [
                        Action::TogglePlayback,
                        Action::SetVolume,
                        Action::ToggleMute,
                        Action::ToggleFullscreen
                    ]
                );
                assert_eq!(
                    view.resolve_remote_playback(Command::SeekRelative(10)),
                    Err(Unavailable)
                );
                assert_eq!(
                    view.resolve_remote_playback(Command::SelectSubtitleTrack(None)),
                    Err(Unavailable)
                );

                view.set_preparing(true, cx);
                assert_idle(view);
                view.set_preparing(false, cx);
                view.set_session_stopping(cx);
                assert_idle(view);
                view.set_playback_active(false, cx);
                assert_idle(view);
                view.set_playback_active(true, cx);
                view.player.as_mut().unwrap().state.failed = true;
                assert_idle(view);
                view.player.as_mut().unwrap().state.failed = false;
                view.end_player(7, true, cx);
                assert_idle(view);
                view.dismiss_player(cx);
                assert!(view.remote_playback_snapshot_at(false).is_none());
            });
            cx.spawn(async |cx| cx.update(|cx| cx.quit()).unwrap())
                .detach();
        });
    }

    #[test]
    fn filters_locator_syntax_from_display_metadata() {
        for locator in [
            "https://host.invalid/clip?session=hidden",
            "file:///local/clip",
            "local/folder/clip",
            r"C:\private\clip",
            "magnet:?xt=secret",
            "token=abc",
            "clip?secret",
            "Unsafe (data:opaque)",
            "Title\nDiagnostics",
        ] {
            assert_eq!(display_metadata(locator), None, "{locator}");
        }
        assert_eq!(
            display_metadata("  Who? The Movie: A Story  "),
            Some("Who? The Movie: A Story")
        );
        assert_eq!(
            attachment_filename("directory/episode.ass"),
            Some("episode.ass")
        );
        assert_eq!(
            attachment_filename("https://host.invalid/episode.ass"),
            None
        );
        assert_eq!(attachment_filename("/private/episode.ass"), None);
    }
}

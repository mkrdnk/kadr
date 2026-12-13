use std::{
    collections::HashMap,
    io,
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

use kadr_media::{
    embedded::{Control, InitialControls, Session, State, Surface},
    players::PlayerPlaybackOptions,
};
use tempfile::NamedTempFile;
use tokio::task::JoinHandle;

use super::{Active, Event, Level, Worker, persist_progress};

mod inhibitor;

const SUBTITLE_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Clone)]
pub struct TorrentSubtitle {
    pub id: usize,
    pub name: String,
}

pub struct EmbeddedPlayback {
    pub id: u64,
    pub title: String,
    pub media_id: String,
    pub episode: Option<(u16, u16)>,
    pub source: String,
    pub surface: Surface,
    pub subtitles: Vec<TorrentSubtitle>,
}

pub(super) struct ActivePlayer {
    id: u64,
    pub(super) session: Session,
    inhibitor: Option<inhibitor::PlaybackInhibitor>,
    subtitles: Vec<TorrentSubtitle>,
    files: HashMap<usize, NamedTempFile>,
    pending: Option<(usize, JoinHandle<io::Result<NamedTempFile>>)>,
    published: Option<(State, Option<usize>)>,
    download_error: bool,
}

impl ActivePlayer {
    pub(super) async fn launch(
        active: &Active,
        resume: Option<Duration>,
        preferences: PlayerPlaybackOptions,
        headless: bool,
        embedded: kadr_storage::EmbeddedPreferences,
    ) -> io::Result<Self> {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        let session = Session::launch(
            active.stream.url.clone(),
            resume,
            preferences,
            active.stream.sequential_http,
            headless,
            InitialControls {
                volume: embedded.volume,
                muted: embedded.muted,
                speed: embedded.speed,
                caption_scale: embedded.caption_scale,
            },
        )
        .await?;
        Ok(Self {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            session,
            inhibitor: inhibitor::PlaybackInhibitor::for_session(headless),
            subtitles: subtitle_files(active),
            files: HashMap::new(),
            pending: None,
            published: None,
            download_error: false,
        })
    }

    pub(super) fn presentation(&self, active: &Active) -> EmbeddedPlayback {
        let language = active.settings.language;
        let source = if active.stream.torrent.is_some() {
            "BitTorrent"
        } else if matches!(
            active.selection.origin,
            super::Origin::Saved { .. } | super::Origin::Managed(_)
        ) {
            language.text("Локальный файл", "Local file")
        } else {
            "HTTP"
        };
        EmbeddedPlayback {
            id: self.id,
            title: active.title.clone(),
            media_id: active.target.media_id.as_str().to_owned(),
            episode: active
                .target
                .episode
                .map(|item| (item.season, item.episode)),
            source: source.into(),
            surface: self.session.surface(),
            subtitles: self.subtitles.clone(),
        }
    }

    pub(super) fn id(&self) -> u64 {
        self.id
    }

    async fn cancel_subtitle(&mut self) {
        if let Some((_, job)) = self.pending.take() {
            job.abort();
            let _ = job.await;
        }
    }
}

fn subtitle_files(active: &Active) -> Vec<TorrentSubtitle> {
    let Some(prepared) = active
        .selection
        .origin
        .prepared()
        .filter(|_| active.stream.torrent.is_some())
    else {
        return Vec::new();
    };
    let Some(selected) = prepared
        .files
        .iter()
        .find(|file| Some(file.id) == active.selection.file_id)
    else {
        return Vec::new();
    };
    let video_stem = selected
        .relative_filename
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or_default()
        .to_lowercase();
    let episode = active
        .target
        .episode
        .map(|episode| format!("s{:02}e{:02}", episode.season, episode.episode));
    let mut subtitles: Vec<_> = prepared
        .files
        .iter()
        .filter_map(|file| {
            let path = &file.relative_filename;
            let extension = path.extension()?.to_str()?.to_ascii_lowercase();
            if !matches!(extension.as_str(), "srt" | "ass" | "ssa" | "vtt")
                || file.len == 0
                || file.len > SUBTITLE_BYTES
            {
                return None;
            }
            let name = path.to_string_lossy().into_owned();
            let stem = path.file_stem()?.to_string_lossy().to_lowercase();
            let matched_name = !video_stem.is_empty()
                && (stem == video_stem
                    || stem
                        .strip_prefix(&video_stem)
                        .is_some_and(|suffix| suffix.starts_with(['.', '-', '_', ' '])));
            let matched_episode = episode
                .as_ref()
                .is_some_and(|episode| stem.contains(episode));
            Some((!(matched_name || matched_episode), name, file.id))
        })
        .collect();
    subtitles.sort_unstable();
    subtitles
        .into_iter()
        .map(|(_, name, id)| TorrentSubtitle { id, name })
        .collect()
}

impl Worker {
    pub(super) async fn retry_embedded(
        &mut self,
        id: u64,
        cancel: tokio_util::sync::CancellationToken,
    ) {
        let Some((_, selection, preferences)) = self
            .embedded_retry
            .as_ref()
            .filter(|(failed_id, _, _)| *failed_id == id && self.active.is_none())
            .cloned()
        else {
            self.send(Event::PlaybackActive(self.active.is_some()));
            return;
        };
        self.selection = Some(selection.clone());
        let player = super::PlayerChoice::Explicit(kadr_storage::PlayerPreference::Kadr);
        if !self
            .start_playback(true, player, preferences.clone(), cancel, None)
            .await
        {
            self.embedded_retry = Some((id, selection, preferences));
        }
    }

    pub(super) async fn embedded_control(&mut self, id: u64, control: Control) {
        let Some(player) = self
            .active
            .as_mut()
            .and_then(|active| active.embedded.as_mut())
            .filter(|player| player.id == id)
        else {
            return;
        };
        if matches!(control, Control::Subtitle(_)) {
            player.cancel_subtitle().await;
        }
        if matches!(control, Control::Seek(_) | Control::SeekRelative(_))
            && !player.session.snapshot().seekable
        {
            return;
        }
        let mut preferences = self.app_state.embedded;
        match &control {
            Control::Volume(value) if value.is_finite() => {
                preferences.volume = value.clamp(0., 100.).round() as u8
            }
            Control::ToggleMute => preferences.muted = !preferences.muted,
            Control::Speed(value) if (0.25..=4.).contains(value) => {
                preferences.speed = (value * 100.).round() as u16
            }
            Control::CaptionScale(value) if (0.5..=2.).contains(value) => {
                preferences.caption_scale = (value * 100.).round() as u16
            }
            _ => {}
        }
        player.session.control(control);
        if preferences != self.app_state.embedded {
            match self
                .storage
                .patch_app_state(kadr_storage::AppStatePatch::EmbeddedControls(preferences))
            {
                Ok(state) => self.app_state = state,
                Err(_) => self.status(
                    Level::Warning,
                    self.settings.language.text(
                        "Не удалось сохранить настройки плеера.",
                        "Could not save player settings.",
                    ),
                ),
            }
        }
    }

    pub(super) async fn embedded_subtitle(&mut self, id: u64, file: usize) {
        let language = self.settings.language;
        let Some(active) = self.active.as_mut() else {
            return;
        };
        let Some(player) = active.embedded.as_mut().filter(|player| player.id == id) else {
            return;
        };
        let Some(subtitle) = player.subtitles.iter().find(|item| item.id == file) else {
            return;
        };
        let title = subtitle.name.clone();
        player.cancel_subtitle().await;
        player.download_error = false;
        if let Some(cached) = player.files.get(&file) {
            player.download_error = player
                .session
                .subtitle(cached.path().to_owned(), title)
                .is_err();
            return;
        }
        let (Some(torrent), Some(prepared)) =
            (&active.stream.torrent, active.selection.origin.prepared())
        else {
            return;
        };
        if active
            .stream
            .reserve_sidecar(prepared, file, language)
            .is_err()
        {
            player.download_error = true;
            self.subtitle_failed();
            return;
        }
        let torrent = torrent.clone();
        let extension = Path::new(&title)
            .extension()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        player.pending = Some((
            file,
            tokio::spawn(async move {
                use std::io::Write;
                let bytes = tokio::time::timeout(
                    Duration::from_secs(30),
                    torrent.read_sidecar(file, SUBTITLE_BYTES),
                )
                .await
                .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "torrent subtitle timed out"))?
                .map_err(|_| io::Error::other("torrent subtitle unavailable"))?;
                let mut file = tempfile::Builder::new()
                    .suffix(&format!(".{extension}"))
                    .tempfile()?;
                file.write_all(&bytes)?;
                Ok(file)
            }),
        ));
    }

    pub(super) async fn publish_embedded(&mut self) {
        let Some(player) = self
            .active
            .as_mut()
            .and_then(|active| active.embedded.as_mut())
        else {
            return;
        };
        let mut failed = false;
        if player
            .pending
            .as_ref()
            .is_some_and(|(_, job)| job.is_finished())
            && let Some((file, job)) = player.pending.take()
        {
            if let Ok(Ok(temp)) = job.await
                && let Some(subtitle) = player.subtitles.iter().find(|subtitle| subtitle.id == file)
            {
                failed = player
                    .session
                    .subtitle(temp.path().to_owned(), subtitle.name.clone())
                    .is_err();
                player.files.insert(file, temp);
            } else {
                failed = true;
            }
        }
        player.download_error |= failed;
        let mut state = player.session.snapshot();
        if let Some(inhibitor) = &mut player.inhibitor {
            inhibitor.update(&state);
        }
        state.subtitle_error |= player.download_error;
        if state.subtitle_error
            && !player
                .published
                .as_ref()
                .is_some_and(|(state, _)| state.subtitle_error)
        {
            failed = true;
        }
        let pending = player.pending.as_ref().map(|(id, _)| *id);
        let update = (state, pending);
        if player.published.as_ref() != Some(&update) {
            player.published = Some(update.clone());
            let id = player.id;
            self.send(Event::EmbeddedUpdated {
                id,
                state: update.0,
                subtitle_pending: update.1,
            });
        }
        if failed {
            self.subtitle_failed();
        }
    }

    fn subtitle_failed(&self) {
        self.status(
            Level::Warning,
            self.settings.language.text(
                "Не удалось загрузить субтитры из раздачи.",
                "Could not load subtitles from this torrent.",
            ),
        );
    }

    pub(super) async fn stop_embedded(&mut self, completed: bool) {
        let Some(active) = &mut self.active else {
            return;
        };
        let Some(mut player) = active.embedded.take() else {
            return;
        };
        drop(player.inhibitor.take());
        player.cancel_subtitle().await;
        let state = player.session.snapshot();
        persist_progress(
            &mut self.storage,
            active,
            state.position,
            state.duration,
            state.completed,
        );
        player.session.stop().await;
        self.send(Event::EmbeddedEnded {
            id: player.id,
            completed,
        });
    }
}

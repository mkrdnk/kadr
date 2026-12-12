use crate::Language;

use std::{io, path::PathBuf, sync::Arc, time::Duration};

use kadr_cache::{CacheLease, CacheManager, FileCoverage};
use kadr_core::source::ManualSource;
use kadr_media::{ByteSource, LocalFile, RemoteSource, Server, ServerOptions};
use kadr_storage::{NetworkLimits, RateLimit};
use kadr_torrent::engine::{EngineOptions, PieceCoverage, PlaybackTorrent, PreparedTorrent};
use tokio_util::sync::CancellationToken;

/// Parse a declared pixel height, not a codec or an arbitrary player argument.
pub(crate) fn preferred_height(value: &str) -> Option<u16> {
    let value = value.strip_suffix(['p', 'i']).unwrap_or(value);
    (!value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| value.parse::<u16>().ok())
        .flatten()
        .filter(|height| (1..=16_384).contains(height))
}

pub(crate) fn preferred_audio_language(value: &str) -> Option<String> {
    if value.len() > 35 {
        return None;
    }
    let mut parts = value.split('-');
    let primary = parts.next()?;
    if !(2..=3).contains(&primary.len())
        || !primary.bytes().all(|byte| byte.is_ascii_alphabetic())
        || !parts.all(|part| {
            !part.is_empty()
                && part.len() <= 8
                && part.bytes().all(|byte| byte.is_ascii_alphanumeric())
        })
    {
        return None;
    }
    // Players accept ISO 639 language preferences, not a promise of a
    // particular regional variant, track index, codec, or dubbing.
    Some(primary.to_ascii_lowercase())
}

pub(crate) fn validate_preferences(
    language: Language,
    preferences: &crate::PlaybackPreferences,
) -> io::Result<()> {
    if preferences
        .preferred_resolution
        .as_deref()
        .is_some_and(|value| preferred_height(value).is_none())
        || preferences
            .preferred_language
            .as_deref()
            .is_some_and(|value| preferred_audio_language(value).is_none())
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            language.text(
                "Некорректные предпочтения качества или языка.",
                "Invalid video quality or language preferences.",
            ),
        ));
    }
    Ok(())
}

/// Direct-player capabilities only. Browser playback deliberately has no
/// corresponding options. Legacy free-text stored labels are not CLI input.
pub(crate) fn player_preferences(
    language: Language,
    preferences: &crate::PlaybackPreferences,
) -> io::Result<kadr_media::players::PlayerPlaybackOptions> {
    validate_preferences(language, preferences)?;
    Ok(kadr_media::players::PlayerPlaybackOptions {
        subtitles_off: preferences.subtitles_off,
        audio_language: preferences
            .preferred_language
            .as_deref()
            .and_then(preferred_audio_language),
    })
}

pub(super) fn engine_options(
    network: &NetworkLimits,
    language: Language,
) -> io::Result<EngineOptions> {
    fn rate(limit: RateLimit, language: Language) -> io::Result<kadr_torrent::engine::RateLimit> {
        Ok(match limit {
            RateLimit::Paused => kadr_torrent::engine::RateLimit::Paused,
            RateLimit::Unlimited => kadr_torrent::engine::RateLimit::Unlimited,
            RateLimit::BytesPerSecond(value) if value >= 16_384 => {
                kadr_torrent::engine::RateLimit::Bps(value.try_into().map_err(|_| {
                    io::Error::other(language.text(
                        "Лимит торрента превышает поддерживаемый диапазон.",
                        "The torrent rate limit is outside the supported range.",
                    ))
                })?)
            }
            RateLimit::BytesPerSecond(_) => {
                return Err(io::Error::other(
                    language.text("Минимальный числовой лимит BitTorrent — 16 384 байт/с. Для остановки выберите paused.", "The minimum numeric BitTorrent limit is 16,384 B/s. Select paused to stop transfers."),
                ));
            }
        })
    }
    Ok(EngineOptions {
        network_enabled: network.torrents_enabled,
        discovery_enabled: true,
        initial_peers: Vec::new(),
        download_limit: rate(network.download, language)?,
        upload_limit: rate(network.upload, language)?,
        peer_limit: usize::from(network.max_connections),
    })
}

pub(super) struct Stream {
    pub url: String,
    pub bytes: Option<Arc<dyn ByteSource>>,
    pub torrent: Option<Arc<PlaybackTorrent>>,
    pub total: Option<u64>,
    pub proxy_warning: bool,
    pub sequential_http: bool,
    http: Option<Server>,
    // The reservation outlives HTTP, torrent tasks and any save operation.
    lease: Option<CacheLease>,
    cancel: CancellationToken,
}

impl Stream {
    pub(super) fn reserve_sidecar(
        &self,
        prepared: &PreparedTorrent,
        file_id: usize,
        language: Language,
    ) -> io::Result<()> {
        let coverage = selected_coverage(language, prepared, file_id)?;
        self.lease
            .as_ref()
            .ok_or_else(|| io::Error::other("missing torrent cache lease"))?
            .grow(&coverage)
            .map_err(|_| io::Error::other("cannot reserve subtitle cache space"))
    }

    pub async fn http(
        language: Language,
        source: &ManualSource,
        cancel: CancellationToken,
    ) -> io::Result<Self> {
        let url = source
            .http_url()
            .ok_or_else(|| {
                io::Error::other(
                    language.text("Ожидался HTTP-источник.", "Expected an HTTP source."),
                )
            })?
            .as_str()
            .to_owned();
        let mut sequential_http = false;
        let remote = match RemoteSource::open(&url, cancel.clone()).await {
            Ok(remote) => {
                // A successful HEAD does not prove Range support. Probe before
                // exposing a proxy that would otherwise fail on its first GET.
                match remote.read_at(0, 1).await {
                    Ok(_) => Ok(remote),
                    Err(error) => {
                        sequential_http = error.kind() == io::ErrorKind::Unsupported;
                        Err(error)
                    }
                }
            }
            Err(error) => Err(error),
        };
        if cancel.is_cancelled() {
            return Err(io::Error::from(io::ErrorKind::Interrupted));
        }
        match remote {
            Ok(remote) => {
                let mime = remote
                    .content_type()
                    .unwrap_or("application/octet-stream")
                    .to_owned();
                let mime = if mime == "application/octet-stream" {
                    mime_for_name(source.http_url().expect("validated HTTP").path()).to_owned()
                } else {
                    mime
                };
                Self::serve(Arc::new(remote), None, None, cancel, &mime).await
            }
            // Direct HTTP remains supported even when the origin has no stable
            // validators/Range. Browser and Save cannot invent a safe proxy.
            Err(_) => Ok(Self {
                url,
                bytes: None,
                torrent: None,
                total: None,
                proxy_warning: true,
                sequential_http,
                http: None,
                lease: None,
                cancel,
            }),
        }
    }

    pub async fn saved(
        language: Language,
        path: PathBuf,
        cancel: CancellationToken,
    ) -> io::Result<Self> {
        let mime = mime_for_name(&path.to_string_lossy());
        let source = LocalFile::open(path).await.map_err(|_| {
            io::Error::other(language.text(
                "Сохранённый файл недоступен. Выберите другой источник.",
                "The saved file is unavailable. Choose another source.",
            ))
        })?;
        Self::serve(Arc::new(source), None, None, cancel, mime).await
    }

    pub async fn local_file(
        source: LocalFile,
        path: PathBuf,
        cancel: CancellationToken,
    ) -> io::Result<Self> {
        let mime = mime_for_name(&path.to_string_lossy());
        Self::serve(Arc::new(source), None, None, cancel, mime).await
    }

    pub async fn torrent(
        language: Language,
        prepared: &PreparedTorrent,
        file_id: usize,
        cache: &CacheManager,
        options: EngineOptions,
        cancel: CancellationToken,
    ) -> io::Result<Self> {
        let files = selected_coverage(language, prepared, file_id)?;
        let lease = cache
            .reserve_files(prepared.validated_info_hash(), &files)
            .map_err(|error| torrent_cache_error(language, error))?;
        // After initialization the handle follows its lease. It can outlive
        // the original player and HTTP endpoint during an episode handoff.
        let startup = CancellationToken::new();
        let opening = prepared.start(file_id, lease.path().to_owned(), options, startup.clone());
        tokio::pin!(opening);
        let torrent = tokio::select! {
            biased;
            () = cancel.cancelled() => {
                startup.cancel();
                if let Ok(torrent) = opening.await {
                    torrent.stop().await;
                }
                return Err(io::Error::from(io::ErrorKind::Interrupted));
            }
            open = &mut opening => open,
        }
        .map_err(|_| {
            io::Error::other(language.text(
                "Не удалось запустить торрент. Проверьте сеть, лимиты и доступное место.",
                "Couldn’t start the torrent. Check the network, limits, and available disk space.",
            ))
        })?;
        Self::serve_torrent(prepared, file_id, torrent, lease, cancel).await
    }

    pub async fn serve_torrent(
        prepared: &PreparedTorrent,
        file_id: usize,
        torrent: PlaybackTorrent,
        lease: CacheLease,
        cancel: CancellationToken,
    ) -> io::Result<Self> {
        let mime = prepared
            .files
            .iter()
            .find(|file| file.id == file_id)
            .map(|file| mime_for_name(&file.relative_filename.to_string_lossy()))
            .unwrap_or("application/octet-stream");
        let bytes = torrent.source.clone();
        Self::serve(bytes, Some(Arc::new(torrent)), Some(lease), cancel, mime).await
    }

    async fn serve(
        source: Arc<dyn ByteSource>,
        torrent: Option<Arc<PlaybackTorrent>>,
        lease: Option<CacheLease>,
        cancel: CancellationToken,
        mime: &str,
    ) -> io::Result<Self> {
        let server = match Server::start_with_content_type(
            source.clone(),
            ServerOptions {
                read_timeout: Duration::from_secs(30),
            },
            mime,
        )
        .await
        {
            Ok(server) => server,
            Err(error) => {
                if let Some(torrent) = &torrent {
                    torrent.stop().await;
                }
                return Err(error);
            }
        };
        Ok(Self {
            url: server.private_url(),
            total: Some(source.len()),
            bytes: Some(source),
            torrent,
            http: Some(server),
            lease,
            cancel,
            proxy_warning: false,
            sequential_http: false,
        })
    }

    pub async fn close_reader(&mut self) {
        self.cancel.cancel();
        if let Some(http) = self.http.take() {
            let _ = http.shutdown().await;
        }
        self.bytes = None;
    }

    pub fn take_torrent(&mut self) -> Option<(Arc<PlaybackTorrent>, CacheLease)> {
        Some((self.torrent.take()?, self.lease.take()?))
    }

    pub async fn stop(&mut self) {
        self.close_reader().await;
        if let Some(torrent) = self.torrent.take() {
            torrent.stop().await;
        }
    }
}

pub(super) fn selected_coverage(
    language: Language,
    prepared: &PreparedTorrent,
    file_id: usize,
) -> io::Result<Vec<FileCoverage>> {
    prepared
        .selected_file_coverage(file_id)
        .map(cache_coverage)
        .map_err(|_| {
            io::Error::other(language.text(
                "Выбранный файл отсутствует в раздаче.",
                "The selected file is missing from this release.",
            ))
        })
}

pub(super) fn cache_coverage(coverage: PieceCoverage) -> Vec<FileCoverage> {
    coverage
        .files
        .into_iter()
        .filter(|file| !file.padding)
        .map(|file| FileCoverage {
            path: PathBuf::from("payload").join(file.relative_filename),
            length: file.length,
            ranges: vec![file.file_range],
        })
        .collect()
}

pub(super) fn torrent_cache_error(language: Language, error: kadr_cache::Error) -> io::Error {
    use kadr_cache::Error;
    io::Error::other(match error {
        Error::QuotaCapacity { .. } | Error::QuotaExceeded => {
            language.text("Выбранный файл превышает свободный лимит кэша. Выберите меньший файл или увеличьте лимит в настройках.", "The selected file exceeds the available cache limit. Choose a smaller file or increase the limit in Settings.")
        }
        Error::DiskCapacity { .. } | Error::OutOfSpace => {
            language.text("Для выбранного файла не хватает места на диске. Освободите место или выберите меньший файл.", "There isn’t enough disk space for the selected file. Free up space or choose a smaller file.")
        }
        _ => language.text("Не удалось подготовить кэш. Проверьте каталог кэша в настройках.", "Couldn’t prepare the cache. Check the cache folder in Settings."),
    })
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

pub(super) fn mime_for_name(name: &str) -> &'static str {
    match name
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "ogv" | "ogg" => "video/ogg",
        "mkv" => "video/x-matroska",
        "mov" => "video/quicktime",
        "wav" => "audio/wav",
        "mp3" => "audio/mpeg",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_player_preferences_use_only_validated_language_and_subtitle_capabilities() {
        let stored = kadr_storage::UserSettings {
            preferred_language: Some("RU".into()),
            preferred_resolution: Some(720),
            subtitles: crate::SubtitlePreference::Off,
            ..Default::default()
        };
        let inherited = crate::PlaybackOverrides::default().resolve(&stored);
        assert_eq!(inherited.preferred_resolution.as_deref(), Some("720p"));
        let inherited = player_preferences(Language::Russian, &inherited).unwrap();
        assert_eq!(inherited.audio_language.as_deref(), Some("ru"));
        assert!(inherited.subtitles_off);
        let overrides = crate::PlaybackOverrides {
            preferred_resolution: Some(Some("1080p".into())),
            preferred_language: Some(Some("EN-us".into())),
            subtitles: Some(crate::SubtitlePreference::PlayerDefault),
        };
        let explicit = player_preferences(Language::Russian, &overrides.resolve(&stored)).unwrap();
        assert_eq!(explicit.audio_language.as_deref(), Some("en"));
        assert!(!explicit.subtitles_off);
        let automatic = crate::PlaybackOverrides {
            preferred_resolution: Some(None),
            preferred_language: Some(None),
            subtitles: None,
        };
        let automatic = automatic.resolve(&stored);
        assert!(automatic.preferred_resolution.is_none());
        assert!(
            player_preferences(Language::Russian, &automatic)
                .unwrap()
                .audio_language
                .is_none()
        );
    }

    #[test]
    fn invalid_request_preferences_fail_before_any_playback() {
        for language in [
            "",
            "--script=x",
            "en,ru",
            "ru\n",
            "r",
            "English",
            "en--US",
            "en_US",
        ] {
            let preferences = crate::PlaybackPreferences {
                preferred_language: Some(language.into()),
                ..Default::default()
            };
            assert!(
                validate_preferences(Language::Russian, &preferences).is_err(),
                "{language:?}"
            );
        }
        for resolution in ["0p", "1080p --script=x", "65535p", "-1", "4K", ""] {
            let preferences = crate::PlaybackPreferences {
                preferred_resolution: Some(resolution.into()),
                ..Default::default()
            };
            assert!(
                validate_preferences(Language::Russian, &preferences).is_err(),
                "{resolution:?}"
            );
        }
        for resolution in ["720", "1080p", "2160p", "1080i"] {
            assert!(preferred_height(resolution).is_some(), "{resolution}");
        }
    }
}

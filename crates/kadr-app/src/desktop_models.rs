//! Pure display conversions. Never copy source URLs or descriptors into UI DTOs.

use kadr_engine::{
    CacheUsage, FileChoice, LibraryItem, PlayerPreference, RateLimit, Settings, SourceCandidate,
    TransferStatus,
    catalog::{Media, MediaKind},
    source::SourceKind,
};
use kadr_ui::{
    EpisodeRow, LibraryRow, MediaCard, PlayerChoice, PreferencesDraft, RateLimit as UiRateLimit,
    SourceKind as UiSourceKind, SourceRow, TorrentFileRow, TorrentTransferView, TransferView,
};

pub(super) fn catalog_kind(kind: kadr_ui::MediaKind) -> MediaKind {
    match kind {
        kadr_ui::MediaKind::Movie => MediaKind::Movie,
        kadr_ui::MediaKind::Series => MediaKind::Series,
    }
}

pub(super) fn ui_kind(kind: MediaKind) -> kadr_ui::MediaKind {
    match kind {
        MediaKind::Movie => kadr_ui::MediaKind::Movie,
        MediaKind::Series => kadr_ui::MediaKind::Series,
    }
}

pub(super) fn catalog_request(request: &kadr_ui::CatalogRequest) -> kadr_engine::Command {
    use kadr_engine::catalog::{CatalogQuery, CatalogSort, YearRange};
    kadr_engine::Command::CatalogPage {
        request: request.id,
        query: CatalogQuery {
            kind: catalog_kind(request.query.kind),
            sort: match request.query.sort {
                kadr_ui::CatalogSort::Popular => CatalogSort::Popular,
                kadr_ui::CatalogSort::Trending => CatalogSort::Trending,
            },
            genres: request.query.genre.iter().cloned().collect(),
            years: request.query.year.map(|year| YearRange {
                start: year,
                end: year,
            }),
            page: request.page,
            limit: 24,
        },
    }
}

pub(super) fn current_year() -> u16 {
    let mut days = std::time::UNIX_EPOCH
        .elapsed()
        .unwrap_or_default()
        .as_secs()
        / 86_400;
    (1970_u16..=2199)
        .find(|year| {
            let leap =
                year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
            let year_days = 365 + u64::from(leap);
            if days < year_days {
                true
            } else {
                days -= year_days;
                false
            }
        })
        .unwrap_or(2199)
}

pub(super) fn playback_preferences(
    options: kadr_ui::PlaybackOptions,
) -> kadr_engine::PlaybackPreferences {
    kadr_engine::PlaybackPreferences {
        preferred_resolution: options.preferred_resolution,
        preferred_language: options.preferred_language,
        subtitles_off: options.subtitles_off,
    }
}

pub(super) fn preference(player: PlayerChoice) -> PlayerPreference {
    match player {
        PlayerChoice::Mpv => PlayerPreference::Mpv,
        PlayerChoice::Vlc => PlayerPreference::Vlc,
        PlayerChoice::Browser => PlayerPreference::Browser,
    }
}

pub(super) fn choice(player: PlayerPreference) -> PlayerChoice {
    match player {
        PlayerPreference::Mpv => PlayerChoice::Mpv,
        PlayerPreference::Vlc => PlayerChoice::Vlc,
        PlayerPreference::Browser => PlayerChoice::Browser,
    }
}

fn display_rate(limit: RateLimit) -> UiRateLimit {
    match limit {
        RateLimit::Paused => UiRateLimit::Paused,
        RateLimit::Unlimited => UiRateLimit::Unlimited,
        RateLimit::BytesPerSecond(bytes) => UiRateLimit::Bps(bytes),
    }
}

fn engine_rate(limit: UiRateLimit) -> RateLimit {
    match limit {
        UiRateLimit::Paused => RateLimit::Paused,
        UiRateLimit::Unlimited => RateLimit::Unlimited,
        UiRateLimit::Bps(bytes) => RateLimit::BytesPerSecond(bytes),
    }
}

pub(super) fn preferences_draft(settings: &Settings) -> PreferencesDraft {
    PreferencesDraft {
        cache_limit_bytes: settings.cache_limit_bytes,
        download_limit: display_rate(settings.network.download),
        upload_limit: display_rate(settings.network.upload),
        peer_limit: u32::from(settings.network.max_connections),
        torrents_enabled: settings.network.torrents_enabled,
        catalog_enabled: settings.catalog_enabled,
        catalog_proxy: settings.catalog_proxy.clone(),
        trakt_client_id: settings.trakt_client_id.clone(),
        cache_directory: settings
            .cache_directory
            .as_ref()
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_default(),
    }
}

pub(super) fn settings_from_draft(
    mut settings: Settings,
    draft: &PreferencesDraft,
) -> Result<Settings, &'static str> {
    // Do not truncate a UI integer to the engine type. All semantic limits
    // remain the backend's responsibility, including zero versus unlimited.
    let peers = u16::try_from(draft.peer_limit)
        .map_err(|_| "Число соединений не помещается в допустимый диапазон.")?;
    settings.cache_limit_bytes = draft.cache_limit_bytes;
    settings.network.download = engine_rate(draft.download_limit);
    settings.network.upload = engine_rate(draft.upload_limit);
    settings.network.max_connections = peers;
    settings.network.torrents_enabled = draft.torrents_enabled;
    settings.catalog_enabled = draft.catalog_enabled;
    settings.trakt_client_id = draft.trakt_client_id.clone();
    settings.catalog_proxy = draft
        .catalog_proxy
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    // Preserve a non-UTF8 native picker path across an unchanged UI round-trip.
    let current_path = settings
        .cache_directory
        .as_ref()
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_default();
    if draft.cache_directory != current_path {
        settings.cache_directory = if draft.cache_directory.trim().is_empty() {
            None
        } else {
            Some(draft.cache_directory.clone().into())
        };
    }
    Ok(settings)
}

pub(super) fn source_kind(kind: Option<SourceKind>) -> UiSourceKind {
    match kind {
        Some(SourceKind::Http) => UiSourceKind::Http,
        Some(SourceKind::Magnet) => UiSourceKind::Magnet,
        Some(SourceKind::TorrentFile) => UiSourceKind::TorrentFile,
        None => UiSourceKind::LocalFile,
    }
}

pub(super) fn media_card(media: Media) -> MediaCard {
    let mut attribution = if media.id.starts_with("trakt:") {
        "Метаданные: Trakt".to_owned()
    } else {
        media.attribution
    };
    if let Some(license) = media.license {
        attribution.push_str(" · ");
        attribution.push_str(&license);
    }
    if !media.id.starts_with("trakt:") && !media.source_page.is_empty() {
        attribution.push_str(" · ");
        attribution.push_str(&media.source_page);
    }
    MediaCard {
        id: media.id,
        title: media.title,
        original_title: media.original_title,
        year: media.year,
        description: Some(media.description),
        poster_url: media.poster_url,
        backdrop_url: media.backdrop_url,
        rating_tenths: media.rating_tenths,
        external_ratings: media
            .external_ratings
            .into_iter()
            .map(|rating| {
                let value = if rating.max_tenths == 1000 {
                    format!("{}%", rating.rating_tenths / 10)
                } else {
                    format!(
                        "{:.1}/{}",
                        f32::from(rating.rating_tenths) / 10.,
                        rating.max_tenths / 10
                    )
                };
                kadr_ui::DetailRating {
                    provider: rating.source.label().into(),
                    value,
                }
            })
            .collect(),
        runtime_minutes: media.runtime_minutes.map(u32::from),
        genres: media.genres,
        certification: media.certification,
        kind: ui_kind(media.kind),
        episodes: media
            .episodes
            .into_iter()
            .map(|episode| EpisodeRow {
                season: episode.season,
                number: episode.number,
                title: episode.title,
                runtime_minutes: episode.runtime_minutes.map(u32::from),
                screenshot_url: episode.screenshot_url,
            })
            .collect(),
        attribution,
    }
}

pub(super) fn source_row(source: SourceCandidate) -> SourceRow {
    SourceRow {
        index: source.index,
        recommended: source.recommended,
        possible_match: source.possible_match,
        title: source.title,
        kind: source_kind(Some(source.kind)),
        quality: source.quality,
        video_codec: source.video_codec,
        audio_codec: source.audio_codec,
        peers: source.peers,
        language: source.language,
        resolution: source.resolution,
        languages: source.languages,
        origin: source.origin,
        license: (!source.license.is_empty()).then_some(source.license),
        size: source.size,
        seeds: source.seeds,
        rutracker: source.rutracker,
    }
}

pub(super) fn torrent_file(file: FileChoice) -> TorrentFileRow {
    TorrentFileRow {
        index: file.index,
        name: file.name,
        size: file.len,
        season: file.season,
        episode: file.episode,
        ambiguous: file.ambiguous,
    }
}

pub(super) fn transfer_view(transfer: TransferStatus) -> TransferView {
    TransferView {
        stage: transfer.stage,
        viewing: transfer.viewing,
        torrent: transfer.torrent.map(|torrent| TorrentTransferView {
            indexed_seeds: torrent.indexed_seeds,
            download_bps: torrent.download_bps,
            upload_bps: torrent.upload_bps,
            peers: torrent.peers,
        }),
        done: transfer.done,
        total: transfer.total,
        buffered: transfer.buffered,
        saving: transfer.saving,
    }
}

fn seconds(value: f64) -> Option<u64> {
    (value.is_finite() && value >= 0.0 && value < u64::MAX as f64).then_some(value as u64)
}

pub(super) fn library_row(item: LibraryItem) -> LibraryRow {
    let progress = item.progress.as_ref();
    let details = match progress {
        Some(progress) if progress.completed => "Просмотр завершён".into(),
        _ if item.episode.is_some() => {
            let episode = item.episode.as_ref().expect("checked episode");
            format!("Сезон {}, серия {}", episode.season, episode.number)
        }
        Some(_) => "Есть сохранённая позиция".into(),
        None if item.opened_at.is_some() => "Ранее открыто".into(),
        None if item.favorite => "В избранном".into(),
        None => "Источник подготовлен".into(),
    };
    LibraryRow {
        id: item.id,
        media_id: item.media_id,
        episode: item.episode.map(|episode| (episode.season, episode.number)),
        title: item.title,
        poster_url: item.poster_url,
        details,
        favorite: item.favorite,
        opened_at: item.opened_at,
        completed: progress.is_some_and(|value| value.completed),
        position: progress.and_then(|progress| seconds(progress.position_seconds)),
        duration: progress.and_then(|progress| progress.duration_seconds.and_then(seconds)),
    }
}

pub(super) fn resume_row(item: kadr_engine::ResumeItem) -> Option<kadr_ui::ResumeRow> {
    let action = match item.action {
        kadr_engine::ResumeAction::Continue {
            position_seconds,
            duration_seconds,
        } => kadr_ui::ResumeAction::Continue {
            position: seconds(position_seconds)?,
            duration: duration_seconds.and_then(|duration| seconds(duration.ceil())),
        },
        kadr_engine::ResumeAction::NextEpisode => kadr_ui::ResumeAction::NextEpisode,
    };
    Some(kadr_ui::ResumeRow {
        id: item.id,
        media_id: item.media_id,
        title: item.title,
        poster_url: item.poster_url,
        episode: item.episode.map(|episode| (episode.season, episode.number)),
        action,
    })
}

pub(super) fn cache_usage(usage: &CacheUsage) -> String {
    format!(
        "Временный кэш: {} байт; зарезервировано: {} байт; лимит: {} байт. Активных записей: {}.",
        usage.actual_bytes, usage.reserved_bytes, usage.limit_bytes, usage.active_entries,
    )
}

/// A backend suggestion must never turn into a path or expose a signed URL in
/// the native save dialog. The actual destination is always picked by the user.
pub(super) fn suggested_filename(input: &str) -> String {
    if input.is_empty() || input.contains("://") || input.starts_with("magnet:") {
        return "video.mp4".into();
    }
    let name = input.rsplit(['/', '\\']).next().unwrap_or("");
    let name = name.split(['?', '#']).next().unwrap_or("");
    if name.is_empty() || matches!(name, "." | "..") || name.chars().any(|ch| ch.is_control()) {
        "video.mp4".into()
    } else {
        name.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preferences_round_trip_without_interpreting_paused_as_unlimited() {
        let settings = Settings::default();
        let draft = preferences_draft(&settings);
        assert_eq!(
            settings_from_draft(settings.clone(), &draft).unwrap(),
            settings
        );
        let mut draft = draft;
        draft.download_limit = UiRateLimit::Paused;
        draft.upload_limit = UiRateLimit::Unlimited;
        let changed = settings_from_draft(settings, &draft).unwrap();
        assert_eq!(changed.network.download, RateLimit::Paused);
        assert_eq!(changed.network.upload, RateLimit::Unlimited);
    }

    #[test]
    fn oversized_connection_count_is_rejected_instead_of_wrapping() {
        let settings = Settings::default();
        let mut draft = preferences_draft(&settings);
        draft.peer_limit = u32::from(u16::MAX) + 1;
        assert!(settings_from_draft(settings.clone(), &draft).is_err());
        draft.peer_limit = u32::MAX;
        assert!(settings_from_draft(settings.clone(), &draft).is_err());
        draft.peer_limit = u32::from(u16::MAX);
        assert_eq!(
            settings_from_draft(settings, &draft)
                .unwrap()
                .network
                .max_connections,
            u16::MAX,
        );
    }

    #[test]
    fn non_player_settings_changes_preserve_default_player() {
        let settings = Settings {
            default_player: PlayerPreference::Vlc,
            ..Settings::default()
        };
        let mut draft = preferences_draft(&settings);
        draft.catalog_enabled = !draft.catalog_enabled;
        let changed = settings_from_draft(settings, &draft).unwrap();
        assert_eq!(changed.default_player, PlayerPreference::Vlc);
    }

    #[test]
    fn proxy_draft_round_trips_trims_and_clears_without_parsing() {
        let settings = Settings {
            catalog_proxy: Some("socks5h://127.0.0.1:1080".into()),
            ..Settings::default()
        };
        let mut draft = preferences_draft(&settings);
        assert_eq!(draft.catalog_proxy, settings.catalog_proxy);
        assert_eq!(
            settings_from_draft(settings.clone(), &draft).unwrap(),
            settings
        );
        draft.catalog_proxy = Some("  https://proxy.example:8443 \n".into());
        assert_eq!(
            settings_from_draft(settings.clone(), &draft)
                .unwrap()
                .catalog_proxy
                .as_deref(),
            Some("https://proxy.example:8443")
        );
        for value in [None, Some(" \t ".into())] {
            draft.catalog_proxy = value;
            assert_eq!(
                settings_from_draft(settings.clone(), &draft)
                    .unwrap()
                    .catalog_proxy,
                None
            );
        }
        draft.catalog_proxy = Some("not a proxy".into());
        assert_eq!(
            settings_from_draft(settings, &draft).unwrap().catalog_proxy,
            draft.catalog_proxy
        );
    }

    #[test]
    fn source_rows_preserve_engine_kind_index_and_provenance() {
        let source = SourceCandidate {
            index: 7,
            recommended: true,
            possible_match: false,
            kind: SourceKind::Magnet,
            title: "Разрешённое видео".into(),
            quality: Some("720p".into()),
            video_codec: Some("VP9".into()),
            audio_codec: Some("Opus".into()),
            peers: Some(4),
            language: None,
            resolution: Some(720),
            languages: vec![],
            license: "CC0".into(),
            origin: "Публичный каталог".into(),
            size: None,
            seeds: None,
            rutracker: false,
        };
        let row = source_row(source);
        assert_eq!(row.index, 7);
        assert!(row.recommended);
        assert!(!row.possible_match);
        assert_eq!(row.kind, UiSourceKind::Magnet);
        assert_eq!(row.quality.as_deref(), Some("720p"));
        assert_eq!(
            (
                row.video_codec.as_deref(),
                row.audio_codec.as_deref(),
                row.peers
            ),
            (Some("VP9"), Some("Opus"), Some(4))
        );
        assert_eq!(row.language, None);
        assert_eq!(row.license.as_deref(), Some("CC0"));
        assert_eq!(row.origin, "Публичный каталог");
    }

    #[test]
    fn popcorn_rows_preserve_provider_and_upstream_without_special_playback_handles() {
        for origin in ["Popcorn API", "Popcorn API · YTS"] {
            let row = source_row(SourceCandidate {
                index: 53,
                recommended: false,
                possible_match: false,
                kind: SourceKind::Magnet,
                title: "Movie release".into(),
                quality: Some("1080p".into()),
                video_codec: None,
                audio_codec: None,
                language: None,
                resolution: Some(1080),
                languages: vec![],
                license: String::new(),
                origin: origin.into(),
                size: Some(1_024),
                seeds: Some(8),
                peers: None,
                rutracker: false,
            });
            assert_eq!(row.index, 53);
            assert_eq!(row.origin, origin);
            assert_eq!(row.kind, UiSourceKind::Magnet);
            assert_eq!(row.license, None);
            assert!(!row.rutracker);
            assert!(!row.recommended);
        }
    }

    #[test]
    fn source_rows_preserve_possible_and_exact_matches_without_changing_handles() {
        for possible_match in [false, true] {
            let row = source_row(SourceCandidate {
                index: 42,
                recommended: false,
                possible_match,
                kind: SourceKind::Magnet,
                title: "Tracker release".into(),
                quality: None,
                video_codec: None,
                audio_codec: None,
                peers: None,
                language: None,
                resolution: None,
                languages: vec![],
                license: String::new(),
                origin: "RuTracker".into(),
                size: Some(1_024),
                seeds: Some(8),
                rutracker: true,
            });
            assert_eq!(row.possible_match, possible_match);
            assert_eq!(row.index, 42);
            assert!(!row.recommended);
            assert!(row.rutracker);
            assert_eq!(row.seeds, Some(8));
        }
    }

    #[test]
    fn media_conversion_retains_episodes_license_and_public_attribution() {
        let card = media_card(Media {
            id: "test:series".into(),
            title: "Сериал".into(),
            original_title: None,
            year: None,
            description: "Описание".into(),
            rating_tenths: None,
            runtime_minutes: None,
            genres: vec![],
            certification: None,
            external_ratings: vec![],
            backdrop_url: None,
            poster_url: None,
            kind: MediaKind::Series,
            episodes: vec![kadr_engine::catalog::Episode {
                season: 2,
                number: 3,
                title: "Эпизод".into(),
                description: String::new(),
                runtime_minutes: Some(42),
                screenshot_url: None,
            }],
            attribution: "Автор".into(),
            license: Some("CC BY".into()),
            source_page: "https://example.invalid/public-item".into(),
            external: Default::default(),
        });
        assert_eq!(card.id, "test:series");
        assert_eq!(card.kind, kadr_ui::MediaKind::Series);
        assert_eq!(card.episodes[0].season, 2);
        assert_eq!(card.episodes[0].number, 3);
        assert!(card.attribution.contains("Автор"));
        assert!(card.attribution.contains("CC BY"));
        assert!(
            card.attribution
                .contains("https://example.invalid/public-item")
        );
        assert_eq!(card.year, None);
        assert_eq!(card.poster_url, None);
    }

    #[test]
    fn torrent_row_preserves_backend_index_and_episode_ambiguity() {
        let row = torrent_file(FileChoice {
            index: 9,
            name: "series.S02E03.mp4".into(),
            len: 1234,
            season: Some(2),
            episode: Some(3),
            ambiguous: true,
        });
        assert_eq!(row.index, 9);
        assert_eq!(row.size, 1234);
        assert_eq!((row.season, row.episode), (Some(2), Some(3)));
        assert!(row.ambiguous);
    }

    #[test]
    fn library_rows_keep_opaque_ids_and_do_not_invent_progress() {
        let row = library_row(LibraryItem {
            id: "test:series@2:3".into(),
            media_id: "test:series".into(),
            title: "Series".into(),
            poster_url: None,
            favorite: true,
            opened_at: Some(123),
            episode: Some(kadr_engine::LibraryEpisode {
                season: 2,
                number: 3,
            }),
            progress: None,
        });
        assert_eq!(row.id, "test:series@2:3");
        assert_eq!(row.details, "Сезон 2, серия 3");
        assert!(row.favorite);
        assert_eq!(row.opened_at, Some(123));
        assert_eq!(row.position, None);
        assert_eq!(row.duration, None);
        assert!(!row.completed);
    }

    #[test]
    fn library_rows_display_only_measured_progress() {
        let row = library_row(LibraryItem {
            id: "opaque-item".into(),
            media_id: "opaque-item".into(),
            title: "Movie".into(),
            poster_url: None,
            favorite: false,
            opened_at: None,
            episode: None,
            progress: Some(kadr_engine::LibraryProgress {
                position_seconds: 61.9,
                duration_seconds: Some(f64::NAN),
                completed: true,
            }),
        });
        assert_eq!(row.id, "opaque-item");
        assert_eq!(row.details, "Просмотр завершён");
        assert_eq!(row.position, Some(61));
        assert_eq!(row.duration, None);
        assert!(row.completed);
    }

    #[test]
    #[cfg(unix)]
    fn unchanged_lossy_display_does_not_corrupt_native_cache_path() {
        use std::os::unix::ffi::OsStringExt;
        let path = std::path::PathBuf::from(std::ffi::OsString::from_vec(
            b"/tmp/kadr-cache-\xff".to_vec(),
        ));
        let settings = Settings {
            cache_directory: Some(path.clone()),
            ..Settings::default()
        };
        let draft = preferences_draft(&settings);
        let changed = settings_from_draft(settings, &draft).unwrap();
        assert_eq!(changed.cache_directory, Some(path));
    }

    #[test]
    fn save_dialog_never_receives_a_path_url_or_query() {
        for input in [
            "",
            "https://host/video.mp4?token=secret",
            "magnet:?xt=secret",
            "..",
            "bad\nname",
        ] {
            assert_eq!(suggested_filename(input), "video.mp4");
        }
        assert_eq!(suggested_filename("/private/film.mp4"), "film.mp4");
        assert_eq!(suggested_filename(r"C:\private\film.mp4"), "film.mp4");
        assert_eq!(suggested_filename("film.mp4?secret#part"), "film.mp4");
    }

    #[test]
    fn telemetry_unknown_and_invalid_values_stay_unknown() {
        assert_eq!(seconds(f64::NAN), None);
        assert_eq!(seconds(f64::INFINITY), None);
        assert_eq!(seconds(-1.0), None);
        assert_eq!(seconds(0.0), Some(0));
        assert_eq!(seconds(61.9), Some(61));
        let transfer = transfer_view(TransferStatus {
            stage: "Получение метаданных".into(),
            viewing: true,
            torrent: Some(kadr_engine::TorrentTransferStatus {
                indexed_seeds: Some(23),
                download_bps: None,
                upload_bps: None,
                peers: None,
            }),
            done: None,
            total: None,
            buffered: None,
            saving: String::new(),
        });
        assert_eq!(transfer.remaining(), None);
        let torrent = transfer.torrent.unwrap();
        assert_eq!(torrent.indexed_seeds, Some(23));
        assert_eq!(torrent.download_bps, None);
        assert_eq!(torrent.peers, None);
        assert_eq!(transfer.total, None);
    }

    #[test]
    fn saved_local_video_is_not_labeled_as_http_or_torrent() {
        assert_eq!(source_kind(None), UiSourceKind::LocalFile);
        for player in PlayerChoice::ALL {
            assert_eq!(choice(preference(player)), player);
        }
    }
}

//! Pure display conversions. Never copy source URLs or descriptors into UI DTOs.

use kadr_ui::UiText;

use kadr_engine::{
    FileChoice, LibraryItem, PlayerPreference, SourceCandidate, TransferStatus,
    catalog::{Media, MediaKind},
    source::SourceKind,
};
use kadr_ui::{
    EpisodeRow, LibraryRow, MediaCard, PlayerChoice, SourceKind as UiSourceKind, SourceRow,
    TorrentFileRow, TorrentTransferView, TransferView,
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

pub(super) fn catalog_page(page: kadr_engine::catalog::CatalogPage) -> kadr_ui::CatalogPage {
    kadr_ui::CatalogPage {
        items: page.items.into_iter().map(media_card).collect(),
        next_page: page.next_page,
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

pub(super) fn playback_overrides(
    options: kadr_ui::PlaybackOptions,
) -> kadr_engine::PlaybackOverrides {
    kadr_engine::PlaybackOverrides {
        preferred_resolution: options.preferred_resolution,
        preferred_language: options.preferred_language,
        subtitles: options.subtitles_off.map(|off| {
            if off {
                kadr_engine::SubtitlePreference::Off
            } else {
                kadr_engine::SubtitlePreference::PlayerDefault
            }
        }),
    }
}

pub(super) fn open_in(player: PlayerChoice) -> kadr_engine::Command {
    let preference = match player {
        PlayerChoice::Auto => return kadr_engine::Command::OpenInAuto,
        PlayerChoice::Kadr => PlayerPreference::Kadr,
        PlayerChoice::Mpv => PlayerPreference::Mpv,
        PlayerChoice::Vlc => PlayerPreference::Vlc,
        PlayerChoice::Browser => PlayerPreference::Browser,
    };
    kadr_engine::Command::OpenIn(preference)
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
    let attribution = if media.id.starts_with("trakt:") {
        match media.license {
            Some(license) => UiText::localized_owned(
                format!("Метаданные: Trakt · {license}"),
                format!("Metadata: Trakt · {license}"),
            ),
            None => UiText::localized("Метаданные: Trakt", "Metadata: Trakt"),
        }
    } else {
        let mut attribution = media.attribution;
        if let Some(license) = media.license {
            attribution.push_str(" · ");
            attribution.push_str(&license);
        }
        if !media.source_page.is_empty() {
            attribution.push_str(" · ");
            attribution.push_str(&media.source_page);
        }
        attribution.into()
    };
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

pub(super) fn managed_media_card(media: Media) -> MediaCard {
    let mut card = media_card(media);
    // Managed cards use the validated artwork published by the download controller.
    card.poster_url = None;
    card.backdrop_url = None;
    for episode in &mut card.episodes {
        episode.screenshot_url = None;
    }
    card
}

pub(super) fn downloads(snapshot: kadr_engine::Downloads) -> kadr_ui::DownloadsView {
    kadr_ui::DownloadsView {
        used_bytes: snapshot.used_bytes,
        free_bytes: snapshot.free_bytes,
        titles: snapshot
            .titles
            .into_iter()
            .map(|title| kadr_ui::DownloadTitle {
                media: managed_media_card(title.media),
                items: title
                    .items
                    .into_iter()
                    .map(|item| kadr_ui::DownloadItem {
                        id: kadr_ui::DownloadId::new(item.id.as_i64()),
                        episode: item.episode.map(|episode| (episode.season, episode.number)),
                        state: download_state(item.state),
                        verified_bytes: item.verified_bytes,
                        total_bytes: item.total_bytes,
                        quality: item.quality,
                        language: item.language,
                    })
                    .collect(),
            })
            .collect(),
    }
}

fn download_state(state: kadr_engine::DownloadState) -> kadr_ui::DownloadState {
    use kadr_engine::{DownloadFailure as Failure, DownloadState as Engine};
    use kadr_ui::DownloadState as Ui;

    match state {
        Engine::Queued => Ui::Queued,
        Engine::Downloading => Ui::Downloading,
        Engine::Paused => Ui::Paused,
        Engine::WaitingForDestination => Ui::WaitingForDestination,
        Engine::Failed(failure) => Ui::Failed(match failure {
            Failure::AuthorizationRequired => UiText::localized(
                "Войдите на сайт источника и повторите загрузку.",
                "Sign in on the source site and retry the download.",
            ),
            Failure::SourceUnavailable => UiText::localized(
                "Источник видео недоступен.",
                "The video source is unavailable.",
            ),
            Failure::SourceChanged => UiText::localized(
                "Файл в источнике изменился.",
                "The source file has changed.",
            ),
            Failure::Network => UiText::localized(
                "Не удалось загрузить видео из-за ошибки сети.",
                "A network error interrupted the download.",
            ),
            Failure::DestinationUnavailable => UiText::localized(
                "Подключите диск с папкой загрузок.",
                "Connect the drive containing the download folder.",
            ),
            Failure::InsufficientSpace => UiText::localized(
                "На диске недостаточно места.",
                "There isn’t enough disk space.",
            ),
            Failure::Integrity => UiText::localized(
                "Не удалось проверить целостность файла.",
                "Couldn’t verify the file’s integrity.",
            ),
            Failure::Io => UiText::localized(
                "Не удалось прочитать или записать файл.",
                "Couldn’t read or write the file.",
            ),
            Failure::Other => UiText::localized(
                "Не удалось завершить загрузку.",
                "Couldn’t complete the download.",
            ),
        }),
        Engine::Ready => Ui::Ready,
        Engine::Missing => Ui::Missing,
    }
}

pub(super) fn download_command(action: &kadr_ui::DownloadAction) -> Option<kadr_engine::Command> {
    use kadr_engine::{Command, DownloadId, DownloadTarget as EngineTarget};
    use kadr_ui::{DownloadAction as Action, DownloadTarget as UiTarget};

    let id = |id: &kadr_ui::DownloadId| DownloadId::new(id.as_i64()).ok();
    Some(match action {
        Action::Refresh => Command::RefreshDownloads,
        Action::Pause(value) => Command::PauseDownload(id(value)?),
        Action::Resume(value) => Command::ResumeDownload(id(value)?),
        Action::Retry(value) => Command::RetryDownload(id(value)?),
        Action::Cancel(value) => Command::CancelDownload(id(value)?),
        Action::Play(value) | Action::PlayFromStart(value) => Command::PlayDownload {
            id: id(value)?,
            resume: matches!(action, Action::Play(_)),
        },
        Action::Remove(target) => Command::RemoveDownloads(match target {
            UiTarget::Film(id) => EngineTarget::Film(id.clone()),
            UiTarget::Episode {
                media_id,
                season,
                episode,
            } => EngineTarget::Episode {
                media_id: media_id.clone(),
                season: *season,
                episode: *episode,
            },
            UiTarget::Season { media_id, season } => EngineTarget::Season {
                media_id: media_id.clone(),
                season: *season,
            },
        }),
    })
}

pub(super) fn download_selection(
    selection: &kadr_ui::DownloadSelection,
) -> kadr_engine::DownloadSelection {
    use kadr_engine::DownloadSelection as Engine;
    use kadr_ui::DownloadSelection as Ui;

    match selection {
        Ui::Film => Engine::Film,
        Ui::Season { season } => Engine::Season { season: *season },
        Ui::Episodes(episodes) => Engine::Episodes(
            episodes
                .iter()
                .map(|episode| kadr_engine::LibraryEpisode {
                    season: episode.season,
                    number: episode.number,
                })
                .collect(),
        ),
    }
}

pub(super) fn download_source_state<T, U>(
    state: kadr_engine::AsyncState<T>,
    map: impl FnOnce(T) -> U,
) -> kadr_ui::DownloadSourceState<U> {
    match state {
        kadr_engine::AsyncState::Loading => kadr_ui::DownloadSourceState::Loading,
        kadr_engine::AsyncState::Ready(value) => kadr_ui::DownloadSourceState::Ready(map(value)),
        kadr_engine::AsyncState::Error(message) => kadr_ui::DownloadSourceState::Error(message),
    }
}

fn download_episode(episode: kadr_engine::LibraryEpisode) -> kadr_ui::DownloadEpisode {
    kadr_ui::DownloadEpisode {
        season: episode.season,
        number: episode.number,
    }
}

fn download_source_issue(issue: kadr_engine::DownloadSourceIssue) -> kadr_ui::DownloadSourceIssue {
    kadr_ui::DownloadSourceIssue {
        episode: issue.episode.map(download_episode),
        message: issue.message,
    }
}

pub(super) fn download_source_options(
    options: kadr_engine::DownloadSourceOptions,
) -> kadr_ui::DownloadSourceOptions {
    kadr_ui::DownloadSourceOptions {
        targets: options
            .targets
            .into_iter()
            .map(|target| kadr_ui::DownloadSourceTarget {
                episode: target.episode.map(download_episode),
                sources: target.sources.into_iter().map(source_row).collect(),
            })
            .collect(),
        common: options.common.into_iter().map(source_row).collect(),
        issues: options
            .issues
            .into_iter()
            .map(download_source_issue)
            .collect(),
    }
}

pub(super) fn download_source_review(
    review: kadr_engine::DownloadSourceReview,
) -> kadr_ui::DownloadSourceReview {
    kadr_ui::DownloadSourceReview {
        confirmation: review.confirmation,
        ready: review
            .ready
            .into_iter()
            .map(|episode| episode.map(download_episode))
            .collect(),
        replacements: review
            .replacements
            .into_iter()
            .map(|episode| episode.map(download_episode))
            .collect(),
        issues: review
            .issues
            .into_iter()
            .map(download_source_issue)
            .collect(),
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
        export: transfer.export.map(|progress| kadr_ui::ExportProgress {
            written_bytes: progress.written_bytes,
            total_bytes: progress.total_bytes,
        }),
    }
}

fn seconds(value: f64) -> Option<u64> {
    (value.is_finite() && value >= 0.0 && value < u64::MAX as f64).then_some(value as u64)
}

pub(super) fn library_row(item: LibraryItem) -> LibraryRow {
    let progress = item.progress.as_ref();
    let details = match progress {
        Some(progress) if progress.completed => {
            UiText::localized("Просмотр завершён", "Finished watching")
        }
        _ if item.episode.is_some() => {
            let episode = item.episode.as_ref().expect("checked episode");
            let (season, number) = (episode.season, episode.number);
            UiText::localized_owned(
                format!("Сезон {season}, серия {number}"),
                format!("Season {season}, episode {number}"),
            )
        }
        Some(_) => UiText::localized("Есть сохранённая позиция", "Watch position saved"),
        None if item.opened_at.is_some() => UiText::localized("Ранее открыто", "Previously opened"),
        None if item.favorite => UiText::localized("Добавлено", "Added"),
        None => UiText::localized("Источник подготовлен", "Source prepared"),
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

pub(super) fn next_episode(offer: kadr_engine::NextEpisode) -> kadr_ui::NextEpisode {
    use kadr_engine::NextEpisodeState as EngineState;
    use kadr_ui::NextEpisodeState as UiState;

    kadr_ui::NextEpisode {
        id: offer.id,
        season: offer.episode.season,
        number: offer.episode.number,
        state: match offer.state {
            EngineState::Available => UiState::Available,
            EngineState::Preparing => UiState::Preparing,
            EngineState::Ready => UiState::Ready,
        },
    }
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
    fn download_actions_preserve_ids_and_exact_removal_targets() {
        use kadr_engine::{Command, DownloadTarget as EngineTarget};
        use kadr_ui::{DownloadAction as Action, DownloadId, DownloadTarget};

        let id = DownloadId::new(i64::MAX - 3);
        let raw = id.as_i64();
        assert!(matches!(
            download_command(&Action::Refresh),
            Some(Command::RefreshDownloads)
        ));
        assert!(
            matches!(download_command(&Action::Pause(id)), Some(Command::PauseDownload(value)) if value.as_i64() == raw)
        );
        assert!(
            matches!(download_command(&Action::Resume(id)), Some(Command::ResumeDownload(value)) if value.as_i64() == raw)
        );
        assert!(
            matches!(download_command(&Action::Retry(id)), Some(Command::RetryDownload(value)) if value.as_i64() == raw)
        );
        assert!(
            matches!(download_command(&Action::Cancel(id)), Some(Command::CancelDownload(value)) if value.as_i64() == raw)
        );
        assert!(
            matches!(download_command(&Action::Play(id)), Some(Command::PlayDownload { id, resume: true }) if id.as_i64() == raw)
        );
        assert!(
            matches!(download_command(&Action::PlayFromStart(id)), Some(Command::PlayDownload { id, resume: false }) if id.as_i64() == raw)
        );
        assert!(download_command(&Action::Play(DownloadId::new(0))).is_none());

        for (ui, engine) in [
            (
                DownloadTarget::Film("trakt:movie:12".into()),
                EngineTarget::Film("trakt:movie:12".into()),
            ),
            (
                DownloadTarget::Episode {
                    media_id: "trakt:show:12".into(),
                    season: 2,
                    episode: 3,
                },
                EngineTarget::Episode {
                    media_id: "trakt:show:12".into(),
                    season: 2,
                    episode: 3,
                },
            ),
            (
                DownloadTarget::Season {
                    media_id: "trakt:show:12".into(),
                    season: 2,
                },
                EngineTarget::Season {
                    media_id: "trakt:show:12".into(),
                    season: 2,
                },
            ),
        ] {
            assert!(
                matches!(download_command(&Action::Remove(ui)), Some(Command::RemoveDownloads(target)) if target == engine)
            );
        }
    }

    #[test]
    fn download_snapshot_keeps_queue_order_and_display_safe_failures() {
        use kadr_engine::{DownloadFailure as Failure, DownloadState as Engine};
        use kadr_ui::DownloadState as Ui;

        let mut snapshot = crate::desktop_downloads::tests::snapshot("/data".into());
        let title = &mut snapshot.titles[0];
        title.media.id = "trakt:show:12".into();
        title.media.kind = MediaKind::Series;
        let states = [
            (Engine::Queued, Ui::Queued),
            (Engine::Downloading, Ui::Downloading),
            (Engine::Paused, Ui::Paused),
            (Engine::WaitingForDestination, Ui::WaitingForDestination),
            (
                Engine::Failed(Failure::InsufficientSpace),
                Ui::Failed(UiText::localized(
                    "На диске недостаточно места.",
                    "There isn’t enough disk space.",
                )),
            ),
            (Engine::Ready, Ui::Ready),
            (Engine::Missing, Ui::Missing),
        ];
        let ids = [47, 46, 45, 44, 43, 42, 41];
        title.items = states
            .iter()
            .zip(ids)
            .map(|((state, _), id)| kadr_engine::DownloadItem {
                id: kadr_engine::DownloadId::new(id).unwrap(),
                episode: Some(kadr_engine::LibraryEpisode {
                    season: 4,
                    number: 2,
                }),
                state: *state,
                verified_bytes: 64,
                total_bytes: Some(128),
                quality: Some("1080p".into()),
                language: Some("ru".into()),
            })
            .collect();
        let view = downloads(snapshot);
        assert_eq!((view.used_bytes, view.free_bytes), (256, Some(8192)));
        let title = &view.titles[0];
        assert_eq!(
            title.media.attribution.as_str(kadr_ui::Language::Russian),
            "Метаданные: Trakt"
        );
        assert!(title.media.poster_url.is_none());
        assert!(title.media.backdrop_url.is_none());
        for (item, ((_, state), id)) in title.items.iter().zip(states.iter().zip(ids)) {
            assert_eq!(item.id.as_i64(), id);
            assert_eq!(&item.state, state);
            assert_eq!(item.episode, Some((4, 2)));
            assert_eq!((item.verified_bytes, item.total_bytes), (64, Some(128)));
            assert_eq!(item.quality.as_deref(), Some("1080p"));
            assert_eq!(item.language.as_deref(), Some("ru"));
        }
    }

    #[test]
    fn title_automatic_values_override_global_preferences() {
        let inherited = playback_overrides(kadr_ui::PlaybackOptions::default());
        assert_eq!(inherited, kadr_engine::PlaybackOverrides::default());

        let explicit = playback_overrides(kadr_ui::PlaybackOptions {
            preferred_resolution: Some(None),
            preferred_language: Some(Some("ru".into())),
            subtitles_off: Some(false),
        });
        assert_eq!(explicit.preferred_resolution, Some(None));
        assert_eq!(explicit.preferred_language, Some(Some("ru".into())));
        assert_eq!(
            explicit.subtitles,
            Some(kadr_engine::SubtitlePreference::PlayerDefault)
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
        assert!(
            card.attribution
                .as_str(kadr_ui::Language::Russian)
                .contains("Автор")
        );
        assert!(
            card.attribution
                .as_str(kadr_ui::Language::Russian)
                .contains("CC BY")
        );
        assert!(
            card.attribution
                .as_str(kadr_ui::Language::Russian)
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
        assert_eq!(
            row.details.as_str(kadr_ui::Language::Russian),
            "Сезон 2, серия 3"
        );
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
        assert_eq!(
            row.details.as_str(kadr_ui::Language::Russian),
            "Просмотр завершён"
        );
        assert_eq!(row.position, Some(61));
        assert_eq!(row.duration, None);
        assert!(row.completed);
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
            viewing: false,
            media_id: String::new(),
            episode: None,
            export: Some(kadr_engine::ExportProgress {
                written_bytes: 4096,
                total_bytes: None,
            }),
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
        assert!(!transfer.viewing);
        assert_eq!(
            transfer.export,
            Some(kadr_ui::ExportProgress {
                written_bytes: 4096,
                total_bytes: None,
            })
        );
    }

    #[test]
    fn saved_local_video_is_not_labeled_as_http_or_torrent() {
        assert_eq!(source_kind(None), UiSourceKind::LocalFile);
    }
}

pub(super) fn embedded_control(action: &kadr_ui::PlayerAction) -> kadr_engine::EmbeddedControl {
    use kadr_engine::EmbeddedControl as Engine;
    use kadr_ui::PlayerAction as Ui;
    match *action {
        Ui::TogglePause => Engine::TogglePause,
        Ui::Seek(position) => Engine::Seek(position as f64 / 1000.),
        Ui::SeekRelative(delta) => Engine::SeekRelative(f64::from(delta)),
        Ui::Volume(volume) => Engine::Volume(f64::from(volume)),
        Ui::ToggleMute => Engine::ToggleMute,
        Ui::Speed(percent) => Engine::Speed(f64::from(percent) / 100.),
        Ui::CaptionScale(percent) => Engine::CaptionScale(f64::from(percent) / 100.),
        Ui::CaptionPosition(percent) => Engine::CaptionPosition(percent),
        Ui::Audio(track) => Engine::Audio(track),
        Ui::Subtitle(track) => Engine::Subtitle(track),
        Ui::TorrentSubtitle(_) => unreachable!("subtitle downloads are dispatched separately"),
    }
}

pub(super) fn embedded_state(
    state: kadr_engine::EmbeddedState,
    subtitle_pending: Option<usize>,
) -> kadr_ui::PlayerState {
    let diagnostics = [
        state.video_size.map(|(w, h)| format!("{w} × {h}")),
        state.video_codec,
        state.audio_codec,
        state.fps.map(|fps| format!("{fps:.2} FPS")),
    ]
    .into_iter()
    .flatten()
    .collect();
    kadr_ui::PlayerState {
        loaded: state.loaded,
        failed: state.failed,
        seeking: state.seeking,
        buffered: state.buffered,
        chapters: state.chapters,
        speed: state.speed,
        caption_scale: state.caption_scale,
        dropped_frames: state.dropped_frames,
        buffer_seconds: state.buffer_seconds,
        diagnostics,
        position: state.position,
        duration: state.duration,
        seekable: state.seekable,
        paused: state.paused,
        muted: state.muted,
        buffering: state.buffering,
        volume: state.volume,
        subtitle_pending,
        subtitle_error: state.subtitle_error,
        tracks: state
            .tracks
            .into_iter()
            .map(|track| {
                let mut name = match (track.title, track.language) {
                    (Some(title), Some(language)) => format!("{title} · {language}"),
                    (Some(name), None) | (None, Some(name)) => name,
                    (None, None) => format!("#{}", track.id),
                };
                for detail in [
                    (!track.subtitle).then_some(track.codec).flatten(),
                    track
                        .channels
                        .filter(|channels| *channels > 0)
                        .map(|channels| format!("{channels} ch")),
                    track.forced.then(|| "Forced".into()),
                    track.hearing_impaired.then(|| "SDH".into()),
                ]
                .into_iter()
                .flatten()
                {
                    name.push_str(" · ");
                    name.push_str(&detail);
                }
                kadr_ui::PlayerTrack {
                    id: track.id,
                    subtitle: track.subtitle,
                    selected: track.selected,
                    name,
                }
            })
            .collect(),
    }
}
